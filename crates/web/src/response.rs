use std::collections::BTreeMap;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use serde::Serialize;

use crate::error::{BindingIssue, VALIDATION_PROBLEM_TYPE, WebError, WebResult};
use crate::problem::ProblemDetails;
use crate::sse::{IntoSseEvent, IntoSseStream, SseResponse};

pub type BoxBodyStream = Pin<Box<dyn Stream<Item = WebResult<Bytes>> + Send>>;

#[derive(Default)]
pub enum WebBody {
    #[default]
    Empty,
    Buffered(Bytes),
    Stream(BoxBodyStream),
}

impl WebBody {
    pub fn empty() -> Self {
        Self::Empty
    }

    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        let bytes = bytes.into();
        if bytes.is_empty() {
            Self::Empty
        } else {
            Self::Buffered(bytes)
        }
    }

    pub fn from_stream<S, E>(stream: S) -> Self
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<WebError> + 'static,
    {
        let mapped = Box::pin(StreamAdapter { inner: stream });
        Self::Stream(mapped)
    }

    pub fn as_bytes(&self) -> Option<&Bytes> {
        match self {
            Self::Empty => None,
            Self::Buffered(bytes) => Some(bytes),
            Self::Stream(_) => None,
        }
    }

    pub async fn into_bytes(self) -> WebResult<Bytes> {
        match self {
            Self::Empty => Ok(Bytes::new()),
            Self::Buffered(bytes) => Ok(bytes),
            Self::Stream(_) => {
                let collected = self.collect().await?;
                Ok(collected.to_bytes())
            }
        }
    }
}

struct StreamAdapter<S> {
    inner: S,
}

impl<S, E> Stream for StreamAdapter<S>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: Into<WebError>,
{
    type Item = WebResult<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // SAFETY: structural pin projection to inner stream field without moving it.
        let inner = unsafe { self.map_unchecked_mut(|s| &mut s.inner) };
        match inner.poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err.into()))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Body for WebBody {
    type Data = Bytes;
    type Error = WebError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match &mut *self {
            Self::Empty => Poll::Ready(None),
            Self::Buffered(bytes) => {
                if bytes.is_empty() {
                    *self = Self::Empty;
                    Poll::Ready(None)
                } else {
                    let chunk = std::mem::take(bytes);
                    *self = Self::Empty;
                    Poll::Ready(Some(Ok(Frame::data(chunk))))
                }
            }
            Self::Stream(stream) => match stream.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Buffered(bytes) => bytes.is_empty(),
            Self::Stream(_) => false,
        }
    }

    fn size_hint(&self) -> http_body::SizeHint {
        match self {
            Self::Empty => http_body::SizeHint::with_exact(0),
            Self::Buffered(bytes) => http_body::SizeHint::with_exact(bytes.len() as u64),
            Self::Stream(_) => http_body::SizeHint::default(),
        }
    }
}

pub type WebResponse = http::Response<WebBody>;

pub trait IntoResponse {
    fn into_response(self) -> WebResult<WebResponse>;
}

impl IntoResponse for WebResponse {
    fn into_response(self) -> WebResult<WebResponse> {
        Ok(self)
    }
}

impl IntoResponse for WebResult<WebResponse> {
    fn into_response(self) -> WebResult<WebResponse> {
        self
    }
}

impl IntoResponse for StatusCode {
    fn into_response(self) -> WebResult<WebResponse> {
        Ok(Results::status(self))
    }
}

pub struct Json<T>(pub T);

impl<T> IntoResponse for Json<T>
where
    T: Serialize,
{
    fn into_response(self) -> WebResult<WebResponse> {
        Results::json(StatusCode::OK, &self.0)
    }
}

pub struct Results;

impl Results {
    pub fn ok() -> WebResponse {
        Self::status(StatusCode::OK)
    }

    pub fn no_content() -> WebResponse {
        Self::status(StatusCode::NO_CONTENT)
    }

    pub fn not_modified() -> WebResponse {
        Self::status(StatusCode::NOT_MODIFIED)
    }

    pub fn status(status: StatusCode) -> WebResponse {
        response(status, WebBody::empty(), None)
    }

    pub fn text(status: StatusCode, body: impl Into<Bytes>) -> WebResponse {
        response(
            status,
            WebBody::from_bytes(body),
            Some(HeaderValue::from_static("text/plain; charset=utf-8")),
        )
    }

