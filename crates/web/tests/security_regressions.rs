//! Regression tests for the High and Medium findings of the lifecycle/HTTP security audit:
//! request scope disposal (L-01), connection/header/body timeouts (H-01), connection limits,
//! rejecting `allow_any_origin()` + `allow_credentials()` CORS policies (H-03), exception detail
//! masking (H-04), forwarded header hardening (H-05), rate-limiter store bounds and IPv6 /64
//! partitioning (H-06), and connection abort before singleton disposal on drain timeout (L-03).
//!
//! SIGTERM handling (L-02) and `accept()` errors (H-02) mutate process-wide state (signal
//! handlers, `RLIMIT_NOFILE`) and live in their own test binaries.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body::{Body, Frame};
use http_body_util::Full;
use rustnx_hosting::{AsyncDispose, DisposeFuture, HostApplicationBuilderSettings};
use rustnx_web::{
    CancellationToken, CorsPolicy, DEFAULT_BODY_READ_TIMEOUT, DEFAULT_HEADER_READ_TIMEOUT,
    DEFAULT_MAX_CONNECTIONS, ExceptionHandlerOptions, FixedWindowLimiter, FixedWindowOptions,
    HttpServerOptions, RateLimitPolicy, RateLimiter, RequestContext, Results, SlidingWindowLimiter,
    SlidingWindowOptions, TokenBucketLimiter, TokenBucketOptions, WebApplication,
    WebApplicationBuilder, WebError, WebResponse, WebResult,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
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

// ---------------------------------------------------------------------------------------------
// H-04: exception detail masking
// ---------------------------------------------------------------------------------------------

#[test]
fn exception_handler_options_hide_details_by_default() {
    assert!(!ExceptionHandlerOptions::default().include_details);
}

#[tokio::test]
async fn internal_error_details_are_hidden_in_production_and_shown_in_development() {
    let mut prod_app = WebApplication::builder().build();
    prod_app
        .map_get("/boom", || async {
            Err::<WebResponse, _>(WebError::Internal("db password leaked".to_string()))
        })
        .unwrap();

    let prod_res = prod_app.handle(get("/boom")).await;
    assert_eq!(prod_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let prod_json: Value = serde_json::from_slice(prod_res.body().as_bytes().unwrap()).unwrap();
    assert_eq!(
        prod_json["detail"],
        "An unexpected internal error occurred."
    );

    let mut dev_app = WebApplication::builder_with_settings(HostApplicationBuilderSettings {
        environment_name: Some("Development".to_string()),
        ..Default::default()
    })
    .build();
    dev_app
        .map_get("/boom", || async {
            Err::<WebResponse, _>(WebError::Internal("db password leaked".to_string()))
        })
        .unwrap();

    let dev_res = dev_app.handle(get("/boom")).await;
    assert_eq!(dev_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let dev_json: Value = serde_json::from_slice(dev_res.body().as_bytes().unwrap()).unwrap();
    assert_eq!(dev_json["detail"], "db password leaked");
}

// ---------------------------------------------------------------------------------------------
// H-05: forwarded headers right-to-left & fail-closed allowed_hosts
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn forwarded_headers_use_rightmost_values_and_require_allowed_hosts() {
    let mut builder = WebApplication::builder();
    builder.configure_forwarded_headers(|opts| {
        opts.known_networks.push("10.0.0.0/8".to_string());
        opts.forward_limit = Some(2);
    });

    let mut app = builder.build();
    app.use_forwarded_headers();
    app.map_get("/who", |ctx: RequestContext| async move {
        Results::json(
            StatusCode::OK,
            &json!({
                "ip": ctx.client_ip(),
                "scheme": ctx.scheme(),
                "host": ctx.host(),
            }),
        )
    })
    .unwrap();

    let trusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50000);
    let shutdown = CancellationToken::new();

    // Multi-line X-Forwarded-For + spoofed leftmost proto/host + empty allowed_hosts
    let req1 = Request::builder()
        .method("GET")
        .uri("/who")
        .header("host", "internal.local")
        .header("x-forwarded-for", "1.1.1.1")
        .header("x-forwarded-for", "198.51.100.7, 10.1.2.3")
        .header("x-forwarded-proto", "http")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "evil.attacker.com")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let res1 = app
        .handle_with_peer_and_shutdown(req1, Some(trusted_peer), &shutdown)
        .await;
    let json1: Value = serde_json::from_slice(res1.body().as_bytes().unwrap()).unwrap();
    assert_eq!(json1["ip"], "198.51.100.7");
    assert_eq!(json1["scheme"], "https");
    assert_eq!(json1["host"], "internal.local");

    // RFC 7239 Forwarded with multiple elements: rightmost proto/host wins when allowed
    let mut builder2 = WebApplication::builder();
    builder2.configure_forwarded_headers(|opts| {
        opts.trust_all = true;
        opts.allowed_hosts.push("edge.nxigma.dev".to_string());
    });
    let mut app2 = builder2.build();
    app2.use_forwarded_headers();
    app2.map_get("/who", |ctx: RequestContext| async move {
        Results::json(
            StatusCode::OK,
            &json!({
                "scheme": ctx.scheme(),
                "host": ctx.host(),
            }),
        )
    })
    .unwrap();

    let req2 = Request::builder()
        .method("GET")
        .uri("/who")
        .header("host", "internal.local")
        .header(
            "forwarded",
            "for=1.2.3.4;proto=http;host=evil.attacker.com, for=203.0.113.10;proto=https;host=edge.nxigma.dev",
        )
        .body(Full::new(Bytes::new()))
        .unwrap();
    let res2 = app2.handle(req2).await;
    let json2: Value = serde_json::from_slice(res2.body().as_bytes().unwrap()).unwrap();
    assert_eq!(json2["scheme"], "https");
    assert_eq!(json2["host"], "edge.nxigma.dev");
}

// ---------------------------------------------------------------------------------------------
// H-06: bounded rate-limiter stores & IPv6 /64 partitioning
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn rate_limiters_evict_expired_entries_and_enforce_max_entries() {
    let fixed = FixedWindowLimiter::new(FixedWindowOptions {
        permit_limit: 5,
        window: Duration::from_millis(25),
    })
    .with_max_entries(2);
    assert!(fixed.acquire("k1").is_acquired());
    assert!(fixed.acquire("k2").is_acquired());
    assert!(fixed.acquire("k3").is_acquired());
    assert!(fixed.len() <= 2);

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(fixed.acquire("fresh").is_acquired());
    assert_eq!(fixed.len(), 1);

    let sliding = SlidingWindowLimiter::new(SlidingWindowOptions {
        permit_limit: 5,
        window: Duration::from_millis(25),
        segments_per_window: 2,
    })
    .with_max_entries(2);
    assert!(sliding.acquire("s1").is_acquired());
    assert!(sliding.acquire("s2").is_acquired());
    assert!(sliding.acquire("s3").is_acquired());
    assert!(sliding.len() <= 2);

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(sliding.acquire("fresh").is_acquired());
    assert_eq!(sliding.len(), 1);

    let bucket = TokenBucketLimiter::new(TokenBucketOptions {
        token_limit: 1,
        tokens_per_period: 1,
        replenishment_period: Duration::from_millis(20),
    })
    .with_max_entries(2);
    assert!(bucket.acquire("b1").is_acquired());
    assert!(bucket.acquire("b2").is_acquired());
    assert!(bucket.acquire("b3").is_acquired());
    assert!(bucket.len() <= 2);

    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(bucket.acquire("fresh").is_acquired());
    assert_eq!(bucket.len(), 1);
}

#[tokio::test]
async fn default_rate_limiter_partitions_ipv6_by_64_prefix() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(RateLimitPolicy::new(FixedWindowLimiter::new(
            FixedWindowOptions {
                permit_limit: 1,
                window: Duration::from_secs(30),
            },
        )));
    });
    let mut app = builder.build();
    app.use_rate_limiter();
    app.map_get("/v6", || async { Results::ok() }).unwrap();

    let shutdown = CancellationToken::new();
    let peer1: SocketAddr = "[2001:db8:abcd:0001::10]:4000".parse().unwrap();
    let peer2: SocketAddr = "[2001:db8:abcd:0001::99]:4001".parse().unwrap();
    let peer_other_net: SocketAddr = "[2001:db8:abcd:0002::10]:4002".parse().unwrap();

    let r1 = app
        .handle_with_peer_and_shutdown(get("/v6"), Some(peer1), &shutdown)
        .await;
    assert_eq!(r1.status(), StatusCode::OK);

    // Same /64 prefix shares the rate limit bucket
    let r2 = app
        .handle_with_peer_and_shutdown(get("/v6"), Some(peer2), &shutdown)
        .await;
    assert_eq!(r2.status(), StatusCode::TOO_MANY_REQUESTS);

    // Different /64 prefix gets its own bucket
    let r3 = app
        .handle_with_peer_and_shutdown(get("/v6"), Some(peer_other_net), &shutdown)
        .await;
    assert_eq!(r3.status(), StatusCode::OK);
}

