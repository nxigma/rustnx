use std::collections::HashMap;

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::Full;
use tsnx_web::{PROBLEM_JSON_CONTENT_TYPE, ProblemDetails, Results, WebApplication};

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
    assert_eq!(metadata.produces().len(), 1);
    assert_eq!(metadata.produces()[0].status(), StatusCode::OK);
    assert_eq!(
        metadata.produces()[0].content_type(),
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
async fn group_summary_and_description_are_defaults() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_summary("Api summary")
            .with_description("Api description");

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap();
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();

    assert_eq!(metadata.summary(), Some("Api summary"));
    assert_eq!(metadata.description(), Some("Api description"));
}

#[tokio::test]
async fn route_summary_and_description_override_group() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_summary("Group summary")
            .with_description("Group description");

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .with_summary("Route summary")
        .with_description("Route description");
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();

    assert_eq!(metadata.summary(), Some("Route summary"));
    assert_eq!(metadata.description(), Some("Route description"));
}

#[tokio::test]
async fn nested_group_summary_and_description_override_parent() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_summary("Api summary")
            .with_description("Api description");

        let mut v1 = api.group("/v1");
        v1.with_summary("V1 summary")
            .with_description("V1 description");

        v1.map_get("/status", |_| async {
            Ok(Results::text(StatusCode::OK, "ok"))
        })
        .unwrap();
    }

    let metadata = app.metadata(&Method::GET, "/api/v1/status").unwrap();

    assert_eq!(metadata.summary(), Some("V1 summary"));
    assert_eq!(metadata.description(), Some("V1 description"));
}

#[tokio::test]
async fn group_produces_are_merged_and_most_specific_wins() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.produces(StatusCode::OK);
        api.produces_with_content_type(StatusCode::BAD_REQUEST, "application/problem+json");

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .produces_with_content_type(StatusCode::OK, "application/json")
        .produces(StatusCode::BAD_REQUEST)
        .produces_with_content_type(StatusCode::OK, "application/xml");
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();
    let ok: Vec<_> = metadata
        .produces()
        .iter()
        .filter(|produces| produces.status() == StatusCode::OK)
        .collect();
    let bad_request: Vec<_> = metadata
        .produces()
        .iter()
        .filter(|produces| produces.status() == StatusCode::BAD_REQUEST)
        .collect();

    assert_eq!(ok.len(), 2);
    assert!(
        ok.iter()
            .any(|produces| produces.content_type() == Some("application/json"))
    );
    assert!(
        ok.iter()
            .any(|produces| produces.content_type() == Some("application/xml"))
    );
    assert_eq!(bad_request.len(), 1);
    assert_eq!(
        bad_request[0].content_type(),
        Some("application/problem+json")
    );
}