    pub fn html(status: StatusCode, body: impl Into<Bytes>) -> WebResponse {
        response(
            status,
            WebBody::from_bytes(body),
            Some(HeaderValue::from_static("text/html; charset=utf-8")),
        )
    }

    pub fn sse<S>(source: S) -> SseResponse
    where
        S: IntoSseStream,
    {
        SseResponse::new(source.into_sse_stream())
    }

    pub fn sse_from_broadcast<T>(receiver: tokio::sync::broadcast::Receiver<T>) -> SseResponse
    where
        T: IntoSseEvent + Clone + Send + 'static,
    {
        SseResponse::from_broadcast(receiver)
    }

    pub fn sse_from_mpsc<T>(receiver: tokio::sync::mpsc::Receiver<T>) -> SseResponse
    where
        T: IntoSseEvent + Send + 'static,
    {
        SseResponse::from_mpsc(receiver)
    }

    pub fn bytes(
        status: StatusCode,
        body: impl Into<Bytes>,
        content_type: impl AsRef<str>,
    ) -> WebResult<WebResponse> {
        let content_type = HeaderValue::from_str(content_type.as_ref())
            .map_err(|error| WebError::Internal(error.to_string()))?;
        Ok(response(
            status,
            WebBody::from_bytes(body),
            Some(content_type),
        ))
    }

    pub fn stream<S, E>(
        stream: S,
        status: StatusCode,
        content_type: impl AsRef<str>,
    ) -> WebResult<WebResponse>
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<WebError> + 'static,
    {
        Self::stream_with_headers(stream, status, content_type, HeaderMap::new())
    }

    pub fn stream_with_headers<S, E>(
        stream: S,
        status: StatusCode,
        content_type: impl AsRef<str>,
        headers: HeaderMap,
    ) -> WebResult<WebResponse>
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<WebError> + 'static,
    {
        let content_type = HeaderValue::from_str(content_type.as_ref())
            .map_err(|error| WebError::Internal(error.to_string()))?;
        let mut response = response(status, WebBody::from_stream(stream), Some(content_type));
        response.headers_mut().extend(headers);
        Ok(response)
    }

    pub fn json<T>(status: StatusCode, value: &T) -> WebResult<WebResponse>
    where
        T: Serialize,
    {
        let body = serde_json::to_vec(value)?;
        Ok(response(
            status,
            WebBody::from_bytes(body),
            Some(HeaderValue::from_static("application/json; charset=utf-8")),
        ))
    }

    pub fn created<T>(location: impl AsRef<str>, value: &T) -> WebResult<WebResponse>
    where
        T: Serialize,
    {
        let mut response = Self::json(StatusCode::CREATED, value)?;
        let location = HeaderValue::from_str(location.as_ref())
            .map_err(|error| WebError::Internal(error.to_string()))?;

        response.headers_mut().insert(header::LOCATION, location);
        Ok(response)
    }

    pub fn not_found(detail: impl Into<String>) -> WebResponse {
        Self::problem(StatusCode::NOT_FOUND, "Not Found", detail)
    }

    pub fn bad_request(detail: impl Into<String>) -> WebResponse {
        Self::problem(StatusCode::BAD_REQUEST, "Bad Request", detail)
    }

    pub fn problem(status: StatusCode, title: &str, detail: impl Into<String>) -> WebResponse {
        ProblemDetails::new(status, title)
            .with_detail(detail)
            .into_web_response()
    }

    pub fn problem_details(problem: ProblemDetails) -> WebResponse {
        problem.into_web_response()
    }

    pub fn binding_problem(issues: &[BindingIssue]) -> WebResponse {
        ProblemDetails::from_binding_issues(issues).into_web_response()
    }

    pub fn validation_problem(
        errors: BTreeMap<String, Vec<String>>,
        title: Option<&str>,
        status: Option<StatusCode>,
    ) -> WebResponse {
        let problem = ProblemDetails::new(
            status.unwrap_or(StatusCode::BAD_REQUEST),
            title.unwrap_or("One or more validation errors occurred."),
        )
        .with_type(VALIDATION_PROBLEM_TYPE)
        .with_extension("errors", errors);

        problem.into_web_response()
    }
}

fn response(status: StatusCode, body: WebBody, content_type: Option<HeaderValue>) -> WebResponse {
    let mut response = http::Response::new(body);
    *response.status_mut() = status;

    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }

    response
}
