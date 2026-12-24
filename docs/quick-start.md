# Quick Start

Build an HTTP Web API with Dependency Injection, declarative `From*` parameter binding, and RFC 9457 Problem Details error handling.

## Minimal Web API

Add `rustnx` to your `Cargo.toml`:

```toml
[dependencies]
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx = { version = "0.15", features = ["web"] }
```

```rust
use rustnx::web::StatusCode;
use serde::{Deserialize, Serialize};
use rustnx::web::{
    FromBody, FromRoute, FromServices, Results, WebApplication, WebResponse, WebResult,
};

struct CatalogService;

impl CatalogService {
    fn status_for(&self, id: &str) -> &'static str {
        if id.starts_with("prd-") { "in-stock" } else { "backorder" }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CreateProduct {
    name: String,
    price: u32,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.services().add_singleton(|_| Ok(CatalogService));

    let mut app = builder.build();

    app.map_get(
        "/api/products/:id",
        |FromRoute(id): FromRoute<String>, FromServices(catalog): FromServices<CatalogService>| async move {
            Results::json(
                StatusCode::OK,
                &serde_json::json!({
                    "id": id,
                    "status": catalog.status_for(&id),
                }),
            )
        },
    )?
    .with_name("GetProductById")?
    .with_summary("Retrieve product details by unique identifier")
    .with_tags(["Products"])
    .produces(StatusCode::OK);

    app.map_post(
        "/api/products",
        |FromBody(input): FromBody<CreateProduct>| async move {
            Results::created("/api/products/prd-1", &input)
        },
    )?
    .with_name("CreateProduct")?
    .with_tags(["Products"]);

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

Run the bundled example in this repository:

```bash
cargo run -p rustnx-web --example hello
```

## Choosing Features

`rustnx` compiles only what its features enable. Enable the parts you use and exactly one database driver:

```toml
# A PostgreSQL API with authentication: no SQLite, no MySQL.
rustnx = { version = "0.15", features = ["web", "auth", "data-postgres", "data-uuid", "data-chrono"] }

# A worker without HTTP: turn the default `web` feature off.
rustnx = { version = "0.15", default-features = false, features = ["data-postgres", "resilience"] }
```

Each `data-<driver>` feature builds only that sqlx driver and that dialect of the SQL builder. Depending on `rustnx-data` directly, write `rustnx-data = { version = "0.15", default-features = false, features = ["postgres"] }`, because its default feature is `sqlite`.

Crates in the dependency graph of `rustnx` with one feature (from `cargo tree -e normal`, 0.15.0; 51 without any feature):

| Feature | Crates | Brings in |
|---|---|---|
| `web` (default) | 89 | hyper, the router, middleware |
| `auth` | 119 | `web`, JWT and JWKS, cookies, OpenID Connect, OAuth |
| `health-checks` | 90 | `web` |
| `openapi`, `openapi-scalar` | 96 | `web`, the OpenAPI document and UI |
| `http` | 105 | the outbound `HttpClient` |
| `telemetry` | 90 | `web`, W3C traceparent propagation, Prometheus metrics, live trace streaming |
| `resilience` | 52 | retries, circuit breakers, rate limiters for outbound calls |
| `data` alone | 154 | `rustnx-data` and sqlx without a driver |
| `data-sqlite` | 164 | the SQLite driver (bundled `libsqlite3`, compiles C) |
| `data-postgres` | 174 | the PostgreSQL driver |
| `data-mysql` | 188 | the MySQL driver (RSA for authentication) |
| `data-uuid`, `data-chrono`, `data-time`, `data-decimal`, `data-json` | 154–160 | one column type family each |
| `full` | 199 | everything above with SQLite |

Features share crates, so combined costs do not add up: `web,auth,data-postgres` is 202 crates. Run `rustnx target tune` to make debug builds lighter as well (see [cli.md](./cli.md)).

## Next Steps

- Explore [Routing & Endpoints](./routing.md) and [Route Groups](./route-groups.md)
- Learn typed request extraction in [Declarative Binding (`From*`)](./declarative-binding.md)
- Configure DI lifetimes in [Dependency Injection](./dependency-injection.md)
- Load layered settings in [Configuration](./configuration.md) and [Options Pattern](./options.md)
- Run background workers and graceful shutdown in [Hosted Services & Lifecycle](./hosted-services.md)
