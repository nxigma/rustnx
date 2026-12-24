use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use rustnx_telemetry::{
    MetricsRegistry, TelemetryOptions, TelemetryServiceCollectionExt, TelemetryStore,
    TelemetryWebApplicationExt, TraceContext, parse_traceparent,
};
use rustnx_web::{Results, WebApplication};
use tracing::Instrument;
use tracing_subscriber::layer::SubscriberExt;

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[tokio::test]
async fn use_telemetry_propagates_w3c_traceparent_and_records_metrics() {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|opts| {
        opts.service_name = "catalog-api".to_string();
        opts.service_version = "0.8.0".to_string();
    });
    let mut app = builder.build();
    app.use_telemetry();
    app.map_metrics("/metrics").unwrap();

    app.map_get("/products", |ctx: rustnx_web::RequestContext| async move {
        let trace_ctx = ctx.get_typed_item::<TraceContext>().expect("trace context");
        assert_eq!(trace_ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(
            trace_ctx.parent_span_id.as_deref(),
            Some("00f067aa0ba902b7")
        );
        Results::text(StatusCode::OK, "ok")
    })
    .unwrap();

    let incoming_traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let req = Request::builder()
        .method("GET")
        .uri("/products")
        .header("traceparent", incoming_traceparent)
        .body(Full::new(Bytes::new()))
        .unwrap();

    let res = app.handle(req).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()["x-trace-id"],
        "4bf92f3577b34da6a3ce929d0e0e4736"
    );
    let out_tp = parse_traceparent(res.headers()["traceparent"].to_str().unwrap()).unwrap();
    assert_eq!(out_tp.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_ne!(out_tp.parent_span_id, "00f067aa0ba902b7");

    let metrics_res = app.handle(request("GET", "/metrics")).await;
    assert_eq!(metrics_res.status(), StatusCode::OK);
    let body =
        String::from_utf8(metrics_res.into_body().into_bytes().await.unwrap().to_vec()).unwrap();
    assert!(
        body.contains("service_info{service_name=\"catalog-api\",service_version=\"0.8.0\"} 1")
    );
    assert!(body.contains("http_requests_total{method=\"GET\",status=\"200\"} 1"));
    assert!(body.contains("http_request_duration_seconds_count 1"));
}

#[tokio::test]
async fn generated_trace_ids_are_random_and_trace_flags_are_normalized() {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|_| {});
    let mut app = builder.build();
    app.use_telemetry();
    app.map_get("/trace", || async { Results::ok() }).unwrap();

    let first = app.handle(request("GET", "/trace")).await;
    let second = app.handle(request("GET", "/trace")).await;
    let first_tp = parse_traceparent(first.headers()["traceparent"].to_str().unwrap()).unwrap();
    let second_tp = parse_traceparent(second.headers()["traceparent"].to_str().unwrap()).unwrap();

    for tp in [&first_tp, &second_tp] {
        assert_eq!(tp.trace_id.len(), 32);
        assert!(
            tp.trace_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "trace-id must be lowercase hex, got {:?}",
            tp.trace_id
        );
        assert_ne!(tp.trace_id, "0".repeat(32));
    }
    assert_ne!(first_tp.trace_id, second_tp.trace_id);
    assert_ne!(first_tp.parent_span_id, second_tp.parent_span_id);

    for (incoming_flags, expected_flags) in [("0b", "01"), ("0a", "00")] {
        let req = Request::builder()
            .method("GET")
            .uri("/trace")
            .header(
                "traceparent",
                format!("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-{incoming_flags}"),
            )
            .body(Full::new(Bytes::new()))
            .unwrap();
        let res = app.handle(req).await;
        let out_tp = parse_traceparent(res.headers()["traceparent"].to_str().unwrap()).unwrap();
        assert_eq!(out_tp.trace_flags, expected_flags);
    }
}

#[test]
fn telemetry_layer_captures_parent_child_spans_and_streams_sse() {
    let store = TelemetryStore::new({
        let mut options = TelemetryOptions::default();
        options.service_name = "orders-api".to_string();
        options.service_version = "0.8.0".to_string();
        options.ring_buffer_capacity = 2;
        options.stream_capacity = 16;
        options
    });

    let subscriber = tracing_subscriber::registry().with(store.layer());
    let mut rx = store.subscribe();

    tracing::subscriber::with_default(subscriber, || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = tracing::info_span!(
                "http.request",
                trace_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                span_id = "1111111111111111"
            );
            async {
                let child = tracing::info_span!("db.query", table = "orders");
                async {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                .instrument(child)
                .await;
            }
            .instrument(root)
            .await;
        });
    });

    let snapshot = store.snapshot();
    assert_eq!(snapshot.len(), 2);
    assert_eq!(snapshot[0].name, "db.query");
    assert_eq!(snapshot[0].trace_id, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(
        snapshot[0].parent_span_id.as_deref(),
        Some("1111111111111111")
    );
    assert_eq!(snapshot[1].name, "http.request");

    let first_live = rx.try_recv().unwrap();
    assert_eq!(first_live.name, "db.query");
}

