#![cfg(feature = "include-dir")]

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use include_dir::{Dir, include_dir};
use rustnx_web::assets::IncludeDirAssets;
use rustnx_web::{Asset, WebApplication};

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

#[tokio::test]
async fn include_dir_assets_have_etags_and_fingerprints() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", IncludeDirAssets::new(&ASSETS))
        .unwrap();

    let response = app.handle(request("/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
    let etag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let expected = Asset::from_static(b"console.log(\"embedded\");").etag();
    assert_eq!(etag, expected);

    let response = app
        .handle(
            Request::builder()
                .uri("/assets/app.js")
                .header(header::IF_NONE_MATCH, &etag)
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], etag.as_str());

    let fingerprinted =
        Asset::from_static(b"console.log(\"embedded\");").fingerprinted_path("app.js");
    let response = app
        .handle(request(&format!("/assets/{fingerprinted}")))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        rustnx_web::IMMUTABLE_CACHE_CONTROL
    );
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"console.log(\"embedded\");")
    );
}
