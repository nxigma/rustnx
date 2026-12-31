---
name: rustnx
description: Build, extend, or debug Rust backend services with the RustNX framework. Use when a project depends on the `rustnx` crate or its `rustnx-*` crates, when scaffolding a RustNX workspace with the `rustnx` CLI, or when working in the RustNX repository itself. Covers hosting/DI, configuration, the web API, auth, data access and migrations, OpenAPI 3.1, health checks, and the CLI.
---

# RustNX

RustNX is a structured backend framework and Cargo workspace CLI for Rust (edition 2024, MSRV 1.88). It mirrors ASP.NET Core: a host with DI, layered configuration, typed `Options<T>`, middleware, declarative request binding, and RFC 9457 Problem Details.

This skill is the entry point. Read the linked reference or example for the task at hand instead of guessing an API.

## Core Rules

- Read the relevant reference before writing code. The repository `docs/` pages are the source of truth.
- Enable only the facade features you need: `web` (default), `auth`, `health-checks`, `openapi`, `openapi-scalar`, `rust-embed`, `include-dir`, `data`, `data-sqlite`, `data-postgres`, `data-mysql`, `resilience`, `telemetry`, `http`, or `full`. Pick exactly one `data-<driver>`; each builds only its sqlx driver and SQL dialect. `full` includes `data-sqlite`, so a PostgreSQL app lists its features instead of using `full`. Without HTTP, set `default-features = false`. Depending on `rustnx-data` directly, use `default-features = false, features = ["postgres"]` (its default is `sqlite`).
- `map_*`, `api_*`, `map_endpoint(s)`, `map_openapi`, and health-check mappings return `Result`; propagate with `?`. `group` returns a `RouteGroup` directly.
- Handlers take up to 8 typed extractors in any order. At most one `FromBody<T>` per handler.
- `FromServices<T>` resolves `Arc<T>`; register the service first.
- `map_*` routes need explicit schema registration for OpenAPI. Prefer `api_*` when the spec matters.
- Keep `docs/*.md`, `llms.txt`, and `CHANGELOG.md` in sync with behavior changes.
- Match existing style. Do not add comments unless they are necessary.

## Quick Start

```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx = { version = "0.16", features = ["web"] }
```

```rust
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

## Workflow

1. Identify the module: hosting/DI, web, auth, data, OpenAPI, health checks, or CLI.
2. Read the matching reference below and open the full `docs/` page for edge cases.
3. Start from the closest example and adapt it. Do not invent methods or types.
4. Register dependencies before building the app; registration order matters for configuration and middleware.
5. Verify with `cargo fmt`, `cargo clippy`, and the relevant `cargo test`.

## Task Router

| Task | Read |
| --- | --- |
| Add an endpoint, group, extractor, middleware, or error response | [references/web.md](references/web.md) |
| Register services, bind configuration, add options, run background work | [references/hosting.md](references/hosting.md) |
| Protect routes with JWT, API keys, roles, or policies | [references/auth.md](references/auth.md) |
| Query a database, track changes, transact, or migrate | [references/data.md](references/data.md) |
| Generate or export an OpenAPI 3.1 document | [references/openapi.md](references/openapi.md) |
| Add liveness/readiness probes | [references/health-checks.md](references/health-checks.md) |
| Call an upstream HTTP API, retry, or rate-limit outbound calls | [docs/http-client.md](../../docs/http-client.md) |
| Scaffold or manage a workspace from the terminal | [references/cli.md](references/cli.md) |
| Avoid common mistakes | [references/pitfalls.md](references/pitfalls.md) |
| Change RustNX itself | [references/repository.md](references/repository.md) |

## Examples

| Example | Shows |
| --- | --- |
| [examples/minimal-api.rs](examples/minimal-api.rs) | Builder, route, `FromRoute`, `Results` |
| [examples/dependency-injection.rs](examples/dependency-injection.rs) | Singleton and scoped services, `FromServices` |
| [examples/configuration-options.rs](examples/configuration-options.rs) | Layered configuration, `Options<T>`, validation |
| [examples/route-groups.rs](examples/route-groups.rs) | Prefix groups, `FromQuery`/`FromBody`/`FromHeader` |
| [examples/middleware.rs](examples/middleware.rs) | DI-resolved `MiddlewareService` and request items |
| [examples/auth-jwt.rs](examples/auth-jwt.rs) | JWT bearer, roles, and policies |
| [examples/data-sqlite.rs](examples/data-sqlite.rs) | `#[derive(Entity)]`, `#[derive(DbContext)]`, typed query, soft-delete filter, `save_changes` |
| [examples/openapi.rs](examples/openapi.rs) | `api_*`, schema derive, strict spec, Scalar |
| [examples/health-checks.rs](examples/health-checks.rs) | Tagged health endpoints |
| [examples/background-worker.rs](examples/background-worker.rs) | `HostApplicationBuilder` and `BackgroundService` |

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For a focused change, run `cargo test -p <crate>` and `cargo clippy -p <crate> --all-targets`.

## Canonical Documentation (repository paths)

- `docs/quick-start.md`
- `docs/dependency-injection.md`, `docs/configuration.md`, `docs/options.md`, `docs/hosted-services.md`, `docs/logging.md`
- `docs/routing.md`, `docs/static-files.md`, `docs/route-groups.md`, `docs/declarative-binding.md`, `docs/http-context.md`, `docs/middleware.md`
- `docs/responses.md`, `docs/exception-handling.md`, `docs/endpoint-filters.md`
- `docs/cors.md`, `docs/forwarded-headers.md`, `docs/rate-limiting.md`, `docs/http-client.md`
- `docs/auth.md`, `docs/data-protection.md`, `docs/data.md`, `docs/openapi.md`, `docs/health-checks.md`, `docs/cli.md`
- `docs/releasing.md` (changing RustNX itself)
- `docs/decisions/0001-openapi-3-1-and-schema-binding.md`
