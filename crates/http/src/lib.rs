//! Built-in HTTP/1 client with W3C `traceparent` propagation and
//! [`ResiliencePipeline`] integration.
//!
//! Every attempt creates a child span, injects a fresh `traceparent`, and then
//! sends the request through the configured resilience pipeline (retry,
//! circuit breaker, rate limiter, timeout). Inside a pipeline, `408`, `429` and
//! `5xx` responses count as transient failures; when attempts run out, the last
//! response is returned.
//!
//! Defaults: a 100 second timeout per attempt, a 10 second connect timeout, and
//! a 10 MiB response body limit.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustnx_hosting::ServiceCollection;
use rustnx_resilience::{ResilienceError, ResiliencePipeline};
use rustnx_telemetry::{TraceContext, current_trace_context, with_trace_context};
use tracing::Instrument;

#[cfg(feature = "tls")]
use hyper_rustls::HttpsConnector;

/// [`http`](https://docs.rs/http) types used to build requests and read responses, so callers
/// do not need their own `http` dependency. They are the same types as `rustnx_web`'s
/// re-exports.
pub use http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, header,
};

/// Buffered outbound request body.
pub type HttpRequest = Request<Bytes>;
/// Buffered upstream response body.
pub type HttpResponse = Response<Bytes>;
/// Resilience pipeline matching this client's request/response types.
pub type HttpResiliencePipeline = ResiliencePipeline<HttpResponse, HttpClientError>;
/// Boxed future returned by custom [`Transport`] implementations.
pub type BoxHttpFuture =
    Pin<Box<dyn Future<Output = Result<HttpResponse, HttpClientError>> + Send>>;

/// Errors surfaced by [`HttpClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HttpClientError {
    /// The request URI could not be parsed or is not absolute.
    InvalidUri(String),
    /// The transport failed (connection, TLS, protocol, or body read).
    Transport(String),
    /// A client-level timeout elapsed.
    Timeout,
    /// The resilience pipeline's circuit breaker is open.
    CircuitOpen,
    /// The call was cancelled through the pipeline's cancellation token.
    Cancelled,
    /// The response body exceeded [`HttpClientOptions::max_response_body_bytes`].
    ResponseTooLarge { limit: usize },
    /// A `408`, `429` or `5xx` response, as seen by the resilience pipeline's
    /// retry predicate and circuit breaker. [`HttpClient`] returns the response
    /// itself once attempts run out, so callers do not receive this variant.
    TransientStatus(StatusCode),
}

impl fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUri(uri) => write!(f, "invalid request URI: {uri}"),
            Self::Transport(message) => write!(f, "HTTP transport error: {message}"),
            Self::Timeout => f.write_str("HTTP request timed out"),
            Self::CircuitOpen => f.write_str("HTTP circuit breaker is open"),
            Self::Cancelled => f.write_str("HTTP request was cancelled"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "HTTP response body exceeded {limit} bytes")
            }
            Self::TransientStatus(status) => write!(f, "transient HTTP status {status}"),
        }
    }
}

impl std::error::Error for HttpClientError {}

/// Low-level HTTP/1 transport. Implement this to plug in a custom connector
/// (proxies, HTTP/2, mock servers).
pub trait Transport: Send + Sync + 'static {
    fn send(&self, request: HttpRequest) -> BoxHttpFuture;
}

/// Default per-attempt timeout, matching .NET's `HttpClient.Timeout`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(100);
/// Default TCP connect timeout of the built-in transport.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default limit on a buffered response body (10 MiB).
pub const DEFAULT_MAX_RESPONSE_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Default longest `Retry-After` delay a pipeline waits for before retrying.
pub const DEFAULT_MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Configuration for a [`HttpClient`].
#[non_exhaustive]
pub struct HttpClientOptions {
    /// Headers applied to every request unless the request already sets them.
    pub default_headers: HeaderMap,
    /// Per-attempt timeout around the transport call, including reading the
    /// body. Defaults to [`DEFAULT_TIMEOUT`]; `None` waits indefinitely.
    pub timeout: Option<Duration>,
    /// TCP connect timeout of the built-in transport. Defaults to
    /// [`DEFAULT_CONNECT_TIMEOUT`].
    pub connect_timeout: Option<Duration>,
    /// Largest response body the built-in transport buffers. Defaults to
    /// [`DEFAULT_MAX_RESPONSE_BODY_BYTES`]; `None` removes the limit. Custom
    /// [`Transport`]s enforce their own limits.
    pub max_response_body_bytes: Option<usize>,
    /// Longest `Retry-After` delay honored before retrying a transient status
    /// (default [`DEFAULT_MAX_RETRY_AFTER`]). A response asking for a longer
    /// wait is returned as is, without retrying.
    pub max_retry_after: Duration,
    /// Whether to send a W3C `traceparent` header (default `true`). Turn it
    /// off for clients that call third-party APIs which should not see your
    /// trace ids; the local `http.client` span is still recorded.
    pub propagate_trace_context: bool,
    /// Optional resilience pipeline wrapping attempts.
    pub pipeline: Option<HttpResiliencePipeline>,
    /// Custom transport; `None` uses the built-in hyper connector.
    pub transport: Option<Arc<dyn Transport>>,
}

