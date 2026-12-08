use rustnx::hosting::{Configuration, Options, OptionsServiceCollectionExt, ServiceCollection};

#[test]
fn facade_exposes_hosting_di_and_options() {
    #[derive(Default)]
    struct AppSettings {
        name: String,
    }

    let _config = Configuration::new();
    let mut services = ServiceCollection::new();
    services
        .add_options::<AppSettings>()
        .configure(|s| s.name = "rustnx".to_string());

    let provider = services.build();
    let settings = provider.get::<Options<AppSettings>>().unwrap();
    assert_eq!(settings.name, "rustnx");
}

#[cfg(feature = "web")]
#[tokio::test]
async fn facade_web_and_prelude_handle_requests() {
    use http::{Method, Request, StatusCode};
    use http_body_util::{BodyExt, Empty};
    use rustnx::prelude::*;

    let mut app = WebApplication::builder().build();
    app.map_get(
        "/hello/:name",
        |FromRoute(name): FromRoute<String>| async move {
            Results::text(StatusCode::OK, format!("Hello, {name}!"))
        },
    )
    .unwrap();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/hello/RustNX")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"Hello, RustNX!");
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn facade_auth_protects_routes_with_web() {
    use http::{Method, Request, StatusCode};
    use http_body_util::Empty;
    use rustnx::auth::{
        AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
        ClaimsPrincipal, JwtBearerOptions,
    };
    use rustnx::web::{Results, WebApplication};

    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(
        JwtBearerOptions::try_with_hs256_secret("facade-auth-secret-at-least-32-bytes!!").unwrap(),
    );
    builder.services().add_authorization();

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    let _ = std::any::type_name::<ClaimsPrincipal>();
    app.map_get("/secret", || async { Results::ok() })
        .unwrap()
        .require_authorization();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/secret")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[cfg(feature = "health-checks")]
#[tokio::test]
async fn facade_health_checks_exposes_endpoint() {
    use http::{Method, Request, StatusCode};
    use http_body_util::Empty;
    use rustnx::health_checks::{
        HealthCheckResult, HealthChecksServiceCollectionExt, HealthChecksWebApplicationExt,
    };
    use rustnx::web::WebApplication;

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_health_checks()
        .add_fn_check("self", |_| async { HealthCheckResult::healthy() });

    let mut app = builder.build();
    app.map_health_checks("/health").unwrap();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[cfg(feature = "data-sqlite")]
#[tokio::test]
async fn facade_data_sqlite_opens_db_context() {
    use rustnx::data::{DbContext, DbContextOptions, DbPool};

    let pool = DbPool::connect(&DbContextOptions::default()).await.unwrap();
    let db = DbContext::new(pool);
    assert_eq!(db.execute_raw("SELECT 1").await.unwrap(), 0);
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn facade_openapi_serves_generated_spec() {
    use http::{Method, Request, StatusCode};
    use http_body_util::{BodyExt, Empty};
    use rustnx::openapi::{JsonSchema, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt};
    use rustnx::web::{FromRoute, Results, WebApplication};

    #[derive(serde::Deserialize, serde::Serialize, JsonSchema)]
    #[schemars(crate = "rustnx::openapi::schemars")]
    struct ItemDto {
        id: String,
    }

    let mut builder = WebApplication::builder();
    builder.add_openapi(|opts| {
        opts.with_title("Facade API").with_version("1.0.0");
    });

    let mut app = builder.build();
    app.api_get(
        "/items/:id",
        |FromRoute(id): FromRoute<String>| async move { Results::json(StatusCode::OK, &ItemDto { id }) },
    )
    .unwrap();
    app.map_openapi("/openapi/v1.json").unwrap();
    app.validate().unwrap();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/openapi/v1.json")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let spec: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(spec["openapi"], "3.1.0");
    assert_eq!(spec["info"]["title"], "Facade API");
    assert!(spec["paths"]["/items/{id}"]["get"].is_object());
}

#[cfg(feature = "openapi-scalar")]
#[tokio::test]
async fn facade_openapi_scalar_serves_docs_ui() {
    use http::{Method, Request, StatusCode, header};
    use http_body_util::{BodyExt, Empty};
    use rustnx::openapi::ScalarWebApplicationExt;
    use rustnx::web::WebApplication;

    let mut app = WebApplication::builder().build();
    app.map_scalar("/docs").unwrap();

    let response = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/docs")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(content_type.contains("text/html"));
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("/openapi/v1.json"));
    assert!(html.contains("@scalar/api-reference"));
}
