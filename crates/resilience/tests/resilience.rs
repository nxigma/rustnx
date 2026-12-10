use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustnx_hosting::{CancellationToken, ServiceCollection};
use rustnx_resilience::{
    CircuitBreakerOptions, CircuitState, ResilienceError, ResiliencePipeline, ResilienceRegistry,
    ResilienceServiceCollectionExt, RetryOptions,
};

#[tokio::test]
async fn retry_retries_transient_errors_and_respects_max_attempts() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let pipeline: ResiliencePipeline<&'static str, &'static str> = ResiliencePipeline::builder()
        .with_retry(RetryOptions::constant(3, Duration::from_millis(1)).with_jitter(false))
        .build();

    let attempts_clone = Arc::clone(&attempts);
    let result = pipeline
        .execute(move |ctx| {
            let attempts = Arc::clone(&attempts_clone);
            async move {
                let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                assert_eq!(ctx.attempt(), n);
                if n < 3 { Err("transient") } else { Ok("ok") }
            }
        })
        .await;

    assert_eq!(result, Ok("ok"));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn timeout_cancels_attempt_token_and_triggers_fallback() {
    let captured_token = Arc::new(std::sync::Mutex::new(None));
    let captured_token_clone = Arc::clone(&captured_token);

    let pipeline: ResiliencePipeline<&'static str, &'static str> = ResiliencePipeline::builder()
        .with_fallback(|err| async move {
            assert!(matches!(err, ResilienceError::Timeout(_)));
            Ok("fallback")
        })
        .with_timeout(Duration::from_millis(20))
        .build();

    let result = pipeline
        .execute(move |ctx| {
            let slot = Arc::clone(&captured_token_clone);
            async move {
                *slot.lock().unwrap() = Some(ctx.cancellation_token().clone());
                ctx.cancellation_token().cancelled().await;
                Ok("late")
            }
        })
        .await;

    assert_eq!(result, Ok("fallback"));
    assert!(
        captured_token
            .lock()
            .unwrap()
            .as_ref()
            .expect("token captured")
            .is_cancelled()
    );
}

#[tokio::test]
async fn circuit_breaker_trips_recovers_and_supports_manual_chaos_controls() {
    let pipeline: ResiliencePipeline<&'static str, &'static str> = ResiliencePipeline::builder()
        .with_circuit_breaker({
            let mut options = CircuitBreakerOptions::default();
            options.failure_threshold = 0.5;
            options.minimum_throughput = 4;
            options.sampling_duration = Duration::from_secs(30);
            options.break_duration = Duration::from_millis(25);
            options
        })
        .build();

    let cb = pipeline.circuit_breaker().unwrap().clone();
    assert_eq!(cb.state(), CircuitState::Closed);

    // 2 ok, 2 fail => 50% failure rate at minimum_throughput=4 -> Open
    for i in 0..4 {
        let ok = i < 2;
        let _ = pipeline
            .execute(move |_| async move { if ok { Ok("ok") } else { Err("boom") } })
            .await;
    }
    assert_eq!(cb.state(), CircuitState::Open);

    let rejected = pipeline.execute(|_| async { Ok("ok") }).await;
    assert_eq!(rejected, Err(ResilienceError::CircuitOpen));

    // Wait break_duration -> HalfOpen -> probe succeeds -> Closed
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert_eq!(cb.state(), CircuitState::HalfOpen);
    assert_eq!(
        pipeline.execute(|_| async { Ok("recovered") }).await,
        Ok("recovered")
    );
    assert_eq!(cb.state(), CircuitState::Closed);

    // Chaos testing: manual_trip stays Open past break_duration until manual_reset
    cb.manual_trip();
    assert_eq!(cb.state(), CircuitState::Open);
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert_eq!(cb.state(), CircuitState::Open);
    assert_eq!(
        pipeline.execute(|_| async { Ok("blocked") }).await,
        Err(ResilienceError::CircuitOpen)
    );

    cb.manual_reset();
    assert_eq!(cb.state(), CircuitState::Closed);
    assert_eq!(
        pipeline.execute(|_| async { Ok("restored") }).await,
        Ok("restored")
    );
}

#[tokio::test]
async fn outer_cancellation_stops_execution_without_fallback() {
    let token = CancellationToken::new();
    let pipeline: ResiliencePipeline<&'static str, &'static str> = ResiliencePipeline::builder()
        .with_fallback(|_| async { Ok("fallback") })
        .build();

    token.cancel();
    let result = pipeline
        .execute_with_token(token, |_| async { Ok("never") })
        .await;
    assert_eq!(result, Err(ResilienceError::Cancelled));
}

