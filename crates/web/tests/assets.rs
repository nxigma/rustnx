use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use rustnx_web::{Asset, AssetProvider, Results, WebApplication};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

struct Assets;

impl AssetProvider for Assets {
    fn get(&self, path: &str) -> Option<Asset> {
        match path {
            "index.html" => Some(Asset::from_static(b"<h1>home</h1>")),
            "app.js" => Some(Asset::from_static(b"console.log('hello');")),
            "style.css" => Some(Asset::from_static(b"body { color: red; }")),
            "custom" => Some(
                Asset::from_static(b"custom")
                    .with_content_type("application/x-rustnx-test")
                    .with_cache_control("public, max-age=60"),
            ),
            "nested/index.html" => Some(Asset::from_static(b"nested index")),
            _ => None,
        }
    }
}

#[tokio::test]
async fn serves_assets_indexes_and_content_types() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", Assets).unwrap();

    let response = app.handle(request("GET", "/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        response.headers()[header::CONTENT_LENGTH],
        "console.log('hello');".len().to_string()
    );
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"console.log('hello');")
    );

    for uri in ["/assets", "/assets/"] {
        let response = app.handle(request("GET", uri)).await;
        assert_eq!(response.status(), StatusCode::OK, "uri: {uri}");
        assert_eq!(
            response.into_body().into_bytes().await.unwrap(),
            Bytes::from_static(b"<h1>home</h1>")
        );
    }

    let response = app.handle(request("GET", "/assets/nested/")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"nested index")
    );

    let response = app.handle(request("GET", "/assets/custom")).await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-rustnx-test"
    );
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "public, max-age=60"
    );
}

#[tokio::test]
async fn missing_assets_and_traversal_are_not_found() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", Assets).unwrap();

    for uri in [
        "/assets/missing.txt",
        "/assets/../secret.txt",
        "/assets/%2e%2e/secret.txt",
        "/assets/%5c..%5csecret.txt",
    ] {
        let response = app.handle(request("GET", uri)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "uri: {uri}");
    }
}

#[tokio::test]
async fn head_returns_headers_without_a_body() {
    let mut app = WebApplication::builder().build();
    app.map_assets("/assets", Assets).unwrap();

    let response = app.handle(request("HEAD", "/assets/style.css")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/css; charset=utf-8"
    );
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "20");
    assert!(response.into_body().into_bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn group_asset_routes_include_the_group_prefix() {
    let mut app = WebApplication::builder().build();

    {
        let mut group = app.group("/api");
        group.map_assets("/assets", Assets).unwrap();
    }

    let response = app.handle(request("GET", "/api/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn fallback_serves_index_without_covering_explicit_routes() {
    let mut app = WebApplication::builder().build();
    app.map_get("/api", || async {
        Results::text(StatusCode::OK, "api response")
    })
    .unwrap();
    app.map_assets("/assets", Assets).unwrap();
    app.map_fallback_to_file("index.html", Assets).unwrap();

    let response = app.handle(request("GET", "/api")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"api response")
    );

    for uri in ["/", "/dashboard", "/settings/profile"] {
        let response = app.handle(request("GET", uri)).await;
        assert_eq!(response.status(), StatusCode::OK, "uri: {uri}");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8",
            "uri: {uri}"
        );
        assert_eq!(
            response.into_body().into_bytes().await.unwrap(),
            Bytes::from_static(b"<h1>home</h1>"),
            "uri: {uri}"
        );
    }

    let response = app.handle(request("GET", "/assets/app.js")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"console.log('hello');")
    );
}

#[tokio::test]
async fn fallback_preserves_an_existing_root_route() {
    let mut app = WebApplication::builder().build();
    app.map_get("/", || async {
        Results::text(StatusCode::OK, "root route")
    })
    .unwrap();
    app.map_fallback_to_file("index.html", Assets).unwrap();

    let response = app.handle(request("GET", "/")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"root route")
    );

    let response = app.handle(request("GET", "/dashboard")).await;
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"<h1>home</h1>")
    );
}

#[tokio::test]
async fn group_fallback_serves_index_for_group_routes() {
    let mut app = WebApplication::builder().build();

    {
        let mut group = app.group("/app");
        group.map_fallback_to_file("index.html", Assets).unwrap();
    }

    for uri in ["/app", "/app/dashboard"] {
        let response = app.handle(request("GET", uri)).await;
        assert_eq!(response.status(), StatusCode::OK, "uri: {uri}");
        assert_eq!(
            response.into_body().into_bytes().await.unwrap(),
            Bytes::from_static(b"<h1>home</h1>"),
            "uri: {uri}"
        );
    }
}

#[test]
fn fallback_rejects_a_missing_asset() {
    let mut app = WebApplication::builder().build();
    assert!(app.map_fallback_to_file("missing.html", Assets).is_err());
}
