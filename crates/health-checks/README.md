# rustnx-health-checks

Health checks for RustNX: registered checks with tags and timeouts, aggregated status, and HTTP endpoints for liveness and readiness probes.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `health-checks` feature.

## Install

```toml
[dependencies]
rustnx-web = "0.15"
rustnx-health-checks = "0.15"
```

## Example

```rust,no_run
use rustnx_health_checks::{
    HealthCheckOptions, HealthCheckResult, HealthChecksServiceCollectionExt,
    HealthChecksWebApplicationExt,
};
use rustnx_web::WebApplication;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_health_checks()
        .add_fn_check("self", |_| async { HealthCheckResult::healthy() });

    let mut app = builder.build();
    app.map_health_checks("/health")?;
    app.map_health_checks_with("/ready", HealthCheckOptions::default().with_tag("ready"))?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

`rustnx-data`'s `DatabaseHealthCheck::new(pool)` adds a `SELECT 1` readiness check for a database.

## Documentation

- [Health checks](https://github.com/nxigma/rustnx/blob/main/docs/health-checks.md)
- [API reference](https://docs.rs/rustnx-health-checks)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