#[tokio::test]
async fn di_registers_typed_and_named_pipelines() {
    let mut services = ServiceCollection::new();
    services.add_resilience(|r| {
        r.add_pipeline::<String, &'static str, _>(|p| {
            p.with_fallback(|_| async { Ok("typed-fallback".to_string()) })
        })
        .add_named_pipeline::<String, &'static str, _>("payment", |p| {
            p.with_circuit_breaker(CircuitBreakerOptions::default())
        });
    });

    let provider = services.build();
    let typed = provider
        .get::<ResiliencePipeline<String, &'static str>>()
        .unwrap();
    let res = typed.execute(|_| async { Err("fail") }).await;
    assert_eq!(res, Ok("typed-fallback".to_string()));

    let registry = provider.get::<ResilienceRegistry>().unwrap();
    let named = registry
        .get::<String, &'static str>("payment")
        .expect("named pipeline missing");
    let cb = registry.circuit_breaker("payment").unwrap();
    cb.manual_trip();
    assert_eq!(
        named.execute(|_| async { Ok("x".to_string()) }).await,
        Err(ResilienceError::CircuitOpen)
    );
    assert_eq!(registry.circuit_breakers().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn token_bucket_rate_limiter_enforces_burst_per_key_and_refills() {
    use rustnx_resilience::{TokenBucketRateLimiter, TokenBucketRateLimiterOptions};

    let limiter = TokenBucketRateLimiter::new(TokenBucketRateLimiterOptions::new(
        2,
        1,
        Duration::from_millis(100),
    ));

    assert!(limiter.try_acquire("store-a"));
    assert!(limiter.try_acquire("store-a"));
    assert!(!limiter.try_acquire("store-a"));
    assert!(limiter.try_acquire("store-b"));
    assert_eq!(limiter.len(), 2);

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(limiter.try_acquire("store-a"));
}

#[tokio::test(start_paused = true)]
async fn pipeline_rate_limiter_paces_keyed_attempts() {
    use rustnx_resilience::TokenBucketRateLimiterOptions;

    let pipeline: ResiliencePipeline<&'static str, &'static str> = ResiliencePipeline::builder()
        .with_rate_limiter(TokenBucketRateLimiterOptions::new(
            1,
            1,
            Duration::from_millis(100),
        ))
        .build();

    assert_eq!(
        pipeline
            .execute_keyed("store-a", |_| async { Ok("first") })
            .await,
        Ok("first")
    );

    let start = tokio::time::Instant::now();
    assert_eq!(
        pipeline
            .execute_keyed("store-a", |_| async { Ok("second") })
            .await,
        Ok("second")
    );
    assert!(start.elapsed() >= Duration::from_millis(100));

    assert_eq!(
        pipeline
            .execute_keyed("store-b", |_| async { Ok("other") })
            .await,
        Ok("other")
    );
}

#[tokio::test(start_paused = true)]
async fn token_bucket_acquire_can_be_cancelled_while_waiting() {
    use rustnx_resilience::{
        RateLimitCancelled, TokenBucketRateLimiter, TokenBucketRateLimiterOptions,
    };

    let limiter = TokenBucketRateLimiter::new(TokenBucketRateLimiterOptions::new(
        1,
        1,
        Duration::from_secs(60),
    ));
    assert!(limiter.try_acquire("store-a"));

    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        cancel.cancel();
    });

    assert_eq!(
        limiter.acquire_with_token("store-a", &token).await,
        Err(RateLimitCancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn token_bucket_tracks_keys_across_shards() {
    use rustnx_resilience::{TokenBucketRateLimiter, TokenBucketRateLimiterOptions};

    let limiter = TokenBucketRateLimiter::new(TokenBucketRateLimiterOptions::new(
        1,
        1,
        Duration::from_secs(1),
    ));

    for index in 0..512 {
        assert!(limiter.try_acquire(&format!("store-{index}")));
    }
    assert_eq!(limiter.len(), 512);
    assert!(!limiter.is_empty());
}

#[tokio::test(start_paused = true)]
async fn token_bucket_capped_entries_stay_within_shard_budget() {
    use rustnx_resilience::{TokenBucketRateLimiter, TokenBucketRateLimiterOptions};

    let limiter = TokenBucketRateLimiter::new(TokenBucketRateLimiterOptions::new(
        1,
        1,
        Duration::from_secs(1),
    ))
    .with_max_entries(16);

    for index in 0..512 {
        assert!(limiter.try_acquire(&format!("store-{index}")));
    }
    assert!(limiter.len() <= 16);
    assert!(!limiter.is_empty());
}
