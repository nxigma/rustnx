use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderValue, StatusCode, header};

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::middleware::{Middleware, Next, boxed_middleware};
use crate::problem::ProblemDetails;
use crate::response::{Results, WebResponse};

pub struct RateLimitLease {
    is_acquired: bool,
    retry_after_seconds: Option<u64>,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl RateLimitLease {
    pub fn acquired() -> Self {
        Self {
            is_acquired: true,
            retry_after_seconds: None,
            release: None,
        }
    }

    pub fn acquired_with_release<F>(release: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        Self {
            is_acquired: true,
            retry_after_seconds: None,
            release: Some(Box::new(release)),
        }
    }

    pub fn rejected(retry_after_seconds: Option<u64>) -> Self {
        Self {
            is_acquired: false,
            retry_after_seconds,
            release: None,
        }
    }

    pub fn is_acquired(&self) -> bool {
        self.is_acquired
    }

    pub fn retry_after_seconds(&self) -> Option<u64> {
        self.retry_after_seconds
    }
}

impl Drop for RateLimitLease {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

pub trait RateLimiter: Send + Sync + 'static {
    fn acquire(&self, key: &str) -> RateLimitLease;
}

#[derive(Clone, Debug)]
pub struct FixedWindowOptions {
    pub permit_limit: usize,
    pub window: Duration,
}

struct FixedWindowState {
    window_start: Instant,
    count: usize,
}

pub struct FixedWindowLimiter {
    options: FixedWindowOptions,
    store: Mutex<HashMap<String, FixedWindowState>>,
}

impl FixedWindowLimiter {
    pub fn new(options: FixedWindowOptions) -> Self {
        Self {
            options,
            store: Mutex::new(HashMap::new()),
        }
    }
}

impl RateLimiter for FixedWindowLimiter {
    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let mut store = self.store.lock().expect("fixed window store poisoned");
        let entry = store
            .entry(key.to_string())
            .or_insert_with(|| FixedWindowState {
                window_start: now,
                count: 0,
            });

        if now.duration_since(entry.window_start) >= self.options.window {
            entry.window_start = now;
            entry.count = 0;
        }

        if entry.count < self.options.permit_limit {
            entry.count += 1;
            RateLimitLease::acquired()
        } else {
            let remaining = self
                .options
                .window
                .saturating_sub(now.duration_since(entry.window_start));
            let retry_after = remaining.as_secs().max(1);
            RateLimitLease::rejected(Some(retry_after))
        }
    }
}

#[derive(Clone, Debug)]
pub struct SlidingWindowOptions {
    pub permit_limit: usize,
    pub window: Duration,
    pub segments_per_window: usize,
}

struct Segment {
    start: Instant,
    count: usize,
}

pub struct SlidingWindowLimiter {
    options: SlidingWindowOptions,
    store: Mutex<HashMap<String, Vec<Segment>>>,
}

impl SlidingWindowLimiter {
    pub fn new(options: SlidingWindowOptions) -> Self {
        Self {
            options,
            store: Mutex::new(HashMap::new()),
        }
    }
}

impl RateLimiter for SlidingWindowLimiter {
    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let segments_count = self.options.segments_per_window.max(1);
        let segment_duration = self.options.window / segments_count as u32;

        let mut store = self.store.lock().expect("sliding window store poisoned");
        let segments = store.entry(key.to_string()).or_default();

        segments.retain(|seg| now.duration_since(seg.start) < self.options.window);

        let total: usize = segments.iter().map(|seg| seg.count).sum();
        if total < self.options.permit_limit {
            if let Some(last) = segments.last_mut()
                && now.duration_since(last.start) < segment_duration
            {
                last.count += 1;
            } else {
                segments.push(Segment {
                    start: now,
                    count: 1,
                });
            }
            RateLimitLease::acquired()
        } else {
            let retry_after = segments
                .first()
                .map(|oldest| {
                    self.options
                        .window
                        .saturating_sub(now.duration_since(oldest.start))
                        .as_secs()
                        .max(1)
                })
                .unwrap_or_else(|| self.options.window.as_secs().max(1));
            RateLimitLease::rejected(Some(retry_after))
        }
    }
}

