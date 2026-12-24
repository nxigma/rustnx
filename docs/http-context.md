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
| `trace_identifier()` | Correlation ID for the current request: the trace id of an incoming `traceparent` or of the trace `use_telemetry` started (the same value as `X-Trace-Id`), else `rustnx-<process>-<sequence>` with a random prefix per process |
| `set_trace_identifier(id)` | Sets it, for tracing middleware; returns `false` if it was already read or set |
| `cancellation_token()` | Cooperative `CancellationToken` cancelled on timeout or server shutdown |
| `insert_item` / `get_item` / `insert_typed_item` / `get_typed_item` | Per-request state dictionary and type-keyed feature bag (`items`) |

## Lifecycle Hooks (`on_starting` & `on_completed`)

Register callbacks before the response is finalized using `on_starting` and `on_completed`:

```rust
app.use_middleware(|ctx, next| async move {
    let started = std::time::Instant::now();

    ctx.on_starting(move |response| {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if let Ok(val) = rustnx::web::HeaderValue::from_str(&format!("app;dur={elapsed_ms:.1}")) {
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
    opts.header_read_timeout = Some(Duration::from_secs(30)); // Default: 30s, slowloris protection
    opts.body_read_timeout = Some(Duration::from_secs(30)); // Default: 30s -> 408 Request Timeout
    opts.max_connections = Some(10_000); // Default: 10 000 concurrent connections
    opts.per_core_workers = Some(4); // Experimental, Unix only: N dedicated worker threads
});
```

- **`max_body_size_bytes`**: Enforced both on `Content-Length` headers and incrementally while streaming body frames. The `413` still passes through the middleware (CORS headers, logs, metrics), but the endpoint is not called; `context.is_body_rejected()` tells middleware that the body is missing.
- **Per-route override**: `.with_max_body_size_bytes(bytes)` on a route builder or route group overrides the server default for those endpoints, so a single upload or webhook route can accept larger (or smaller) bodies without weakening every route.
- **`request_timeout`**: Cancels the request's `CancellationToken` before dropping the handler future and returns `503 Service Unavailable` (`https://nxigma.dev/problems/timeout`).
- **`header_read_timeout`**: Maximum time to receive the request line and headers. Slow or stalled clients are disconnected. `None` disables it.
- **`body_read_timeout`**: Maximum time to receive the full request body. On expiry the server returns `408 Request Timeout` with `Connection: close`. `None` disables it.
- **`max_connections`**: Maximum concurrently open connections. When reached, the server stops accepting until a connection closes (pending clients wait in the OS backlog). `None` disables it.
- **`per_core_workers`** (experimental, Unix only): serves connections on N dedicated threads, each with its own single-threaded runtime and `SO_REUSEPORT` listener; a connection never moves between threads. `None` (default) serves on the caller's shared runtime. While the server runs, other processes of the same user can bind the same port.
- Transient `accept()` failures (for example `EMFILE` when file descriptors run out) are logged and retried after a short backoff; they never stop the server.
- `run()` shuts down gracefully on `SIGINT` and `SIGTERM` (Ctrl+C on non-Unix platforms).
- Long-lived SSE or streaming handlers should stop when `cancellation_token()` is cancelled; otherwise graceful drain can wait until `shutdown_drain_timeout` expires. SSE responses can chain `.with_cancellation(context.cancellation_token().clone())` to stop automatically.

## Request Service Scope

Every request gets its own DI scope (`context.services()`). After the response is produced and `on_completed` callbacks have run, the scope is disposed, so services registered with `add_scoped_disposable` / `add_transient_disposable` are released once per request. If the request is aborted (client disconnect, connection dropped at shutdown), the scope is still disposed in the background.