impl Default for HttpClientOptions {
    fn default() -> Self {
        Self {
            default_headers: HeaderMap::new(),
            timeout: Some(DEFAULT_TIMEOUT),
            connect_timeout: Some(DEFAULT_CONNECT_TIMEOUT),
            max_response_body_bytes: Some(DEFAULT_MAX_RESPONSE_BODY_BYTES),
            max_retry_after: DEFAULT_MAX_RETRY_AFTER,
            propagate_trace_context: true,
            pipeline: None,
            transport: None,
        }
    }
}

impl Clone for HttpClientOptions {
    fn clone(&self) -> Self {
        Self {
            default_headers: self.default_headers.clone(),
            timeout: self.timeout,
            connect_timeout: self.connect_timeout,
            max_response_body_bytes: self.max_response_body_bytes,
            max_retry_after: self.max_retry_after,
            propagate_trace_context: self.propagate_trace_context,
            pipeline: self.pipeline.clone(),
            transport: self.transport.clone(),
        }
    }
}

impl fmt::Debug for HttpClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClientOptions")
            .field("default_headers", &self.default_headers)
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_response_body_bytes", &self.max_response_body_bytes)
            .field("max_retry_after", &self.max_retry_after)
            .field("propagate_trace_context", &self.propagate_trace_context)
            .field("pipeline", &self.pipeline.is_some())
            .field("transport", &self.transport.is_some())
            .finish()
    }
}

/// Builder for [`HttpClient`].
pub struct HttpClientBuilder {
    options: HttpClientOptions,
}

impl Default for HttpClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClientBuilder {
    pub fn new() -> Self {
        Self {
            options: HttpClientOptions::default(),
        }
    }

    /// Sets the per-attempt timeout around the transport call (default
    /// [`DEFAULT_TIMEOUT`]).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.options.timeout = Some(timeout);
        self
    }

    /// Sets the TCP connect timeout of the built-in transport (default
    /// [`DEFAULT_CONNECT_TIMEOUT`]).
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.options.connect_timeout = Some(timeout);
        self
    }

    /// Sets the largest response body the built-in transport buffers (default
    /// [`DEFAULT_MAX_RESPONSE_BODY_BYTES`]).
    pub fn max_response_body_bytes(mut self, limit: usize) -> Self {
        self.options.max_response_body_bytes = Some(limit);
        self
    }

    /// Adds headers applied to every request that does not set them itself.
    /// Every value of a multi-valued header is kept; a name given again
    /// replaces its earlier default values.
    pub fn default_headers(mut self, headers: HeaderMap) -> Self {
        for name in headers.keys() {
            self.options.default_headers.remove(name);
            for value in headers.get_all(name) {
                self.options
                    .default_headers
                    .append(name.clone(), value.clone());
            }
        }
        self
    }

    /// Sends a W3C `traceparent` header (default `true`); see
    /// [`HttpClientOptions::propagate_trace_context`].
    pub fn propagate_trace_context(mut self, propagate: bool) -> Self {
        self.options.propagate_trace_context = propagate;
        self
    }

    /// Sets the longest `Retry-After` delay honored before retrying (default
    /// [`DEFAULT_MAX_RETRY_AFTER`]).
    pub fn max_retry_after(mut self, limit: Duration) -> Self {
        self.options.max_retry_after = limit;
        self
    }

    /// Wraps every attempt in a [`ResiliencePipeline`].
    pub fn with_pipeline(mut self, pipeline: HttpResiliencePipeline) -> Self {
        self.options.pipeline = Some(pipeline);
        self
    }

    /// Uses a custom [`Transport`] instead of the built-in hyper connector.
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.options.transport = Some(transport);
        self
    }

    pub fn build(self) -> HttpClient {
        HttpClient::with_options(self.options)
    }
}

