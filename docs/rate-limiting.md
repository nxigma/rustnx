# Rate Limiting

`rustnx::web` includes rate limiting middleware supporting **Fixed Window**, **Sliding Window**, **Token Bucket**, and **Concurrency** limiters with dynamic partitioning and per-route/group policy overrides.

## Configuration

```rust
use std::time::Duration;
use rustnx::web::{FixedWindowLimiter, FixedWindowOptions, RateLimitPolicy};

let mut builder = WebApplication::builder();
builder.add_rate_limiter(|rl| {
    rl.set_default_policy(
        RateLimitPolicy::new(FixedWindowLimiter::new(FixedWindowOptions::new(
            100,
            Duration::from_secs(60),
        )))
        .with_partition_key(|ctx| ctx.header("x-api-key").unwrap_or("anon").to_string()),
    );
    rl.add_sliding_window_limiter("Strict", |options| {
        options.permit_limit = 10;
        options.window = Duration::from_secs(60);
        options.segments_per_window = 6;
    });
});

let mut app = builder.build();
app.use_rate_limiter();
```

- Rejected requests return `429 Too Many Requests` (`application/problem+json`) with a `Retry-After` header, customizable via `rl.on_rejected(...)`.
- `ConcurrencyLimiter` releases its permit automatically when the request finishes via `on_completed`.
- `FixedWindowLimiter`, `SlidingWindowLimiter`, and `TokenBucketLimiter` periodically evict expired entries and enforce a bounded LRU cap (`DEFAULT_MAX_RATE_LIMIT_PARTITIONS = 10_000`, customizable with `.with_max_entries(...)`).
- When no custom `.with_partition_key(...)` is configured, IPv6 client addresses are normalized to their `/64` prefix.

## Limits Per Plan

A tiered policy gives each tier, such as a customer's plan, its own limit, with one bucket per caller within a tier:

```rust
use rustnx::auth::ClaimRateLimitExt;
use rustnx::web::{RateLimitPolicy, TokenBucketLimiter};

builder.add_rate_limiter(|rl| {
    rl.set_default_policy(
        RateLimitPolicy::per_claim("plan")
            .limit("free", TokenBucketLimiter::per_minute(60))
            .limit("pro", TokenBucketLimiter::per_minute(1_000))
            .fallback(TokenBucketLimiter::per_minute(10)), // anonymous callers, unknown plans
    );
});

app.use_authentication();
app.use_rate_limiter(); // after authentication, so the plan is known
```

- **Choosing the tier.** `per_claim("plan")` (from `rustnx-auth`) reads the tier from the authenticated user's claim and gives each user (`sub`) their own bucket. `RateLimitPolicy::per_tier(|ctx| ...)` takes any function returning the tier, and `.partition_by(|ctx| ...)` changes the caller, such as an organization id. A caller of `None` uses the client IP.
- **Fallback.** `fallback` covers anonymous callers and tiers without a `limit`, and is required (`add_policy` panics without it). An unknown tier is logged once as a warning.
- **Separate buckets.** Every tier has its own limiter, so tiers and callers never share a bucket and no partition string is parsed.
- **Burst and refill.** `TokenBucketLimiter::per_minute(n)` / `per_second(n)` allow bursts of `n` and refill one token every `period / n`.
- **Headers.** Responses on a tiered policy carry [IETF RateLimit headers](https://datatracker.ietf.org/doc/draft-ietf-httpapi-ratelimit-headers/) naming the tier: `RateLimit-Policy: "pro";q=1000;w=60` and `RateLimit: "pro";r=998;t=1` (remaining requests, seconds until the quota is full again). Fixed window, sliding window, and token bucket limiters report them; custom limiters do through `RateLimiter::quota` and `RateLimitLease::with_remaining`.

## Route & Group Overrides

- `.require_rate_limiting()` / `.require_rate_limiting_policy("Strict")` on `RouteGroup` or `RouteHandlerBuilder`
- `.disable_rate_limiting()` to exempt health checks or public endpoints

## Outbound Calls

The middleware above protects incoming requests. To pace calls you make to upstream services per store, tenant, or API key, use the async token bucket in `rustnx::resilience`:

```rust
use std::time::Duration;
use rustnx::resilience::{TokenBucketRateLimiter, TokenBucketRateLimiterOptions};

let limiter = TokenBucketRateLimiter::new(TokenBucketRateLimiterOptions::new(
    20,                        // burst per key
    20,                        // tokens added per period
    Duration::from_secs(1),    // replenishment period
));

limiter.acquire(store_id).await;          // waits for a token
client.post(url, payload).await?;          // then call the upstream API
```

- Every key has an independent bucket. Buckets are spread over 16 internal shards (less mutex contention, no allocation for keys already tracked) and idle buckets are evicted per shard under an approximate `max_entries` cap (default 10 000, `.with_max_entries(...)`).
- `try_acquire` consumes a token without waiting, for fail-fast callers.
- `acquire_with_token` accepts a `CancellationToken` and returns `RateLimitCancelled` when it is cancelled while waiting.
- To compose it with retries and circuit breaking, add `.with_rate_limiter(options)` to a `ResiliencePipeline` and select the bucket with `execute_keyed(key, ...)` or `execute_with_token_and_key(token, key, ...)`. `execute` without a key shares one bucket.
