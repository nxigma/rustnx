use http::StatusCode;
use rustnx::web::{FromBody, FromHeader, FromQuery, FromRoute, Results, WebApplication};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<u32>,
    tag: Vec<String>,
}

#[derive(Deserialize)]
struct CreateProduct {
    name: String,
    price_cents: u64,
}

#[derive(Deserialize)]
struct RequestHeaders {
    #[serde(rename = "X-Request-Id")]
    request_id: Option<String>,
}

#[derive(Serialize)]
struct ProductDto {
    id: u64,
    name: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = WebApplication::builder().build();

    let mut api = app.group("/api");
    api.with_tags(["Products"]);

    api.map_get(
        "/products/:id",
        |FromRoute(id): FromRoute<u64>, FromQuery(query): FromQuery<ListQuery>| async move {
            Results::json(
                StatusCode::OK,
                &serde_json::json!({
                    "id": id,
                    "limit": query.limit,
                    "tags": query.tag,
                }),
            )
        },
    )?
    .with_name("GetProduct")?
    .with_summary("Get a product");

    api.map_post(
        "/products",
        |FromBody(body): FromBody<CreateProduct>, FromHeader(headers): FromHeader<RequestHeaders>| async move {
            let id = 1;
            let _ = (headers.request_id, body.price_cents);
            Results::created(
                format!("/api/products/{id}"),
                &ProductDto { id, name: body.name },
            )
        },
    )?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
