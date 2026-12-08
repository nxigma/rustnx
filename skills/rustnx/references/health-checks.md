# Health Checks

Module: `rustnx::health_checks` (enable the `health-checks` feature on `rustnx`).

Canonical doc: `docs/health-checks.md`.

## Register and Map

```rust
use rustnx::health_checks::{
    HealthCheckOptions, HealthCheckResult, HealthChecksServiceCollectionExt,
    HealthChecksWebApplicationExt,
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

- `add_health_checks()` returns a builder; `add_fn_check(name, check)` registers a closure check.
- Implement `HealthCheck` for reusable or DI-backed checks.
- `map_health_checks(path)` exposes all checks; `map_health_checks_with(path, options)` filters by tag and applies timeouts.
- `HealthCheckOptions` supports `.with_tag(...)` and `.with_tags([...])`.

## Results

- `HealthCheckResult::healthy()`, `::degraded(description)`, `::unhealthy(description)`.
- `.with_description(...)`, `.with_error(...)`, and structured data are available on the result.
- Aggregate status: `Healthy` or `Degraded` returns `200 OK`; `Unhealthy` returns `503 Service Unavailable`.
- The response is a JSON `HealthReport` with `status`, `total_duration_ms`, and per-check `entries`, plus `Cache-Control: no-store, no-cache`.
- Raw database errors stay out of the public payload unless `.with_error_details(true)` is enabled.

## Database Probe

```rust
use rustnx::data::DatabaseHealthCheck;
use rustnx::health_checks::HealthChecksServiceCollectionExt;

builder
    .services()
    .add_health_checks()
    .add_check("database", DatabaseHealthCheck::new(pool));
```

Use a `ready` tag for dependency readiness and leave liveness checks dependency-free so a failing database does not restart the process.
