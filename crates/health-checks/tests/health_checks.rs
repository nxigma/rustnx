use std::sync::Arc;
use std::time::Duration;

use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use rustnx_health_checks::{
    HealthCheckOptions, HealthCheckRegistration, HealthCheckResult,
    HealthChecksServiceCollectionExt, HealthChecksWebApplicationExt, HealthStatus,
};
use rustnx_web::WebApplication;

fn get_request(path: &str) -> Request<Empty<bytes::Bytes>> {
    Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Empty::new())
        .unwrap()
}

async fn read_json(response: rustnx_web::WebResponse) -> serde_json::Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn health_checks_aggregates_status_filters_tags_and_enforces_timeouts() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_health_checks()
        .add_fn_check("self", |_| async {
            HealthCheckResult::healthy().with_description("process alive")
        })
        .add_registration(
            HealthCheckRegistration::new(
                "cache",
                Arc::new(FnWrapper(|_| async {
                    HealthCheckResult::degraded("high latency").with_data("latency_ms", 120)
                })),
            )
            .with_tags(["ready"]),
        )
        .add_registration(
            HealthCheckRegistration::new(
                "slow_db",
                Arc::new(FnWrapper(|_| async {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    HealthCheckResult::healthy()
                })),
            )
            .with_tags(["ready"])
            .with_timeout(Duration::from_millis(15)),
        );

    let mut app = builder.build();
    app.map_health_checks("/health").unwrap();
    app.map_health_checks_with("/live", HealthCheckOptions::default().with_tag("live"))
        .unwrap();
    app.map_health_checks_with("/ready", HealthCheckOptions::default().with_tag("ready"))
        .unwrap();

    // /health runs all checks -> slow_db times out -> 503 Unhealthy
    let health = app.handle(get_request("/health")).await;
    assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = read_json(health).await;
    assert_eq!(body["status"], "Unhealthy");
    assert_eq!(body["entries"]["self"]["status"], "Healthy");
    assert_eq!(body["entries"]["cache"]["status"], "Degraded");
    assert_eq!(body["entries"]["slow_db"]["status"], "Unhealthy");

    // /live has no checks matching "live" -> 200 Healthy
    let live = app.handle(get_request("/live")).await;
    assert_eq!(live.status(), StatusCode::OK);
    let live_body = read_json(live).await;
    assert_eq!(live_body["status"], "Healthy");

    // /ready runs cache + slow_db -> 503 Unhealthy
    let ready = app.handle(get_request("/ready")).await;
    assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn degraded_check_returns_configured_status_code() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_health_checks()
        .add_fn_check("redis", |_| async {
            HealthCheckResult::degraded("warm-up")
        });

    let mut app = builder.build();
    app.map_health_checks_with(
        "/health",
        HealthCheckOptions {
            degraded_status_code: StatusCode::TOO_MANY_REQUESTS,
            ..Default::default()
        },
    )
    .unwrap();

    let res = app.handle(get_request("/health")).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = read_json(res).await;
    assert_eq!(body["status"], "Degraded");
    assert_eq!(
        HealthStatus::Healthy.combine(HealthStatus::Degraded),
        HealthStatus::Degraded
    );
}

struct FnWrapper<F>(F);

impl<F, Fut> rustnx_health_checks::HealthCheck for FnWrapper<F>
where
    F: Fn(rustnx_health_checks::HealthCheckContext) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = HealthCheckResult> + Send + 'static,
{
    fn check(
        &self,
        context: rustnx_health_checks::HealthCheckContext,
    ) -> rustnx_health_checks::HealthCheckFuture<'_> {
        Box::pin((self.0)(context))
    }
}
