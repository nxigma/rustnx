# Hosted Services & Lifecycle (`rustnx::hosting`)

`HostApplicationBuilder` and `Host` coordinate configuration layering, DI validation, `HostedService` startup/shutdown, `BackgroundService` execution, signal handling (`SIGINT` / `SIGTERM`), and deterministic `AsyncDispose` cleanup.

## `HostApplicationBuilder`

```rust
use rustnx::hosting::{
    BackgroundFuture, BackgroundService, CancellationToken, HostApplicationBuilder,
    HostServiceCollectionExt, Result,
};

struct Worker;

impl BackgroundService for Worker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async move {
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut builder = HostApplicationBuilder::new();
    builder.services.add_background_service(|_| Ok(Worker));

    let mut host = builder.build()?;
    host.run().await
}
```

`HostApplicationBuilder::new()` automatically layers `appsettings.json` (optional), `appsettings.<Environment>.json` (optional), environment variables, and optional CLI arguments (`HostApplicationBuilder::with_args`), and enables `validate_on_build: true`.

## Lifecycle Order

1. `Host::start()` runs all `StartupValidator` implementations before starting any service.
2. Each `HostedService` starts in registration order. `HostOptions::startup_timeout` (default 30s) is a single deadline for the whole startup phase, not a per-service timeout. If a later service fails or times out on start, already-started services are stopped in reverse order and the `ServiceProvider` is disposed before returning the error.
3. A service whose `start()` fails or is cancelled must clean up its own partial resources. The host only calls `stop()` for services whose `start()` completed successfully.
4. `HostApplicationLifetime::application_started()` is cancelled once all services are running.
5. `Host::run()` waits for `SIGINT`, `SIGTERM`, or `HostApplicationLifetime::stop_application()`.
6. `Host::stop()` cancels `application_stopping()`, stops every started `HostedService` in reverse registration order, and then runs `ServiceProvider::dispose().await`. Each service gets its own `HostOptions::shutdown_timeout` (default 30s), and a slow or failing service does not prevent earlier services from being stopped. Provider disposal is a separate phase with the same timeout. Finally `application_stopped()` is cancelled.

## `BackgroundService` Error Behavior

By default (`BackgroundServiceExceptionBehavior::StopHost`), an `Err` or panic from `BackgroundService::execute()` triggers host shutdown and propagates from `Host::run()`. Set `BackgroundServiceExceptionBehavior::Ignore` on `HostOptions` to keep the host running on background task errors or panics.

## `WebApplication` Integration

`WebApplicationBuilder` is backed by `HostApplicationBuilder`, and `WebServer` coordinates the full `Host` lifecycle around the HTTP server:

```rust
use rustnx::hosting::{HostServiceCollectionExt, OptionsServiceCollectionExt};
use rustnx::web::WebApplication;

let mut builder = WebApplication::builder_with_args(std::env::args().skip(1));
let env_name = builder.environment().environment_name.clone();
let port = builder
    .configuration()
    .get_string("Server:Port")
    .and_then(|p| p.parse::<u16>().ok())
    .unwrap_or(3000);

builder
    .services()
    .add_options::<ServerOptions>()
    .bind_configuration("Server")
    .validate_on_start();
builder.services().add_background_service(|_| Ok(Worker));

let mut app = builder.try_build()?;
// `run()` / `bind().await?.run()` runs Host::start(), serves HTTP requests,
// waits for SIGINT/SIGTERM or stop_application(), drains connections,
// and runs Host::stop() + AsyncDispose on shutdown.
app.run(([127, 0, 0, 1], port)).await?;
```
