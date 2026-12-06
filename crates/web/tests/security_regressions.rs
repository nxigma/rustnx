//! Regression tests for the High findings of the lifecycle/HTTP security audit:
//! request scope disposal (L-01), connection/header/body timeouts (H-01), connection limits,
//! and rejecting `allow_any_origin()` + `allow_credentials()` CORS policies (H-03).
//!
//! SIGTERM handling (L-02) and `accept()` errors (H-02) mutate process-wide state (signal
//! handlers, `RLIMIT_NOFILE`) and live in their own test binaries.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body::{Body, Frame};
use http_body_util::Full;
use rustnx_hosting::{AsyncDispose, DisposeFuture};
use rustnx_web::{
    CancellationToken, CorsPolicy, DEFAULT_BODY_READ_TIMEOUT, DEFAULT_HEADER_READ_TIMEOUT,
    DEFAULT_MAX_CONNECTIONS, HttpServerOptions, RequestContext, Results, WebApplication,
    WebApplicationBuilder, WebError, WebResponse, WebResult,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------------

fn get(uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

struct RunningServer {
    port: u16,
    shutdown: CancellationToken,
    handle: JoinHandle<WebResult<()>>,
}

impl RunningServer {
    async fn start(app: WebApplication) -> Self {
        let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
        let port = server.listening_port();
        let shutdown = CancellationToken::new();
        let token = shutdown.clone();
        let handle = tokio::spawn(async move { server.run_with_shutdown(token).await });
        Self {
            port,
            shutdown,
            handle,
        }
    }

    async fn connect(&self) -> TcpStream {
        TcpStream::connect(("127.0.0.1", self.port)).await.unwrap()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.handle.await.unwrap().unwrap();
    }
}

/// Reads until the peer closes the connection, failing the test if that takes longer than
/// `limit`.
async fn read_until_closed(stream: &mut TcpStream, limit: Duration) -> String {
    let mut raw = Vec::new();
    tokio::time::timeout(limit, stream.read_to_end(&mut raw))
        .await
        .expect("server did not close the connection in time")
        .unwrap_or_default();
    String::from_utf8_lossy(&raw).into_owned()
}

// ---------------------------------------------------------------------------------------------
// L-01: request scope disposal
// ---------------------------------------------------------------------------------------------

struct ScopedResource {
    disposed: Arc<AtomicUsize>,
}

impl AsyncDispose for ScopedResource {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            self.disposed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

struct TransientResource {
    disposed: Arc<AtomicUsize>,
}

impl AsyncDispose for TransientResource {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            self.disposed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

fn builder_with_disposables(
    scoped: &Arc<AtomicUsize>,
    transient: &Arc<AtomicUsize>,
) -> WebApplicationBuilder {
    let mut builder = WebApplication::builder();
    let scoped = Arc::clone(scoped);
    builder.services().add_scoped_disposable(move |_| {
        Ok(ScopedResource {
            disposed: Arc::clone(&scoped),
        })
    });
    let transient = Arc::clone(transient);
    builder.services().add_transient_disposable(move |_| {
        Ok(TransientResource {
            disposed: Arc::clone(&transient),
        })
    });
    builder
}

async fn wait_for_count(counter: &AtomicUsize, expected: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while counter.load(Ordering::SeqCst) != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected {expected} disposals, saw {}",
            counter.load(Ordering::SeqCst)
        )
    });
}

#[tokio::test]
async fn request_scope_disposables_are_disposed_after_every_request() {
    let scoped = Arc::new(AtomicUsize::new(0));
    let transient = Arc::new(AtomicUsize::new(0));
    let seen_in_on_completed = Arc::new(Mutex::new(Vec::new()));
    let mut app = builder_with_disposables(&scoped, &transient).build();

    let observed = Arc::clone(&scoped);
    let recorded = Arc::clone(&seen_in_on_completed);
    app.map_get("/work", move |ctx: RequestContext| {
        let observed = Arc::clone(&observed);
        let recorded = Arc::clone(&recorded);
        async move {
            // Resolved twice: the scoped instance is shared, the transient one is not.
            let _a = ctx.services().get::<ScopedResource>().unwrap();
            let _b = ctx.services().get::<ScopedResource>().unwrap();
            let _t1 = ctx.services().get::<TransientResource>().unwrap();
            let _t2 = ctx.services().get::<TransientResource>().unwrap();

            ctx.on_completed(move |_| async move {
                // Completion hooks run before the request scope is torn down.
                recorded
                    .lock()
                    .unwrap()
                    .push(observed.load(Ordering::SeqCst));
            });
            Results::text(StatusCode::OK, "ok")
        }
    })
    .unwrap();

    let first = app.handle(get("/work")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(scoped.load(Ordering::SeqCst), 1);
    assert_eq!(transient.load(Ordering::SeqCst), 2);

    let second = app.handle(get("/work")).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(scoped.load(Ordering::SeqCst), 2);
    assert_eq!(transient.load(Ordering::SeqCst), 4);
    assert_eq!(*seen_in_on_completed.lock().unwrap(), vec![0, 1]);
}

#[tokio::test]
async fn request_scope_is_disposed_when_handler_errors_or_panics() {
    let scoped = Arc::new(AtomicUsize::new(0));
    let transient = Arc::new(AtomicUsize::new(0));
    let mut app = builder_with_disposables(&scoped, &transient).build();

    app.map_get("/panic", |ctx: RequestContext| async move {
        let _resource = ctx.services().get::<ScopedResource>().unwrap();
        if ctx.path() == "/panic" {
            panic!("handler failure");
        }
        Results::text(StatusCode::OK, "unreachable")
    })
    .unwrap();

    app.map_get("/error", |ctx: RequestContext| async move {
        let _resource = ctx.services().get::<ScopedResource>().unwrap();
        Err::<WebResponse, _>(WebError::Internal("handler error".into()))
    })
    .unwrap();

    let response = app.handle(get("/panic")).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(scoped.load(Ordering::SeqCst), 1);

    let error_response = app.handle(get("/error")).await;
    assert_eq!(error_response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(scoped.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn request_scope_is_disposed_when_request_future_is_dropped() {
    let scoped = Arc::new(AtomicUsize::new(0));
    let transient = Arc::new(AtomicUsize::new(0));
    let mut app = builder_with_disposables(&scoped, &transient).build();

    app.map_get("/hang", |ctx: RequestContext| async move {
        let _resource = ctx.services().get::<ScopedResource>().unwrap();
        std::future::pending::<()>().await;
        Results::text(StatusCode::OK, "unreachable")
    })
    .unwrap();

    // Simulates a client disconnect: hyper drops the in-flight request future.
    let outcome = tokio::time::timeout(Duration::from_millis(50), app.handle(get("/hang"))).await;
    assert!(outcome.is_err(), "handler should still be pending");

    wait_for_count(&scoped, 1).await;
}

// ---------------------------------------------------------------------------------------------
// H-01: header/body timeouts and connection limit
// ---------------------------------------------------------------------------------------------

#[test]
fn server_options_enable_protective_limits_by_default() {
    let options = HttpServerOptions::default();
    assert_eq!(
        options.header_read_timeout,
        Some(DEFAULT_HEADER_READ_TIMEOUT)
    );
    assert_eq!(options.body_read_timeout, Some(DEFAULT_BODY_READ_TIMEOUT));
    assert_eq!(options.max_connections, Some(DEFAULT_MAX_CONNECTIONS));
}

#[tokio::test]
async fn slow_request_headers_are_cut_off_by_header_read_timeout() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.header_read_timeout = Some(Duration::from_millis(200));
    });
    let mut app = builder.build();
    app.map_get("/", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();
    let server = RunningServer::start(app).await;

    // Slowloris: start a request but never finish the header block.
    let mut stream = server.connect().await;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Slow: 1\r\n")
        .await
        .unwrap();

    let raw = read_until_closed(&mut stream, Duration::from_secs(3)).await;
    assert!(!raw.contains("200 OK"), "unexpected response: {raw}");

    server.stop().await;
}

/// A request body that yields one chunk and then never completes.
struct StalledBody {
    sent_first: bool,
}

impl Body for StalledBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.sent_first {
            Poll::Pending
        } else {
            self.sent_first = true;
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"ab")))))
        }
    }
}