// ---------------------------------------------------------------------------------------------
// L-03: aborting connections after drain timeout before singleton disposal
// ---------------------------------------------------------------------------------------------

struct OrderedSingleton {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl AsyncDispose for OrderedSingleton {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            self.events.lock().unwrap().push("singleton_disposed");
            Ok(())
        })
    }
}

struct HandlerDropMarker {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl Drop for HandlerDropMarker {
    fn drop(&mut self) {
        self.events.lock().unwrap().push("handler_dropped");
    }
}

#[tokio::test]
async fn shutdown_aborts_stuck_connections_before_disposing_singletons() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());

    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| {
        opts.shutdown_drain_timeout = Some(Duration::from_millis(60));
    });
    let events_disp = Arc::clone(&events);
    builder.services().add_singleton_disposable(move |_| {
        Ok(OrderedSingleton {
            events: Arc::clone(&events_disp),
        })
    });

    let mut app = builder.build();
    let _ = app.services().get::<OrderedSingleton>().unwrap();

    let entered_route = Arc::clone(&entered);
    let events_route = Arc::clone(&events);
    app.map_get("/stuck", move || {
        let entered_route = Arc::clone(&entered_route);
        let events_route = Arc::clone(&events_route);
        async move {
            let _marker = HandlerDropMarker {
                events: events_route,
            };
            entered_route.notify_one();
            std::future::pending::<()>().await;
            Results::ok()
        }
    })
    .unwrap();

    let server = RunningServer::start(app).await;
    let mut stream = server.connect().await;
    stream
        .write_all(b"GET /stuck HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();

    entered.notified().await;
    server.stop().await;

    assert_eq!(
        *events.lock().unwrap(),
        vec!["handler_dropped", "singleton_disposed"]
    );
}

