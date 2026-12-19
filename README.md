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

- **Dependency Injection & Hosting (`rustnx::hosting`)**: `Singleton` (`add_singleton_instance` alias), `Scoped`, and `Transient` lifetimes, build-time singleton validation, ASP.NET Core-style dual-node case-insensitive `Configuration` (`Memory`, `Json`, env vars with raw-string preservation & Linux `MAIL`-safe coexistence, CLI args) with case-insensitive `bind` / `bind_root`, `Options<T>` validation, `HostedService` / `BackgroundService` lifecycles with configurable restart supervision (`BackgroundServiceOptions`, `RestartPolicy`, exponential backoff), startup/per-service shutdown timeouts, `SIGINT`/`SIGTERM` graceful shutdown, and deterministic reverse-order `AsyncDispose`.
- **HTTP Client (`rustnx::http`)**: Built-in HTTP/1.1 client (`HttpClient`, hyper + rustls with TLS on by default) with buffered requests/responses, per-attempt and connect timeouts, bounded response bodies, automatic W3C `traceparent` propagation, `ResiliencePipeline` integration (retry, circuit breaker, per-key token bucket), a pluggable `Transport`, and `add_http_client` DI registration.
- **Web API (`rustnx::web`)**: Hyper HTTP/1.1 server with slow-client timeouts (`header_read_timeout`, `body_read_timeout`), `max_connections` backpressure, bind address diagnostics, radix routing, nested route groups, declarative `From*` extractors, composable middleware, endpoint filters, CORS validation, trusted forwarded headers, bounded rate limiting (with IPv6 `/64` partitioning), data protection (AEAD key ring with automatic rotation and filesystem persistence), stateless antiforgery with HMAC-SHA256 or Data Protection tokens (`Antiforgery`, `AntiforgeryFilter`, `use_antiforgery`, `require_antiforgery` / `ignore_antiforgery`, `__Host-` HTTPS cookies, `X-CSRF-Token` header, `application/x-www-form-urlencoded` & `multipart/form-data` `__RequestVerificationToken` extraction, session/user binding & rotation), RFC 9457 Problem Details, `Results::bytes` / `stream_with_headers`, Server-Sent Events (`Results::sse*`, keep-alive, cancellation), static file serving (`map_static`), embedded assets (`map_assets`, `map_fallback_to_file`, optional `rust-embed` / `include-dir`), and HTTP caching (`ETag` / `Last-Modified` validators, conditional `304 Not Modified`, SHA-256 content fingerprints with immutable URL caching).
- **Authentication & Authorization (`rustnx::auth`)**: `ClaimsPrincipal`, `FromUser`, JWT Bearer (`validate_exp`, `validate_nbf`, >= 32-byte HS256 secret enforcement), API Key (`constant_time_eq`), policy/role-based authorization, fallback policies, and fail-closed middleware enforcement.
- **Data Access & Migrations (`rustnx::data`, `rustnx-data-build`)**: `sqlx`-backed `DbContext`, `DbSet` (with `QueryTrackingBehavior` / `as_no_tracking`), change tracking (`ConcurrencyConflict` enforcement), explicit `DbTransaction` & savepoints, nested `unit_of_work` / isolated `unit_of_work_new`, atomic locked SQL & code migrations (SHA-256 checksums, audit columns, non-transactional & DDL timeout options, SQLite `defer_foreign_keys`), `rustnx db` diagnostics CLI, and compile-time migration registry codegen.
- **Observability, Telemetry & Health Checks (`rustnx::telemetry`, `rustnx::health_checks`)**: W3C `traceparent` correlation on `RequestContext`, `use_telemetry` propagation + `X-Trace-Id`, `TelemetryLayer` (`tracing_subscriber::Layer` with bounded ring buffer + live SSE waterfall via `map_telemetry`), Prometheus `/metrics` (`map_metrics`), `tracing` request logging middleware, and tagged health check endpoints (`Healthy` / `Degraded` / `Unhealthy`).
- **Resilience & Fault Tolerance (`rustnx::resilience`)**: Composable `ResiliencePipeline` (`Fallback -> Retry -> RateLimiter -> CircuitBreaker -> Timeout`) with constant/linear/exponential backoff + jitter, async per-key `TokenBucketRateLimiter` for pacing outbound calls, sliding-window `CircuitBreakerHandle` with `manual_trip` / `manual_reset` chaos controls, `CancellationToken` integration, and `add_resilience` DI registration.
- **OpenAPI 3.1 (`rustnx::openapi`)**: Typed `api_*` handler introspection, single-generator Draft 2020-12 `$ref` schema components, strict undocumented-schema checks, copy-on-write endpoint overrides, `/openapi/v1.json` serving, optional Scalar UI (`openapi-scalar`), and spec export.
- **Workspace & Project CLI (`rustnx-cli`, `rustnx-core`)**: Cargo-backed CLI for project scaffolding (`console`, `library`, `webapi`), `workspace init` (`Cargo.toml`, `rustnx.toml`, `AGENTS.md`, `.agents/skills/rustnx/SKILL.md`), `Cargo.toml` workspace member management, inter-crate path dependency wiring with cycle detection, dependency graph inspection (`rustnx graph`), SQL migration commands (`rustnx db`), and watch mode.

