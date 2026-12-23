<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./resources/images/rustnx-lockup-white.svg" />
    <img src="./resources/images/rustnx-lockup-black.svg" alt="RustNX" width="320" />
  </picture>
</p>

<p align="center">
  <strong>Structured Backend Application Framework and Workspace CLI for Rust</strong>
</p>

<p align="center">
  <a href="https://crates.io/crates/rustnx"><img src="https://img.shields.io/crates/v/rustnx?color=2563eb&label=crates.io" alt="crates.io version" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-2563eb.svg" alt="License: MIT" /></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/rust-%3E%3D1.88.0-047857" alt="Rust Version" /></a>
  <img src="https://img.shields.io/badge/status-pre--1.0-d97706.svg" alt="Status: pre-1.0" />
</p>

<p align="center">
  <a href="./docs/quick-start.md"><strong>Explore Documentation &amp; Quick Start &rarr;</strong></a>
</p>

---

## Overview

RustNX is a backend application framework and Cargo workspace CLI for building structured, maintainable services in Rust.

### What's Implemented

- **Dependency Injection & Hosting (`rustnx::hosting`)**: `Singleton`/`Scoped`/`Transient` lifetimes, case-insensitive configuration & `Options<T>` validation, and `HostedService` / `BackgroundService` graceful lifecycles ([DI](./docs/dependency-injection.md), [Configuration](./docs/configuration.md), [Hosted Services](./docs/hosted-services.md)).
- **HTTP Client (`rustnx::http`)**: Hyper + rustls HTTP/1.1 client with timeouts, bounded responses, `traceparent` propagation, and `ResiliencePipeline` integration ([HTTP Client](./docs/http-client.md)).
- **Web API (`rustnx::web`)**: Hyper HTTP/1.1 server with radix routing, `From*` extractors, middleware, CORS, rate limiting, antiforgery, Problem Details, SSE, and static/embedded assets ([Routing](./docs/routing.md), [Middleware](./docs/middleware.md), [Static Files](./docs/static-files.md)).
- **Authentication & Authorization (`rustnx::auth`)**: Cookie auth, JWT Bearer / OIDC / OAuth, API Key, `ClaimsPrincipal`, and policy/role authorization ([Auth](./docs/auth.md), [Auth Security](./docs/auth-security.md)).
- **Data Access & Migrations (`rustnx::data`, `rustnx-data-build`)**: EF Core-style `#[derive(Entity)]` / `#[derive(DbContext)]`, typed queries, relations (`include`, navigation expressions), row locks, native SQLite/Postgres/MySQL types & `ValueConverter`, change tracking, transactions, and atomic migrations ([Data Access](./docs/data.md)).
- **Observability & Health Checks (`rustnx::telemetry`, `rustnx::health_checks`)**: W3C `traceparent` correlation, live SSE span waterfall, Prometheus `/metrics`, request logging, and tagged `/health` endpoints ([Logging](./docs/logging.md), [Health Checks](./docs/health-checks.md)).
- **Resilience (`rustnx::resilience`)**: Composable `ResiliencePipeline` (fallback, retry with jitter, token-bucket rate limiter, circuit breaker, timeout) with `CancellationToken` support.
- **OpenAPI 3.1 (`rustnx::openapi`)**: Typed `api_*` endpoint introspection, Draft 2020-12 `$ref` schema generation, `/openapi/v1.json`, and optional Scalar UI ([OpenAPI](./docs/openapi.md)).
- **Workspace & Project CLI (`rustnx-cli`, `rustnx-core`)**: Cargo workspace scaffolding, member/dependency management, dependency graph inspection, `rustnx db` commands, and watch mode ([CLI Reference](./docs/cli.md)).

## Stability

RustNX is pre-1.0. Following Cargo's SemVer rules for `0.x`, a minor release (`0.13` → `0.14`)
may contain breaking changes, while patch releases (`0.14.0` → `0.14.1`) stay compatible: depend
on `rustnx = "0.14"` to receive patches only. From 0.9 on, breaking changes are marked
**Breaking** in the [changelog](./CHANGELOG.md). APIs documented as experimental may change in
any release.

