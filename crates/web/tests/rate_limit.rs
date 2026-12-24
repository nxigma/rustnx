use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{
    ConcurrencyLimiter, ConcurrencyOptions, FixedWindowLimiter, FixedWindowOptions,
    RateLimitPolicy, Results, TokenBucketLimiter, TokenBucketOptions, WebApplication, WebResponse,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

fn request(uri: &str, headers: &[(&str, &str)]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method("GET").uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(Full::new(Bytes::new())).unwrap()
}

fn body_json(response: &WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn fixed_window_and_route_group_overrides_enforce_429_and_retry_after() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(
            RateLimitPolicy::new(FixedWindowLimiter::new(FixedWindowOptions::new(
                2,
                Duration::from_secs(30),
            )))
            .with_partition_key(|ctx| ctx.header("x-api-key").unwrap_or("anon").to_string()),
        );
        rl.add_sliding_window_limiter("Strict", |options| {
            options.permit_limit = 1;
            options.window = Duration::from_secs(30);
            options.segments_per_window = 3;
        });
    });

    let mut app = builder.build();
    app.use_rate_limiter();

    app.map_get("/default", || async { Results::ok() }).unwrap();
    app.map_get("/health", || async { Results::ok() })
        .unwrap()
        .disable_rate_limiting();

    {
        let mut admin = app.group("/admin");
        admin.require_rate_limiting_policy("Strict");
        admin.map_get("/stats", || async { Results::ok() }).unwrap();
    }

    // 2 requests for key-a pass; 3rd returns 429 with Retry-After
    assert_eq!(
        app.handle(request("/default", &[("x-api-key", "key-a")]))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.handle(request("/default", &[("x-api-key", "key-a")]))
            .await
            .status(),
        StatusCode::OK
    );
    let rejected = app
        .handle(request("/default", &[("x-api-key", "key-a")]))
        .await;
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(rejected.headers().contains_key("retry-after"));
    assert_eq!(body_json(&rejected)["status"], 429);

    // Different partition key still succeeds
    assert_eq!(
        app.handle(request("/default", &[("x-api-key", "key-b")]))
            .await
            .status(),
        StatusCode::OK
    );

    // Disabled endpoint is never rate limited
    for _ in 0..5 {
        assert_eq!(
            app.handle(request("/health", &[("x-api-key", "key-a")]))
                .await
                .status(),
            StatusCode::OK
        );
    }

    // Group policy "Strict" allows 1 then rejects
    assert_eq!(
        app.handle(request("/admin/stats", &[])).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.handle(request("/admin/stats", &[])).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn token_bucket_and_custom_on_rejected_handler() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(RateLimitPolicy::new(TokenBucketLimiter::new(
            TokenBucketOptions::new(1, 1, Duration::from_secs(60)),
        )));
        rl.on_rejected(|_ctx, retry_after| async move {
            Results::json(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "slow_down", "retryAfter": retry_after }),
            )
        });
    });

    let mut app = builder.build();
    app.use_rate_limiter();
    app.map_get("/work", || async { Results::ok() }).unwrap();

    assert_eq!(
        app.handle(request("/work", &[])).await.status(),
        StatusCode::OK
    );
    let rejected = app.handle(request("/work", &[])).await;
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body_json(&rejected)["error"], "slow_down");
}

#[tokio::test]
async fn concurrency_limiter_releases_permit_when_request_completes() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(RateLimitPolicy::new(ConcurrencyLimiter::new(
            ConcurrencyOptions::new(1),
        )));
    });

    let mut app = builder.build();
    app.use_rate_limiter();

    let entered_route = entered.clone();
    let release_route = release.clone();
    app.map_get("/slow", move || {
        let entered_route = entered_route.clone();
        let release_route = release_route.clone();
        async move {
            entered_route.notify_one();
            release_route.notified().await;
            Results::ok()
        }
    })
    .unwrap();

    let app_arc = Arc::new(app);
    let first_app = app_arc.clone();
    let first_task = tokio::spawn(async move { first_app.handle(request("/slow", &[])).await });

    entered.notified().await;

    // While first request is in-flight, second request is rejected
    let second = app_arc.handle(request("/slow", &[])).await;
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);

    // Complete first request, then a third request succeeds
    release.notify_one();
    let first = first_task.await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let third = tokio::spawn({
        let release_third = release.clone();
        let app_third = app_arc.clone();
        async move {
            let fut = app_third.handle(request("/slow", &[]));
            release_third.notify_one();
            fut.await
        }
    })
    .await
    .unwrap();
    assert_eq!(third.status(), StatusCode::OK);
}