## Stability

RustNX is pre-1.0. Following Cargo's SemVer rules for `0.x`, a minor release (`0.10` → `0.11`)
may contain breaking changes, while patch releases (`0.10.1` → `0.10.2`) stay compatible: depend
on `rustnx = "0.10"` to receive patches only. From 0.9 on, breaking changes are marked
**Breaking** in the [changelog](./CHANGELOG.md). APIs documented as experimental may change in
any release.

RustNX has not had an independent security audit yet; security fixes are covered by
regression tests (see `crates/web/tests/security_regressions.rs`).

## Workspace Crates

| Crate | Path | Purpose |
| --- | --- | --- |
| `rustnx` | [`crates/rustnx`](./crates/rustnx) | Main crate (`rustnx::{hosting, web, auth, data, health_checks, openapi, resilience, telemetry, http, prelude}`) |
| `rustnx-hosting` | [`crates/hosting`](./crates/hosting) | DI container, configuration, options, and host lifecycle |
| `rustnx-web` | [`crates/web`](./crates/web) | HTTP server, routing, extractors, middleware, and Problem Details |
| `rustnx-http` | [`crates/http`](./crates/http) | Built-in HTTP/1 client with tracing, resilience pipelines, and optional TLS |
| `rustnx-auth` | [`crates/auth`](./crates/auth) | JWT Bearer, API Key, and policy/role authorization |
| `rustnx-openapi` | [`crates/openapi`](./crates/openapi) | OpenAPI 3.1 document generation, `$ref` components, and export |
| `rustnx-data` | [`crates/data`](./crates/data) | `DbContext`, `DbSet`, change tracking, and migrations |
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
http = "1"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
rustnx = { version = "0.10", features = ["web"] }
```

```rust
use http::StatusCode;
use rustnx::web::{FromRoute, Results, WebApplication};

let mut app = WebApplication::builder().build();

app.map_get("/hello/:name", |FromRoute(name): FromRoute<String>| async move {
    Results::text(StatusCode::OK, format!("Hello, {name}!"))
})?;

app.run(([127, 0, 0, 1], 3000)).await?;
```

Run the bundled example with `cargo run -p rustnx-web --example hello`.

## Roadmap

### 0.11.0 — Authentication lifecycle + HTTP caching

Authentication grows from token validation into the full ASP.NET Core-style lifecycle. Each layer builds on the previous one; see [docs/auth.md](./docs/auth.md).

- **Core (`rustnx-auth`, `rustnx-web`)**:
  - `AuthenticationTicket` + `AuthenticationProperties` (redirect URI, `ExpiresUtc`, `IsPersistent`, `Items`).
  - `IAuthenticationService` with `authenticate` / `challenge` / `forbid` / `sign_in` / `sign_out`, per-operation default schemes, and a scheme registry.
  - Challenge/forbid responses from authorization middleware: `302` to login for browser schemes, Problem Details + `WWW-Authenticate` otherwise.
- **Data Protection (`rustnx-web`)**:
  - `IDataProtectionProvider` / `IDataProtector` with AEAD (`AES-GCM` / `ChaCha20-Poly1305`), key ids embedded in payloads, automatic rotation, and a pluggable persistent key store (in-memory + filesystem built in).
  - Shared foundation for cookie tickets, OIDC correlation cookies, and antiforgery token encryption.
- **Cookie authentication (`rustnx-auth`)**:
  - `add_cookie_authentication` (ASP.NET Core `AddCookie` shape): encrypted + authenticated ticket, sliding expiration, chunking, `Secure` / `SameSite` / `HttpOnly`, `__Host-` prefix, and `OnValidatePrincipal` / `OnSigningIn` / `OnRedirectToLogin` events.
  - Redirect login with local-only `returnUrl` validation, plus `sign_in` / `sign_out` endpoints.
- **CSRF (`rustnx-web`)**:
  - Bind antiforgery tokens to the authenticated session, rotate on sign-in/sign-out, and auto-validate state-changing endpoints.
  - `multipart/form-data` request-token extraction (`__RequestVerificationToken`) and Data Protection-backed token encryption alongside the stateless HMAC path.
- **JWT Bearer + rotating JWKS (`rustnx-auth`)**:
  - `Authority` / `MetadataAddress` discovery through `rustnx-http`.
  - JWKS cache keyed by `kid`, honouring `Cache-Control`/ETag, with periodic refresh + jitter, single-flight refresh on an unknown `kid`, and last-known-good fallback.
  - `OnTokenValidated` / `OnAuthenticationFailed` / `OnChallenge` events and optional `SaveToken`.
- **OpenID Connect + OAuth (`rustnx-auth`)**:
  - `RemoteAuthenticationHandler` with correlation cookies, `state`, `nonce`, and PKCE.
  - `add_openid_connect`: discovery, redirect to the authorization endpoint, `/signin-oidc` callback, code exchange, ID-token validation, federated sign-out, and `SaveTokens` / `GetTokenAsync`.
  - Generic `add_oauth` plus built-in provider adapters (Google, Microsoft, GitHub).
- **Security regression coverage**: cookie tampering and rotation, `state`/`nonce`/PKCE mismatches, JWKS rotation races, and challenge/return-URL handling; mapped threat by threat in [docs/auth-security.md](./docs/auth-security.md).
- **Static asset caching (`rustnx-web`)**: build-time `ETag` / `Last-Modified` metadata with `304 Not Modified`, SHA-256 content fingerprints, and immutable cache headers for fingerprinted URLs.

### 0.12.0 — EF Core-style data model + typed queries (`rustnx-data`)

The data layer gains EF Core's model and query vocabulary. Design and LINQ mapping: [ADR 0002](./docs/decisions/0002-ef-core-style-data-model-and-typed-queries.md).

- **Model metadata**:
  - `#[derive(Entity)]` with `#[key]`, `#[column(...)]`, `#[concurrency_token]`, and `#[navigation]` attributes, generating typed column handles (`Order::TOTAL_AMOUNT`) instead of column-name strings.
  - `EntityTypeConfiguration` / `EntityTypeBuilder` (EF `IEntityTypeConfiguration<T>`): precision, max length, indexes, composite keys, and relations (`has_one` / `with_many` / `has_foreign_key` / `on_delete`).
