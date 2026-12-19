# HTTP Client

`rustnx::http` is a built-in HTTP/1.1 client for outbound calls. Each attempt
injects a W3C `traceparent`, emits an `http.client` span, and can be wrapped in
a `ResiliencePipeline` (retry, circuit breaker, per-key rate limiter, timeout).

TLS is enabled by default through the crate's `tls` feature (`hyper-rustls`
with webpki roots and the `aws-lc-rs` crypto provider, which prefers the
post-quantum `X25519MLKEM768` key exchange). The provider is selected
explicitly, so it does not conflict with crates that enable `ring`. Building
`aws-lc-rs` needs a C compiler; disable the `tls` feature for plain HTTP only.

Defaults keep a misbehaving upstream from hanging or exhausting the process:

| Option | Default |
| --- | --- |
| `timeout` (per attempt, includes reading the body) | 100 s (as .NET `HttpClient.Timeout`) |
| `connect_timeout` | 10 s |
| `max_response_body_bytes` | 10 MiB, then `HttpClientError::ResponseTooLarge` |
| `max_retry_after` | 60 s (see below) |

Set an option to `None` in `add_http_client(|opts| ...)` to remove the bound.

## Quick Start

```rust
use std::time::Duration;
use rustnx::http::{HttpClient, HttpResiliencePipeline};
use rustnx::resilience::{ResiliencePipeline, RetryOptions, TokenBucketRateLimiterOptions};

let pipeline: HttpResiliencePipeline = ResiliencePipeline::builder()
    .with_retry(RetryOptions::exponential(3))
    .with_rate_limiter(TokenBucketRateLimiterOptions::new(
        20,                     // burst per key
        20,                     // tokens per period
        Duration::from_secs(1),
    ))
    .build();

let client = HttpClient::builder()
    .timeout(Duration::from_secs(10))
    .with_pipeline(pipeline)
    .build();

let response = client
    .get("https://api.example.com/orders")
    .await
    .expect("upstream call");
assert!(response.status().is_success());
```

`send_keyed(key, request)` selects the rate limiter bucket, for example a store
or tenant id. `send(request)` shares one default bucket. `get` and `post` are
convenience helpers; `send` accepts a full `HttpRequest` (`Request<Bytes>`).
`rustnx::http` re-exports the `http` types you need (`Request`, `Response`,
`Method`, `StatusCode`, `HeaderMap`, `HeaderName`, `HeaderValue`, `Uri`, `header`),
so no separate `http` dependency is needed:

```rust
use rustnx::http::{HttpRequest, Method, Request, StatusCode, header};

let request: HttpRequest = Request::builder()
    .method(Method::POST)
    .uri("https://api.example.com/orders")
    .header(header::CONTENT_TYPE, "application/json")
    .body(body.into())?;
let response = client.send(request).await?;
if response.status() == StatusCode::CREATED { /* ... */ }
```

Responses are buffered into `HttpResponse` (`Response<Bytes>`); HTTP status codes are not
treated as errors.

With a pipeline, `408`, `429` and `5xx` responses count as transient failures,
like .NET's standard resilience handler: the retry strategy retries them and the
circuit breaker counts them. When attempts run out, `send` returns the last
response rather than an error. Other statuses (for example `404`) are returned
on the first attempt. A `Retry-After` header (seconds or HTTP-date) delays the
next attempt until the requested time, so the wait is the longer of the backoff
and `Retry-After`; a response asking for more than `max_retry_after` is
returned at once instead of retried. Every method is retried, including `POST`, so make
non-idempotent calls idempotent (for example with an idempotency key) before
adding retries. A custom `should_retry` predicate sees these responses as
`ResilienceError::Inner(HttpClientError::TransientStatus(status))`.

## W3C Trace Context

- Inside a request handled by `use_telemetry`, the client creates a child span:
  the `trace-id` is inherited, a fresh `span-id` is generated, and
  `parent_span-id` points at the current request span.
- Each retry attempt is a new child span with the same `trace-id`.
- Outside a traced request (background jobs), the client starts a new trace.
  To continue an existing one, wrap the call:

```rust
use rustnx::telemetry::{TraceContext, with_trace_context};

with_trace_context(TraceContext::root(), async {
    client.get("https://api.example.com/health").await
}).await?;
```

`current_trace_context()` returns the context active on the current task; `TraceContext::root()` starts a new trace and `TraceContext::child()` continues an existing one with a fresh span id.

The `http.client` span records `method`, `url`, `status`, `trace_id`,
`span_id`, and `parent_span_id`, so it appears in the telemetry waterfall.
`url` is `scheme://host[:port]/path`: userinfo and the query string are left
out because they often carry credentials, access tokens or request signatures.

## Dependency Injection

```rust
use rustnx::http::HttpClientServiceCollectionExt;

builder.services().add_http_client(|opts| {
    opts.timeout = Some(Duration::from_secs(10));
    opts.pipeline = Some(pipeline);
});
```

## Custom Transports

Implement `rustnx::http::Transport` and pass it with `.transport(Arc::new(...))`
to plug in a different connector, proxy, HTTP/2, or a mock in tests. With DI,
set it on the options: `add_http_client(|opts| opts.transport = Some(transport))`.

## Default Headers

`default_headers(map)` adds headers to every request that does not set them
itself. Multi-valued headers keep every value, and a request that sets a header
keeps only its own values for that name.

## Current MVP Limits

- HTTP/1.1 only; bodies are buffered.
- No redirects, proxies, compression, or `tracestate` propagation yet.
- `traceparent` goes to every destination of a client. For a client that calls
  third-party APIs, turn it off with `.propagate_trace_context(false)` (or
  `opts.propagate_trace_context = false`); the local span is still recorded.
