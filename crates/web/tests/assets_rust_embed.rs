#![cfg(feature = "rust-embed")]

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use rustnx_web::WebApplication;

#[derive(rust_embed::RustEmbed)]
#[folder = "tests/fixtures/assets"]
struct Assets;

fn request(uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[tokio::test]
async fn rust_embed_assets_are_served() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", Assets).unwrap();

    let response = app.handle(request("/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"console.log(\"embedded\");")
    );

    let response = app.handle(request("/assets/nested/")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"nested embedded index")
    );
}
