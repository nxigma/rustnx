use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode};
use http_body::{Body, Frame};
use http_body_util::Full;
use rustnx_web::{
    CancellationToken, ExceptionHandler, ExceptionHandlerFuture, MiddlewareService, Next,
    ProblemDetails, RequestContext, Results, TIMEOUT_PROBLEM_TYPE, WebApplication, WebError,
    WebResponse,
};
use serde_json::{Value, json};

fn raw_request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn body_json(response: &WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

fn body_text(response: &WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[derive(Debug)]
struct InsufficientStockError {
    sku: String,
}

impl fmt::Display for InsufficientStockError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "insufficient stock for SKU {}", self.sku)
    }
}

impl std::error::Error for InsufficientStockError {}

struct DomainExceptionHandler;

impl ExceptionHandler for DomainExceptionHandler {
    fn try_handle<'a>(
        &'a self,
        _context: &'a RequestContext,
        error: &'a WebError,
    ) -> ExceptionHandlerFuture<'a> {
        Box::pin(async move {
            if let Some(stock_err) = error.downcast_ref::<InsufficientStockError>() {
                let problem = ProblemDetails::new(StatusCode::CONFLICT, "Insufficient Stock")
                    .with_type("https://nxigma.dev/problems/insufficient-stock")
                    .with_detail(stock_err.to_string())
                    .with_extension("sku", &stock_err.sku);
                return Ok(Some(Results::problem_details(problem)));
            }
            Ok(None)
        })
    }
}