#[derive(Clone, Debug)]
pub struct TokenBucketOptions {
    pub token_limit: usize,
    pub tokens_per_period: usize,
    pub replenishment_period: Duration,
}

struct BucketState {
    tokens: usize,
    last_refill: Instant,
}

pub struct TokenBucketLimiter {
    options: TokenBucketOptions,
    store: Mutex<HashMap<String, BucketState>>,
}

impl TokenBucketLimiter {
    pub fn new(options: TokenBucketOptions) -> Self {
        Self {
            options,
            store: Mutex::new(HashMap::new()),
        }
    }
}

impl RateLimiter for TokenBucketLimiter {
    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let mut store = self.store.lock().expect("token bucket store poisoned");
        let entry = store.entry(key.to_string()).or_insert_with(|| BucketState {
            tokens: self.options.token_limit,
            last_refill: now,
        });

        let elapsed = now.duration_since(entry.last_refill);
        if elapsed >= self.options.replenishment_period
            && !self.options.replenishment_period.is_zero()
        {
            let periods =
                (elapsed.as_nanos() / self.options.replenishment_period.as_nanos()) as usize;
            if periods > 0 {
                let added = periods.saturating_mul(self.options.tokens_per_period);
                entry.tokens = (entry.tokens.saturating_add(added)).min(self.options.token_limit);
                let advance = self.options.replenishment_period * periods as u32;
                entry.last_refill += advance;
            }
        }