#[tokio::test]
async fn stalled_request_body_returns_408_and_closes_connection() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.body_read_timeout = Some(Duration::from_millis(100));
    });
    let mut app = builder.build();
    app.map_post("/upload", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, format!("bytes={}", ctx.body().len()))
    })
    .unwrap();

    let request = Request::builder()
        .method("POST")
        .uri("/upload")
        .body(StalledBody { sent_first: false })
        .unwrap();

    let response = tokio::time::timeout(Duration::from_secs(2), app.handle(request))
        .await
        .expect("body read must be bounded by body_read_timeout");
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    assert_eq!(response.headers()["connection"], "close");
}

#[tokio::test]
async fn slow_body_over_tcp_gets_408_instead_of_holding_the_connection() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.body_read_timeout = Some(Duration::from_millis(200));
    });
    let mut app = builder.build();
    app.map_post("/upload", |ctx: RequestContext| async move {
        Results::text(StatusCode::OK, format!("bytes={}", ctx.body().len()))
    })
    .unwrap();
    let server = RunningServer::start(app).await;

    let mut stream = server.connect().await;
    stream
        .write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nab")
        .await
        .unwrap();

    let raw = read_until_closed(&mut stream, Duration::from_secs(3)).await;
    assert!(
        raw.starts_with("HTTP/1.1 408"),
        "unexpected response: {raw}"
    );

    server.stop().await;
}

