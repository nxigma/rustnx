use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{
    FromBody, FromHeader, FromQuery, FromRoute, FromServices, FromServicesArc, JSON_CONTENT_TYPE,
    ParameterSource, REQUEST_BINDING_PROBLEM_TYPE, RequestContext, Results, WebApplication,
    WebResponse, WebResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn json_request(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Request<Full<Bytes>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");

    for &(name, value) in headers {
        builder = builder.header(name, value);
    }

    builder
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

fn raw_request(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method(method).uri(uri);

    for &(name, value) in headers {
        builder = builder.header(name, value);
    }

    builder
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

fn body_json(response: &WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

fn body_text(response: &WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UpdateWarehouse {
    name: String,
    capacity: u32,
}

#[derive(Debug, Deserialize)]
struct WarehouseHeaders {
    #[serde(rename = "If-Match")]
    version: Option<String>,
    x_tenant_id: String,
}

struct WarehouseService {
    region: &'static str,
}

async fn update_warehouse(
    FromRoute(id): FromRoute<String>,
    FromBody(input): FromBody<UpdateWarehouse>,
    FromHeader(headers): FromHeader<WarehouseHeaders>,
    FromServices(service): FromServices<WarehouseService>,
) -> WebResult<WebResponse> {
    Results::json(
        StatusCode::OK,
        &json!({
            "id": id,
            "name": input.name,
            "capacity": input.capacity,
            "version": headers.version,
            "tenant": headers.x_tenant_id,
            "region": service.region,
        }),
    )
}

#[tokio::test]
async fn binds_route_body_header_and_service_in_async_fn_handler() {
    let mut builder = WebApplication::builder();
    builder.services().add_singleton(|_| {
        Ok(WarehouseService {
            region: "ap-southeast-1",
        })
    });

    let mut app = builder.build();
    app.map_put("/warehouses/:id", update_warehouse).unwrap();

    let response = app
        .handle(json_request(
            "PUT",
            "/warehouses/wh-01",
            &[("if-match", "\"v3\""), ("X-Tenant-Id", "acme")],
            r#"{"name":"Central Hub","capacity":1500}"#,
        ))
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(&response),
        json!({
            "id": "wh-01",
            "name": "Central Hub",
            "capacity": 1500,
            "version": "\"v3\"",
            "tenant": "acme",
            "region": "ap-southeast-1",
        })
    );
}

#[derive(Debug, Deserialize)]
struct OrgItemRoute {
    org_id: String,
    item_id: u64,
}

#[tokio::test]
async fn from_route_supports_scalar_struct_and_tuple_and_reports_invalid_type() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items/:id", |FromRoute(id): FromRoute<u64>| async move {
        Results::text(StatusCode::OK, format!("item {id}"))
    })
    .unwrap();

    app.map_get(
        "/orgs/:org_id/items/:item_id",
        |FromRoute(route): FromRoute<OrgItemRoute>| async move {
            Results::text(
                StatusCode::OK,
                format!("{}:{}", route.org_id, route.item_id),
            )
        },
    )
    .unwrap();

    app.map_get(
        "/pairs/:left/:right",
        |FromRoute((left, right)): FromRoute<(String, i32)>| async move {
            Results::text(StatusCode::OK, format!("{left}={right}"))
        },
    )
    .unwrap();

    let ok_scalar = app.handle(raw_request("GET", "/items/42", &[], "")).await;
    assert_eq!(ok_scalar.status(), StatusCode::OK);
    assert_eq!(body_text(&ok_scalar), "item 42");

    let ok_struct = app
        .handle(raw_request("GET", "/orgs/rustnx/items/99", &[], ""))
        .await;
    assert_eq!(ok_struct.status(), StatusCode::OK);
    assert_eq!(body_text(&ok_struct), "rustnx:99");

    let ok_tuple = app
        .handle(raw_request("GET", "/pairs/offset/-7", &[], ""))
        .await;
    assert_eq!(ok_tuple.status(), StatusCode::OK);
    assert_eq!(body_text(&ok_tuple), "offset=-7");

    let bad_scalar = app.handle(raw_request("GET", "/items/nope", &[], "")).await;
    assert_eq!(bad_scalar.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&bad_scalar);
    assert_eq!(problem["type"], REQUEST_BINDING_PROBLEM_TYPE);
    assert_eq!(problem["issues"][0]["path"], "id");
    assert_eq!(problem["issues"][0]["code"], "invalid_type");
    assert!(problem["errors"]["id"].is_array());
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum SortOrder {
    Asc,
    Desc,
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: String,
    page: Option<u32>,
    active: bool,
    sort: Option<SortOrder>,
    #[serde(default)]
    tag: Vec<String>,
}

#[tokio::test]
async fn from_query_parses_typed_fields_repeated_arrays_and_reports_errors() {
    let mut app = WebApplication::builder().build();

    app.map_get(
        "/search",
        |FromQuery(query): FromQuery<SearchQuery>| async move {
            Results::json(
                StatusCode::OK,
                &json!({
                    "q": query.q,
                    "page": query.page,
                    "active": query.active,
                    "sort": query.sort,
                    "tag": query.tag,
                }),
            )
        },
    )
    .unwrap();

    let response = app
        .handle(raw_request(
            "GET",
            "/search?q=industrial+sensor&page=3&active=true&sort=desc&tag=iot&tag=edge",
            &[],
            "",
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(&response),
        json!({
            "q": "industrial sensor",
            "page": 3,
            "active": true,
            "sort": "desc",
            "tag": ["iot", "edge"],
        })
    );

    let missing_required = app
        .handle(raw_request("GET", "/search?active=1", &[], ""))
        .await;
    assert_eq!(missing_required.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&missing_required);
    assert_eq!(problem["issues"][0]["path"], "q");
    assert_eq!(problem["issues"][0]["code"], "required");

    let bad_enum = app
        .handle(raw_request(
            "GET",
            "/search?q=sensor&active=true&sort=random",
            &[],
            "",
        ))
        .await;
    assert_eq!(bad_enum.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&bad_enum);
    assert_eq!(problem["issues"][0]["path"], "sort");
    assert_eq!(problem["issues"][0]["code"], "invalid_enum_value");
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogBatch {
    #[allow(dead_code)]
    catalog: CatalogNode,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogNode {
    #[allow(dead_code)]
    variants: Vec<VariantNode>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VariantNode {
    #[allow(dead_code)]
    sku: String,
    #[allow(dead_code)]
    price: u32,
}

#[tokio::test]
async fn from_body_enforces_content_type_and_reports_structured_nested_paths() {
    let mut app = WebApplication::builder().build();

    app.map_post(
        "/batches",
        |FromBody(_batch): FromBody<CatalogBatch>| async { Results::status(StatusCode::ACCEPTED) },
    )
    .unwrap();

    // Missing or wrong Content-Type -> 415 Unsupported Media Type
    let wrong_media = app
        .handle(raw_request(
            "POST",
            "/batches",
            &[("content-type", "text/plain")],
            "{}",
        ))
        .await;
    assert_eq!(wrong_media.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Vendor +json media type is accepted
    let vendor_json = app
        .handle(raw_request(
            "POST",
            "/batches",
            &[("content-type", "application/vnd.rustnx+json; charset=utf-8")],
            r#"{"catalog":{"variants":[{"sku":"A1","price":100}]}}"#,
        ))
        .await;
    assert_eq!(vendor_json.status(), StatusCode::ACCEPTED);

    // Nested array index + field invalid_type path
    let bad_nested = app
        .handle(json_request(
            "POST",
            "/batches",
            &[],
            r#"{"catalog":{"variants":[{"sku":"A1","price":100},{"sku":"A2","price":"expensive"}]}}"#,
        ))
        .await;
    assert_eq!(bad_nested.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&bad_nested);
    assert_eq!(problem["type"], REQUEST_BINDING_PROBLEM_TYPE);
    assert_eq!(problem["issues"][0]["path"], "catalog.variants[1].price");
    assert_eq!(problem["issues"][0]["code"], "invalid_type");
    assert!(problem["errors"]["catalog.variants[1].price"].is_array());

    // Unknown property rejected on strict #[serde(deny_unknown_fields)] DTO
    let unknown_field = app
        .handle(json_request(
            "POST",
            "/batches",
            &[],
            r#"{"catalog":{"variants":[],"unexpected":true}}"#,
        ))
        .await;
    assert_eq!(unknown_field.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&unknown_field);
    assert_eq!(problem["issues"][0]["path"], "catalog.unexpected");
    assert_eq!(problem["issues"][0]["code"], "unknown_key");

    // Missing required nested property
    let missing_field = app
        .handle(json_request(
            "POST",
            "/batches",
            &[],
            r#"{"catalog":{"variants":[{"sku":"A1"}]}}"#,
        ))
        .await;
    assert_eq!(missing_field.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&missing_field);
    assert_eq!(problem["issues"][0]["path"], "catalog.variants[0].price");
    assert_eq!(problem["issues"][0]["code"], "required");

    // Malformed JSON -> root path $ with invalid_json
    let malformed = app
        .handle(json_request("POST", "/batches", &[], "{not valid"))
        .await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let problem = body_json(&malformed);
    assert_eq!(problem["issues"][0]["path"], "$");
    assert_eq!(problem["issues"][0]["code"], "invalid_json");
}

#[tokio::test]
async fn duplicate_from_body_extractors_are_rejected_at_registration() {
    let mut app = WebApplication::builder().build();

    let result = app.map_post(
        "/double-body",
        |FromBody(_a): FromBody<Value>, FromBody(_b): FromBody<Value>| async { Results::ok() },
    );

    let err = match result {
        Ok(_) => panic!("expected duplicate FromBody registration to fail"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("request body more than once"));
}

trait Greeter: Send + Sync {
    fn greet(&self, target: &str) -> String;
}

struct FormalGreeter;

impl Greeter for FormalGreeter {
    fn greet(&self, target: &str) -> String {
        format!("Welcome, {target}")
    }
}

struct RequestId(usize);

#[tokio::test]
async fn from_services_shares_scoped_instance_within_request_and_resolves_trait_objects() {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut builder = WebApplication::builder();

    let scoped_counter = counter.clone();
    builder.services().add_scoped(move |_| {
        let next = scoped_counter.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(RequestId(next))
    });
    builder
        .services()
        .add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(FormalGreeter)));

    let mut app = builder.build();
    app.map_get(
        "/whoami/:name",
        |FromRoute(name): FromRoute<String>,
         FromServices(first): FromServices<RequestId>,
         FromServices(second): FromServices<RequestId>,
         FromServicesArc(greeter): FromServicesArc<dyn Greeter>| async move {
            Results::text(
                StatusCode::OK,
                format!("{} #{}:{}", greeter.greet(&name), first.0, second.0),
            )
        },
    )
    .unwrap();

    let first = app.handle(raw_request("GET", "/whoami/Ada", &[], "")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(body_text(&first), "Welcome, Ada #1:1");

    let second = app
        .handle(raw_request("GET", "/whoami/Grace", &[], ""))
        .await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(body_text(&second), "Welcome, Grace #2:2");
}

#[tokio::test]
async fn declarative_extractors_populate_route_metadata_automatically() {
    let mut builder = WebApplication::builder();
    builder.services().add_singleton(|_| {
        Ok(WarehouseService {
            region: "eu-west-1",
        })
    });

    let mut app = builder.build();
    app.map_put("/warehouses/:id", update_warehouse).unwrap();

    let metadata = app.metadata(&Method::PUT, "/warehouses/123").unwrap();
    let accepts = metadata
        .accepts()
        .expect("FromBody should populate accepts");
    assert_eq!(accepts.content_type(), JSON_CONTENT_TYPE);
    assert!(accepts.schema().is::<UpdateWarehouse>());

    let bindings = metadata.bindings();
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].source(), ParameterSource::Route);
    assert!(bindings[0].schema().is::<String>());
    assert_eq!(bindings[1].source(), ParameterSource::Header);
    assert!(bindings[1].schema().is::<WarehouseHeaders>());
}

#[tokio::test]
async fn request_context_imperative_bind_methods_share_the_same_semantics() {
    let mut app = WebApplication::builder().build();

    app.map_post("/imperative/:id", |ctx: RequestContext| async move {
        let id: u64 = ctx.bind_route()?;
        let query: SearchQuery = ctx.bind_query()?;
        let headers: WarehouseHeaders = ctx.bind_headers()?;
        let body: UpdateWarehouse = ctx.bind_body()?;

        Results::json(
            StatusCode::OK,
            &json!({
                "id": id,
                "q": query.q,
                "tenant": headers.x_tenant_id,
                "name": body.name,
            }),
        )
    })
    .unwrap();

    let response = app
        .handle(json_request(
            "POST",
            "/imperative/7?q=bolt&active=false",
            &[("x-tenant-id", "globex")],
            r#"{"name":"West","capacity":200}"#,
        ))
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(&response),
        json!({
            "id": 7,
            "q": "bolt",
            "tenant": "globex",
            "name": "West",
        })
    );
}
