#![cfg(feature = "include-dir")]

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use include_dir::{Dir, include_dir};
use rustnx_web::WebApplication;
use rustnx_web::assets::IncludeDirAssets;

static ASSETS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/tests/fixtures/assets");

fn request(uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[tokio::test]
async fn include_dir_assets_are_served() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", IncludeDirAssets::new(&ASSETS))
        .unwrap();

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
