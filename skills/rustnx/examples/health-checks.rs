use rustnx::health_checks::{
    HealthCheckOptions, HealthCheckResult, HealthChecksServiceCollectionExt,
    HealthChecksWebApplicationExt,
};
use rustnx::web::WebApplication;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_health_checks()
        .add_fn_check("self", |_| async { HealthCheckResult::healthy() })
        .add_fn_check("ready", |_| async {
            HealthCheckResult::healthy().with_description("dependencies initialized")
        });

    let mut app = builder.build();
    app.map_health_checks("/health")?;
    app.map_health_checks_with("/ready", HealthCheckOptions::default().with_tag("ready"))?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
