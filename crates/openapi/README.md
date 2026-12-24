# rustnx-openapi

OpenAPI 3.1 documents generated from RustNX routes: request and response schemas from `JsonSchema` types, parameters from the route's extractors, reusable components, a strict mode that fails on undocumented routes, and an optional Scalar UI.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `openapi` feature.

## Install

```toml
[dependencies]
serde = { version = "1", features = ["derive"] }
rustnx-web = "0.15"
rustnx-openapi = "0.15"
```

## Example

```rust,no_run
use rustnx_openapi::{
    JsonSchema, OpenApiRouteExt, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt,
};
use rustnx_web::{FromBody, Results, StatusCode, WebApplication};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
struct CreateItem {
    name: String,
}

#[derive(Serialize, JsonSchema)]
struct ItemDto {
    id: u64,
    name: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.add_openapi(|o| {
        o.with_title("Catalog API").with_version("1.0.0");
    });

    let mut app = builder.build();
    app.api_post("/items", |FromBody(body): FromBody<CreateItem>| async move {
        Results::created("/items/1", &ItemDto { id: 1, name: body.name })
    })?
    .with_summary("Create a catalog item")
    .produces_json::<ItemDto>(StatusCode::CREATED);

    app.map_openapi("/openapi/v1.json")?;
    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

Features: `scalar` serves the Scalar API reference UI; `auth` documents security schemes from `rustnx-auth`.

## Documentation

- [OpenAPI](https://github.com/nxigma/rustnx/blob/main/docs/openapi.md)
- [API reference](https://docs.rs/rustnx-openapi)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
