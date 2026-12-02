use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use serde_json::json;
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
async fn created_returns_201_with_location_and_json_body() {
    let mut app = WebApplication::builder().build();

    app.map_post("/items", |_| async {
        Results::created("/items/1", &json!({ "id": 1, "name": "ada" }))
    })
    .unwrap();

    let response = app.handle(request("POST", "/items")).await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()["location"], "/items/1");
    assert_eq!(
        response.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    assert_eq!(body_text(&response), r#"{"id":1,"name":"ada"}"#);
}