// ---------------------------------------------------------------------------------------------
// H-07: ignore untrusted x-remote-addr header
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn x_remote_addr_header_is_ignored_when_peer_addr_is_absent() {
    let mut builder = WebApplication::builder();
    builder.configure_forwarded_headers(|opts| {
        opts.forward_limit = Some(1);
    });
    let mut app = builder.build();
    app.use_forwarded_headers();
    app.map_get("/who", |ctx: RequestContext| async move {
        Results::json(
            StatusCode::OK,
            &json!({
                "ip": ctx.client_ip(),
                "scheme": ctx.scheme(),
            }),
        )
    })
    .unwrap();

    let req = Request::builder()
        .method("GET")
        .uri("/who")
        .header("x-remote-addr", "127.0.0.1")
        .header("x-forwarded-for", "203.0.113.50")
        .header("x-forwarded-proto", "https")
        .body(Full::new(Bytes::new()))
        .unwrap();

    let res = app.handle(req).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(res.body().as_bytes().unwrap()).unwrap();
    assert_eq!(body["ip"], Value::Null);
    assert_eq!(body["scheme"], "http");
}

// ---------------------------------------------------------------------------------------------
// H-08: CORS preflight respects endpoint & group CORS metadata
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn cors_preflight_respects_endpoint_policy_and_disable_cors_metadata() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_default_policy(|p| {
            p.with_origins(["https://default.example"])
                .allow_any_method();
        })
        .add_policy("PartnerOnly", |p| {
            p.with_origins(["https://partner.example"])
                .with_methods(["POST"]);
        });
    });

    let mut app = builder.build();
    app.use_cors();

    app.map_get("/items", || async { Results::ok() }).unwrap();
    app.map_post("/items", || async { Results::ok() })
        .unwrap()
        .require_cors_policy("PartnerOnly");
    app.map_get("/no-cors", || async { Results::ok() })
        .unwrap()
        .disable_cors();

    // Preflight for GET /items uses default policy
    let get_preflight = app
        .handle(
            Request::builder()
                .method("OPTIONS")
                .uri("/items")
                .header("origin", "https://default.example")
                .header("access-control-request-method", "GET")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(get_preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        get_preflight.headers()["access-control-allow-origin"],
        "https://default.example"
    );

    // Preflight for POST /items selects PartnerOnly policy
    let post_preflight_partner = app
        .handle(
            Request::builder()
                .method("OPTIONS")
                .uri("/items")
                .header("origin", "https://partner.example")
                .header("access-control-request-method", "POST")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(post_preflight_partner.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        post_preflight_partner.headers()["access-control-allow-origin"],
        "https://partner.example"
    );

    let post_preflight_default = app
        .handle(
            Request::builder()
                .method("OPTIONS")
                .uri("/items")
                .header("origin", "https://default.example")
                .header("access-control-request-method", "POST")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(post_preflight_default.status(), StatusCode::NO_CONTENT);
    assert!(
        !post_preflight_default
            .headers()
            .contains_key("access-control-allow-origin")
    );

    // Preflight for /no-cors respects disable_cors()
    let disabled_preflight = app
        .handle(
            Request::builder()
                .method("OPTIONS")
                .uri("/no-cors")
                .header("origin", "https://default.example")
                .header("access-control-request-method", "GET")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(disabled_preflight.status(), StatusCode::NO_CONTENT);
    assert!(
        !disabled_preflight
            .headers()
            .contains_key("access-control-allow-origin")
    );
}
