# rustnx-hosting

Dependency injection, layered configuration, typed options, and hosted services with a graceful lifecycle, modeled on ASP.NET Core's `Microsoft.Extensions.*`.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Every RustNX application uses it, as `rustnx::hosting`.

## Install

```toml
[dependencies]
rustnx-hosting = "0.15"
```

## Example

```rust,no_run
use rustnx_hosting::{
    BackgroundFuture, BackgroundService, CancellationToken, HostApplicationBuilder,
    HostServiceCollectionExt, Result,
};

struct Clock;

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
    builder.services.add_singleton(|_| Ok(Clock));
    builder.services.add_background_service(|_| Ok(Worker));

    let mut host = builder.build()?;
    host.run().await
}
```

## What it covers

- **Dependency injection:** singleton, scoped, and transient lifetimes, trait objects (`add_singleton_arc`), several registrations of one type (`get_all`), async disposal, and validation of the graph when the host is built.
- **Configuration:** `appsettings.json`, `appsettings.<Environment>.json`, environment variables, and command-line arguments, layered in that order.
- **Options:** typed sections bound from configuration and validated at startup.
- **Hosted services:** `HostedService` and `BackgroundService`, with ordered start and stop, `SIGINT` / `SIGTERM` handling, and a shutdown timeout.

## Documentation

- [Dependency injection](https://github.com/nxigma/rustnx/blob/main/docs/dependency-injection.md)
- [Configuration](https://github.com/nxigma/rustnx/blob/main/docs/configuration.md)
- [Options](https://github.com/nxigma/rustnx/blob/main/docs/options.md)
- [Hosted services](https://github.com/nxigma/rustnx/blob/main/docs/hosted-services.md)
- [Logging](https://github.com/nxigma/rustnx/blob/main/docs/logging.md)
- [API reference](https://docs.rs/rustnx-hosting)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
