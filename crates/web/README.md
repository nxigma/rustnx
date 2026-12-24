# rustnx-web

The HTTP layer of RustNX: a hyper server, routing with route groups, declarative parameter binding, a middleware pipeline, and RFC 9457 Problem Details, in the style of ASP.NET Core minimal APIs.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `web` feature.

## Install

```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx-web = "0.15"
```

## Example

```rust,no_run
use rustnx_web::{FromRoute, Results, StatusCode, WebApplication};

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

## What it covers

- **Routing:** `map_get` / `map_post` / ..., route groups with shared prefixes, filters, and metadata.
- **Binding:** `FromRoute`, `FromQuery`, `FromBody`, `FromHeader`, `FromServices` (DI), and custom `FromRequest` types.
- **Middleware:** a pipeline with exception handling, CORS, forwarded headers, rate limiting (fixed and sliding window, token bucket, concurrency, and limits per plan), antiforgery, and static files.
- **Responses:** `Results` helpers, JSON, server-sent events, and Problem Details for errors.
- **Safe defaults:** body size limits, header and body read timeouts, a connection cap, and graceful shutdown (see the [security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md#security-relevant-defaults)).

Features: `rust-embed` and `include-dir` serve static files embedded in the binary.

## Documentation

- [Routing](https://github.com/nxigma/rustnx/blob/main/docs/routing.md)
- [Route groups](https://github.com/nxigma/rustnx/blob/main/docs/route-groups.md)
- [Parameter binding](https://github.com/nxigma/rustnx/blob/main/docs/declarative-binding.md)
- [Middleware](https://github.com/nxigma/rustnx/blob/main/docs/middleware.md)
- [Responses](https://github.com/nxigma/rustnx/blob/main/docs/responses.md)
- [Exception handling](https://github.com/nxigma/rustnx/blob/main/docs/exception-handling.md)
- [Rate limiting](https://github.com/nxigma/rustnx/blob/main/docs/rate-limiting.md)
- [CORS](https://github.com/nxigma/rustnx/blob/main/docs/cors.md)
- [Static files](https://github.com/nxigma/rustnx/blob/main/docs/static-files.md)
- [API reference](https://docs.rs/rustnx-web)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