/// HTTP/1 client with per-attempt trace propagation.
pub struct HttpClient {
    transport: Arc<dyn Transport>,
    options: HttpClientOptions,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    /// Builds a client with the built-in hyper connector (`https` requires the
    /// `tls` feature, enabled by default).
    pub fn new() -> Self {
        Self::builder().build()
    }

    pub fn builder() -> HttpClientBuilder {
        HttpClientBuilder::new()
    }

    /// Builds a client from [`HttpClientOptions`].
    pub fn with_options(options: HttpClientOptions) -> Self {
        let transport = match &options.transport {
            Some(transport) => Arc::clone(transport),
            None => Arc::new(HyperTransport::new(&options)),
        };
        Self { transport, options }
    }

    /// Sends a request without a rate limiter partition key.
    pub async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpClientError> {
        self.execute(None, request).await
    }

    /// Sends a request using `key` as the resilience pipeline's rate limiter
    /// partition (for example a store id or tenant).
    pub async fn send_keyed(
        &self,
        key: impl Into<String>,
        request: HttpRequest,
    ) -> Result<HttpResponse, HttpClientError> {
        let key = key.into();
        self.execute(Some(key.as_str()), request).await
    }

    /// Convenience `GET` for an absolute URI.
    pub async fn get(&self, uri: impl AsRef<str>) -> Result<HttpResponse, HttpClientError> {
        let request = Request::builder()
            .method("GET")
            .uri(parse_uri(uri.as_ref())?)
            .body(Bytes::new())
            .map_err(|error| HttpClientError::InvalidUri(error.to_string()))?;
        self.send(request).await
    }

    /// Convenience `POST` with a buffered body for an absolute URI.
    pub async fn post(
        &self,
        uri: impl AsRef<str>,
        body: impl Into<Bytes>,
    ) -> Result<HttpResponse, HttpClientError> {
        let request = Request::builder()
            .method("POST")
            .uri(parse_uri(uri.as_ref())?)
            .body(body.into())
            .map_err(|error| HttpClientError::InvalidUri(error.to_string()))?;
        self.send(request).await
    }

    async fn execute(
        &self,
        key: Option<&str>,
        request: HttpRequest,
    ) -> Result<HttpResponse, HttpClientError> {
        let request = self.with_default_headers(request);
        let trace = current_trace_context().unwrap_or_else(TraceContext::root);
        with_trace_context(trace, self.execute_inner(key, request)).await
    }

    async fn execute_inner(
        &self,
        key: Option<&str>,
        request: HttpRequest,
    ) -> Result<HttpResponse, HttpClientError> {
        let Some(pipeline) = &self.options.pipeline else {
            return self.send_once(request).await;
        };

        // Transient statuses become errors so the retry predicate and circuit
        // breaker see them; the latest such response is kept so it can be
        // returned when attempts run out. A `Retry-After` delay holds the next
        // attempt back until the server's deadline, on top of the backoff that
        // already elapsed, so the final attempt never waits for nothing.
        let last_transient: Mutex<Option<HttpResponse>> = Mutex::new(None);
        let not_before: Mutex<Option<tokio::time::Instant>> = Mutex::new(None);
        let max_retry_after = self.options.max_retry_after;
        let attempt = |_| async {
            let deadline = not_before.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(deadline) = deadline {
                tokio::time::sleep_until(deadline).await;
            }
            let response = self.send_once(request.clone()).await?;
            let status = response.status();
            if !is_transient_status(status) {
                return Ok(response);
            }
            match retry_after(response.headers()) {
                Some(delay) if delay > max_retry_after => return Ok(response),
                Some(delay) => {
                    *not_before.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(tokio::time::Instant::now() + delay);
                }
                None => {}
            }
            *last_transient.lock().unwrap_or_else(|e| e.into_inner()) = Some(response);
            Err(HttpClientError::TransientStatus(status))
        };
        let result = match key {
            Some(key) => pipeline.execute_keyed(key, attempt).await,
            None => pipeline.execute(attempt).await,
        };
        match result {
            Ok(response) => Ok(response),
            Err(ResilienceError::Inner(HttpClientError::TransientStatus(status))) => last_transient
                .into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .ok_or(HttpClientError::TransientStatus(status)),
            Err(error) => Err(map_pipeline_error(error)),
        }
    }