        if entry.tokens > 0 {
            entry.tokens -= 1;
            RateLimitLease::acquired()
        } else {
            let remaining = self
                .options
                .replenishment_period
                .saturating_sub(now.duration_since(entry.last_refill));
            let retry_after = remaining.as_secs().max(1);
            RateLimitLease::rejected(Some(retry_after))
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConcurrencyOptions {
    pub permit_limit: usize,
}

pub struct ConcurrencyLimiter {
    options: ConcurrencyOptions,
    active: Arc<Mutex<HashMap<String, usize>>>,
}

impl ConcurrencyLimiter {
    pub fn new(options: ConcurrencyOptions) -> Self {
        Self {
            options,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl RateLimiter for ConcurrencyLimiter {
    fn acquire(&self, key: &str) -> RateLimitLease {
        let mut active = self.active.lock().expect("concurrency store poisoned");
        let current = active.entry(key.to_string()).or_insert(0);
        if *current < self.options.permit_limit {
            *current += 1;
            let store = self.active.clone();
            let partition = key.to_string();
            RateLimitLease::acquired_with_release(move || {
                let mut active = store.lock().expect("concurrency store poisoned");
                if let Some(count) = active.get_mut(&partition) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        active.remove(&partition);
                    }
                }
            })
        } else {
            RateLimitLease::rejected(Some(1))
        }
    }
}

type PartitionKeyFn = Arc<dyn Fn(&RequestContext) -> String + Send + Sync>;
type RejectedHandler = Arc<
    dyn Fn(
            RequestContext,
            Option<u64>,
        ) -> Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct RateLimitPolicy {
    limiter: Arc<dyn RateLimiter>,
    partition_key: Option<PartitionKeyFn>,
}

impl RateLimitPolicy {
    pub fn new<L: RateLimiter>(limiter: L) -> Self {
        Self {
            limiter: Arc::new(limiter),
            partition_key: None,
        }
    }

    pub fn with_partition_key<F>(mut self, partition_key: F) -> Self
    where
        F: Fn(&RequestContext) -> String + Send + Sync + 'static,
    {
        self.partition_key = Some(Arc::new(partition_key));
        self
    }

    fn resolve_key(&self, context: &RequestContext) -> String {
        if let Some(partition_key) = &self.partition_key {
            partition_key(context)
        } else {
            context.client_ip().unwrap_or_else(|| "global".to_string())
        }
    }
}

#[derive(Clone)]
pub struct RateLimiterOptions {
    pub rejection_status_code: StatusCode,
    default_policy: Option<RateLimitPolicy>,
    policies: HashMap<String, RateLimitPolicy>,
    on_rejected: Option<RejectedHandler>,
}

impl Default for RateLimiterOptions {
    fn default() -> Self {
        Self {
            rejection_status_code: StatusCode::TOO_MANY_REQUESTS,
            default_policy: None,
            policies: HashMap::new(),
            on_rejected: None,
        }
    }
}

impl RateLimiterOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_fixed_window_limiter(
        &mut self,
        name: impl Into<String>,
        options: FixedWindowOptions,
    ) -> &mut Self {
        self.add_policy(name, RateLimitPolicy::new(FixedWindowLimiter::new(options)))
    }

    pub fn add_sliding_window_limiter(
        &mut self,
        name: impl Into<String>,
        options: SlidingWindowOptions,
    ) -> &mut Self {
        self.add_policy(
            name,
            RateLimitPolicy::new(SlidingWindowLimiter::new(options)),
        )
    }

    pub fn add_token_bucket_limiter(
        &mut self,
        name: impl Into<String>,
        options: TokenBucketOptions,
    ) -> &mut Self {
        self.add_policy(name, RateLimitPolicy::new(TokenBucketLimiter::new(options)))
    }

    pub fn add_concurrency_limiter(
        &mut self,
        name: impl Into<String>,
        options: ConcurrencyOptions,
    ) -> &mut Self {
        self.add_policy(name, RateLimitPolicy::new(ConcurrencyLimiter::new(options)))
    }

    pub fn set_default_policy(&mut self, policy: RateLimitPolicy) -> &mut Self {
        self.default_policy = Some(policy);
        self
    }

    pub fn add_policy(&mut self, name: impl Into<String>, policy: RateLimitPolicy) -> &mut Self {
        self.policies.insert(name.into(), policy);
        self
    }

    pub fn on_rejected<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(RequestContext, Option<u64>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.on_rejected = Some(Arc::new(move |ctx, retry_after| {
            Box::pin(handler(ctx, retry_after))
        }));
        self
    }

    pub fn get_policy(&self, name: Option<&str>) -> Option<&RateLimitPolicy> {
        match name {
            Some(name) => self.policies.get(name),
            None => self.default_policy.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RateLimitEndpointMetadata {
    Enabled(Option<String>),
    Disabled,
}

pub(crate) fn rate_limiter_middleware(options: RateLimiterOptions) -> Middleware {
    boxed_middleware(move |context: RequestContext, next: Next| {
        let options = options.clone();

        async move {
            let mut policy_name: Option<String> = None;

            if let Some(meta) = context
                .endpoint_metadata()
                .and_then(|meta| meta.get_typed_metadata::<RateLimitEndpointMetadata>())
            {
                match meta {
                    RateLimitEndpointMetadata::Disabled => return next.run(context).await,
                    RateLimitEndpointMetadata::Enabled(Some(name)) => {
                        policy_name = Some(name.clone());
                    }
                    RateLimitEndpointMetadata::Enabled(None) => {}
                }
            }

            let Some(policy) = options.get_policy(policy_name.as_deref()).cloned() else {
                return next.run(context).await;
            };

            let key = policy.resolve_key(&context);
            let lease = policy.limiter.acquire(&key);

            if lease.is_acquired() {
                context.on_completed(move |_ctx| async move {
                    drop(lease);
                });
                next.run(context).await
            } else {
                let retry_after = lease.retry_after_seconds();
                let mut response = if let Some(on_rejected) = &options.on_rejected {
                    on_rejected(context, retry_after).await?
                } else {
                    let problem =
                        ProblemDetails::new(options.rejection_status_code, "Too Many Requests")
                            .with_detail("Quota exceeded. Please retry later.");
                    Results::problem_details(problem)
                };

                if let Some(seconds) = retry_after
                    && seconds > 0
                    && let Ok(val) = HeaderValue::from_str(&seconds.to_string())
                {
                    response.headers_mut().insert(header::RETRY_AFTER, val);
                }

                Ok(response)
            }
        }
    })
}
