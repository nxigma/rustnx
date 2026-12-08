use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Sleep;
use tokio_util::sync::ReusableBoxFuture;

use crate::error::{WebError, WebResult};
use crate::response::{IntoResponse, Results, WebResponse};

pub type BoxSseStream = Pin<Box<dyn Stream<Item = WebResult<SseEvent>> + Send>>;

/// A single Server-Sent Events message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    event: Option<String>,
    id: Option<String>,
    retry: Option<Duration>,
    data: Option<String>,
    comment: Option<String>,
}

impl SseEvent {
    pub fn data(data: impl Into<String>) -> Self {
        Self {
            data: Some(data.into()),
            ..Self::default()
        }
    }

    pub fn json<T>(value: &T) -> WebResult<Self>
    where
        T: Serialize,
    {
        Ok(Self::data(serde_json::to_string(value)?))
    }

    pub fn comment(text: impl Into<String>) -> Self {
        Self {
            comment: Some(text.into()),
            ..Self::default()
        }
    }

    pub fn event(mut self, name: impl Into<String>) -> Self {
        self.event = Some(name.into());
        self
    }

    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn retry(mut self, duration: Duration) -> Self {
        self.retry = Some(duration);
        self
    }

    /// Encodes the event using the SSE wire format.
    pub fn encode(&self) -> Bytes {
        let mut output = String::new();

        if let Some(comment) = &self.comment {
            let comment = normalize_newlines(comment);
            for line in comment.split('\n') {
                if line.is_empty() {
                    output.push_str(":\n");
                } else {
                    output.push_str(": ");
                    output.push_str(line);
                    output.push('\n');
                }
            }
        }

        if let Some(event) = &self.event {
            push_field(&mut output, "event", event);
        }
        if let Some(id) = &self.id {
            push_field(&mut output, "id", id);
        }
        if let Some(retry) = self.retry {
            output.push_str("retry: ");
            output.push_str(&retry.as_millis().to_string());
            output.push('\n');
        }
        if let Some(data) = &self.data {
            let data = normalize_newlines(data);
            if data.is_empty() {
                output.push_str("data:\n");
            } else {
                for line in data.split('\n') {
                    output.push_str("data: ");
                    output.push_str(line);
                    output.push('\n');
                }
            }
        }

        output.push('\n');
        Bytes::from(output)
    }
}

fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

fn push_field(output: &mut String, name: &str, value: &str) {
    output.push_str(name);
    output.push_str(": ");
    for character in value.chars() {
        if character == '\r' || character == '\n' {
            output.push(' ');
        } else {
            output.push(character);
        }
    }
    output.push('\n');
}

/// Converts a source item into an SSE event.
///
/// Implemented for `SseEvent`, common text/JSON payloads, and
/// `Result<T, E>` where `E: Into<WebError>`.
pub trait IntoSseEvent {
    fn into_sse_event(self) -> WebResult<SseEvent>;
}

impl IntoSseEvent for SseEvent {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        Ok(self)
    }
}

impl IntoSseEvent for String {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        Ok(SseEvent::data(self))
    }
}

impl IntoSseEvent for &str {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        Ok(SseEvent::data(self))
    }
}

impl IntoSseEvent for Box<str> {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        Ok(SseEvent::data(self.into_string()))
    }
}

impl IntoSseEvent for Bytes {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        let data = String::from_utf8(self.to_vec())
            .map_err(|error| WebError::Internal(format!("SSE data is not valid UTF-8: {error}")))?;
        Ok(SseEvent::data(data))
    }
}

impl IntoSseEvent for serde_json::Value {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        match self {
            serde_json::Value::String(value) => Ok(SseEvent::data(value)),
            value => Ok(SseEvent::data(value.to_string())),
        }
    }
}

impl<T, E> IntoSseEvent for Result<T, E>
where
    T: IntoSseEvent,
    E: Into<WebError>,
{
    fn into_sse_event(self) -> WebResult<SseEvent> {
        self.map_err(Into::into)?.into_sse_event()
    }
}

/// Converts an SSE source into a stream of events.
///
/// Implemented for any `Stream<Item = T>` where `T: IntoSseEvent`.
/// Use [`Results::sse_from_broadcast`] or [`Results::sse_from_mpsc`] for
/// Tokio channels: a blanket `Stream` implementation cannot overlap with
/// concrete receiver implementations under Rust coherence rules.
pub trait IntoSseStream {
    fn into_sse_stream(self) -> BoxSseStream;
}

impl<S, I> IntoSseStream for S
where
    S: Stream<Item = I> + Send + 'static,
    I: IntoSseEvent + Send + 'static,
{
    fn into_sse_stream(self) -> BoxSseStream {
        Box::pin(StreamSseSource {
            inner: Box::pin(self),
        })
    }
}

/// A response builder for Server-Sent Events.
pub struct SseResponse {
    source: BoxSseStream,
    event_name: Option<String>,
    keep_alive: Option<Duration>,
    cancellation: Option<crate::CancellationToken>,
}

impl SseResponse {
    pub(crate) fn new(source: BoxSseStream) -> Self {
        Self {
            source,
            event_name: None,
            keep_alive: None,
            cancellation: None,
        }
    }

    pub(crate) fn from_broadcast<T>(receiver: broadcast::Receiver<T>) -> Self
    where
        T: IntoSseEvent + Clone + Send + 'static,
    {
        Self::new(Box::pin(BroadcastSseSource {
            receiver: Some(receiver),
            pending: ReusableBoxFuture::new(std::future::pending()),
            has_pending: false,
        }))
    }

