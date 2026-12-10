# Hosting, DI, Configuration, and Options

Module: `rustnx::hosting` (always available; no facade feature required).

Canonical docs: `docs/dependency-injection.md`, `docs/configuration.md`, `docs/options.md`, `docs/hosted-services.md`, `docs/logging.md`.

## Builders

- `WebApplication::builder()` wraps `HostApplicationBuilder`; `builder.services()` returns `&mut ServiceCollection`.
- `HostApplicationBuilder::new()` exposes `builder.services` and `builder.configuration` as public fields, loads `appsettings.json`, `appsettings.<Environment>.json`, environment variables, and optional CLI args, and enables `validate_on_build`.
- `HostApplicationBuilder::with_args(args)` / `WebApplication::builder_with_args(args)` add CLI configuration.
- `WebApplication::builder().build()` returns `WebApplication`; `HostApplicationBuilder::build()` returns `Result<Host>`.

## Service Lifetimes

| Lifetime | Register | Semantics |
| --- | --- | --- |
| Singleton | `add_singleton`, `add_singleton_instance`, `add_instance` | One instance shared by the provider |
| Scoped | `add_scoped` | One instance per HTTP request scope |
| Transient | `add_transient` | New instance on every resolution |

```rust
use rustnx::web::{FromServices, Results, WebApplication};

struct CatalogService;
struct CatalogRepository;

let mut builder = WebApplication::builder();
builder.services().add_singleton(|_| Ok(CatalogService));
builder.services().add_scoped(|ctx| {
    let catalog = ctx.get::<CatalogService>()?;
    Ok(CatalogRepository)
});

let mut app = builder.build();

app.map_get("/catalog", |FromServices(repo): FromServices<CatalogRepository>| async move {
    Results::ok()
})?;
```

- Trait objects: `add_singleton_arc::<dyn Trait, _>(|_| Ok(Arc::new(Impl)))`, resolve with `get_arc::<dyn Trait>()` or `FromServicesArc<dyn Trait>`.
- Disposal: `add_*_disposable` for `AsyncDispose`; disposed in reverse creation order by `scope.dispose().await` / `provider.dispose().await`.
- Validation: `services.build_with_options(ServiceProviderOptions::default().with_validate_on_build(true))` eagerly constructs singletons and catches captive dependencies.
- Multi-registration: last registration wins for `get`; `get_all` returns every registration in order.
- Independent bindings of the same type: `create_token::<T>("label")` with `add_token_singleton` / `add_token_scoped` / `add_token_transient`, resolve with `get_token`.
- Group registrations: implement `ServiceInstaller::install(self, services: &mut ServiceCollection, config: Option<&Configuration>)` and call `builder.install((InstallerA, InstallerB))` (forwards `Configuration`) or `services.install(...)` / `services.install_all(...)`.

## Configuration

Later providers override earlier ones.

| Provider | Source |
| --- | --- |
| `MemoryConfigurationProvider` | In-memory `serde_json::Value` |
| `JsonConfigurationProvider` | JSON file, `optional: bool` |
| `EnvironmentVariablesConfigurationProvider` | Process env; `__` maps to `:`, optional prefix |
| `CommandLineConfigurationProvider` | `--key=value`, `--key value`, `--flag`, `key=value` |

```rust
use serde::Deserialize;
use rustnx::hosting::{
    Configuration, EnvironmentVariablesConfigurationProvider, JsonConfigurationProvider,
    MemoryConfigurationProvider,
};
use serde_json::json;

let config = Configuration::new();
config.add_provider(MemoryConfigurationProvider::new(json!({
    "Server": { "Host": "127.0.0.1", "Port": 8080 }
})))?;
config.add_provider(JsonConfigurationProvider::new("appsettings.json", true))?;
config.add_provider(EnvironmentVariablesConfigurationProvider::with_prefix("APP_"))?;

#[derive(Deserialize)]
struct ServerConfig {
    host: String,
    port: u16,
}

let server: ServerConfig = config.bind("Server")?;
let port = config.get_string("Server:Port");
```

Keys are ASCII case-insensitive and use `:` as the hierarchy delimiter. Struct binding matches `snake_case`, `PascalCase`, and `SCREAMING_SNAKE_CASE`; array indices sort numerically.

## Options Pattern

```rust
use serde::Deserialize;
use rustnx::hosting::{Options, OptionsServiceCollectionExt, ServiceCollection};

#[derive(Default, Deserialize)]
#[serde(default)]
struct ServerOptions {
    host: String,
    port: u16,
}

let mut services = ServiceCollection::new();
services
    .add_options::<ServerOptions>()
    .bind_configuration("Server")
    .configure(|opts| {
        if opts.host.is_empty() {
            opts.host = "127.0.0.1".to_string();
        }
    })
    .validate(|opts| {
        if opts.port == 0 {
            Err("port must be greater than zero".to_string())
        } else {
            Ok(())
        }
    })
    .validate_on_start();

let provider = services.build();
let options = provider.get::<Options<ServerOptions>>()?;
```

`Options<T>` dereferences to `T`. `configure` and `bind_configuration` run in registration order; validation runs after all configuration. `validate_on_start()` registers a `StartupValidator`.

## Hosted and Background Services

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

- `HostedService` has `start(&self, CancellationToken) -> HostFuture<'_>` and `stop(...)`; register with `add_hosted_service`.
- Startup order is registration order. `HostOptions::startup_timeout` (default 30s) is one deadline for the whole startup phase. Failure stops already-started services in reverse order; a service whose `start()` fails must clean up its own partial state.
- `Host::run()` waits for `SIGINT`/`SIGTERM` or `HostApplicationLifetime::stop_application()`.
- Shutdown is reverse order. `HostOptions::shutdown_timeout` (default 30s) applies per service, so a hanging service does not prevent earlier services from stopping; `AsyncDispose` runs afterwards as a separate phase.
- Background service errors stop the host by default; set `HostOptions::background_service_exception_behavior` to `Ignore` to log and keep running. Ignored errors, panics, and early normal completion are logged.
- For per-service supervision use `add_background_service_with_options` with `BackgroundServiceOptions`: `RestartPolicy::{Never, OnFailure, Always}`, `stop_host_on_completion`, exponential `backoff` (initial/max/multiplier/jitter/`max_restarts`/`reset_after`), and `RestartExhaustedBehavior::{StopHost, LogOnly}`. Shutdown/`stopping_token` cancellation wins over restart backoff. Only the top-level `execute()` future is supervised; use `JoinSet`/`TaskTracker` for child tasks.

## Logging

`HostApplicationBuilder::build()` and `WebApplicationBuilder::build()` read `Logging:LogLevel`, register `LoggingOptions`, and initialize `tracing` with `RUST_LOG` override support.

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

```rust
use rustnx::web::{HttpLoggingOptions, WebApplication};

let mut app = WebApplication::builder().build();
let mut logging = HttpLoggingOptions::default();
logging.include_query = true;
logging.skip_paths = vec!["/health".to_string()];
app.use_http_logging_with(logging);
```

Requests log method, path, status, and latency; `info` below 400, `warn` for 4xx, `error` for 5xx.