RustNX has not had an independent security audit yet; security fixes are covered by
regression tests (see `crates/web/tests/security_regressions.rs`, and
[docs/auth-security.md](./docs/auth-security.md) for authentication).

## Workspace Crates

| Crate | Path | Purpose |
| --- | --- | --- |
| `rustnx` | [`crates/rustnx`](./crates/rustnx) | Main crate (`rustnx::{hosting, web, auth, data, health_checks, openapi, resilience, telemetry, http, prelude}`) |
| `rustnx-hosting` | [`crates/hosting`](./crates/hosting) | DI container, configuration, options, and host lifecycle |
| `rustnx-web` | [`crates/web`](./crates/web) | HTTP server, routing, extractors, middleware, and Problem Details |
| `rustnx-http` | [`crates/http`](./crates/http) | Built-in HTTP/1 client with tracing, resilience pipelines, and optional TLS |
| `rustnx-auth` | [`crates/auth`](./crates/auth) | JWT Bearer, API Key, and policy/role authorization |
| `rustnx-openapi` | [`crates/openapi`](./crates/openapi) | OpenAPI 3.1 document generation, `$ref` components, and export |
| `rustnx-data` | [`crates/data`](./crates/data) | Entities, contexts, typed queries, change tracking, interceptors, and migrations |
| `rustnx-data-macros` | [`crates/data-macros`](./crates/data-macros) | `#[derive(Entity)]`, `#[derive(DbContext)]`, and `#[derive(FromRow)]` |
| `rustnx-data-build` | [`crates/data-build`](./crates/data-build) | Compile-time migration discovery and codegen (`build.rs`) |
| `rustnx-health-checks` | [`crates/health-checks`](./crates/health-checks) | Health check aggregation, timeouts, and `/health` endpoints |
| `rustnx-resilience` | [`crates/resilience`](./crates/resilience) | Polly-modeled retry, rate limiter, circuit breaker, timeout, and fallback pipelines |
| `rustnx-telemetry` | [`crates/telemetry`](./crates/telemetry) | W3C `traceparent`, Prometheus `/metrics`, and live SSE span streaming |
| `rustnx-core` | [`crates/core`](./crates/core) | Cargo workspace discovery, `petgraph` DAG, and `Cargo.toml` helpers |
| `rustnx-cli` | [`apps/cli`](./apps/cli) | `rustnx` CLI binary wrapping Cargo, scaffolding, and migrations |

## CLI

`apps/cli` (backed by `crates/core` and `crates/data`) wraps Cargo commands and manages workspace manifests, path references, and SQL migrations:

```bash
cargo run -p rustnx-cli -- new webapi HelloApi
cargo run -p rustnx-cli -- graph
cargo run -p rustnx-cli -- workspace list
```

See [docs/cli.md](./docs/cli.md) for the full command reference.

## Quick Start

```toml
[dependencies]
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
rustnx = { version = "0.14", features = ["web"] }
```

```rust
use rustnx::web::{FromRoute, Results, StatusCode, WebApplication};

let mut app = WebApplication::builder().build();

app.map_get("/hello/:name", |FromRoute(name): FromRoute<String>| async move {
    Results::text(StatusCode::OK, format!("Hello, {name}!"))
})?;

app.run(([127, 0, 0, 1], 3000)).await?;
```

Run the bundled example with `cargo run -p rustnx-web --example hello`.

## Roadmap

### 0.14.1 — Workspace tooling (`rustnx-cli`, `rustnx-core`)

- `--affected` builds and tests, crate boundary checks from `rustnx.toml` (including external dependencies per layer, usable from `cargo test`), and `rustnx target size` / `gc` / `tune` to keep `target/` small ([v0.14.1 roadmap](./docs/roadmap-v0.14.1.md)).

### 0.15.0 — Real-world data and access (`rustnx-data`, `rustnx-auth`, `rustnx-web`)

- Upserts on natural keys with inserted/updated counts, `distinct_on`, an official raw-SQL path that maps to entities, filters reusable in raw SQL, custom column types (PostGIS example), database-backed API keys with hashing, caching, and DI, per-plan rate limits from a claim, and leaner driver features ([v0.15.0 roadmap](./docs/roadmap-v0.15.0.md)).

