# rustnx-resilience

Resilience pipelines modeled on Polly: retry with constant, linear, or exponential backoff and jitter, circuit breaker (with manual trip and reset for chaos testing), timeout, fallback, and a per-key token bucket rate limiter, integrated with `CancellationToken` and dependency injection.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `resilience` feature.

## Install

```toml
[dependencies]
rustnx-resilience = "0.15"
```

## Example

```rust,no_run
use std::time::Duration;

use rustnx_resilience::{CircuitBreakerOptions, ResiliencePipeline, RetryOptions};

#[tokio::main]
async fn main() {
    let pipeline: ResiliencePipeline<String, std::io::Error> = ResiliencePipeline::builder()
        .with_retry(RetryOptions::exponential(3))
        .with_circuit_breaker(CircuitBreakerOptions::default())
        .with_timeout(Duration::from_secs(2))
        .build();

    let result = pipeline
        .execute(|ctx| async move {
            // Called again on failure; `ctx.attempt()` counts from 1.
            let _ = ctx.attempt();
            Ok::<_, std::io::Error>("response".to_string())
        })
        .await;
    println!("{result:?}");
}
```

`execute_keyed` selects a rate limiter bucket per key, and `ResilienceServiceCollectionExt` registers named pipelines in DI. [`rustnx-http`](https://crates.io/crates/rustnx-http) runs every request through a pipeline.

## Documentation

- [HTTP client with resilience](https://github.com/nxigma/rustnx/blob/main/docs/http-client.md)
- [Rate limiting (outbound calls)](https://github.com/nxigma/rustnx/blob/main/docs/rate-limiting.md#outbound-calls)
- [API reference](https://docs.rs/rustnx-resilience)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
