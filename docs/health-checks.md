# Health Checks (`rustnx::health_checks`)

`rustnx::health_checks` (enable the `health-checks` feature on `rustnx`) provides concurrent health probe execution, tag filtering (liveness vs readiness), per-check timeouts, and HTTP endpoint mapping.

## Registering & Mapping Health Checks

```rust
use std::sync::Arc;
use std::time::Duration;
use rustnx::health_checks::{
    HealthCheckOptions, HealthCheckRegistration, HealthCheckResult,
    HealthChecksServiceCollectionExt, HealthChecksWebApplicationExt,
};
use rustnx::web::WebApplication;

let mut builder = WebApplication::builder();
builder
    .services()
    .add_health_checks()
    .add_fn_check("self", |_| async { HealthCheckResult::healthy() });

let mut app = builder.build();
app.map_health_checks("/health")?;
app.map_health_checks_with("/ready", HealthCheckOptions::default().with_tag("ready"))?;
```

## Status Codes & Output

By default, `Healthy` and `Degraded` return `200 OK`, and `Unhealthy` returns `503 Service Unavailable` with a JSON `HealthReport` (`status`, `total_duration_ms`, and per-check `entries`) and `Cache-Control: no-store, no-cache`.