    fn with_default_headers(&self, mut request: HttpRequest) -> HttpRequest {
        let defaults = &self.options.default_headers;
        for name in defaults.keys() {
            if request.headers().contains_key(name) {
                continue;
            }
            for value in defaults.get_all(name) {
                request.headers_mut().append(name.clone(), value.clone());
            }
        }
        request
    }

    async fn send_once(&self, mut request: HttpRequest) -> Result<HttpResponse, HttpClientError> {
        let trace = current_trace_context()
            .map(|context| context.child())
            .unwrap_or_else(TraceContext::root);
        if self.options.propagate_trace_context
            && let Ok(value) = HeaderValue::from_str(&trace.to_traceparent())
        {
            request
                .headers_mut()
                .insert(http::header::HeaderName::from_static("traceparent"), value);
        }

        let method = request.method().clone();
        let url = redacted_url(request.uri());
        let span = tracing::info_span!(
            "http.client",
            method = %method,
            url = %url,
            trace_id = %trace.trace_id,
            span_id = %trace.span_id,
            parent_span_id = trace.parent_span_id.as_deref().unwrap_or(""),
            status = tracing::field::Empty,
        );

        let transport = Arc::clone(&self.transport);
        let timeout = self.options.timeout;
        let result = async {
            let future = transport.send(request);
            match timeout {
                Some(limit) => tokio::time::timeout(limit, future)
                    .await
                    .map_err(|_| HttpClientError::Timeout)?,
                None => future.await,
            }
        }
        .instrument(span.clone())
        .await;

        if let Ok(response) = &result {
            span.record("status", response.status().as_u16());
        }
        result
    }
}

fn parse_uri(raw: &str) -> Result<Uri, HttpClientError> {
    let uri: Uri = raw
        .parse()
        .map_err(|error: http::uri::InvalidUri| HttpClientError::InvalidUri(error.to_string()))?;
    if uri.scheme().is_none() || uri.authority().is_none() {
        return Err(HttpClientError::InvalidUri(raw.to_string()));
    }
    Ok(uri)
}

/// `408 Request Timeout`, `429 Too Many Requests` and every `5xx`, the statuses
/// .NET's standard resilience handler treats as transient.
fn is_transient_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

/// Delay requested by a `Retry-After` header, as delta-seconds or an HTTP-date
/// (a date in the past means no delay).
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers
        .get(http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(
        at.duration_since(std::time::SystemTime::now())
            .unwrap_or(Duration::ZERO),
    )
}

/// `scheme://host[:port]/path` without userinfo or query, which often carry
/// credentials, API keys or request signatures.
fn redacted_url(uri: &Uri) -> String {
    let mut url = String::new();
    if let Some(scheme) = uri.scheme_str() {
        url.push_str(scheme);
        url.push_str("://");
    }
    if let Some(host) = uri.host() {
        url.push_str(host);
    }
    if let Some(port) = uri.port_u16() {
        url.push(':');
        url.push_str(&port.to_string());
    }
    url.push_str(uri.path());
    url
}

fn map_pipeline_error(error: ResilienceError<HttpClientError>) -> HttpClientError {
    match error {
        ResilienceError::Inner(error) => error,
        ResilienceError::Timeout(_) => HttpClientError::Timeout,
        ResilienceError::CircuitOpen => HttpClientError::CircuitOpen,
        ResilienceError::Cancelled => HttpClientError::Cancelled,
    }
}

#[derive(Clone)]
enum HyperClient {
    #[cfg(not(feature = "tls"))]
    Plain(Client<HttpConnector, Full<Bytes>>),
    #[cfg(feature = "tls")]
    Tls(Client<HttpsConnector<HttpConnector>, Full<Bytes>>),
}

struct HyperTransport {
    client: HyperClient,
    max_response_body_bytes: Option<usize>,
}

