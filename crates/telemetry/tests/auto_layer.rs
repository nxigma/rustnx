use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_telemetry::{TelemetryServiceCollectionExt, TelemetryStore, TelemetryWebApplicationExt};
use rustnx_web::{Results, WebApplication};

#[tokio::test]
async fn try_build_automatically_attaches_telemetry_layer_to_global_subscriber() {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|opts| {
        opts.service_name = "auto-layer-api".to_string();
    });

    let mut app = builder.try_build().expect("try_build should succeed");
    app.use_telemetry();
    app.map_get("/ping", || async { Results::text(StatusCode::OK, "pong") })
        .unwrap();

    let req = Request::builder()
        .method("GET")
        .uri("/ping")
        .header(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .body(Full::new(Bytes::new()))
        .unwrap();

    let res = app.handle(req).await;
    assert_eq!(res.status(), StatusCode::OK);

    let store = app.services().get::<TelemetryStore>().unwrap();
    let spans = store.snapshot();
    assert!(
        spans
            .iter()
            .any(|s| s.name == "http.request" && s.trace_id == "4bf92f3577b34da6a3ce929d0e0e4736"),
        "expected http.request span in TelemetryStore, got: {spans:?}"
    );
}
