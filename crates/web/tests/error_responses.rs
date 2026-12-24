//! Errors returned as `Err` and rejected request bodies still pass through the middleware,
//! which sees the final status: logs, CORS headers, and the endpoint are checked here;
//! metrics and trace headers in `rustnx-telemetry`'s tests.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{RequestContext, Results, WebApplication, WebError};

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (buffer, tracing::subscriber::set_default(subscriber))
}

fn post(uri: &str, headers: &[(&str, &str)], body: &'static [u8]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method("POST").uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(Full::new(Bytes::from_static(body))).unwrap()
}

fn log_line<'a>(logs: &'a str, path: &str) -> &'a str {
    logs.lines()
        .find(|line| {
            line.contains("rustnx_web::logging") && line.contains(&format!("path={path} "))
        })
        .unwrap_or_else(|| panic!("no log line for {path} in:\n{logs}"))
}

#[tokio::test]
async fn http_logging_records_the_final_status_of_errors() {
    let (logs, _guard) = capture_logs();
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| opts.max_body_size_bytes = 8);
    let mut app = builder.build();
    app.use_http_logging();
    app.map_post("/upload", || async { Results::ok() }).unwrap();
    app.map_get("/boom", || async {
        Err::<rustnx_web::WebResponse, _>(WebError::Internal("database down".into()))
    })
    .unwrap();

    let not_found = app.handle(post("/missing", &[], b"")).await;
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    let too_large = app.handle(post("/upload", &[], b"0123456789")).await;
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let failed = app
        .handle(Request::get("/boom").body(Full::new(Bytes::new())).unwrap())
        .await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let logs = logs.text();
    let line = log_line(&logs, "/missing");
    assert!(
        line.contains("WARN") && line.contains("status=404"),
        "{line}"
    );
    let line = log_line(&logs, "/upload");
    assert!(
        line.contains("WARN") && line.contains("status=413"),
        "{line}"
    );
    let line = log_line(&logs, "/boom");
    assert!(
        line.contains("ERROR") && line.contains("status=500"),
        "{line}"
    );
    assert!(line.contains("database down"), "{line}");
}

#[tokio::test]
async fn a_rejected_body_runs_the_middleware_but_never_the_endpoint() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| opts.max_body_size_bytes = 8);
    builder.add_cors(|cors| {
        cors.add_default_policy(|policy| {
            policy.with_origins(["https://app.example.com"]);
        });
    });
    let mut app = builder.build();
    app.use_cors();

    let seen_rejected = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&seen_rejected);
    app.use_middleware(move |ctx: RequestContext, next| {
        let seen = Arc::clone(&seen);
        async move {
            seen.store(ctx.is_body_rejected(), Ordering::SeqCst);
            next.run(ctx).await
        }
    });

    let called = Arc::new(AtomicBool::new(false));
    let endpoint_called = Arc::clone(&called);
    app.map_post("/upload", move || {
        let called = Arc::clone(&endpoint_called);
        async move {
            called.store(true, Ordering::SeqCst);
            Results::ok()
        }
    })
    .unwrap();

    let response = app
        .handle(post(
            "/upload",
            &[("origin", "https://app.example.com")],
            b"0123456789",
        ))
        .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // The browser can read the 413 instead of reporting a CORS failure.
    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert!(seen_rejected.load(Ordering::SeqCst));
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn antiforgery_does_not_mask_an_oversized_upload_with_a_403() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| opts.max_body_size_bytes = 8);
    builder.add_antiforgery(|af| {
        af.with_secret(vec![7u8; 32]);
    });
    let mut app = builder.build();
    app.use_antiforgery();
    app.map_post("/documents", || async { Results::ok() })
        .unwrap();

    let response = app
        .handle(post(
            "/documents",
            &[("content-type", "multipart/form-data; boundary=x")],
            b"--x\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\nlarge\r\n--x--\r\n",
        ))
        .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn an_error_log_line_keeps_the_request_span() {
    use tracing::Instrument;

    let (logs, _guard) = capture_logs();
    let mut app = WebApplication::builder().build();
    // Stands in for `use_telemetry`, which runs the rest of the pipeline in its span.
    app.use_middleware(|ctx: RequestContext, next| async move {
        let span = tracing::info_span!("http.request", trace_id = "4bf92f35");
        next.run(ctx).instrument(span).await
    });
    app.use_http_logging();

    let response = app
        .handle(
            Request::get("/missing")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let logs = logs.text();
    let line = log_line(&logs, "/missing");
    assert!(
        line.contains("http.request{trace_id=\"4bf92f35\"}"),
        "{line}"
    );
}
