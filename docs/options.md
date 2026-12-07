# Options Pattern (`rustnx::hosting`)

`Options<T>` provides strongly-typed, validated configuration objects backed by the DI container.

## Registering, Binding, and Validating

Use `OptionsServiceCollectionExt` (`add_options::<T>()` and `configure_options::<T, F>()`) to compose configuration callbacks, bind `Configuration` sections, and register validation rules:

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
```

Resolving `Options<ServerOptions>` runs all `configure` and `bind_configuration` steps in registration order, then runs all `validate` callbacks, returning `DiError::OptionsValidation` if any check fails.

## Startup Validation

Calling `.validate_on_start()` registers a `StartupValidator` that eagerly resolves `Options<T>` when the host starts (or when `validate_on_build: true` is enabled on `HostApplicationBuilder::build()`), catching misconfiguration before any `HostedService` starts.
