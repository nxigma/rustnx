use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use tsnx_web::{Results, WebApplication};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn body_text(response: &tsnx_web::WebResponse) -> String {
    let bytes = response.body().clone().into_inner().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn head_falls_back_to_get_without_a_body() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "items"))
    })
    .unwrap();

    let response = app.handle(request("HEAD", "/items")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    assert!(body_text(&response).is_empty());
}

#[tokio::test]
async fn explicit_head_route_overrides_get() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "get"))
    })
    .unwrap();

    app.map_head("/items", |_| async {
        let mut response = Results::status(StatusCode::NO_CONTENT);
        response
            .headers_mut()
            .insert("x-head", http::HeaderValue::from_static("yes"));
        Ok(response)
    })
    .unwrap();

    let response = app.handle(request("HEAD", "/items")).await;

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["x-head"], "yes");
    assert!(body_text(&response).is_empty());
}

#[tokio::test]
async fn options_returns_no_content_and_allow_header() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "items"))
    })
    .unwrap();
    app.map_post("/items", |_| async {
        Ok(Results::status(StatusCode::CREATED))
    })
    .unwrap();

    let response = app.handle(request("OPTIONS", "/items")).await;

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["allow"], "GET, HEAD, POST, OPTIONS");
    assert!(body_text(&response).is_empty());
}

#[tokio::test]
async fn explicit_options_route_overrides_automatic_handling() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "items"))
    })
    .unwrap();
    app.map_options("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "custom options"))
    })
    .unwrap();

    let response = app.handle(request("OPTIONS", "/items")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "custom options");
}

#[tokio::test]
async fn method_not_allowed_includes_head_and_options() {
    let mut app = WebApplication::builder().build();

    app.map_get("/items", |_| async {
        Ok(Results::text(StatusCode::OK, "items"))
    })
    .unwrap();

    let response = app.handle(request("PUT", "/items")).await;

    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()["allow"], "GET, HEAD, OPTIONS");
}

#[tokio::test]
async fn unknown_head_and_options_return_not_found() {
    let app = WebApplication::builder().build();

    let response = app.handle(request("HEAD", "/missing")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body_text(&response).is_empty());

    let response = app.handle(request("OPTIONS", "/missing")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
