# Dependency Injection (`rustnx::hosting`)

`rustnx::hosting` provides a thread-safe Dependency Injection container with `Singleton`, `Scoped`, and `Transient` lifetimes.

## Service Lifetimes

| Lifetime | Registration | Semantics |
|---|---|---|
| `Singleton` | `add_singleton` / `add_singleton_instance` / `add_instance` | Instantiated once (atomically on first resolution) and shared across all scopes |
| `Scoped` | `add_scoped` | Instantiated once per HTTP request scope (`create_scope()`) and shared within that request |
| `Transient` | `add_transient` | Instantiated fresh on every resolution |

```rust
use rustnx::hosting::{ServiceCollection, ServiceProvider};

let mut services = ServiceCollection::new();
services.add_singleton(|_| Ok(DatabasePool::connect()));
services.add_scoped(|ctx| {
    let pool = ctx.get::<DatabasePool>()?;
    Ok(OrderRepository::new(pool))
});

let root = ServiceProvider::new(services);
let scope = root.create_scope();
let repo = scope.get::<OrderRepository>()?;
```

## Trait-Object Services (`dyn Trait`)

Register and resolve trait abstractions with `add_singleton_arc`, `add_scoped_arc`, `add_transient_arc`, or `add_instance_arc`:

```rust
use std::sync::Arc;

trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

services.add_singleton_arc::<dyn Clock, _>(|_| Ok(Arc::new(SystemClock)));

let clock = scope.get_arc::<dyn Clock>()?;
```

In `rustnx::web` handlers, concrete services are extracted via `FromServices<T>` and trait-object services via `FromServicesArc<dyn Trait>`.

## Multi-Registration, Tokens, and Installers

- **Multi-Registration**: Registering multiple implementations of the same type or trait uses last-wins semantics for `get` / `get_arc`, while `get_all` / `get_all_arc` return every registered instance in registration order.
- **Typed Tokens (`Token<T>`)**: Use `create_token::<T>("label")` with `add_token_singleton` / `add_token_scoped` / `add_token_transient` and `get_token` when multiple independent bindings share the same Rust type.
- **Modular Installers (`ServiceInstaller`)**: Group cohesive registrations by implementing `ServiceInstaller::install(self, services: &mut ServiceCollection, config: Option<&Configuration>)` and applying single or batch installers (tuples `(A, B, ...)`, arrays `[I; N]`, `Vec<I>`, `Option<I>`) via `builder.install(...)` (which forwards `Configuration`) or `services.install(...)` / `services.install_with_config(...)` / `services.install_all(...)`.

## Eager Validation & `AsyncDispose`

- **Build-Time Validation**: `services.build_with_options(ServiceProviderOptions::default().with_validate_on_build(true))` eagerly constructs singletons and validates dependency graphs (including captive dependencies) at build time.
- **Reverse-Order Disposal**: Services registered with `add_singleton_disposable`, `add_scoped_disposable`, or `add_transient_disposable` (implementing `AsyncDispose`) are disposed in reverse creation order when `scope.dispose().await` or `provider.dispose().await` is called.

## Architectural Guards

- **Scoped-from-Root Rejection**: Resolving a `Scoped` service directly from the root `ServiceProvider` fails fast with `DiError::ScopedFromRoot`.
- **Captive Dependency Prevention**: A `Singleton` factory attempting to resolve a `Scoped` service (directly or transitively via `Transient`) fails fast with `DiError::CaptiveDependency`.
- **Circular Dependency Detection**: Cycles in factory resolution chains return `DiError::CircularDependency`.
- **Known Limitation**: Singleton initialization errors are cached in the per-service `OnceLock` and are not retried automatically.
