use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use rustnx_web::{CancellationToken, IntoResponse, Results, SseEvent, WebApplication};
use tokio::sync::{broadcast, mpsc};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

struct EventStream {
    events: Vec<SseEvent>,
}

struct PendingEventStream;

impl Stream for PendingEventStream {
    type Item = SseEvent;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Stream for EventStream {
    type Item = SseEvent;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.events.is_empty() {
            Poll::Ready(None)
        } else {
            Poll::Ready(Some(self.events.remove(0)))
        }
    }
}

#[test]
fn encodes_fields_and_multiline_data() {
    let event = SseEvent::data("line one\r\nline two")
        .event("log")
        .id("42")
        .retry(Duration::from_millis(1500));

    assert_eq!(
        String::from_utf8(event.encode().to_vec()).unwrap(),
        "event: log\nid: 42\nretry: 1500\ndata: line one\ndata: line two\n\n"
    );
}

#[test]
fn encodes_comment_only_event() {
    assert_eq!(
        SseEvent::comment("keep-alive").encode(),
        Bytes::from_static(b": keep-alive\n\n")
    );
}

#[tokio::test]
async fn sse_response_sets_headers_and_applies_default_event_name() {
    let mut app = WebApplication::builder().build();

    app.map_get("/logs", || async {
        Results::sse(EventStream {
            events: vec![SseEvent::data("one"), SseEvent::data("two").event("custom")],
        })
        .with_event_name("log")
    })
    .unwrap();

    let response = app.handle(request("GET", "/logs")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
    assert_eq!(response.headers()["x-accel-buffering"], "no");

    let body = response.into_body().into_bytes().await.unwrap();
    assert_eq!(
        String::from_utf8(body.to_vec()).unwrap(),
        "event: log\ndata: one\n\nevent: custom\ndata: two\n\n"
    );
}

#[tokio::test]
async fn broadcast_receiver_is_supported_and_skips_lagged_messages() {
    let (sender, receiver) = broadcast::channel(2);

    sender.send(SseEvent::data("one")).unwrap();
    sender.send(SseEvent::data("two")).unwrap();
    sender.send(SseEvent::data("three")).unwrap();
    drop(sender);

    let response = Results::sse_from_broadcast(receiver)
        .into_response()
        .unwrap();
    let body = response.into_body().into_bytes().await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();

    assert_eq!(body.matches("data:").count(), 2, "body: {body}");
}

#[tokio::test]
async fn mpsc_receiver_is_supported() {
    let (sender, receiver) = mpsc::channel(4);
    sender.send(SseEvent::data("one")).await.unwrap();
    sender.send(SseEvent::data("two")).await.unwrap();
    drop(sender);

    let response = Results::sse_from_mpsc(receiver).into_response().unwrap();
    let body = response.into_body().into_bytes().await.unwrap();

    assert_eq!(
        String::from_utf8(body.to_vec()).unwrap(),
        "data: one\n\ndata: two\n\n"
    );
}

#[tokio::test]
async fn cancellation_ends_an_idle_sse_stream() {
    let cancellation = CancellationToken::new();
    let response = Results::sse(PendingEventStream)
        .with_cancellation(cancellation.clone())
        .into_response()
        .unwrap();

    let task = tokio::spawn(async move { response.into_body().into_bytes().await.unwrap() });

    tokio::task::yield_now().await;
    cancellation.cancel();

    let body = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("SSE stream did not stop after cancellation")
        .unwrap();
    assert!(body.is_empty());
}
