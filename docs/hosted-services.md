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

## `BackgroundService` Error Behavior and Supervision

By default (`BackgroundServiceExceptionBehavior::StopHost`), an `Err` or panic from `BackgroundService::execute()` triggers host shutdown and propagates from `Host::run()`. Set `BackgroundServiceExceptionBehavior::Ignore` on `HostOptions` to keep the host running on background task errors or panics; ignored errors and panics are still logged with `tracing::error!`. This default policy only stops the worker: it does not restart it.

Use `add_background_service_with_options` for per-service supervision:

```rust
use std::time::Duration;
use rustnx::hosting::{
    BackgroundServiceExceptionBehavior, BackgroundServiceOptions, RestartPolicy,
    RestartExhaustedBehavior,
};

let mut options = BackgroundServiceOptions::default();
options.on_error = BackgroundServiceExceptionBehavior::Ignore;
options.restart = RestartPolicy::OnFailure;
options.backoff.initial = Duration::from_millis(500);
options.backoff.max = Duration::from_secs(30);
options.backoff.max_restarts = Some(5);
options.backoff.reset_after = Some(Duration::from_secs(60));
options.on_exhausted = RestartExhaustedBehavior::StopHost;

builder.services.add_background_service_with_options(options, |ctx| Ok(Worker));
```

`RestartPolicy::Never` is the default; `OnFailure` restarts `Err`/panic, and `Always` also restarts early `Ok(())` completion. `stop_host_on_completion` turns early completion into a fatal error and takes priority over restart. `on_error = StopHost` also prevents restart; `OnFailure` with `StopHost` is rejected at build time. Backoff uses exponential delay (1s initial, 30s max, 2x multiplier) with jitter by default; `max_restarts` counts consecutive restarts and `reset_after` resets both the count and backoff after a stable run. `None` means unlimited restarts and makes `on_exhausted` unreachable.

Shutdown and `stopping_token` cancellation always win: the host does not wait for restart backoff, and a cancelled worker is not treated as a failure. Only the future returned by `execute()` is supervised. Tasks created inside it with `tokio::spawn` are detached; services that spawn children should track them with `tokio::task::JoinSet` or `tokio_util::task::TaskTracker` and stop them when `stopping_token` is cancelled.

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
