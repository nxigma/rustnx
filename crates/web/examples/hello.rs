use http::StatusCode;
use rustnx_web::{Endpoint, FromRoute, RequestContext, Results, WebApplication, WebResult};

struct DemoEndpoints;

impl Endpoint for DemoEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        let mut api = app.group("/api");
        api.with_tags(["Demo"]);

        api.map_get(
            "/hello/:name",
            |FromRoute(name): FromRoute<String>| async move {
                Ok(Results::text(StatusCode::OK, format!("Hello, {name}!")))
            },
        )?
        .with_name("Hello")?
        .with_summary("Say hello")
        .with_tag("Hello")
        .produces(StatusCode::OK);

        api.map_post("/echo", |context: RequestContext| async move {
            let body = String::from_utf8_lossy(context.body()).into_owned();

            Results::json(
                StatusCode::OK,
                &serde_json::json!({
                    "method": context.method().as_str(),
                    "path": context.path(),
                    "query": context.query(),
                    "body": body,
                }),
            )
        })?;

        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = WebApplication::builder().build();

    app.map_get("/", || async {
        Ok(Results::text(StatusCode::OK, "Hello from rustnx-web"))
    })?;

    app.use_middleware(|context, next| async move {
        println!("--> {} {}", context.method(), context.path());
        next.run(context).await
    });

    app.map_endpoints([DemoEndpoints])?;

    let port = std::env::var("RUSTNX_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3000);

    println!("listening on http://127.0.0.1:{port}");
    app.run(([127, 0, 0, 1], port)).await?;

    Ok(())
}
