# rustnx-http

An HTTP/1 client for RustNX with W3C `traceparent` propagation and [`rustnx-resilience`](https://crates.io/crates/rustnx-resilience) pipelines.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `http` feature.

Every attempt creates a child span, injects a fresh `traceparent`, and goes through the configured resilience pipeline (retry, circuit breaker, rate limiter, timeout). Inside a pipeline, `408`, `429`, and `5xx` responses count as transient failures; when attempts run out, the last response is returned. Defaults: a 100 second timeout per attempt, a 10 second connect timeout, and a 10 MiB response body limit.

## Install

```toml
[dependencies]
rustnx-http = "0.15"
rustnx-resilience = "0.15"
```

## Example

```rust,no_run
use std::time::Duration;

use rustnx_http::{HttpClient, HttpResiliencePipeline};
use rustnx_resilience::{ResiliencePipeline, RetryOptions};

#[tokio::main]
async fn main() {
    let pipeline: HttpResiliencePipeline = ResiliencePipeline::builder()
        .with_retry(RetryOptions::exponential(3))
        .build();

    let client = HttpClient::builder()
        .timeout(Duration::from_secs(10))
        .with_pipeline(pipeline)
        .build();

    let response = client.get("https://api.example.com/orders").await.expect("upstream call");
    assert!(response.status().is_success());
}
```

`rustnx_http` re-exports the `http` types it uses (`Request`, `Response`, `Method`, `StatusCode`, `HeaderMap`, ...). Feature `tls` (default) enables HTTPS with rustls.

## Documentation

- [HTTP client](https://github.com/nxigma/rustnx/blob/main/docs/http-client.md)
- [API reference](https://docs.rs/rustnx-http)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
