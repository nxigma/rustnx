use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use http_body_util::Full;
use rustnx_web::{CancellationToken, Json, Results, VALIDATION_PROBLEM_TYPE, WebApplication};
use serde_json::{Value, json};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn body_text(response: &rustnx_web::WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn body_json(response: &rustnx_web::WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

struct ChunkStream {
    chunks: Vec<&'static str>,
    index: usize,
}

impl Stream for ChunkStream {
    type Item = Result<Bytes, rustnx_web::WebError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.index < self.chunks.len() {
            let chunk = self.chunks[self.index];
            self.index += 1;
            Poll::Ready(Some(Ok(Bytes::from_static(chunk.as_bytes()))))
        } else {
            Poll::Ready(None)
        }
    }
}

struct InfallibleChunkStream {
    chunks: Vec<&'static str>,
    index: usize,
}

impl Stream for InfallibleChunkStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.index < self.chunks.len() {
            let chunk = self.chunks[self.index];
            self.index += 1;
            Poll::Ready(Some(Ok(Bytes::from_static(chunk.as_bytes()))))
        } else {
            Poll::Ready(None)
        }
    }
}

#[tokio::test]
async fn created_returns_201_with_location_and_json_body() {
    let mut app = WebApplication::builder().build();

    app.map_post("/items", || async {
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

#[tokio::test]
async fn results_status_problem_and_json_wrapper_helpers() {
    let mut app = WebApplication::builder().build();

    app.map_get("/no-content", || async { Results::no_content() })
        .unwrap();
    app.map_get("/not-modified", || async { Results::not_modified() })
        .unwrap();
    app.map_get("/missing-item", || async {
        Results::not_found("item 99 not found")
    })
    .unwrap();
    app.map_get("/bad-input", || async {
        Results::bad_request("invalid filter")
    })
    .unwrap();
    app.map_get("/validation", || async {
        Results::validation_problem(
            BTreeMap::from([(
                "email".to_string(),
                vec!["Email address is invalid".to_string()],
            )]),
            None,
            None,
        )
    })
    .unwrap();
    app.map_get("/typed-json", || async { Json(json!({ "status": "ok" })) })
        .unwrap();

    assert_eq!(
        app.handle(request("GET", "/no-content")).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.handle(request("GET", "/not-modified")).await.status(),
        StatusCode::NOT_MODIFIED
    );

    let nf = app.handle(request("GET", "/missing-item")).await;
    assert_eq!(nf.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(&nf)["detail"], "item 99 not found");

    let br = app.handle(request("GET", "/bad-input")).await;
    assert_eq!(br.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&br)["detail"], "invalid filter");

    let vp = app.handle(request("GET", "/validation")).await;
    assert_eq!(vp.status(), StatusCode::BAD_REQUEST);
    let vp_json = body_json(&vp);
    assert_eq!(vp_json["type"], VALIDATION_PROBLEM_TYPE);
    assert_eq!(vp_json["errors"]["email"][0], "Email address is invalid");

    let tj = app.handle(request("GET", "/typed-json")).await;
    assert_eq!(tj.status(), StatusCode::OK);
    assert_eq!(body_json(&tj), json!({ "status": "ok" }));
}

#[tokio::test]
async fn results_stream_delivers_chunked_body_and_suppresses_body_for_head() {
    let mut app = WebApplication::builder().build();

    app.map_get("/events", || async {
        Results::stream(
            ChunkStream {
                chunks: vec!["data: one\n\n", "data: two\n\n"],
                index: 0,
            },
            StatusCode::OK,
            "text/event-stream; charset=utf-8",
        )
    })
    .unwrap();

    let response = app.handle(request("GET", "/events")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    let bytes = response.into_body().into_bytes().await.unwrap();
    assert_eq!(
        String::from_utf8(bytes.to_vec()).unwrap(),
        "data: one\n\ndata: two\n\n"
    );

    let head = app.handle(request("HEAD", "/events")).await;
    assert_eq!(head.status(), StatusCode::OK);
    let head_bytes = head.into_body().into_bytes().await.unwrap();
    assert!(head_bytes.is_empty());
}

#[tokio::test]
async fn bytes_helper_sets_status_body_and_content_type() {
    let mut app = WebApplication::builder().build();

    app.map_get("/pixel", || async {
        Results::bytes(StatusCode::OK, Bytes::from_static(b"PNG"), "image/png")
    })
    .unwrap();

    let response = app.handle(request("GET", "/pixel")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        response.body().as_bytes().cloned().unwrap_or_default(),
        Bytes::from_static(b"PNG")
    );
}

#[tokio::test]
async fn stream_with_headers_preserves_content_type_and_adds_headers() {
    let mut app = WebApplication::builder().build();

    app.map_get("/events", || async {
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));

        Results::stream_with_headers(
            InfallibleChunkStream {
                chunks: vec!["data: one\n\n", "data: two\n\n"],
                index: 0,
            },
            StatusCode::OK,
            "text/event-stream; charset=utf-8",
            headers,
        )
    })
    .unwrap();

    let response = app.handle(request("GET", "/events")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let bytes = response.into_body().into_bytes().await.unwrap();
    assert_eq!(
        String::from_utf8(bytes.to_vec()).unwrap(),
        "data: one\n\ndata: two\n\n"
    );
}

#[tokio::test]
async fn bind_error_includes_requested_address() {
    let first = WebApplication::builder()
        .build()
        .bind(([127, 0, 0, 1], 0))
        .await
        .unwrap();
    let addr = first.local_addr();

    let error = match WebApplication::builder().build().bind(addr).await {
        Ok(_) => panic!("second bind unexpectedly succeeded"),
        Err(error) => error,
    };

    assert!(
        error
            .to_string()
            .contains(&format!("failed to bind {addr}")),
        "unexpected bind error: {error}"
    );
}

#[tokio::test]
async fn bind_exposes_ephemeral_listening_port_and_serves_requests() {
    let mut app = WebApplication::builder().build();
    app.map_get("/health", || async {
        Results::text(StatusCode::OK, "healthy")
    })
    .unwrap();

    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    assert_ne!(port, 0);

    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        server.run_with_shutdown(server_shutdown).await.unwrap();
    });

    let raw = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        raw
    })
    .await
    .unwrap();
    assert!(raw.starts_with("HTTP/1.1 200 OK"));
    assert!(raw.ends_with("healthy"));

    shutdown.cancel();
    task.await.unwrap();
}
