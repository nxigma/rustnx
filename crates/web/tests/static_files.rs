use std::path::Path;

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use rustnx_web::WebApplication;

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("index.html"), "<h1>home</h1>");
    write(dir.path().join("app.js"), "console.log('hello');");
    write(dir.path().join("style.css"), "body { color: red; }");
    write(dir.path().join("blob.bin"), [0, 1, 2, 3]);
    write(dir.path().join("nested/index.html"), "nested index");
    dir
}

#[tokio::test]
async fn serves_files_indexes_and_content_types() {
    let dir = fixture();
    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();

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

    let response = app.handle(request("GET", "/assets")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"<h1>home</h1>")
    );

    let response = app.handle(request("GET", "/assets/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"<h1>home</h1>")
    );

    let response = app.handle(request("GET", "/assets/nested/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"nested index")
    );

    let response = app.handle(request("GET", "/assets/blob.bin")).await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        response.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(&[0, 1, 2, 3])
    );
}

#[tokio::test]
async fn missing_files_and_traversal_are_not_found() {
    let dir = fixture();
    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();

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
    let dir = fixture();
    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();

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
async fn group_static_routes_include_the_group_prefix() {
    let dir = fixture();
    let mut app = WebApplication::builder().build();

    {
        let mut group = app.group("/api");
        group.map_static("/assets", dir.path()).unwrap();
    }

    let response = app.handle(request("GET", "/api/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn registration_rejects_a_missing_static_root() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = WebApplication::builder().build();

    assert!(
        app.map_static("/assets", dir.path().join("missing"))
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_cannot_escape_the_static_root() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path().join("secret.txt"), "secret");
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), dir.path().join("link")).unwrap();

    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();

    let response = app.handle(request("GET", "/assets/link")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn static_prefix_does_not_match_sibling_prefixes() {
    let dir = fixture();
    write(dir.path().join("-secret.txt"), "should not match");

    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();
    app.map_get("/assets-v2", || async {
        rustnx_web::Results::text(StatusCode::OK, "v2")
    })
    .unwrap();

    let sibling = app.handle(request("GET", "/assets-secret.txt")).await;
    assert_eq!(sibling.status(), StatusCode::NOT_FOUND);

    let v2 = app.handle(request("GET", "/assets-v2")).await;
    assert_eq!(v2.status(), StatusCode::OK);
    assert_eq!(
        v2.into_body().into_bytes().await.unwrap(),
        Bytes::from_static(b"v2")
    );
}

#[tokio::test]
async fn builder_filters_apply_to_exact_and_wildcard_static_routes() {
    let dir = fixture();
    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path())
        .unwrap()
        .add_endpoint_filter(|_ctx, _next| async {
            Ok(rustnx_web::Results::status(StatusCode::FORBIDDEN))
        });

    for uri in ["/assets", "/assets/", "/assets/app.js"] {
        let response = app.handle(request("GET", uri)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "uri: {uri}");
    }
}

#[tokio::test]
async fn static_files_send_validators_and_answer_conditional_requests() {
    let dir = fixture();
    let mut app = WebApplication::builder().build();
    app.map_static("/assets", dir.path()).unwrap();

    let response = app.handle(request("GET", "/assets/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    assert!(etag.starts_with("W/\""), "etag: {etag}");
    let last_modified = response.headers()[header::LAST_MODIFIED]
        .to_str()
        .unwrap()
        .to_string();
    assert!(response.headers().get(header::CACHE_CONTROL).is_none());

    let not_modified = |name: header::HeaderName, value: String| {
        Request::builder()
            .uri("/assets/app.js")
            .header(name, value)
            .body(Full::new(Bytes::new()))
            .unwrap()
    };

    let response = app
        .handle(not_modified(header::IF_NONE_MATCH, etag.clone()))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], etag.as_str());

    let response = app
        .handle(not_modified(header::IF_MODIFIED_SINCE, last_modified))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

    // Changing the file changes the validator.
    write(dir.path().join("app.js"), "console.log('changed, longer');");
    let response = app
        .handle(not_modified(header::IF_NONE_MATCH, etag.clone()))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(response.headers()[header::ETAG], etag.as_str());
}