#[test]
#[should_panic(expected = "rate limit policy `api`: `window` must be greater than zero")]
fn fixed_window_limiter_rejects_unset_window() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.add_fixed_window_limiter("api", |options| options.permit_limit = 10);
    });
}

#[test]
#[should_panic(expected = "rate limit policy `api`: `tokens_per_period` must be greater than zero")]
fn token_bucket_limiter_rejects_unset_refill() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.add_token_bucket_limiter("api", |options| {
            options.token_limit = 10;
            options.replenishment_period = Duration::from_secs(1);
        });
    });
}

fn tiered_app(policy: rustnx_web::TieredRateLimitPolicy) -> rustnx_web::WebApplication {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(policy);
    });
    let mut app = builder.build();
    app.use_rate_limiter();
    app.map_get("/", || async { Results::ok() }).unwrap();
    app
}

fn header<'a>(response: &'a WebResponse, name: &str) -> Option<&'a str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn tiered_policies_limit_each_tier_and_caller_separately_and_send_ratelimit_headers() {
    let app = tiered_app(
        RateLimitPolicy::per_tier(|ctx| ctx.header("x-plan").map(str::to_string))
            .limit("free", TokenBucketLimiter::per_minute(2))
            .limit("pro", TokenBucketLimiter::per_minute(5))
            .fallback(TokenBucketLimiter::per_minute(1))
            .partition_by(|ctx| ctx.header("x-user").map(str::to_string)),
    );
    let call = |plan: Option<&'static str>, user: Option<&'static str>| {
        let mut headers = Vec::new();
        if let Some(plan) = plan {
            headers.push(("x-plan", plan));
        }
        if let Some(user) = user {
            headers.push(("x-user", user));
        }
        app.handle(request("/", &headers))
    };

    let first = call(Some("free"), Some("alice")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(
        header(&first, "ratelimit-policy"),
        Some("\"free\";q=2;w=60")
    );
    assert_eq!(header(&first, "ratelimit"), Some("\"free\";r=1;t=30"));
    assert_eq!(
        call(Some("free"), Some("alice")).await.status(),
        StatusCode::OK
    );
    let rejected = call(Some("free"), Some("alice")).await;
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(header(&rejected, "retry-after").is_some());
    assert!(
        header(&rejected, "ratelimit")
            .unwrap()
            .starts_with("\"free\";r=0;")
    );

    // Another caller on the same plan has its own bucket; a pro caller has a bigger one.
    assert_eq!(
        call(Some("free"), Some("bob")).await.status(),
        StatusCode::OK
    );
    for _ in 0..5 {
        assert_eq!(
            call(Some("pro"), Some("alice")).await.status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        call(Some("pro"), Some("alice")).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // Anonymous callers and unknown plans share the fallback limit (per caller).
    let anonymous = call(None, Some("carol")).await;
    assert_eq!(
        header(&anonymous, "ratelimit-policy"),
        Some("\"fallback\";q=1;w=60")
    );
    assert_eq!(
        call(Some("enterprise"), Some("carol")).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[test]
#[should_panic(expected = "needs .fallback")]
fn tiered_policies_need_a_fallback() {
    let mut builder = WebApplication::builder();
    builder.add_rate_limiter(|rl| {
        rl.add_policy(
            "plans",
            RateLimitPolicy::per_tier(|_| None).limit("free", TokenBucketLimiter::per_minute(1)),
        );
    });
}

#[test]
fn per_minute_buckets_report_their_quota() {
    use rustnx_web::{RateLimitQuota, RateLimiter};
    let quota = |limiter: TokenBucketLimiter| limiter.quota().unwrap();
    assert_eq!(
        quota(TokenBucketLimiter::per_minute(1_000)),
        RateLimitQuota::new(1_000, Duration::from_secs(60))
    );
    assert_eq!(
        quota(TokenBucketLimiter::per_second(10)),
        RateLimitQuota::new(10, Duration::from_secs(1))
    );
    let lease = TokenBucketLimiter::per_minute(60).acquire("k");
    assert_eq!(lease.remaining(), Some((59, 1)));
}
