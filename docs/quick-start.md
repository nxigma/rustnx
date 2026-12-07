# Quick Start

Build an HTTP Web API with Dependency Injection, declarative `From*` parameter binding, and RFC 9457 Problem Details error handling.

## Minimal Web API

Add the `rustnx` facade crate to your `Cargo.toml`:

```toml
[dependencies]
http = "1"
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx = { version = "0.6", features = ["web"] }
```

```rust
use http::StatusCode;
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

## Next Steps

- Explore [Routing & Endpoints](./routing.md) and [Route Groups](./route-groups.md)
- Learn typed request extraction in [Declarative Binding (`From*`)](./declarative-binding.md)
- Configure DI lifetimes in [Dependency Injection](./dependency-injection.md)
- Load layered settings in [Configuration](./configuration.md) and [Options Pattern](./options.md)
- Run background workers and graceful shutdown in [Hosted Services & Lifecycle](./hosted-services.md)
