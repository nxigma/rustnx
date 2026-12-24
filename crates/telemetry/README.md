# rustnx-telemetry

Observability for RustNX: W3C `traceparent` propagation, an in-memory ring buffer of recent spans, Prometheus metrics, and a live server-sent events stream of span waterfalls.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `telemetry` feature.

It integrates with `tracing` and `tracing-subscriber`, so every `tracing::info_span!` or `#[tracing::instrument]` in handlers, data access, or background services flows into the telemetry stream.

## Install

```toml
[dependencies]
rustnx-web = "0.15"
rustnx-telemetry = "0.15"
```

## Example

```rust,no_run
use rustnx_telemetry::{TelemetryServiceCollectionExt, TelemetryWebApplicationExt};
use rustnx_web::WebApplication;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.services().add_telemetry(|o| {
        o.service_name = "orders-api".to_string();
    });

    let mut app = builder.build();
    app.use_telemetry();                    // traceparent, X-Trace-Id, spans, request metrics
    app.map_metrics("/metrics")?;           // Prometheus
    app.map_telemetry("/_rustnx/telemetry")?; // live SSE stream, or ?mode=snapshot

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

The telemetry endpoints expose internal details: protect them with authorization or keep them off public listeners.

## Documentation

- [Logging](https://github.com/nxigma/rustnx/blob/main/docs/logging.md)
- [HTTP client (trace context)](https://github.com/nxigma/rustnx/blob/main/docs/http-client.md#w3c-trace-context)
- [API reference](https://docs.rs/rustnx-telemetry)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