#[tokio::test]
async fn custom_metadata_is_inherited_and_overridden() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_metadata("feature", String::from("inventory"));
        api.with_metadata("team", String::from("platform"));

        let mut v1 = api.group("/v1");
        v1.with_metadata("feature", String::from("v1"));

        v1.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .with_metadata("feature", String::from("route"))
        .with_metadata("operation", String::from("list"));
    }

    let metadata = app.metadata(&Method::GET, "/api/v1/items").unwrap();

    assert_eq!(
        metadata
            .get_metadata::<String>("feature")
            .map(String::as_str),
        Some("route")
    );
    assert_eq!(
        metadata.get_metadata::<String>("team").map(String::as_str),
        Some("platform")
    );
    assert_eq!(
        metadata
            .get_metadata::<String>("operation")
            .map(String::as_str),
        Some("list")
    );
    assert!(metadata.get_metadata::<u32>("feature").is_none());
    assert!(metadata.custom_metadata().contains_key("feature"));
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct RateLimitPolicy {
    requests_per_minute: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AuthScope(&'static str);

struct ItemDto;
struct ItemXmlDto;

#[tokio::test]
async fn metadata_map_and_typed_metadata_are_inherited_and_overridden() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.with_metadata_map(HashMap::from([("team", "platform"), ("tier", "core")]))
            .with_typed_metadata(RateLimitPolicy {
                requests_per_minute: 60,
            })
            .with_typed_metadata(AuthScope("api:read"));

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .with_metadata_map([("tier", "edge"), ("owner", "catalog")])
        .with_typed_metadata(RateLimitPolicy {
            requests_per_minute: 120,
        });
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();

    assert_eq!(metadata.get_metadata::<&str>("team"), Some(&"platform"));
    assert_eq!(metadata.get_metadata::<&str>("tier"), Some(&"edge"));
    assert_eq!(metadata.get_metadata::<&str>("owner"), Some(&"catalog"));
    assert_eq!(
        metadata.get_typed_metadata::<RateLimitPolicy>(),
        Some(&RateLimitPolicy {
            requests_per_minute: 120,
        })
    );
    assert_eq!(
        metadata.get_typed_metadata::<AuthScope>(),
        Some(&AuthScope("api:read"))
    );
    assert_eq!(metadata.typed_metadata().len(), 2);
}

#[tokio::test]
async fn produces_schema_and_problem_dedupe_most_specific_wins() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.produces(StatusCode::OK)
            .produces_schema::<ItemDto>(StatusCode::OK)
            .produces_problem(StatusCode::BAD_REQUEST);

        api.map_get("/items", |_| async {
            Ok(Results::text(StatusCode::OK, "items"))
        })
        .unwrap()
        .produces_typed::<ItemDto>(StatusCode::OK, "application/json")
        .produces_with_content_type(StatusCode::OK, "application/json")
        .produces_typed::<ItemXmlDto>(StatusCode::OK, "application/xml")
        .produces(StatusCode::BAD_REQUEST)
        .produces_with_content_type(StatusCode::BAD_REQUEST, PROBLEM_JSON_CONTENT_TYPE);
    }

    let metadata = app.metadata(&Method::GET, "/api/items").unwrap();
    let ok: Vec<_> = metadata
        .produces()
        .iter()
        .filter(|produces| produces.status() == StatusCode::OK)
        .collect();
    let bad_request: Vec<_> = metadata
        .produces()
        .iter()
        .filter(|produces| produces.status() == StatusCode::BAD_REQUEST)
        .collect();

    assert_eq!(ok.len(), 2);
    let json = ok
        .iter()
        .find(|produces| produces.content_type() == Some("application/json"))
        .unwrap();
    assert!(json.schema().unwrap().is::<ItemDto>());

    let xml = ok
        .iter()
        .find(|produces| produces.content_type() == Some("application/xml"))
        .unwrap();
    assert!(xml.schema().unwrap().is::<ItemXmlDto>());

    assert_eq!(bad_request.len(), 1);
    assert_eq!(
        bad_request[0].content_type(),
        Some(PROBLEM_JSON_CONTENT_TYPE)
    );
    assert!(bad_request[0].schema().unwrap().is::<ProblemDetails>());
}

#[tokio::test]
async fn app_endpoints_exposes_registered_routes_and_metadata() {
    let mut app = WebApplication::builder().build();

    app.map_get("/health", |_| async {
        Ok(Results::text(StatusCode::OK, "ok"))
    })
    .unwrap()
    .with_name("Health")
    .unwrap()
    .with_summary("Health check");

    {
        let mut api = app.group("/api");
        api.with_tag("Items");
        api.map_post("/items/:id", |_| async {
            Ok(Results::text(StatusCode::CREATED, "created"))
        })
        .unwrap()
        .produces_problem(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let endpoints = app.endpoints();
    assert_eq!(endpoints.len(), 2);

    assert_eq!(endpoints[0].method(), &Method::GET);
    assert_eq!(endpoints[0].path(), "/health");
    assert_eq!(endpoints[0].metadata().name(), Some("Health"));
    assert_eq!(endpoints[0].metadata().summary(), Some("Health check"));

    assert_eq!(endpoints[1].method(), &Method::POST);
    assert_eq!(endpoints[1].path(), "/api/items/{id}");
    assert_eq!(endpoints[1].metadata().tags(), &["Items"]);
    assert_eq!(endpoints[1].metadata().produces().len(), 1);
    assert_eq!(
        endpoints[1].metadata().produces()[0].status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}