- **Application contexts**: `#[derive(DbContext)]` with typed `DbSet` fields, `OnModelCreating` / `ModelBuilder`, and `add_db_context::<T>` with options per context type, so one application can use several databases. The untyped `add_db_context` stays.
- **Typed queries** (LINQ equivalents without expression trees): typed `filter` / `order_by`, projection to tuples or `#[derive(FromRow)]` DTOs, `group_by` with aggregates, and `.stream()` (EF `AsAsyncEnumerable`). `DbQuery` stays the `IQueryable` and `Vec` / `Iterator` the `IEnumerable`; materializing is always explicit.
- **Writes**: `DbSet::upsert` / `upsert_many` (`ON CONFLICT`), set-based `execute_update` / `execute_delete`, dirty-field tracking with partial `UPDATE`, and optimistic `#[concurrency_token]` checks.
- **Pipeline hooks**: `SaveChangesInterceptor` and global query filters (soft delete, multi-tenancy) with `.ignore_query_filters()`.

### 0.13.0 — Native database types, relations, and migrations (`rustnx-data`)

- **Driver-specific `DbPool` dispatch** beyond `sqlx::AnyPool` primitive bindings, and `ValueConverter` for native types such as PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, and custom domain types. Requires PostgreSQL (and MySQL) services in CI.
- **Relations in queries**: `include` with batched split queries (no lazy-loading proxies) and navigations inside projections (`Order::CUSTOMER.then(Customer::NAME)`, `Order::ITEMS.sum(...)`).
- **Migrations from the model**: model snapshots and schema diffing that generate migrations.

### Later

- **Static asset pipeline (`rustnx-web`)**: the dependency-free `AssetProvider` core, `map_assets`, SPA `map_fallback_to_file`, and optional `rust-embed` / `include-dir` adapters are implemented. Remaining work:
  - Build-time asset manifest and direct route registration instead of per-request filesystem probes.
  - Build-time Brotli/Gzip precompression with `Accept-Encoding` negotiation.
  - Zero-copy serving for small assets and an optional built-in embedding macro.
- **Typed responses & unified OpenAPI routing (`rustnx-web`, `rustnx-openapi`)**: introduce `TypedResults` concrete response types (`Ok<T>`, `Created<T>`, `NoContent`, `NotFound`, `SseResponse`, and union/branching helpers) that emit OpenAPI status/payload metadata directly from handler return types, and unify `map_*` / `api_*` into a single registration path.
- **Auth polish (`rustnx-auth`, `rustnx-web`)**: `IClaimsTransformation`, `AddPolicyScheme` (cookie vs bearer per request), `CookieSecurePolicy` + HTTPS redirection, and certificate/Negotiate schemes if needed.
- Affected-package build/test orchestration (`--affected`) and configurable crate layer boundary checks in `rustnx-cli` / `rustnx-core`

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
- [ADR 0002: EF Core-Style Data Model & Typed Queries](./docs/decisions/0002-ef-core-style-data-model-and-typed-queries.md) (proposed)

## Trademark Notice

RustNX is an independent open-source project and is not affiliated with, sponsored by, or endorsed by the Rust Foundation or the Rust Project.
