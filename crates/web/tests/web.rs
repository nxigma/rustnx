use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{RequestContext, Results, WebApplication, WebError};
use serde_json::Value;

fn request(method: &str, uri: &str, body: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

fn body_text(response: &rustnx_web::WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn application() -> WebApplication {
    let mut app = WebApplication::builder().build();

    app.map_get("/hello/:name", |context: RequestContext| async move {
        let name = context.param("name").unwrap_or("world");
        let query = context.query().unwrap_or_default();

        Ok(Results::text(
            StatusCode::OK,
            format!("hello {name} {query}"),
        ))
    })
    .unwrap();

    app.map_post("/echo", |context: RequestContext| async move {
        let value: Value = context.json()?;
        Results::json(StatusCode::OK, &value)
    })
    .unwrap();

    app
}

#[tokio::test]
async fn routes_parameterized_get() {
    let response = application()
        .handle(request("GET", "/hello/ada?x=1", ""))
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello ada x=1");
}

#[tokio::test]
async fn parses_json_request_body() {
    let response = application()
        .handle(request("POST", "/echo", r#"{"name":"ada"}"#))
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), r#"{"name":"ada"}"#);
}

#[tokio::test]
async fn returns_not_found_for_unknown_route() {
    let response = application().handle(request("GET", "/missing", "")).await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body_text(&response).contains("no route registered"));
}

#[tokio::test]
async fn returns_method_not_allowed_with_allow_header() {
    let response = application().handle(request("PUT", "/echo", "")).await;

    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()["allow"], "POST, OPTIONS");
}

#[tokio::test]
async fn rejects_invalid_json_with_bad_request() {
    let response = application()
        .handle(request("POST", "/echo", "not json"))
        .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn handler_errors_become_problem_details() {
    let mut app = WebApplication::builder().build();

    app.map_get("/fail", || async {
        Err::<_, WebError>(WebError::Internal("boom".to_string()))
    })
    .unwrap();

    let response = app.handle(request("GET", "/fail", "")).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json; charset=utf-8"
    );
    let body = body_text(&response);
    assert!(!body.contains("boom"));
    assert!(body.contains("An unexpected internal error occurred."));
}

#[tokio::test]
async fn handlers_can_resolve_scoped_services() {
    #[derive(Debug)]
    struct Greeter {
        name: &'static str,
    }

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_singleton::<Greeter, _>(|_| Ok(Greeter { name: "rustnx" }));

    let mut app = builder.build();
    app.map_get("/greet", |context: RequestContext| async move {
        let greeter = context.services().get::<Greeter>()?;
        Ok(Results::text(
            StatusCode::OK,
            format!("hello {}", greeter.name),
        ))
    })
    .unwrap();

    let response = app.handle(request("GET", "/greet", "")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello rustnx");
}