#[test]
fn request_timeout_error_maps_to_408() {
    let response = WebError::RequestTimeout.into_response();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
}

#[tokio::test]
async fn max_connections_applies_backpressure_until_a_connection_closes() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.max_connections = Some(1);
        opts.header_read_timeout = None;
    });
    let mut app = builder.build();
    app.map_get("/", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();
    let server = RunningServer::start(app).await;

    // Occupies the only connection slot without sending anything.
    let idle = server.connect().await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut waiting = server.connect().await;
    waiting
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    let mut buf = [0_u8; 64];
    let blocked = tokio::time::timeout(Duration::from_millis(200), waiting.read(&mut buf)).await;
    assert!(
        blocked.is_err(),
        "second connection must not be served while the limit is reached"
    );

    drop(idle);
    let raw = read_until_closed(&mut waiting, Duration::from_secs(3)).await;
    assert!(
        raw.starts_with("HTTP/1.1 200"),
        "unexpected response: {raw}"
    );

    server.stop().await;
}

// ---------------------------------------------------------------------------------------------
// H-03: CORS any-origin + credentials
// ---------------------------------------------------------------------------------------------

#[test]
fn cors_policy_rejects_any_origin_with_credentials() {
    let mut builder = CorsPolicy::builder();
    builder.allow_any_origin().allow_credentials();
    let error = builder
        .try_build()
        .err()
        .expect("insecure policy must be rejected");
    assert!(error.to_string().contains("allow_any_origin"));

    let mut ok = CorsPolicy::builder();
    ok.with_origins(["https://app.example.com"])
        .allow_credentials();
    assert!(ok.try_build().is_ok());
}

#[test]
fn web_application_build_fails_for_insecure_default_cors_policy() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_default_policy(|policy| {
            policy.allow_any_origin().allow_credentials();
        });
    });

    let error = builder.try_build().err().expect("insecure CORS must fail");
    assert!(error.to_string().contains("allow_credentials"), "{error}");
}

#[test]
fn web_application_build_fails_for_insecure_named_cors_policy() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_policy("Partners", |policy| {
            policy.allow_any_origin().allow_credentials();
        });
    });

    let error = builder.try_build().err().expect("insecure CORS must fail");
    assert!(error.to_string().contains("Partners"), "{error}");
}

#[test]
#[should_panic(expected = "allow_credentials")]
fn web_application_build_panics_for_insecure_cors_policy() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_default_policy(|policy| {
            policy.allow_any_origin().allow_credentials();
        });
    });

    let _ = builder.build();
}
