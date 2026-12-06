<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./resources/images/rustnx-lockup-white.svg" />
    <img src="./resources/images/rustnx-lockup-black.svg" alt="RustNX" width="320" />
  </picture>
</p>

<p align="center">
  <strong>Enterprise Web Application Framework and Modular Workspace System for Rust</strong>
</p>

<p align="center">
  <a href="https://crates.io/crates/rustnx-web"><img src="https://img.shields.io/crates/v/rustnx-web?color=2563eb&label=crates.io" alt="crates.io version" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-2563eb.svg" alt="License: MIT" /></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/rust-%3E%3D1.85.0-047857" alt="Rust Version" /></a>
  <img src="https://img.shields.io/badge/status-experimental-d97706.svg" alt="Status: Experimental" />
  <img src="https://img.shields.io/badge/OpenAPI-3.1-4d7c0f.svg" alt="OpenAPI 3.1" />
  <img src="https://img.shields.io/badge/UI-Scalar-4f46e5.svg" alt="Scalar UI" />
</p>

<p align="center">
  <a href="./docs/quick-start.md"><strong>Explore Official Documentation &amp; Quick Start &rarr;</strong></a>
</p>

---

## Overview

RustNX is a backend application framework and workspace orchestration system designed for building structured, maintainable, and high-throughput services in Rust.

### Core Architectural Pillars

- **Modular Workspace System**: Cargo workspaces with DAG-driven incremental compilation, strict crate boundary enforcement, and structured inter-crate dependency wiring.
- **Enterprise Dependency Injection**: Structured lifetime semantics (`Singleton`, `Scoped`, `Transient`) with isolated per-request lifecycles, circular dependency diagnostics, and deterministic reverse-order drop/cleanup.
- **High-Performance Web API**: Layered middleware pipeline, hierarchical route grouping, declarative parameter extraction with compile-time type safety, and RFC 7807 Problem Details error handling.
- **Integrated API Documentation**: First-class OpenAPI 3.1 metadata extraction (`rustnx-openapi`) and embedded, zero-configuration interactive reference documentation powered by Scalar (`rustnx-scalar`).
- **Coordinated Lifecycle & Resilience**: Predictable graceful shutdown orchestration, asynchronous cooperative cancellation via `CancellationToken`, and request execution deadline enforcement.
- **Unified Developer Tooling**: Comprehensive command-line interface for project scaffolding, compilation, execution, testing, and continuous watch-mode development.

## CLI (Core)

The first CLI slice lives in `apps/cli` and is backed by `crates/core`. It
delegates build, run, test, and clean to Cargo, and scaffolds new Rust
projects.

```bash
cargo run -p rustnx-cli -- new console Hello
cargo run -p rustnx-cli -- graph
cargo run -p rustnx-cli -- workspace list
```

See [docs/cli.md](./docs/cli.md) for the full command reference.

## Web (Core)

The first web slice lives in `crates/web` and integrates with `rustnx-hosting`
for per-request service scopes.

```rust
use http::StatusCode;
use rustnx_web::{FromRoute, Results, WebApplication};

let mut app = WebApplication::builder().build();

app.map_get("/hello/:name", |FromRoute(name): FromRoute<String>| async move {
    Results::text(StatusCode::OK, format!("Hello, {name}!"))
})?;

app.run(([127, 0, 0, 1], 3000)).await?;
```

Run the bundled example with `cargo run -p rustnx-web --example hello`.

## Documentation

- [Quick Start](./docs/quick-start.md)
- [CLI Reference](./docs/cli.md)
- [Routing & Endpoints](./docs/routing.md)
- [Route Groups](./docs/route-groups.md)
- [Declarative Binding (`From*`)](./docs/declarative-binding.md)
- [HTTP Context & Lifecycle](./docs/http-context.md)
- [Middleware](./docs/middleware.md)
- [CORS](./docs/cors.md)
- [Forwarded Headers](./docs/forwarded-headers.md)
- [Rate Limiting](./docs/rate-limiting.md)
- [Endpoint Filters](./docs/endpoint-filters.md)
- [Responses](./docs/responses.md)
- [Exception Handling & Problem Details](./docs/exception-handling.md)
- [Dependency Injection](./docs/dependency-injection.md)
- [Configuration](./docs/configuration.md)
- [Options Pattern](./docs/options.md)
- [Hosted Services & Lifecycle](./docs/hosted-services.md)
- [Logging](./docs/logging.md)
- [Health Checks](./docs/health-checks.md)
- [Data Access (`rustnx-data`)](./docs/data.md)
- [Authentication & Authorization (`rustnx-auth`)](./docs/auth.md)

## Trademark Notice

RustNX is an independent open-source project and is not affiliated with, sponsored by, or endorsed by the Rust Foundation or the Rust Project.
