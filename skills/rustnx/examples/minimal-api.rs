use http::StatusCode;
use rustnx::web::{FromRoute, Results, WebApplication};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = WebApplication::builder().build();

    app.map_get("/", || async { Results::text(StatusCode::OK, "RustNX") })?;

    app.map_get(
        "/hello/:name",
        |FromRoute(name): FromRoute<String>| async move {
            Results::text(StatusCode::OK, format!("Hello, {name}!"))
        },
    )?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