    pub(crate) fn from_mpsc<T>(receiver: mpsc::Receiver<T>) -> Self
    where
        T: IntoSseEvent + Send + 'static,
    {
        Self::new(Box::pin(MpscSseSource { receiver }))
    }

    /// Sets the default `event:` name for events that do not already define one.
    pub fn with_event_name(mut self, name: impl Into<String>) -> Self {
        self.event_name = Some(name.into());
        self
    }

    /// Sends an SSE comment when no event has been written for this duration.
    ///
    /// Passing [`Duration::ZERO`] disables keep-alives.
    pub fn with_keep_alive(mut self, interval: Duration) -> Self {
        self.keep_alive = (!interval.is_zero()).then_some(interval);
        self
    }

    /// Ends the stream when `cancellation` is cancelled.
    ///
    /// Pass [`RequestContext::cancellation_token`](crate::RequestContext::cancellation_token)
    /// so request timeouts and server shutdown also stop the SSE response.
    pub fn with_cancellation(mut self, cancellation: crate::CancellationToken) -> Self {
        self.cancellation = Some(cancellation);
        self
    }
}

impl IntoResponse for SseResponse {
    fn into_response(self) -> WebResult<WebResponse> {
        let cancelled = self.cancellation.map(|token| {
            Box::pin(token.cancelled_owned()) as Pin<Box<dyn Future<Output = ()> + Send>>
        });
        let source = EncodedSseStream {
            source: self.source,
            event_name: self.event_name,
            keep_alive: self.keep_alive,
            sleep: None,
            cancelled,
        };

        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));

        Results::stream_with_headers(
            source,
            StatusCode::OK,
            "text/event-stream; charset=utf-8",
            headers,
        )
    }
}

struct StreamSseSource<S> {
    inner: Pin<Box<S>>,
}

impl<S, I> Stream for StreamSseSource<S>
where
    S: Stream<Item = I>,
    I: IntoSseEvent,
{
    type Item = WebResult<SseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(item)) => Poll::Ready(Some(item.into_sse_event())),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct MpscSseSource<T> {
    receiver: mpsc::Receiver<T>,
}

impl<T> Stream for MpscSseSource<T>
where
    T: IntoSseEvent + Send + 'static,
{
    type Item = WebResult<SseEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        match this.receiver.poll_recv(cx) {
            Poll::Ready(Some(item)) => Poll::Ready(Some(item.into_sse_event())),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

type BroadcastRecvOutput<T> = (
    broadcast::Receiver<T>,
    Result<T, broadcast::error::RecvError>,
);

struct BroadcastSseSource<T> {
    receiver: Option<broadcast::Receiver<T>>,
    pending: ReusableBoxFuture<'static, BroadcastRecvOutput<T>>,
    has_pending: bool,
}

impl<T> Stream for BroadcastSseSource<T>
where
    T: IntoSseEvent + Clone + Send + 'static,
{
    type Item = WebResult<SseEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if !this.has_pending {
                let Some(mut receiver) = this.receiver.take() else {
                    return Poll::Ready(None);
                };
                this.pending.set(async move {
                    let result = receiver.recv().await;
                    (receiver, result)
                });
                this.has_pending = true;
            }

            match this.pending.poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready((receiver, result)) => {
                    this.has_pending = false;
                    this.receiver = Some(receiver);
                    match result {
                        Ok(item) => return Poll::Ready(Some(item.into_sse_event())),
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped,
                                "SSE broadcast receiver lagged; skipping messages"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            this.receiver = None;
                            return Poll::Ready(None);
                        }
                    }
                }
            }
        }
    }
}

struct EncodedSseStream {
    source: BoxSseStream,
    event_name: Option<String>,
    keep_alive: Option<Duration>,
    sleep: Option<Pin<Box<Sleep>>>,
    cancelled: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl EncodedSseStream {
    fn reset_keep_alive(&mut self) {
        self.sleep = self
            .keep_alive
            .map(|interval| Box::pin(tokio::time::sleep(interval)));
    }
}

impl Stream for EncodedSseStream {
    type Item = WebResult<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if let Some(cancelled) = this.cancelled.as_mut()
            && cancelled.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(None);
        }

        if this.keep_alive.is_some() {
            if this.sleep.is_none() {
                this.reset_keep_alive();
            }

            if let Some(sleep) = this.sleep.as_mut()
                && sleep.as_mut().poll(cx).is_ready()
            {
                this.reset_keep_alive();
                return Poll::Ready(Some(Ok(SseEvent::comment("keep-alive").encode())));
            }
        }

        match this.source.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(mut event))) => {
                if event.event.is_none() {
                    event.event.clone_from(&this.event_name);
                }
                this.reset_keep_alive();
                Poll::Ready(Some(Ok(event.encode())))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PendingSource;

    impl Stream for PendingSource {
        type Item = WebResult<SseEvent>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    #[tokio::test(start_paused = true)]
    async fn keep_alive_fires_when_source_is_idle() {
        let mut stream = EncodedSseStream {
            source: Box::pin(PendingSource),
            event_name: None,
            keep_alive: Some(Duration::from_secs(15)),
            sleep: None,
            cancelled: None,
        };

        let task = tokio::spawn(async move {
            std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(15)).await;

        let bytes = task.await.unwrap().unwrap().unwrap();
        assert_eq!(bytes, SseEvent::comment("keep-alive").encode());
    }
}
