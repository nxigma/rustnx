use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::Full;
use tsnx_web::{IEndpoint, Results, WebApplication, WebResult};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

struct CatalogEndpoints;

impl IEndpoint for CatalogEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        let mut catalog = app.group("/catalog");
        catalog.with_tags(["Catalog"]);

        catalog
            .map_get("/items", |_| async {
                Ok(Results::text(StatusCode::OK, "items"))
            })?
            .with_name("ListCatalogItems")?
            .with_tag("Items");

        Ok(())
    }
}

struct HealthEndpoints;

impl IEndpoint for HealthEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        app.map_get("/health", |_| async {
            Ok(Results::text(StatusCode::OK, "ok"))
        })?;

        Ok(())
    }
}

#[tokio::test]
async fn endpoint_maps_routes_and_metadata() {
    let mut app = WebApplication::builder().build();

    app.map_endpoint(CatalogEndpoints).unwrap();

    let response = app.handle(request("GET", "/catalog/items")).await;
    assert_eq!(response.status(), StatusCode::OK);

    let metadata = app.metadata(&Method::GET, "/catalog/items").unwrap();
    assert_eq!(metadata.name(), Some("ListCatalogItems"));
    assert_eq!(metadata.tags(), ["Catalog", "Items"]);
}

#[tokio::test]
async fn map_endpoints_accepts_boxed_endpoints() {
    let mut app = WebApplication::builder().build();

    let endpoints: Vec<Box<dyn IEndpoint>> =
        vec![Box::new(CatalogEndpoints), Box::new(HealthEndpoints)];

    app.map_endpoints(endpoints).unwrap();

    let response = app.handle(request("GET", "/catalog/items")).await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = app.handle(request("GET", "/health")).await;
    assert_eq!(response.status(), StatusCode::OK);
}
