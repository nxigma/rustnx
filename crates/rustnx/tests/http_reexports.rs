#![cfg(all(feature = "web", feature = "http"))]

//! `http` types are re-exported by `rustnx::web`, `rustnx::http`, and the prelude, as the same
//! types `rustnx` uses, so applications need no `http` dependency of their own.

use rustnx::prelude::*;
use rustnx::web::header;

fn same_type<T>(_: T, _: T) {}

#[test]
fn reexports_are_the_types_rustnx_uses() {
    same_type(rustnx::web::StatusCode::OK, rustnx::http::StatusCode::OK);
    same_type(StatusCode::OK, ::http::StatusCode::OK);
    same_type(rustnx::web::http::Method::GET, rustnx::http::Method::GET);
    same_type(
        rustnx::web::HeaderMap::new(),
        rustnx::http::HeaderMap::new(),
    );
    same_type(header::CONTENT_TYPE, rustnx::http::header::CONTENT_TYPE);

    let request: rustnx::http::HttpRequest = rustnx::http::Request::builder()
        .method(rustnx::http::Method::POST)
        .uri("http://localhost/orders")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Default::default())
        .unwrap();
    assert_eq!(request.method(), rustnx::web::Method::POST);
}

#[test]
fn results_take_the_reexported_status_code() {
    let response = Results::json(StatusCode::CREATED, &serde_json::json!({ "id": 1 }));
    assert_eq!(
        response.into_response().unwrap().status(),
        StatusCode::CREATED
    );
}