#[tokio::test]
async fn map_telemetry_serves_json_snapshot_and_sse_headers() {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|opts| {
        opts.service_name = "studio-test".to_string();
    });
    let mut app = builder.build();
    app.map_telemetry("/_rustnx/telemetry").unwrap();

    let snapshot_res = app
        .handle(request("GET", "/_rustnx/telemetry?mode=snapshot"))
        .await;
    assert_eq!(snapshot_res.status(), StatusCode::OK);
    assert_eq!(
        snapshot_res.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    let json: serde_json::Value =
        serde_json::from_slice(&snapshot_res.into_body().into_bytes().await.unwrap()).unwrap();
    assert_eq!(json["service_name"], "studio-test");
    assert!(json["spans"].is_array());

    let sse_res = app.handle(request("GET", "/_rustnx/telemetry")).await;
    assert_eq!(sse_res.status(), StatusCode::OK);
    assert_eq!(
        sse_res.headers()[header::CONTENT_TYPE],
        "text/event-stream; charset=utf-8"
    );
}

#[test]
fn custom_metrics_render_in_prometheus_format() {
    let registry = MetricsRegistry::new();
    registry.increment_counter(
        "orders_created_total",
        "Orders created",
        &[("region", "id")],
        3,
    );
    registry.set_gauge("queue_depth", "Pending jobs", &[], 7.0);
    registry.observe_histogram("db_query_seconds", "Query latency", 0.02);

    let out = registry.render_prometheus(&TelemetryOptions::default());
    assert!(out.contains("orders_created_total{region=\"id\"} 3"));
    assert!(out.contains("queue_depth 7"));
    assert!(out.contains("db_query_seconds_count 1"));
}

#[tokio::test]
async fn errors_are_counted_with_their_final_status_and_carry_trace_headers() {
    let mut builder = WebApplication::builder();
    builder.configure_server(|opts| opts.max_body_size_bytes = 8);
    builder.services().add_telemetry(|_| {});
    let mut app = builder.build();
    app.use_telemetry();
    app.map_metrics("/metrics").unwrap();
    app.map_post("/upload", || async { Results::ok() }).unwrap();

    // An unknown route is returned as an error and becomes a 404 after the middleware.
    let not_found = app.handle(request("GET", "/wp-admin")).await;
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    assert!(not_found.headers().contains_key("x-trace-id"));
    assert!(not_found.headers().contains_key("traceparent"));

    // A body over the limit is rejected before the endpoint, but still measured.
    let too_large = app
        .handle(
            Request::builder()
                .method("POST")
                .uri("/upload")
                .body(Full::new(Bytes::from_static(b"0123456789")))
                .unwrap(),
        )
        .await;
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(too_large.headers().contains_key("x-trace-id"));

    let metrics = app.handle(request("GET", "/metrics")).await;
    let body = String::from_utf8(metrics.into_body().into_bytes().await.unwrap().to_vec()).unwrap();
    assert!(
        body.contains("http_requests_total{method=\"GET\",status=\"404\"} 1"),
        "{body}"
    );
    assert!(
        body.contains("http_requests_total{method=\"POST\",status=\"413\"} 1"),
        "{body}"
    );
    assert!(!body.contains("status=\"500\""), "{body}");
}

#[tokio::test]
async fn problem_trace_id_matches_the_x_trace_id_header() {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|_| {});
    let mut app = builder.build();
    app.use_telemetry();
    app.map_get("/id", |ctx: rustnx_web::RequestContext| async move {
        Results::text(StatusCode::OK, ctx.trace_identifier().to_string())
    })
    .unwrap();

    // No incoming traceparent: telemetry starts a new W3C trace.
    let res = app.handle(request("GET", "/id")).await;
    let header = res.headers()["x-trace-id"].to_str().unwrap().to_string();
    let body = String::from_utf8(res.into_body().into_bytes().await.unwrap().to_vec()).unwrap();
    assert_eq!(body, header);
}
