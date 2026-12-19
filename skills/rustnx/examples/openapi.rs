use rustnx::web::StatusCode;
use rustnx::openapi::{
    JsonSchema, OpenApiRouteExt, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt,
};
use rustnx::web::{FromBody, FromRoute, Results, WebApplication};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rustnx::openapi::schemars")]
struct CreateItem {
    name: String,
    price_cents: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
#[schemars(crate = "rustnx::openapi::schemars")]
struct ItemDto {
    id: u64,
    name: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.add_openapi(|options| {
        options
            .with_title("Catalog API")
            .with_version("1.0.0")
            .with_strict(true);
    });

    let mut app = builder.build();

    app.api_post(
        "/items/:category",
        |FromRoute(category): FromRoute<String>, FromBody(body): FromBody<CreateItem>| async move {
            let _ = (category, body.price_cents);
            Results::created("/items/1", &ItemDto { id: 1, name: body.name })
        },
    )?
    .with_name("CreateItem")?
    .with_summary("Create a catalog item")
    .produces_json::<ItemDto>(StatusCode::CREATED)
    .produces_problem(StatusCode::BAD_REQUEST);

    app.map_openapi("/openapi/v1.json")?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