#[tokio::test]
async fn exception_handler_chain_panic_guard_and_problem_details_customization() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_scoped(|_| Ok(DomainExceptionHandler));

    builder.add_exception_handler_fn(|_ctx, _err| async move { Ok(None) });
    builder.add_exception_handler::<DomainExceptionHandler>();
    builder.configure_exception_handler(|opts| {
        opts.include_details = false;
    });
    builder.add_problem_details(|opts| {
        opts.customize(|ctx, problem| {
            problem.instance = Some(ctx.path().to_string());
            problem.set_extension("traceId", ctx.trace_identifier());
        });
    });

    let mut app = builder.build();

    app.map_post("/orders", || async {
        Err::<WebResponse, _>(WebError::custom(InsufficientStockError {
            sku: "SKU-42".to_string(),
        }))
    })
    .unwrap();

    app.map_get("/panic", || async move {
        if true {
            panic!("secret database connection string leaked");
        }
        Results::ok()
    })
    .unwrap();

    let conflict = app.handle(raw_request("POST", "/orders")).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let body = body_json(&conflict);
    assert_eq!(
        body["type"],
        "https://nxigma.dev/problems/insufficient-stock"
    );
    assert_eq!(body["sku"], "SKU-42");

    let panicked = app.handle(raw_request("GET", "/panic")).await;
    assert_eq!(panicked.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let panic_problem = body_json(&panicked);
    assert_eq!(
        panic_problem["detail"],
        "An unexpected internal error occurred."
    );
    assert_eq!(panic_problem["instance"], "/panic");
    assert!(
        panic_problem["traceId"]
            .as_str()
            .unwrap()
            .starts_with("rustnx-")
    );

    let missing = app.handle(raw_request("GET", "/unknown-route")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let missing_problem = body_json(&missing);
    assert_eq!(missing_problem["instance"], "/unknown-route");
    assert!(missing_problem["traceId"].is_string());
}

#[tokio::test]
async fn trace_identifier_uses_valid_traceparent_and_rejects_invalid_headers() {
    let mut app = WebApplication::builder().build();
    app.map_get("/trace", |ctx: RequestContext| async move {
        rustnx_web::Results::text(StatusCode::OK, ctx.trace_identifier().to_string())
    })
    .unwrap();

    let valid = Request::builder()
        .method("GET")
        .uri("/trace")
        .header(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .body(Full::new(Bytes::new()))
        .unwrap();
    let valid_res = app.handle(valid).await;
    assert_eq!(
        valid_res.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"4bf92f3577b34da6a3ce929d0e0e4736")
    );

    for bad_header in [
        "invalid",
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
    ] {
        let invalid = Request::builder()
            .method("GET")
            .uri("/trace")
            .header("traceparent", bad_header)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let res = app.handle(invalid).await;
        let body = String::from_utf8(res.into_body().into_bytes().await.unwrap().to_vec()).unwrap();
        assert!(
            body.starts_with("rustnx-"),
            "expected fallback trace id for {bad_header:?}, got {body:?}"
        );
    }
}

struct RequestSequence(usize);

struct ScopedCorrelationMiddleware {
    seq: Arc<RequestSequence>,
}

impl MiddlewareService for ScopedCorrelationMiddleware {
    fn invoke(&self, context: RequestContext, next: Next) -> rustnx_web::router::BoxFuture {
        let seq = self.seq.0;
        Box::pin(async move {
            context.insert_item("seq", seq);
            context.on_starting(move |response| {
                response.headers_mut().insert(
                    "x-request-seq",
                    HeaderValue::from_str(&seq.to_string()).unwrap(),
                );
            });
            next.run(context).await
        })
    }
}

#[tokio::test]
async fn items_on_starting_and_on_completed_lifecycle() {
    let counter = Arc::new(AtomicUsize::new(0));
    let completed_log = Arc::new(Mutex::new(Vec::<usize>::new()));

    let mut builder = WebApplication::builder();
    let seq_counter = counter.clone();
    builder.services().add_scoped(move |_| {
        let id = seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(RequestSequence(id))
    });
    builder.services().add_scoped(|ctx| {
        Ok(ScopedCorrelationMiddleware {
            seq: ctx.get::<RequestSequence>()?,
        })
    });

    let mut app = builder.build();
    app.use_service_middleware::<ScopedCorrelationMiddleware>();

    let log_for_route = completed_log.clone();
    app.map_get("/work", move |ctx: RequestContext| {
        let log_for_route = log_for_route.clone();
        async move {
            let seq = *ctx.get_item::<usize>("seq").unwrap();

            ctx.on_completed(move |done_ctx| async move {
                let service_seq = done_ctx.services().get::<RequestSequence>().unwrap().0;
                log_for_route.lock().unwrap().push(service_seq);
            });

            ctx.on_completed(|_| async {
                panic!("completion callback failure must be suppressed");
            });

            Results::text(StatusCode::OK, format!("seq={seq}"))
        }
    })
    .unwrap();

    let first = app.handle(raw_request("GET", "/work")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["x-request-seq"], "1");
    assert_eq!(body_text(&first), "seq=1");

    let second = app.handle(raw_request("GET", "/work")).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(second.headers()["x-request-seq"], "2");
    assert_eq!(body_text(&second), "seq=2");

    assert_eq!(*completed_log.lock().unwrap(), vec![1, 2]);
}

struct ChunkedBody {
    chunks: Vec<Bytes>,
    index: usize,
}

impl Body for ChunkedBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.index < self.chunks.len() {
            let chunk = self.chunks[self.index].clone();
            self.index += 1;
            Poll::Ready(Some(Ok(Frame::data(chunk))))
        } else {
            Poll::Ready(None)
        }
    }
}

