# Logging (`rustnx::hosting` & `rustnx::web`)

`rustnx::hosting` configures `tracing` from `Logging:LogLevel` in `Configuration` (with `RUST_LOG` override support), and `rustnx::web` provides HTTP request logging middleware.

## Configuring Log Levels

In `appsettings.json`:

```json
{
  "Logging": {
    "LogLevel": {
      "Default": "Information",
      "rustnx_web": "Debug",
      "hyper": "Warning"
    }
  }
}
```

`HostApplicationBuilder::build()` and `WebApplicationBuilder::build()` automatically read `Logging:LogLevel`, register `LoggingOptions` in DI, and install the `tracing` subscriber via `try_init()`.

## HTTP Request Logging Middleware

Enable request logging on `WebApplication`:

```rust
use rustnx::web::{HttpLoggingOptions, WebApplication};

let mut app = WebApplication::builder().build();
app.use_http_logging_with(HttpLoggingOptions {
    include_query: true,
    skip_paths: vec!["/health".to_string()],
});
```

Requests are logged with method, path, status code, and latency (`elapsed_ms`), using `info` for `< 400`, `warn` for `4xx`, and `error` for `5xx` or unhandled errors.
