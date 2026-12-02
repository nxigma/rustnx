use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::Full;
use tsnx_web::{Results, WebApplication};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[tokio::test]
async fn metadata_is_stored_for_a_route() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "items"))
    })
    .unwrap()
    .with_name("ListItems")
    .unwrap()
    .with_summary("List all catalog items")
    .with_tags(["Catalog", "Items"])
    .produces(StatusCode::OK)
    .produces_with_content_type(StatusCode::OK, "application/json");

    let metadata = app.metadata(&Method::GET, "/items").unwrap();

    assert_eq!(metadata.name(), Some("ListItems"));
    assert_eq!(metadata.summary(), Some("List all catalog items"));
    assert_eq!(metadata.tags(), ["Catalog", "Items"]);
    assert_eq!(metadata.produces().len(), 2);
    assert_eq!(metadata.produces()[0].status(), StatusCode::OK);
    assert_eq!(metadata.produces()[0].content_type(), None);
    assert_eq!(
        metadata.produces()[1].content_type(),
        Some("application/json")
    );

    let response = app.handle(request("GET", "/items")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn metadata_is_stored_for_group_routes() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .with_name("ApiItems")
        .unwrap()
        .with_tags(["Api"]);
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();

    assert_eq!(metadata.name(), Some("ApiItems"));
    assert_eq!(metadata.tags(), ["Api"]);
}

#[tokio::test]
async fn group_tags_are_applied_and_deduplicated() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_tags(["Api", "Shared"]);

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .with_tags(["Shared", "Items"]);
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();

    assert_eq!(metadata.tags(), ["Api", "Shared", "Items"]);
}

#[tokio::test]
async fn nested_group_tags_are_inherited() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_tag("Api");

        let mut v1 = api.group("/v1");
        v1.with_tag("V1");

        v1.map_get("/status", |_| async {
            Ok(Results::text(StatusCode::OK, "ok"))
        })
        .unwrap()
        .with_tag("Status");
    }

    let metadata = app.metadata(&Method::GET, "/api/v1/status").unwrap();

    assert_eq!(metadata.tags(), ["Api", "V1", "Status"]);
}

#[tokio::test]
async fn duplicate_endpoint_names_are_rejected() {
    let mut app = WebApplication::builder().build();

    app.map_get("/first", |_| async {
        Ok(Results::text(StatusCode::OK, "first"))
    })
    .unwrap()
    .with_name("Same")
    .unwrap();

    let mut second = app
        .map_get("/second", |_| async {
            Ok(Results::text(StatusCode::OK, "second"))
        })
        .unwrap();
    let result = second.with_name("Same");

    let error = match result {
        Ok(_) => panic!("duplicate endpoint name should be rejected"),
        Err(error) => error,
    };

    drop(second);

    assert!(error.to_string().contains("duplicate endpoint name"));
    assert_eq!(
        app.metadata(&Method::GET, "/first").unwrap().name(),
        Some("Same")
    );
    assert_eq!(app.metadata(&Method::GET, "/second").unwrap().name(), None);
}