#[tokio::test]
async fn enforces_max_body_size_bytes_for_both_content_length_and_streaming_chunks() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.max_body_size_bytes = 16;
    });

    let mut app = builder.build();
    app.map_post("/upload", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, format!("bytes={}", ctx.body().len()))
    })
    .unwrap();

    let oversized_header = Request::builder()
        .method("POST")
        .uri("/upload")
        .header("content-length", "32")
        .body(Full::new(Bytes::from_static(&[b'a'; 32])))
        .unwrap();
    let res1 = app.handle(oversized_header).await;
    assert_eq!(res1.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let chunked_oversized = Request::builder()
        .method("POST")
        .uri("/upload")
        .body(ChunkedBody {
            chunks: vec![
                Bytes::from_static(b"0123456789"),
                Bytes::from_static(b"abcdefg"),
            ],
            index: 0,
        })
        .unwrap();
    let res2 = app.handle(chunked_oversized).await;
    assert_eq!(res2.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let ok_req = Request::builder()
        .method("POST")
        .uri("/upload")
        .body(ChunkedBody {
            chunks: vec![Bytes::from_static(b"hello "), Bytes::from_static(b"world")],
            index: 0,
        })
        .unwrap();
    let res3 = app.handle(ok_req).await;
    assert_eq!(res3.status(), StatusCode::OK);
    assert_eq!(body_text(&res3), "bytes=11");
}

#[tokio::test]
async fn per_route_max_body_size_overrides_server_default() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.max_body_size_bytes = 8;
    });

    let mut app = builder.build();
    app.map_post("/upload", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, format!("bytes={}", ctx.body().len()))
    })
    .unwrap()
    .with_max_body_size_bytes(16);
    app.map_post("/small", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, format!("bytes={}", ctx.body().len()))
    })
    .unwrap();

    let upload = Request::builder()
        .method("POST")
        .uri("/upload")
        .body(ChunkedBody {
            chunks: vec![Bytes::from_static(b"hello "), Bytes::from_static(b"world")],
            index: 0,
        })
        .unwrap();
    let res = app.handle(upload).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_text(&res), "bytes=11");

    let small = Request::builder()
        .method("POST")
        .uri("/small")
        .body(ChunkedBody {
            chunks: vec![Bytes::from_static(b"hello "), Bytes::from_static(b"world")],
            index: 0,
        })
        .unwrap();
    let res = app.handle(small).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let upload_too_large = Request::builder()
        .method("POST")
        .uri("/upload")
        .header("content-length", "17")
        .body(Full::new(Bytes::from_static(b"0123456789abcdefg")))
        .unwrap();
    let res = app.handle(upload_too_large).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn request_timeout_cancels_token_returns_503_and_cannot_be_swallowed() {
    let cancelled_observed = Arc::new(AtomicBool::new(false));
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.request_timeout = Some(Duration::from_millis(25));
    });
    builder.add_exception_handler_fn(|_ctx, _err| async move {
        Ok(Some(Results::text(StatusCode::OK, "swallowed")))
    });

    let mut app = builder.build();
    let observed = cancelled_observed.clone();
    app.map_get("/slow", move |token: CancellationToken| {
        let observed = observed.clone();
        async move {
            struct CancelDropGuard(CancellationToken, Arc<AtomicBool>);
            impl Drop for CancelDropGuard {
                fn drop(&mut self) {
                    if self.0.is_cancelled() {
                        self.1.store(true, Ordering::SeqCst);
                    }
                }
            }

            let _guard = CancelDropGuard(token.clone(), observed);
            tokio::time::sleep(Duration::from_millis(200)).await;
            Results::text(StatusCode::OK, "finished")
        }
    })
    .unwrap();

    let response = app.handle(raw_request("GET", "/slow")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let problem = body_json(&response);
    assert_eq!(problem["type"], TIMEOUT_PROBLEM_TYPE);
    assert_eq!(problem["status"], 503);
    assert!(cancelled_observed.load(Ordering::SeqCst));

    let _ = json!({});
}

#[tokio::test]
async fn generated_trace_identifiers_carry_a_process_prefix_and_can_be_set_once() {
    let mut app = WebApplication::builder().build();
    app.use_middleware(|ctx: RequestContext, next| async move {
        if ctx.path() == "/custom" {
            assert!(ctx.set_trace_identifier("abc123"));
            assert!(!ctx.set_trace_identifier("ignored"));
        }
        next.run(ctx).await
    });
    app.map_get("/id", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, ctx.trace_identifier().to_string())
    })
    .unwrap();
    app.map_get("/custom", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, ctx.trace_identifier().to_string())
    })
    .unwrap();

    let get = |uri: &'static str| Request::get(uri).body(Full::new(Bytes::new())).unwrap();
    let first = body_text(&app.handle(get("/id")).await);
    let second = body_text(&app.handle(get("/id")).await);
    // rustnx-<8 hex digits, random per process>-<16 hex digits, sequence>
    let parts: Vec<&str> = first.split('-').collect();
    assert_eq!(parts.len(), 3, "{first}");
    assert_eq!(parts[0], "rustnx");
    assert_eq!(parts[1].len(), 8);
    assert_eq!(parts[2].len(), 16);
    assert!(second.starts_with(&format!("rustnx-{}-", parts[1])));
    assert_ne!(first, second);

    assert_eq!(body_text(&app.handle(get("/custom")).await), "abc123");
}
