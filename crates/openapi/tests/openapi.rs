#![allow(dead_code)]

use std::any::TypeId;

use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustnx_openapi::{
    JsonSchema, NameConflictPolicy, OpenApiDocument, OpenApiEndpointDocs, OpenApiError,
    OpenApiOptions, OpenApiRouteExt, OpenApiRouteGroupExt, OpenApiWebApplicationBuilderExt,
    OpenApiWebApplicationExt, PropertyDocs, SchemaReferenceAction, is_valid_component_name,
};
use rustnx_web::{
    FromBody, FromHeader, FromQuery, FromRoute, FromServices, Results, WebApplication,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const OPENAPI_31_META_SCHEMA: &str = include_str!("fixtures/openapi-3.1-schema.json");

fn assert_valid_openapi_31(doc: &OpenApiDocument) -> Value {
    let meta: Value =
        serde_json::from_str(OPENAPI_31_META_SCHEMA).expect("valid meta-schema fixture");
    let validator = jsonschema::draft202012::new(&meta).expect("compile OpenAPI 3.1 meta-schema");
    let value = serde_json::to_value(doc).expect("serialize OpenApiDocument");

    if let Err(err) = validator.validate(&value) {
        panic!(
            "OpenAPI 3.1 validation failed: {err}\nDocument:\n{}",
            serde_json::to_string_pretty(&value).unwrap()
        );
    }

    let raw_json = serde_json::to_string(&value).unwrap();
    assert!(
        !raw_json.contains("#/$defs/"),
        "raw schemars #/$defs/ pointer leaked into OpenAPI document: {raw_json}"
    );
    assert!(
        value.get("$defs").is_none(),
        "top-level $defs leaked into OpenAPI document"
    );

    if let Some(schemas) = value
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
    {
        for key in schemas.keys() {
            assert!(
                is_valid_component_name(key),
                "invalid component schema key '{key}'"
            );
            assert!(
                schemas[key].get("$defs").is_none(),
                "component '{key}' leaked raw $defs"
            );
        }
    }

    value
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum AccountRole {
    Admin,
    Member,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VariantInput {
    sku: String,
    price_cents: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateProduct {
    name: String,
    variants: Vec<VariantInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
struct ProductDto {
    id: u64,
    name: String,
    role: AccountRole,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProductSearchQuery {
    search_term: Option<String>,
    role: Option<AccountRole>,
    tags: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct ProductHeaders {
    #[serde(rename = "If-Match")]
    version: Option<String>,
    x_request_id: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct TenantItemRoute {
    tenant: String,
    id: u64,
}

struct DummyClock;

#[test]
fn snapshot_full_crud_openapi_document_validates_against_meta_schema() {
    let mut builder = WebApplication::builder();
    builder.services().add_singleton(|_| Ok(DummyClock));
    builder.add_openapi(|opts| {
        opts.with_title("Catalog Service")
            .with_version("2.1.0")
            .with_description("Structured OpenAPI 3.1 API")
            .with_strict(true);
    });

    let mut app = builder.build();
    let mut api = app.group("/api");
    api.with_tags(["Catalog"])
        .produces_problem(StatusCode::INTERNAL_SERVER_ERROR);

    api.api_get(
        "/products",
        |FromQuery(_q): FromQuery<ProductSearchQuery>,
         FromServices(_clock): FromServices<DummyClock>| async { Results::ok() },
    )
    .unwrap()
    .with_name("ListProducts")
    .unwrap()
    .with_summary("List catalog products")
    .produces_json::<Vec<ProductDto>>(StatusCode::OK);

    api.api_post(
        "/products",
        |FromBody(body): FromBody<CreateProduct>,
         FromHeader(_hdr): FromHeader<ProductHeaders>| async move {
            Results::created(
                "/api/products/1",
                &ProductDto {
                    id: 1,
                    name: body.name,
                    role: AccountRole::Admin,
                },
            )
        },
    )
    .unwrap()
    .with_name("CreateProduct")
    .unwrap()
    .with_summary("Create product")
    .produces_json::<ProductDto>(StatusCode::CREATED)
    .produces_problem(StatusCode::CONFLICT);

    api.api_get(
        "/tenants/:tenant/items/:id",
        |FromRoute(_route): FromRoute<TenantItemRoute>| async { Results::ok() },
    )
    .unwrap()
    .with_name("GetTenantItem")
    .unwrap()
    .produces_json::<ProductDto>(StatusCode::OK);

    api.api_get(
        "/pairs/:left/:right",
        |FromRoute(_pair): FromRoute<(String, u32)>| async { Results::ok() },
    )
    .unwrap()
    .with_name("GetPair")
    .unwrap();

    let doc = app
        .generate_openapi()
        .expect("strict OpenAPI should succeed");
    let value = assert_valid_openapi_31(&doc);

    insta::assert_json_snapshot!("full_crud_openapi", value);
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
struct Category {
    name: String,
    children: Vec<Category>,
}

#[test]
fn recursive_schema_emits_component_ref_and_rejects_inline() {
    let mut app = WebApplication::builder().build();
    app.api_post(
        "/categories",
        |FromBody(cat): FromBody<Category>| async move { Results::json(StatusCode::OK, &cat) },
    )
    .unwrap()
    .produces_json::<Category>(StatusCode::OK);

    let mut opts = OpenApiOptions::default();
    opts.with_strict(true);
    let doc = app.generate_openapi_with(&opts).unwrap();
    let val = assert_valid_openapi_31(&doc);

    assert_eq!(
        val["paths"]["/categories"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/Category"
    );
    assert!(val["components"]["schemas"]["Category"].is_object());

    // Attempting to inline a recursive schema fails explicitly.
    let mut inline_opts = OpenApiOptions::default();
    inline_opts.with_schema_reference_id(|ctx| {
        if ctx.type_id == TypeId::of::<Category>() {
            SchemaReferenceAction::Inline
        } else {
            SchemaReferenceAction::Default
        }
    });
    let err = app.generate_openapi_with(&inline_opts).unwrap_err();
    assert!(
        matches!(err, OpenApiError::RecursiveInlineSchema { ref name, .. } if name == "Category"),
        "expected RecursiveInlineSchema, got: {err:?}"
    );
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
struct Page<T> {
    items: Vec<T>,
    total: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
struct UserSummary {
    id: u64,
    email: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
struct OrderSummary {
    id: u64,
    cents: u64,
}

#[test]
fn generic_dtos_produce_valid_distinct_component_names() {
    let mut app = WebApplication::builder().build();
    app.api_get("/users", || async { Results::ok() })
        .unwrap()
        .produces_json::<Page<UserSummary>>(StatusCode::OK);
    app.api_get("/orders", || async { Results::ok() })
        .unwrap()
        .produces_json::<Page<OrderSummary>>(StatusCode::OK);

    let mut opts = OpenApiOptions::default();
    opts.with_strict(true);
    let doc = app.generate_openapi_with(&opts).unwrap();
    let val = assert_valid_openapi_31(&doc);

    let user_ref = val["paths"]["/users"]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"]["$ref"]
        .as_str()
        .unwrap()
        .to_string();
    let order_ref =
        val["paths"]["/orders"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"]
            .as_str()
            .unwrap()
            .to_string();

    assert_ne!(user_ref, order_ref);
    assert!(user_ref.starts_with("#/components/schemas/"));
    assert!(order_ref.starts_with("#/components/schemas/"));
}

mod billing {
    use super::*;

    #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
    pub struct User {
        pub billing_id: String,
    }
}

mod accounts {
    use super::*;

    #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
    pub struct User {
        pub username: String,
    }
}

#[test]
fn schema_name_collision_and_custom_naming_hooks() {
    let mut app = WebApplication::builder().build();
    app.api_post(
        "/billing/users",
        |FromBody(u): FromBody<billing::User>| async move { Results::json(StatusCode::OK, &u) },
    )
    .unwrap();
    app.api_post(
        "/accounts/users",
        |FromBody(u): FromBody<accounts::User>| async move { Results::json(StatusCode::OK, &u) },
    )
    .unwrap();

    // 1. FailClosed by default
    let err = app.generate_openapi().unwrap_err();
    assert!(
        matches!(err, OpenApiError::SchemaNameConflict { ref name, .. } if name == "User"),
        "expected SchemaNameConflict, got: {err:?}"
    );

    // 2. UseSchemaId resolves collision deterministically
    let mut disambiguated = OpenApiOptions::default();
    disambiguated.with_name_conflict_policy(NameConflictPolicy::UseSchemaId);
    let doc = app.generate_openapi_with(&disambiguated).unwrap();
    let val = assert_valid_openapi_31(&doc);
    let schemas = val["components"]["schemas"].as_object().unwrap();
    assert!(schemas.len() >= 2);

    // 3. schema_reference_id Rename + Inline + component override
    let mut custom = OpenApiOptions::default();
    custom
        .with_schema_reference_id(|ctx| {
            if ctx.type_id == TypeId::of::<billing::User>() {
                SchemaReferenceAction::Rename("Billing.User".to_string())
            } else if ctx.type_id == TypeId::of::<accounts::User>() {
                SchemaReferenceAction::Inline
            } else {
                SchemaReferenceAction::Default
            }
        })
        .with_component_schema(
            "Billing.User",
            serde_json::json!({
                "type": "object",
                "properties": { "billing_id": { "type": "string", "format": "uuid" } },
                "required": ["billing_id"]
            }),
        );
    let custom_doc = app.generate_openapi_with(&custom).unwrap();
    let custom_val = assert_valid_openapi_31(&custom_doc);
    assert_eq!(
        custom_val["paths"]["/billing/users"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/Billing.User"
    );
    assert_eq!(
        custom_val["components"]["schemas"]["Billing.User"]["properties"]["billing_id"]["format"],
        "uuid"
    );
    assert_eq!(
        custom_val["paths"]["/accounts/users"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"]["properties"]["username"]["type"],
        "string"
    );

    // 4. Invalid component name is rejected explicitly
    let mut invalid = OpenApiOptions::default();
    invalid.with_schema_reference_id(|_| SchemaReferenceAction::Rename("Bad Name!".to_string()));
    assert!(matches!(
        app.generate_openapi_with(&invalid).unwrap_err(),
        OpenApiError::InvalidComponentName { .. }
    ));
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct PaginationFlatten {
    page: Option<u32>,
    per_page: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct FlattenedQuery {
    filter: String,
    #[serde(flatten)]
    pagination: PaginationFlatten,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct NestedObj {
    a: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct BadNestedQuery {
    nested: NestedObj,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "kind")]
enum ComplexFilter {
    Range { min: u32, max: u32 },
    Exact { value: String },
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct BadEnumQuery {
    filter: ComplexFilter,
}

#[test]
fn query_flatten_works_and_complex_nested_query_fails_explicitly() {
    let mut app = WebApplication::builder().build();
    app.api_get(
        "/search",
        |FromQuery(_q): FromQuery<FlattenedQuery>| async { Results::ok() },
    )
    .unwrap();

    let doc = app.generate_openapi().unwrap();
    let val = assert_valid_openapi_31(&doc);
    let params = val["paths"]["/search"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let names: Vec<(&str, bool)> = params
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap(),
                p["required"].as_bool().unwrap(),
            )
        })
        .collect();
    assert!(names.contains(&("filter", true)));
    assert!(names.contains(&("page", false)));
    assert!(names.contains(&("per_page", true)));

    // Nested object in query -> explicit UnsupportedParameterSchema
    let mut bad_obj_app = WebApplication::builder().build();
    bad_obj_app
        .api_get("/bad", |FromQuery(_q): FromQuery<BadNestedQuery>| async {
            Results::ok()
        })
        .unwrap();
    assert!(matches!(
        bad_obj_app.generate_openapi().unwrap_err(),
        OpenApiError::UnsupportedParameterSchema {
            field: Some(ref f),
            ..
        } if f == "nested"
    ));

    // Complex tagged enum in query -> explicit UnsupportedParameterSchema
    let mut bad_enum_app = WebApplication::builder().build();
    bad_enum_app
        .api_get(
            "/bad-enum",
            |FromQuery(_q): FromQuery<BadEnumQuery>| async { Results::ok() },
        )
        .unwrap();
    assert!(matches!(
        bad_enum_app.generate_openapi().unwrap_err(),
        OpenApiError::UnsupportedParameterSchema {
            field: Some(ref f),
            ..
        } if f == "filter"
    ));
}

#[test]
fn with_openapi_docs_applies_copy_on_write_and_rejects_invalid_paths() {
    let mut app = WebApplication::builder().build();
    app.api_post(
        "/v1/products",
        |FromBody(p): FromBody<CreateProduct>| async move { Results::json(StatusCode::OK, &p) },
    )
    .unwrap()
    .with_openapi_docs(
        OpenApiEndpointDocs::new()
            .deprecated(true)
            .request_body_description("Product creation payload")
            .request_body_property(
                "variants[].sku",
                PropertyDocs::new()
                    .description("Warehouse SKU")
                    .example("SKU-001"),
            ),
    );

    // Second endpoint reusing CreateProduct must keep the shared component unpolluted.
    app.api_post(
        "/v2/products",
        |FromBody(p): FromBody<CreateProduct>| async move { Results::json(StatusCode::OK, &p) },
    )
    .unwrap();

    let doc = app.generate_openapi().unwrap();
    let val = assert_valid_openapi_31(&doc);

    let v1_body = &val["paths"]["/v1/products"]["post"]["requestBody"];
    assert_eq!(v1_body["description"], "Product creation payload");
    assert_eq!(
        v1_body["content"]["application/json"]["schema"]["properties"]["variants"]["items"]["properties"]
            ["sku"]["example"],
        "SKU-001"
    );
    assert_eq!(val["paths"]["/v1/products"]["post"]["deprecated"], true);

    // v2 still points at shared $ref and components.schemas.VariantInput has no v1 example.
    assert_eq!(
        val["paths"]["/v2/products"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CreateProduct"
    );
    assert!(
        val["components"]["schemas"]["VariantInput"]["properties"]["sku"]
            .get("example")
            .is_none()
    );

    // Non-existent property path fails cleanly instead of silently ignoring.
    let mut bad_doc_app = WebApplication::builder().build();
    bad_doc_app
        .api_post(
            "/products",
            |FromBody(p): FromBody<CreateProduct>| async move { Results::json(StatusCode::OK, &p) },
        )
        .unwrap()
        .with_openapi_docs(
            OpenApiEndpointDocs::new()
                .request_body_property("variants[].nonexistent", PropertyDocs::new().example("x")),
        );
    assert!(matches!(
        bad_doc_app.generate_openapi().unwrap_err(),
        OpenApiError::InvalidDocOverridePath { ref doc_path, .. } if doc_path == "variants[].nonexistent"
    ));
}

#[test]
fn map_fallback_lenient_strict_and_register_schema() {
    #[derive(Deserialize, JsonSchema)]
    struct LegacyBody {
        label: String,
    }

    let mut app = WebApplication::builder().build();
    app.map_post("/legacy", |FromBody(_b): FromBody<LegacyBody>| async {
        Results::ok()
    })
    .unwrap();

    // Lenient marks undocumented route explicitly
    let lenient_doc = app.generate_openapi().unwrap();
    let lenient_val = assert_valid_openapi_31(&lenient_doc);
    assert_eq!(
        lenient_val["paths"]["/legacy"]["post"]["x-rustnx-undocumented"],
        true
    );

    // Strict rejects undocumented route
    let mut strict_opts = OpenApiOptions::default();
    strict_opts.with_strict(true);
    let err = app.generate_openapi_with(&strict_opts).unwrap_err();
    assert!(matches!(err, OpenApiError::UndocumentedSchemas(ref items) if items.len() == 1));

    // Registering LegacyBody via SchemaRegistry makes strict mode pass
    strict_opts.register_schema::<LegacyBody>();
    let resolved_doc = app.generate_openapi_with(&strict_opts).unwrap();
    let resolved_val = assert_valid_openapi_31(&resolved_doc);
    assert!(
        resolved_val["paths"]["/legacy"]["post"]
            .get("x-rustnx-undocumented")
            .is_none()
    );
    assert_eq!(
        resolved_val["paths"]["/legacy"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/LegacyBody"
    );
}

#[tokio::test]
async fn map_openapi_serves_late_routes_and_export_detects_drift() {
    let mut builder = WebApplication::builder();
    builder.add_openapi(|opts| {
        opts.with_title("Served API")
            .with_version("0.6.2")
            .with_strict(true);
    });

    let mut app = builder.build();
    // Register /openapi/v1.json BEFORE application routes.
    app.map_openapi("/openapi/v1.json").unwrap();
    app.api_get("/ping", || async { Results::text(StatusCode::OK, "pong") })
        .unwrap()
        .with_name("Ping")
        .unwrap();

    app.validate().unwrap();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/openapi/v1.json")
                .body(rustnx_web::WebBody::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let doc: OpenApiDocument = serde_json::from_slice(&body).unwrap();
    let val = assert_valid_openapi_31(&doc);

    assert!(val["paths"]["/ping"]["get"].is_object());
    assert!(val["paths"].get("/openapi/v1.json").is_none());

    let temp_dir = std::env::temp_dir().join(format!("rustnx-openapi-test-{}", std::process::id()));
    let out_file = temp_dir.join("openapi.json");
    app.export_openapi_strict(&out_file).unwrap();

    let disk_contents = std::fs::read_to_string(&out_file).unwrap();
    let disk_doc: OpenApiDocument = serde_json::from_str(&disk_contents).unwrap();
    assert_eq!(disk_doc, doc);

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[cfg(feature = "auth")]
#[test]
fn auth_feature_emits_bearer_security_scheme_and_401_403_problem_refs() {
    use rustnx_auth::{
        AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt, FromUser,
    };

    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(|o| {
        o.with_hs256_secret("openapi-auth-secret-at-least-32-bytes!");
    });
    builder.services().add_authorization();
    builder.add_openapi(|opts| {
        opts.with_strict(true);
    });

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.api_get("/me", |FromUser(user): FromUser| async move {
        Results::text(StatusCode::OK, user.subject().unwrap_or("anon").to_string())
    })
    .unwrap()
    .require_authorization();

    app.api_get("/public", || async { Results::ok() })
        .unwrap()
        .allow_anonymous();

    let doc = app.generate_openapi().unwrap();
    let val = assert_valid_openapi_31(&doc);

    assert!(val["components"]["securitySchemes"]["BearerAuth"].is_object());
    assert!(val["paths"]["/me"]["get"]["security"][0]["BearerAuth"].is_array());
    assert_eq!(
        val["paths"]["/me"]["get"]["responses"]["401"]["content"]["application/problem+json"]["schema"]
            ["$ref"],
        "#/components/schemas/ProblemDetails"
    );
    assert_eq!(
        val["paths"]["/me"]["get"]["responses"]["403"]["content"]["application/problem+json"]["schema"]
            ["$ref"],
        "#/components/schemas/ProblemDetails"
    );
    assert!(val["paths"]["/public"]["get"].get("security").is_none());
}

#[cfg(feature = "scalar")]
#[tokio::test]
async fn scalar_ui_serves_escaped_html_and_excludes_route_from_openapi() {
    use http::header;
    use rustnx_openapi::ScalarWebApplicationExt;

    let mut app = WebApplication::builder().build();
    app.api_get("/ping", || async { Results::ok() }).unwrap();
    app.map_scalar_with("/docs", |options| {
        options
            .with_title("Catalog <API> & \"Docs\"")
            .with_theme("kepler")
            .with_openapi_url("/custom/openapi.json")
            .with_custom_css("body { background: #111; }</style><script>alert(1)</script>")
            .with_configuration("hideModels", true);
    })
    .unwrap();
    app.map_scalar_api_reference().unwrap();

    // Mounted Scalar routes (including custom `/docs`) are excluded from OpenAPI paths.
    let doc = app.generate_openapi().unwrap();
    let val = assert_valid_openapi_31(&doc);
    assert!(val["paths"]["/ping"]["get"].is_object());
    assert!(val["paths"].get("/docs").is_none());
    assert!(val["paths"].get("/scalar/v1").is_none());

    let docs_resp = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/docs")
                .body(rustnx_web::WebBody::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(docs_resp.status(), StatusCode::OK);
    let content_type = docs_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(content_type.contains("text/html"));
    let body = docs_resp.into_body().collect().await.unwrap().to_bytes();
    let html = std::str::from_utf8(&body).unwrap();

    assert!(html.contains("<title>Catalog &lt;API&gt; &amp; &quot;Docs&quot;</title>"));
    assert!(html.contains("data-url=\"/custom/openapi.json\""));
    assert!(html.contains("&quot;theme&quot;:&quot;kepler&quot;"));
    assert!(html.contains("&quot;hideModels&quot;:true"));
    assert!(!html.contains("</style><script>"));
    assert!(html.contains("@scalar/api-reference"));

    let default_resp = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/scalar/v1")
                .body(rustnx_web::WebBody::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(default_resp.status(), StatusCode::OK);
    let default_body = default_resp.into_body().collect().await.unwrap().to_bytes();
    let default_html = std::str::from_utf8(&default_body).unwrap();
    assert!(default_html.contains("data-url=\"/openapi/v1.json\""));
}

#[test]
fn antiforgery_emits_header_parameter_and_403_problem_ref_for_unsafe_methods() {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(vec![7u8; 32])
            .with_header_name("X-Custom-CSRF");
    });
    builder.add_openapi(|opts| {
        opts.with_strict(true);
    });

    let mut app = builder.build();
    app.use_antiforgery();

    app.api_get("/items", || async { Results::ok() }).unwrap();
    app.api_post("/items", || async { Results::ok() }).unwrap();
    app.api_post("/webhook", || async { Results::ok() })
        .unwrap()
        .ignore_antiforgery();

    let doc = app.generate_openapi().unwrap();
    let val = assert_valid_openapi_31(&doc);

    // Safe GET has no antiforgery header parameter or 403 added.
    assert!(val["paths"]["/items"]["get"].get("parameters").is_none());
    assert!(
        val["paths"]["/items"]["get"]["responses"]
            .get("403")
            .is_none()
    );

    // Unsafe POST under use_antiforgery() emits required header parameter + 403 ProblemDetails.
    let post_params = val["paths"]["/items"]["post"]["parameters"]
        .as_array()
        .unwrap();
    assert!(
        post_params.iter().any(|p| {
            p["name"] == "X-Custom-CSRF" && p["in"] == "header" && p["required"] == true
        })
    );
    assert_eq!(
        val["paths"]["/items"]["post"]["responses"]["403"]["content"]["application/problem+json"]["schema"]
            ["$ref"],
        "#/components/schemas/ProblemDetails"
    );

    // Explicitly ignored POST omits antiforgery parameter and 403.
    assert!(val["paths"]["/webhook"]["post"].get("parameters").is_none());
    assert!(
        val["paths"]["/webhook"]["post"]["responses"]
            .get("403")
            .is_none()
    );
}

mod issue_58 {
    use super::*;

    #[derive(Serialize, Deserialize, JsonSchema)]
    struct ItemDto {
        id: u64,
        note: Option<String>,
    }

    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Tag {
        name: String,
    }

    #[derive(Deserialize, JsonSchema)]
    struct Filter {
        text: Option<String>,
    }

    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Order {
        item: ItemDto,
        tags: Vec<Tag>,
    }

    fn component<'a>(doc: &'a Value, name: &str) -> &'a Value {
        doc.pointer(&format!("/components/schemas/{name}"))
            .unwrap_or_else(|| panic!("no component {name} in {doc:#}"))
    }

    fn required(doc: &Value, name: &str) -> Vec<String> {
        component(doc, name)["required"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn response_schemas_use_the_serialize_contract() {
        let mut builder = WebApplication::builder();
        builder.add_openapi(|_| {});
        let mut app = builder.build();
        app.api_get("/item", || async { Results::ok() })
            .unwrap()
            .produces_json::<ItemDto>(StatusCode::OK);
        app.api_post("/search", |FromBody(_): FromBody<Filter>| async {
            Results::ok()
        })
        .unwrap();

        let doc = assert_valid_openapi_31(&app.generate_openapi().unwrap());
        // Serialized: `note` is always written, as `null` when empty.
        assert_eq!(required(&doc, "ItemDto"), ["id", "note"]);
        // Deserialized (request-only): an `Option` field may be left out, and no suffix.
        assert!(required(&doc, "Filter").is_empty());
        assert!(doc.pointer("/components/schemas/FilterInput").is_none());
    }

    #[test]
    fn a_type_used_both_ways_is_split_only_when_its_schemas_differ() {
        let mut builder = WebApplication::builder();
        builder.add_openapi(|_| {});
        let mut app = builder.build();
        app.api_post("/orders", |FromBody(_): FromBody<Order>| async {
            Results::ok()
        })
        .unwrap()
        .produces_json::<Order>(StatusCode::CREATED);
        app.api_put("/tags", |FromBody(_): FromBody<Tag>| async {
            Results::ok()
        })
        .unwrap()
        .produces_json::<Tag>(StatusCode::OK);

        let doc = assert_valid_openapi_31(&app.generate_openapi().unwrap());

        // `Tag` is the same both ways: one component, referenced by both.
        assert!(doc.pointer("/components/schemas/TagInput").is_none());
        let tags = &doc["paths"]["/tags"]["put"];
        assert_eq!(
            tags["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Tag"
        );

        // `ItemDto` differs (`note`), so `Order`, which contains it, differs too.
        assert_eq!(required(&doc, "ItemDto"), ["id", "note"]);
        assert_eq!(required(&doc, "ItemDtoInput"), ["id"]);
        assert_eq!(
            component(&doc, "OrderInput")["properties"]["item"]["$ref"],
            "#/components/schemas/ItemDtoInput"
        );
        assert_eq!(
            component(&doc, "Order")["properties"]["item"]["$ref"],
            "#/components/schemas/ItemDto"
        );
        let orders = &doc["paths"]["/orders"]["post"];
        assert_eq!(
            orders["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/OrderInput"
        );
        assert_eq!(
            orders["responses"]["201"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Order"
        );
        // Both directions share `Tag` inside `Order`.
        assert_eq!(
            component(&doc, "OrderInput")["properties"]["tags"]["items"]["$ref"],
            "#/components/schemas/Tag"
        );
    }
}
