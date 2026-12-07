# Rate Limiting

`rustnx::web` includes rate limiting middleware supporting **Fixed Window**, **Sliding Window**, **Token Bucket**, and **Concurrency** limiters with dynamic partitioning and per-route/group policy overrides.

## Configuration

```rust
use std::time::Duration;
use rustnx::web::{FixedWindowLimiter, FixedWindowOptions, RateLimitPolicy, SlidingWindowOptions};

let mut builder = WebApplication::builder();
builder.add_rate_limiter(|rl| {
    rl.set_default_policy(
        RateLimitPolicy::new(FixedWindowLimiter::new(FixedWindowOptions {
            permit_limit: 100,
            window: Duration::from_secs(60),
        }))
        .with_partition_key(|ctx| ctx.header("x-api-key").unwrap_or("anon").to_string()),
    );
    rl.add_sliding_window_limiter(
        "Strict",
        SlidingWindowOptions {
            permit_limit: 10,
            window: Duration::from_secs(60),
            segments_per_window: 6,
        },
    );
});

let mut app = builder.build();
app.use_rate_limiter();
```

- Rejected requests return `429 Too Many Requests` (`application/problem+json`) with a `Retry-After` header, customizable via `rl.on_rejected(...)`.
- `ConcurrencyLimiter` releases its permit automatically when the request finishes via `on_completed`.
- `FixedWindowLimiter`, `SlidingWindowLimiter`, and `TokenBucketLimiter` periodically evict expired entries and enforce a bounded LRU cap (`DEFAULT_MAX_RATE_LIMIT_PARTITIONS = 10_000`, customizable with `.with_max_entries(...)`).
- When no custom `.with_partition_key(...)` is configured, IPv6 client addresses are normalized to their `/64` prefix.

## Route & Group Overrides

- `.require_rate_limiting()` / `.require_rate_limiting_policy("Strict")` on `RouteGroup` or `RouteHandlerBuilder`
- `.disable_rate_limiting()` to exempt health checks or public endpoints
