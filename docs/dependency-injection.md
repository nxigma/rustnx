# Dependency Injection (`tsnx-hosting`)

`tsnx-hosting` provides a thread-safe Dependency Injection container with `Singleton`, `Scoped`, and `Transient` lifetimes.

## Service Lifetimes

| Lifetime | Registration | Semantics |
|---|---|---|
| `Singleton` | `add_singleton` / `add_instance` | Instantiated once (atomically on first resolution) and shared across all scopes |
| `Scoped` | `add_scoped` | Instantiated once per HTTP request scope (`create_scope()`) and shared within that request |
| `Transient` | `add_transient` | Instantiated fresh on every resolution |

```rust
use tsnx_hosting::{ServiceCollection, ServiceProvider};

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

In `tsnx-web` handlers, concrete services are extracted via `FromServices<T>` and trait-object services via `FromServicesArc<dyn Trait>`.

## Architectural Guards

- **Scoped-from-Root Rejection**: Resolving a `Scoped` service directly from the root `ServiceProvider` fails fast with `DiError::ScopedFromRoot`.
- **Captive Dependency Prevention**: A `Singleton` factory attempting to resolve a `Scoped` service (directly or transitively via `Transient`) fails fast with `DiError::CaptiveDependency`.
- **Circular Dependency Detection**: Cycles in factory resolution chains return `DiError::CircularDependency`.
- **Known Limitation**: Singleton initialization errors are cached in the per-service `OnceLock` and are not retried automatically.