impl HyperTransport {
    fn new(options: &HttpClientOptions) -> Self {
        let mut http = HttpConnector::new();
        http.set_connect_timeout(options.connect_timeout);
        #[cfg(feature = "tls")]
        http.enforce_http(false);

        let client = {
            #[cfg(feature = "tls")]
            {
                // Name the provider instead of letting rustls pick one from its
                // crate features: that panics when another dependency enables
                // `ring` next to `aws-lc-rs`. aws-lc-rs prefers the post-quantum
                // X25519MLKEM768 key exchange.
                let provider = rustls::crypto::aws_lc_rs::default_provider();
                let connector = hyper_rustls::HttpsConnectorBuilder::new()
                    .with_provider_and_webpki_roots(provider)
                    .expect("aws-lc-rs supports rustls' safe default protocol versions")
                    .https_or_http()
                    .enable_http1()
                    .wrap_connector(http);
                HyperClient::Tls(Client::builder(TokioExecutor::new()).build(connector))
            }
            #[cfg(not(feature = "tls"))]
            {
                HyperClient::Plain(Client::builder(TokioExecutor::new()).build(http))
            }
        };
        Self {
            client,
            max_response_body_bytes: options.max_response_body_bytes,
        }
    }
}

impl Transport for HyperTransport {
    fn send(&self, request: HttpRequest) -> BoxHttpFuture {
        let client = self.client.clone();
        let limit = self.max_response_body_bytes;
        let request = request.map(Full::new);
        Box::pin(async move {
            let response = match client {
                #[cfg(not(feature = "tls"))]
                HyperClient::Plain(client) => client.request(request).await,
                #[cfg(feature = "tls")]
                HyperClient::Tls(client) => client.request(request).await,
            }
            .map_err(|error| HttpClientError::Transport(error_chain(&error)))?;

            let (parts, body) = response.into_parts();
            let bytes = match limit {
                Some(limit) => {
                    let declared = parts
                        .headers
                        .get(http::header::CONTENT_LENGTH)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok());
                    if declared.is_some_and(|length| length > limit as u64) {
                        return Err(HttpClientError::ResponseTooLarge { limit });
                    }
                    Limited::new(body, limit)
                        .collect()
                        .await
                        .map_err(|error| {
                            if error.is::<LengthLimitError>() {
                                HttpClientError::ResponseTooLarge { limit }
                            } else {
                                HttpClientError::Transport(error_chain(error.as_ref()))
                            }
                        })?
                        .to_bytes()
                }
                None => body
                    .collect()
                    .await
                    .map_err(|error| HttpClientError::Transport(error_chain(&error)))?
                    .to_bytes(),
            };
            Ok(Response::from_parts(parts, bytes))
        })
    }
}

/// `error: cause: cause`, since hyper's top-level messages ("client error
/// (Connect)") hide the reason.
fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// Extension methods on [`ServiceCollection`] for registering an [`HttpClient`].
pub trait HttpClientServiceCollectionExt {
    /// Registers a singleton [`HttpClient`] built from the configured options.
    fn add_http_client(&mut self, configure: impl FnOnce(&mut HttpClientOptions)) -> &mut Self;
}