### 0.16.0 — Migrations from the model (`rustnx-data`, `rustnx-cli`)

- Model snapshots and schema diffing that generate migrations (`rustnx db migrations add <name>`), using the store types recorded in 0.13.0.

### Later

- **Static asset pipeline (`rustnx-web`)**: the dependency-free `AssetProvider` core, `map_assets`, SPA `map_fallback_to_file`, and optional `rust-embed` / `include-dir` adapters are implemented. Remaining work:
  - Build-time asset manifest and direct route registration instead of per-request filesystem probes.
  - Build-time Brotli/Gzip precompression with `Accept-Encoding` negotiation.
  - Zero-copy serving for small assets and an optional built-in embedding macro.
- **Typed responses & unified OpenAPI routing (`rustnx-web`, `rustnx-openapi`)**: introduce `TypedResults` concrete response types (`Ok<T>`, `Created<T>`, `NoContent`, `NotFound`, `SseResponse`, and union/branching helpers) that emit OpenAPI status/payload metadata directly from handler return types, and unify `map_*` / `api_*` into a single registration path.
- **Auth polish (`rustnx-auth`, `rustnx-web`)**: `IClaimsTransformation`, `AddPolicyScheme` (cookie vs bearer per request), `CookieSecurePolicy` + HTTPS redirection, and certificate/Negotiate schemes if needed.

## Documentation

- [Quick Start](./docs/quick-start.md)
- [CLI Reference](./docs/cli.md)
- [Routing & Endpoints](./docs/routing.md)
- [Static Files & Assets](./docs/static-files.md)
- [Route Groups](./docs/route-groups.md)
- [Declarative Binding (`From*`)](./docs/declarative-binding.md)
- [HTTP Context & Lifecycle](./docs/http-context.md)
- [Middleware](./docs/middleware.md)
- [CORS](./docs/cors.md)
- [Forwarded Headers](./docs/forwarded-headers.md)
- [Rate Limiting](./docs/rate-limiting.md)
- [HTTP Client](./docs/http-client.md)
- [Endpoint Filters](./docs/endpoint-filters.md)
- [Responses](./docs/responses.md)
- [Exception Handling & Problem Details](./docs/exception-handling.md)
- [Dependency Injection](./docs/dependency-injection.md)
- [Configuration](./docs/configuration.md)
- [Options Pattern](./docs/options.md)
- [Hosted Services & Lifecycle](./docs/hosted-services.md)
- [Logging](./docs/logging.md)
- [Health Checks](./docs/health-checks.md)
- [OpenAPI 3.1](./docs/openapi.md)
- [Data Access](./docs/data.md)
- [Authentication & Authorization](./docs/auth.md)
- [Authentication security model](./docs/auth-security.md)
- [Antiforgery (CSRF)](./docs/antiforgery.md)
- [Data Protection](./docs/data-protection.md)
- [ADR 0001: OpenAPI 3.1 & Schema Binding](./docs/decisions/0001-openapi-3-1-and-schema-binding.md)
- [ADR 0002: EF Core-Style Data Model & Typed Queries](./docs/decisions/0002-ef-core-style-data-model-and-typed-queries.md) (accepted)
- [v0.12.0 Roadmap: EF Core-Style Data Model & Typed Queries](./docs/roadmap-v0.12.0.md) (released in 0.12.0)
- [v0.13.0 Roadmap: Native Database Types & Driver Dispatch](./docs/roadmap-v0.13.0.md) (released in 0.13.0)
- [v0.14.0 Roadmap: Relations in Queries](./docs/roadmap-v0.14.0.md) (released in 0.14.0)
- [v0.14.1 Roadmap: Workspace Tooling](./docs/roadmap-v0.14.1.md) (planned)
- [v0.15.0 Roadmap: Real-World Data and Access](./docs/roadmap-v0.15.0.md) (planned)

## Trademark Notice

RustNX is an independent open-source project and is not affiliated with, sponsored by, or endorsed by the Rust Foundation or the Rust Project.
