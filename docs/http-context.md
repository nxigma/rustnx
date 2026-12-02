# HTTP Context & Lifecycle

`RequestContext` encapsulates per-request HTTP data, scoped DI services, state storage, cooperative cancellation, and response lifecycle hooks.

## Context Members

| Method | Purpose |
|---|---|
| `method()`, `uri()`, `path()`, `query()` | Request HTTP verb, full URI, path, and raw query string |
| `param(name)` / `params()` | Decoded route parameters |
| `header(name)` / `headers()` | Case-insensitive header lookup and full `HeaderMap` |
| `body()` | Bounded request payload `Bytes` |
| `services()` | Per-request scoped `ServiceProvider` |
| `trace_identifier()` | Unique correlation ID for the current request (`tsnx-...`) |
| `cancellation_token()` | Cooperative `CancellationToken` cancelled on timeout or server shutdown |
| `insert_item` / `get_item` / `insert_typed_item` / `get_typed_item` | Per-request state dictionary and type-keyed feature bag (`items`) |

## Lifecycle Hooks (`on_starting` & `on_completed`)

Register callbacks before the response is finalized using `on_starting` and `on_completed`:

```rust
app.use_middleware(|ctx, next| async move {
    let started = std::time::Instant::now();

    ctx.on_starting(move |response| {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if let Ok(val) = http::HeaderValue::from_str(&format!("app;dur={elapsed_ms:.1}")) {
            response.headers_mut().insert("server-timing", val);
        }
    });

    ctx.on_completed(|done_ctx| async move {
        // Scoped services and request items remain accessible here;
        // errors or panics inside on_completed are suppressed safely.
        let _ = done_ctx.trace_identifier();
    });

    next.run(ctx).await
});
```

## Server Limits, Timeouts & Graceful Drain

Configure transport and execution limits via `builder.configure_server`:

```rust
use std::time::Duration;

let mut builder = WebApplication::builder();
builder.configure_server(|opts| {
    opts.max_body_size_bytes = 2 * 1024 * 1024; // Default: 1 MiB -> 413 Payload Too Large
    opts.request_timeout = Some(Duration::from_secs(15)); // -> 503 Service Unavailable
    opts.shutdown_drain_timeout = Some(Duration::from_secs(10));
});
```

- **`max_body_size_bytes`**: Enforced both on `Content-Length` headers and incrementally while streaming body frames.
- **`request_timeout`**: Cancels the request's `CancellationToken` before dropping the handler future and returns `503 Service Unavailable` (`https://tsnx.dev/problems/timeout`).