impl HttpClientServiceCollectionExt for ServiceCollection {
    fn add_http_client(&mut self, configure: impl FnOnce(&mut HttpClientOptions)) -> &mut Self {
        let mut options = HttpClientOptions::default();
        configure(&mut options);
        self.add_instance(HttpClient::with_options(options))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustnx_telemetry::with_trace_context;
    use std::sync::Mutex;

    struct MockTransport {
        requests: Arc<Mutex<Vec<HttpRequest>>>,
        failures: Arc<Mutex<usize>>,
    }

    impl Transport for MockTransport {
        fn send(&self, request: HttpRequest) -> BoxHttpFuture {
            self.requests.lock().unwrap().push(request);
            let failures = Arc::clone(&self.failures);
            Box::pin(async move {
                let mut remaining = failures.lock().unwrap();
                if *remaining > 0 {
                    *remaining -= 1;
                    return Err(HttpClientError::Transport("transient".to_string()));
                }
                Ok(Response::builder()
                    .status(200)
                    .body(Bytes::from_static(b"ok"))
                    .unwrap())
            })
        }
    }

    fn mock_client(
        pipeline: Option<HttpResiliencePipeline>,
    ) -> (HttpClient, Arc<Mutex<Vec<HttpRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport = MockTransport {
            requests: Arc::clone(&requests),
            failures: Arc::new(Mutex::new(0)),
        };
        let mut builder = HttpClient::builder().transport(Arc::new(transport));
        if let Some(pipeline) = pipeline {
            builder = builder.with_pipeline(pipeline);
        }
        (builder.build(), requests)
    }

    fn traceparent(request: &HttpRequest) -> Vec<u8> {
        request
            .headers()
            .get("traceparent")
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    #[tokio::test]
    async fn injects_w3c_traceparent_per_request() {
        let (client, requests) = mock_client(None);
        client
            .get("http://example.test/a")
            .await
            .expect("first request");
        client
            .get("http://example.test/b")
            .await
            .expect("second request");

        let requests = requests.lock().unwrap();
        let first = traceparent(&requests[0]);
        let second = traceparent(&requests[1]);
        assert_ne!(first, second);
        let parsed = rustnx_telemetry::parse_traceparent(std::str::from_utf8(&first).unwrap())
            .expect("valid traceparent");
        assert_eq!(parsed.trace_id.len(), 32);
        assert_eq!(parsed.parent_span_id.len(), 16);
        assert_eq!(parsed.trace_flags, "01");
    }

    #[tokio::test]
    async fn child_span_keeps_trace_id_and_parent_span_id() {
        let (client, requests) = mock_client(None);
        let parent = TraceContext::root();
        with_trace_context(parent.clone(), async {
            client.get("http://example.test/a").await.expect("request");
        })
        .await;

        let requests = requests.lock().unwrap();
        let parsed = rustnx_telemetry::parse_traceparent(
            std::str::from_utf8(&traceparent(&requests[0])).unwrap(),
        )
        .expect("valid traceparent");
        assert_eq!(parsed.trace_id, parent.trace_id);
    }

    #[tokio::test]
    async fn retries_reuse_trace_id_with_fresh_span_ids() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport = MockTransport {
            requests: Arc::clone(&requests),
            failures: Arc::new(Mutex::new(1)),
        };
        let pipeline: HttpResiliencePipeline = ResiliencePipeline::builder()
            .with_retry(
                rustnx_resilience::RetryOptions::constant(2, Duration::from_millis(1))
                    .with_jitter(false),
            )
            .build();
        let client = HttpClient::builder()
            .transport(Arc::new(transport))
            .with_pipeline(pipeline)
            .build();

        client.get("http://example.test/a").await.expect("retried");

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let first = rustnx_telemetry::parse_traceparent(
            std::str::from_utf8(&traceparent(&requests[0])).unwrap(),
        )
        .unwrap();
        let second = rustnx_telemetry::parse_traceparent(
            std::str::from_utf8(&traceparent(&requests[1])).unwrap(),
        )
        .unwrap();
        assert_eq!(first.trace_id, second.trace_id);
        assert_ne!(first.parent_span_id, second.parent_span_id);
    }

    #[tokio::test]
    async fn timeout_is_reported() {
        let transport = Arc::new(SlowTransport);
        let client = HttpClient::builder()
            .transport(transport)
            .timeout(Duration::from_millis(5))
            .build();
        let error = client.get("http://example.test/a").await.unwrap_err();
        assert_eq!(error, HttpClientError::Timeout);
    }

    struct SlowTransport;

    impl Transport for SlowTransport {
        fn send(&self, _request: HttpRequest) -> BoxHttpFuture {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(Response::new(Bytes::new()))
            })
        }
    }

    #[tokio::test]
    async fn rejects_relative_uri() {
        let (client, _) = mock_client(None);
        assert!(matches!(
            client.get("/relative").await.unwrap_err(),
            HttpClientError::InvalidUri(_)
        ));
    }

    #[test]
    fn redacted_url_drops_userinfo_and_query() {
        let uri: Uri =
            "https://user:secret@api.example.test:8443/v2/orders?access_token=abc&sign=def"
                .parse()
                .unwrap();
        assert_eq!(
            redacted_url(&uri),
            "https://api.example.test:8443/v2/orders"
        );
        let plain: Uri = "http://example.test/a".parse().unwrap();
        assert_eq!(redacted_url(&plain), "http://example.test/a");
    }

    #[test]
    fn options_default_to_bounded_timeouts_and_body() {
        let options = HttpClientOptions::default();
        assert_eq!(options.timeout, Some(DEFAULT_TIMEOUT));
        assert_eq!(options.connect_timeout, Some(DEFAULT_CONNECT_TIMEOUT));
        assert_eq!(
            options.max_response_body_bytes,
            Some(DEFAULT_MAX_RESPONSE_BODY_BYTES)
        );
    }

    #[cfg(feature = "tls")]
    #[test]
    fn tls_prefers_post_quantum_key_exchange() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }

    #[test]
    fn builds_the_default_tls_transport() {
        // Exercises the explicit rustls provider selection.
        let _client = HttpClient::new();
    }

    /// Serves one connection: reads the request head, then writes `response`
    /// (if any) and keeps the socket open.
    async fn loopback(response: Option<Vec<u8>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    return;
                }
                head.extend_from_slice(&buf[..n]);
            }
            if let Some(response) = response {
                socket.write_all(&response).await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn rejects_declared_body_over_limit() {
        let url = loopback(Some(
            b"HTTP/1.1 200 OK\r\ncontent-length: 2048\r\n\r\n".to_vec(),
        ))
        .await;
        let client = HttpClient::builder().max_response_body_bytes(1024).build();
        assert_eq!(
            client.get(url).await.unwrap_err(),
            HttpClientError::ResponseTooLarge { limit: 1024 }
        );
    }

    #[tokio::test]
    async fn rejects_chunked_body_over_limit() {
        let mut response = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n800\r\n".to_vec();
        response.extend(std::iter::repeat_n(b'x', 0x800));
        response.extend_from_slice(b"\r\n0\r\n\r\n");
        let url = loopback(Some(response)).await;
        let client = HttpClient::builder().max_response_body_bytes(1024).build();
        assert_eq!(
            client.get(url).await.unwrap_err(),
            HttpClientError::ResponseTooLarge { limit: 1024 }
        );
    }

    #[tokio::test]
    async fn returns_body_within_limit() {
        let url = loopback(Some(
            b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello".to_vec(),
        ))
        .await;
        let client = HttpClient::builder().max_response_body_bytes(1024).build();
        let response = client.get(url).await.unwrap();
        assert_eq!(response.body().as_ref(), b"hello");
    }

    #[tokio::test]
    async fn times_out_when_upstream_never_responds() {
        let url = loopback(None).await;
        let client = HttpClient::builder()
            .timeout(Duration::from_millis(200))
            .build();
        assert_eq!(client.get(url).await.unwrap_err(), HttpClientError::Timeout);
    }

    /// Answers with the queued statuses (and optional `Retry-After` values) in
    /// order, then `200`.
    struct StatusTransport {
        statuses: Mutex<std::collections::VecDeque<(u16, Option<String>)>>,
        calls: Arc<Mutex<usize>>,
    }

    impl Transport for StatusTransport {
        fn send(&self, _request: HttpRequest) -> BoxHttpFuture {
            *self.calls.lock().unwrap() += 1;
            let (status, retry_after) = self
                .statuses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((200, None));
            Box::pin(async move {
                let mut response = Response::builder().status(status);
                if let Some(value) = retry_after {
                    response = response.header(http::header::RETRY_AFTER, value);
                }
                Ok(response.body(Bytes::from(status.to_string())).unwrap())
            })
        }
    }

    fn status_client(statuses: &[u16], attempts: Option<usize>) -> (HttpClient, Arc<Mutex<usize>>) {
        let statuses: Vec<_> = statuses.iter().map(|status| (*status, None)).collect();
        retry_after_client(statuses, attempts)
    }

    fn retry_after_client(
        statuses: Vec<(u16, Option<String>)>,
        attempts: Option<usize>,
    ) -> (HttpClient, Arc<Mutex<usize>>) {
        let calls = Arc::new(Mutex::new(0));
        let transport = StatusTransport {
            statuses: Mutex::new(statuses.into_iter().collect()),
            calls: Arc::clone(&calls),
        };
        let mut builder = HttpClient::builder().transport(Arc::new(transport));
        if let Some(attempts) = attempts {
            builder = builder.with_pipeline(
                ResiliencePipeline::builder()
                    .with_retry(
                        rustnx_resilience::RetryOptions::constant(
                            attempts,
                            Duration::from_millis(1),
                        )
                        .with_jitter(false),
                    )
                    .build(),
            );
        }
        (builder.build(), calls)
    }

    #[tokio::test]
    async fn retries_transient_statuses() {
        let (client, calls) = status_client(&[503, 429, 408], Some(4));
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*calls.lock().unwrap(), 4);
    }

    #[tokio::test]
    async fn returns_last_transient_response_when_attempts_run_out() {
        let (client, calls) = status_client(&[500, 502, 503], Some(3));
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.body().as_ref(), b"503");
        assert_eq!(*calls.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn does_not_retry_client_errors() {
        let (client, calls) = status_client(&[404], Some(3));
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn without_pipeline_transient_status_is_returned_once() {
        let (client, calls) = status_client(&[503], None);
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_retry_after_seconds() {
        let (client, calls) = retry_after_client(vec![(503, Some("2".into()))], Some(2));
        let started = tokio::time::Instant::now();
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*calls.lock().unwrap(), 2);
        assert!(started.elapsed() >= Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_retry_after_http_date() {
        let at = std::time::SystemTime::now() + Duration::from_secs(3);
        let (client, calls) =
            retry_after_client(vec![(429, Some(httpdate::fmt_http_date(at)))], Some(2));
        let started = tokio::time::Instant::now();
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*calls.lock().unwrap(), 2);
        // HTTP-dates have one-second resolution.
        assert!(started.elapsed() >= Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn returns_response_when_retry_after_exceeds_limit() {
        let (client, calls) = retry_after_client(vec![(503, Some("3600".into()))], Some(3));
        let started = tokio::time::Instant::now();
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn parses_retry_after_forms() {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(120)));
        headers.insert(
            http::header::RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(http::header::RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&headers), None);
    }

    #[tokio::test]
    async fn can_turn_off_traceparent_propagation() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport = MockTransport {
            requests: Arc::clone(&requests),
            failures: Arc::new(Mutex::new(0)),
        };
        let client = HttpClient::builder()
            .transport(Arc::new(transport))
            .propagate_trace_context(false)
            .build();
        client.get("http://example.test/a").await.unwrap();
        assert!(
            requests.lock().unwrap()[0]
                .headers()
                .get("traceparent")
                .is_none()
        );
    }

    #[tokio::test]
    async fn keeps_every_value_of_multi_valued_default_headers() {
        let mut defaults = HeaderMap::new();
        defaults.append("accept", HeaderValue::from_static("application/json"));
        defaults.append("accept", HeaderValue::from_static("text/plain"));
        defaults.insert("x-api-key", HeaderValue::from_static("old"));
        let mut replacement = HeaderMap::new();
        replacement.insert("x-api-key", HeaderValue::from_static("new"));

        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport = MockTransport {
            requests: Arc::clone(&requests),
            failures: Arc::new(Mutex::new(0)),
        };
        let client = HttpClient::builder()
            .transport(Arc::new(transport))
            .default_headers(defaults)
            .default_headers(replacement)
            .build();

        client.get("http://example.test/a").await.unwrap();
        let own = Request::builder()
            .uri("http://example.test/b")
            .header("accept", "image/png")
            .body(Bytes::new())
            .unwrap();
        client.send(own).await.unwrap();

        let requests = requests.lock().unwrap();
        let accept: Vec<_> = requests[0].headers().get_all("accept").iter().collect();
        assert_eq!(accept, ["application/json", "text/plain"]);
        let keys: Vec<_> = requests[0].headers().get_all("x-api-key").iter().collect();
        assert_eq!(keys, ["new"]);
        // A header the request sets itself is not merged with the defaults.
        let accept: Vec<_> = requests[1].headers().get_all("accept").iter().collect();
        assert_eq!(accept, ["image/png"]);
    }

    #[tokio::test]
    async fn di_registration_uses_a_custom_transport() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport: Arc<dyn Transport> = Arc::new(MockTransport {
            requests: Arc::clone(&requests),
            failures: Arc::new(Mutex::new(0)),
        });
        let mut services = ServiceCollection::new();
        services.add_http_client(move |options| options.transport = Some(transport));
        let provider = services.build();

        let client = provider.get::<HttpClient>().unwrap();
        let response = client.get("http://example.test/a").await.unwrap();
        assert_eq!(response.body().as_ref(), b"ok");
        assert_eq!(requests.lock().unwrap().len(), 1);
    }
}
