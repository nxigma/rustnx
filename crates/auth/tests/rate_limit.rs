use http::{Method, Request, StatusCode};
use http_body_util::Empty;
use rustnx_auth::{AuthServiceCollectionExt, AuthWebApplicationExt, Claim, ClaimsPrincipal};
use rustnx_web::{Results, WebApplication};

fn get(path: &str, key: Option<&str>) -> Request<Empty<bytes::Bytes>> {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(key) = key {
        builder = builder.header("x-api-key", key);
    }
    builder.body(Empty::new()).unwrap()
}

fn principal(sub: &str, plan: &str) -> ClaimsPrincipal {
    ClaimsPrincipal::authenticated(
        "ApiKey",
        vec![Claim::new("sub", sub), Claim::new("plan", plan)],
    )
}
#[tokio::test]
async fn per_claim_rate_limits_follow_the_users_plan() {
    use rustnx_auth::ClaimRateLimitExt;
    use rustnx_web::{RateLimitPolicy, TokenBucketLimiter};

    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_api_key(|o| {
        o.with_validator(|key| async move {
            let (sub, plan) = key.split_once(':')?;
            Some(principal(sub, plan))
        });
    });
    builder.add_rate_limiter(|rl| {
        rl.set_default_policy(
            RateLimitPolicy::per_claim("plan")
                .limit("free", TokenBucketLimiter::per_minute(1))
                .limit("pro", TokenBucketLimiter::per_minute(3))
                .fallback(TokenBucketLimiter::per_minute(2)),
        );
    });
    let mut app = builder.build();
    app.use_authentication();
    app.use_rate_limiter();
    app.map_get("/", || async { Results::ok() }).unwrap();

    let status = |key: Option<&'static str>| {
        let app = &app;
        async move { app.handle(get("/", key)).await.status() }
    };
    assert_eq!(status(Some("alice:free")).await, StatusCode::OK);
    assert_eq!(
        status(Some("alice:free")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Same plan, another user: its own bucket.
    assert_eq!(status(Some("bob:free")).await, StatusCode::OK);
    for _ in 0..3 {
        assert_eq!(status(Some("dana:pro")).await, StatusCode::OK);
    }
    assert_eq!(
        status(Some("dana:pro")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let res = app.handle(get("/", Some("erin:pro"))).await;
    assert_eq!(
        res.headers().get("ratelimit-policy").unwrap(),
        "\"pro\";q=3;w=60"
    );
    // Anonymous callers use the fallback, by client IP.
    assert_eq!(status(None).await, StatusCode::OK);
    assert_eq!(status(None).await, StatusCode::OK);
    assert_eq!(status(None).await, StatusCode::TOO_MANY_REQUESTS);
}
