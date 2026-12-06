use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{RequestContext, Results, WebApplication};

fn request(uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .body(Full::new(Bytes::new()))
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
        Ok(Results::text(StatusCode::OK, format!("hello {name}")))
    })
    .unwrap();

    app
}

#[tokio::test]
async fn decodes_percent_encoded_route_parameters() {
    let response = application().handle(request("/hello/a%20b")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello a b");

    let response = application().handle(request("/hello/%E2%9C%93")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello ✓");
}

#[tokio::test]
async fn decodes_percent_encoded_slash_inside_a_parameter() {
    let response = application().handle(request("/hello/a%2Fb")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello a/b");
}

#[tokio::test]
async fn rejects_invalid_percent_encoding() {
    let response = application().handle(request("/hello/%ZZ")).await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(body_text(&response).contains("percent-encoding"));

    let response = application().handle(request("/hello/%2")).await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_invalid_utf8_in_route_parameters() {
    let response = application().handle(request("/hello/%FF")).await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(body_text(&response).contains("UTF-8"));
}
