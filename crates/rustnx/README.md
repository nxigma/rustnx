# rustnx

The facade crate of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust: dependency injection, configuration, and hosted services; routing, middleware, and Problem Details; authentication and policy-based authorization; an EF Core-style data layer on sqlx; OpenAPI, health checks, resilience, telemetry, and an HTTP client.

Each part is a module behind a feature, so an application compiles only what it uses.

## Install

```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx = { version = "0.15", features = ["web", "auth", "data-postgres"] }
```

## Example

```rust,no_run
use rustnx::web::{FromRoute, Results, StatusCode, WebApplication};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = WebApplication::builder().build();

    app.map_get("/hello/:name", |FromRoute(name): FromRoute<String>| async move {
        Results::text(StatusCode::OK, format!("Hello, {name}!"))
    })?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

## Features

| Feature | Module | Crate |
|---|---|---|
| (always) | `rustnx::hosting` | [`rustnx-hosting`](https://crates.io/crates/rustnx-hosting): DI, configuration, options, hosted services |
| `web` (default) | `rustnx::web` | [`rustnx-web`](https://crates.io/crates/rustnx-web): server, routing, middleware, Problem Details |
| `auth` | `rustnx::auth` | [`rustnx-auth`](https://crates.io/crates/rustnx-auth): cookies, JWT, OpenID Connect, OAuth, API keys, policies |
| `data-sqlite`, `data-postgres`, `data-mysql` | `rustnx::data` | [`rustnx-data`](https://crates.io/crates/rustnx-data) with one driver |
| `data-uuid`, `data-chrono`, `data-time`, `data-decimal`, `data-json` | `rustnx::data` | native column types |
| `health-checks` | `rustnx::health_checks` | [`rustnx-health-checks`](https://crates.io/crates/rustnx-health-checks) |
| `openapi`, `openapi-scalar` | `rustnx::openapi` | [`rustnx-openapi`](https://crates.io/crates/rustnx-openapi), with the Scalar UI |
| `resilience` | `rustnx::resilience` | [`rustnx-resilience`](https://crates.io/crates/rustnx-resilience) |
| `http` | `rustnx::http` | [`rustnx-http`](https://crates.io/crates/rustnx-http) |
| `telemetry` | `rustnx::telemetry` | [`rustnx-telemetry`](https://crates.io/crates/rustnx-telemetry) |
| `rust-embed`, `include-dir` | `rustnx::web` | embedded static files |
| `full` | all of the above | with SQLite |

Pick one `data-<driver>`: each builds only its sqlx driver and SQL dialect. `full` includes `data-sqlite`, so a PostgreSQL application lists its features instead. Without HTTP, turn the default off: `default-features = false`. [Choosing Features](https://github.com/nxigma/rustnx/blob/main/docs/quick-start.md#choosing-features) lists what each feature brings in.

`rustnx::prelude` re-exports the common types and extension traits of the enabled modules.

## Documentation

- [Quick start](https://github.com/nxigma/rustnx/blob/main/docs/quick-start.md)
- [Routing](https://github.com/nxigma/rustnx/blob/main/docs/routing.md)
- [Dependency injection](https://github.com/nxigma/rustnx/blob/main/docs/dependency-injection.md)
- [Authentication and authorization](https://github.com/nxigma/rustnx/blob/main/docs/auth.md)
- [Data](https://github.com/nxigma/rustnx/blob/main/docs/data.md)
- [API reference](https://docs.rs/rustnx)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
