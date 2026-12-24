use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderValue, StatusCode, header};

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::middleware::{Middleware, Next, boxed_middleware};
use crate::problem::ProblemDetails;
use crate::response::{Results, WebResponse};

pub const DEFAULT_MAX_RATE_LIMIT_PARTITIONS: usize = 10_000;
const MAX_EVICTION_INTERVAL: Duration = Duration::from_secs(60);
const MIN_EVICTION_INTERVAL: Duration = Duration::from_millis(10);

struct StoreEntry<V> {
    value: V,
    last_access_seq: u64,
}

struct PartitionStore<V> {
    entries: HashMap<String, StoreEntry<V>>,
    max_entries: usize,
    next_seq: u64,
    last_eviction: Instant,
    eviction_interval: Duration,
}

impl<V> PartitionStore<V> {
    fn new(max_entries: usize, eviction_interval: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            next_seq: 0,
            last_eviction: Instant::now(),
            eviction_interval: eviction_interval
                .clamp(MIN_EVICTION_INTERVAL, MAX_EVICTION_INTERVAL),
        }
    }

    fn set_max_entries(&mut self, max_entries: usize) {
        self.max_entries = max_entries.max(1);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn with_entry<F, R>(
        &mut self,
        key: &str,
        now: Instant,
        mut is_expired: impl FnMut(&mut V, Instant) -> bool,
        default_value: impl FnOnce() -> V,
        f: F,
    ) -> R
    where
        F: FnOnce(&mut V) -> R,
    {
        if now.duration_since(self.last_eviction) >= self.eviction_interval
            || self.entries.len() >= self.max_entries
        {
            self.entries
                .retain(|_, entry| !is_expired(&mut entry.value, now));
            self.last_eviction = now;
        }

        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;

        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_access_seq = seq;
            return f(&mut entry.value);
        }

        while self.entries.len() >= self.max_entries {
            let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access_seq)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&lru_key);
        }

        let entry = self
            .entries
            .entry(key.to_string())
            .or_insert_with(|| StoreEntry {
                value: default_value(),
                last_access_seq: seq,
            });
        f(&mut entry.value)
    }
}

pub struct RateLimitLease {
    is_acquired: bool,
    retry_after_seconds: Option<u64>,
    remaining: Option<(u64, u64)>,
    release: Option<Box<dyn FnOnce() + Send>>,
}

/// A limiter's quota, for the `RateLimit-Policy` header: `limit` requests per `window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RateLimitQuota {
    pub limit: u64,
    pub window: Duration,
}

impl RateLimitQuota {
    pub fn new(limit: u64, window: Duration) -> Self {
        Self { limit, window }
    }
}

impl RateLimitLease {
    pub fn acquired() -> Self {
        Self {
            is_acquired: true,
            retry_after_seconds: None,
            remaining: None,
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
            remaining: None,
            release: Some(Box::new(release)),
        }
    }

    pub fn rejected(retry_after_seconds: Option<u64>) -> Self {
        Self {
            is_acquired: false,
            retry_after_seconds,
            remaining: None,
            release: None,
        }
    }

    pub fn is_acquired(&self) -> bool {
        self.is_acquired
    }

    pub fn retry_after_seconds(&self) -> Option<u64> {
        self.retry_after_seconds
    }

    /// Records the requests left in the partition's quota and the seconds until it is
    /// fully available again, for the `RateLimit` header.
    pub fn with_remaining(mut self, remaining: u64, reset_seconds: u64) -> Self {
        self.remaining = Some((remaining, reset_seconds));
        self
    }

    /// The requests left and the seconds until the quota resets, when the limiter reports them.
    pub fn remaining(&self) -> Option<(u64, u64)> {
        self.remaining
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

    /// The quota, for `RateLimit-Policy` headers. `None` (the default) sends no headers.
    fn quota(&self) -> Option<RateLimitQuota> {
        None
    }
}

fn ceil_secs(duration: Duration) -> u64 {
    let secs = duration.as_secs();
    if duration.subsec_nanos() > 0 {
        secs + 1
    } else {
        secs
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct FixedWindowOptions {
    pub permit_limit: usize,
    pub window: Duration,
}

impl FixedWindowOptions {
    /// Allows `permit_limit` requests per partition in each fixed `window`.
    pub fn new(permit_limit: usize, window: Duration) -> Self {
        Self {
            permit_limit,
            window,
        }
    }
}

struct FixedWindowState {
    window_start: Instant,
    count: usize,
}

pub struct FixedWindowLimiter {
    options: FixedWindowOptions,
    store: Mutex<PartitionStore<FixedWindowState>>,
}

impl FixedWindowLimiter {
    pub fn new(options: FixedWindowOptions) -> Self {
        let interval = options.window;
        Self {
            options,
            store: Mutex::new(PartitionStore::new(
                DEFAULT_MAX_RATE_LIMIT_PARTITIONS,
                interval,
            )),
        }
    }

    /// Sets the maximum number of partition entries tracked in memory.
    pub fn with_max_entries(self, max_entries: usize) -> Self {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_max_entries(max_entries);
        self
    }

    pub fn len(&self) -> usize {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

impl RateLimiter for FixedWindowLimiter {
    fn quota(&self) -> Option<RateLimitQuota> {
        Some(RateLimitQuota::new(
            self.options.permit_limit as u64,
            self.options.window,
        ))
    }

    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let window = self.options.window;
        let permit_limit = self.options.permit_limit;
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        store.with_entry(
            key,
            now,
            |state, now| now.duration_since(state.window_start) >= window,
            || FixedWindowState {
                window_start: now,
                count: 0,
            },
            |entry| {
                if now.duration_since(entry.window_start) >= window {
                    entry.window_start = now;
                    entry.count = 0;
                }

                let reset =
                    ceil_secs(window.saturating_sub(now.duration_since(entry.window_start)));
                if entry.count < permit_limit {
                    entry.count += 1;
                    RateLimitLease::acquired()
                        .with_remaining((permit_limit - entry.count) as u64, reset)
                } else {
                    RateLimitLease::rejected(Some(reset.max(1))).with_remaining(0, reset.max(1))
                }
            },
        )
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SlidingWindowOptions {
    pub permit_limit: usize,
    pub window: Duration,
    pub segments_per_window: usize,
}

impl SlidingWindowOptions {
    /// Allows `permit_limit` requests per partition in any `window`, tracked in
    /// `segments_per_window` segments.
    pub fn new(permit_limit: usize, window: Duration, segments_per_window: usize) -> Self {
        Self {
            permit_limit,
            window,
            segments_per_window,
        }
    }
}

struct Segment {
    start: Instant,
    count: usize,
}

pub struct SlidingWindowLimiter {
    options: SlidingWindowOptions,
    store: Mutex<PartitionStore<Vec<Segment>>>,
}

impl SlidingWindowLimiter {
    pub fn new(options: SlidingWindowOptions) -> Self {
        let interval = options.window;
        Self {
            options,
            store: Mutex::new(PartitionStore::new(
                DEFAULT_MAX_RATE_LIMIT_PARTITIONS,
                interval,
            )),
        }
    }

    /// Sets the maximum number of partition entries tracked in memory.
    pub fn with_max_entries(self, max_entries: usize) -> Self {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_max_entries(max_entries);
        self
    }

    pub fn len(&self) -> usize {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

impl RateLimiter for SlidingWindowLimiter {
    fn quota(&self) -> Option<RateLimitQuota> {
        Some(RateLimitQuota::new(
            self.options.permit_limit as u64,
            self.options.window,
        ))
    }

    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let window = self.options.window;
        let permit_limit = self.options.permit_limit;
        let segments_count = self.options.segments_per_window.max(1);
        let segment_duration = window / segments_count as u32;

        let mut store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.with_entry(
            key,
            now,
            |segments, now| {
                segments.retain(|seg| now.duration_since(seg.start) < window);
                segments.is_empty()
            },
            Vec::new,
            |segments| {
                segments.retain(|seg| now.duration_since(seg.start) < window);

                let total: usize = segments.iter().map(|seg| seg.count).sum();
                let oldest_reset = |segments: &[Segment]| {
                    segments
                        .first()
                        .map(|oldest| {
                            ceil_secs(window.saturating_sub(now.duration_since(oldest.start)))
                        })
                        .unwrap_or_else(|| ceil_secs(window))
                };
                if total < permit_limit {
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
                        .with_remaining((permit_limit - total - 1) as u64, oldest_reset(segments))
                } else {
                    let retry_after = segments
                        .first()
                        .map(|oldest| {
                            window
                                .saturating_sub(now.duration_since(oldest.start))
                                .as_secs()
                                .max(1)
                        })
                        .unwrap_or_else(|| window.as_secs().max(1));
                    RateLimitLease::rejected(Some(retry_after)).with_remaining(0, retry_after)
                }
            },
        )
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct TokenBucketOptions {
    pub token_limit: usize,
    pub tokens_per_period: usize,
    pub replenishment_period: Duration,
}

impl TokenBucketOptions {
    /// A bucket holding up to `token_limit` tokens, refilled with `tokens_per_period`
    /// tokens every `replenishment_period`.
    pub fn new(
        token_limit: usize,
        tokens_per_period: usize,
        replenishment_period: Duration,
    ) -> Self {
        Self {
            token_limit,
            tokens_per_period,
            replenishment_period,
        }
    }
}

struct BucketState {
    tokens: usize,
    last_refill: Instant,
}

pub struct TokenBucketLimiter {
    options: TokenBucketOptions,
    store: Mutex<PartitionStore<BucketState>>,
}

impl TokenBucketLimiter {
    pub fn new(options: TokenBucketOptions) -> Self {
        let interval = if options.replenishment_period.is_zero() {
            MAX_EVICTION_INTERVAL
        } else {
            options.replenishment_period
        };
        Self {
            options,
            store: Mutex::new(PartitionStore::new(
                DEFAULT_MAX_RATE_LIMIT_PARTITIONS,
                interval,
            )),
        }
    }

    /// `permits` requests a minute per partition, with bursts of up to `permits`: a full
    /// bucket of `permits` tokens, refilled evenly (one token every `60 / permits` seconds).
    ///
    /// # Panics
    ///
    /// If `permits` is zero.
    pub fn per_minute(permits: usize) -> Self {
        Self::per_period(permits, Duration::from_secs(60))
    }

    /// `permits` requests a second per partition, with bursts of up to `permits`.
    ///
    /// # Panics
    ///
    /// If `permits` is zero.
    pub fn per_second(permits: usize) -> Self {
        Self::per_period(permits, Duration::from_secs(1))
    }

    fn per_period(permits: usize, period: Duration) -> Self {
        assert!(permits > 0, "a token bucket needs at least one permit");
        // One token every `period / permits`, so a drained bucket recovers gradually; at
        // very high rates, refill in 1000 steps per period instead.
        let step = period / u32::try_from(permits).unwrap_or(u32::MAX);
        let options = if step >= Duration::from_millis(1) {
            TokenBucketOptions::new(permits, 1, step)
        } else {
            TokenBucketOptions::new(permits, permits.div_ceil(1_000), period / 1_000)
        };
        Self::new(options)
    }

    /// Sets the maximum number of partition entries tracked in memory.
    pub fn with_max_entries(self, max_entries: usize) -> Self {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_max_entries(max_entries);
        self
    }

    pub fn len(&self) -> usize {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

impl RateLimiter for TokenBucketLimiter {
    /// `token_limit` requests per the time an empty bucket takes to fill.
    fn quota(&self) -> Option<RateLimitQuota> {
        let periods = self
            .options
            .token_limit
            .div_ceil(self.options.tokens_per_period.max(1)) as u32;
        Some(RateLimitQuota::new(
            self.options.token_limit as u64,
            self.options.replenishment_period * periods,
        ))
    }

    fn acquire(&self, key: &str) -> RateLimitLease {
        let now = Instant::now();
        let token_limit = self.options.token_limit;
        let tokens_per_period = self.options.tokens_per_period;
        let replenishment_period = self.options.replenishment_period;
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        store.with_entry(
            key,
            now,
            |state, now| {
                if replenishment_period.is_zero() || tokens_per_period == 0 {
                    return false;
                }
                let elapsed = now.duration_since(state.last_refill);
                if elapsed < replenishment_period {
                    return false;
                }
                let periods = (elapsed.as_nanos() / replenishment_period.as_nanos()) as usize;
                periods >= 1
                    && state
                        .tokens
                        .saturating_add(periods.saturating_mul(tokens_per_period))
                        >= token_limit
            },
            || BucketState {
                tokens: token_limit,
                last_refill: now,
            },
            |entry| {
                let elapsed = now.duration_since(entry.last_refill);
                if elapsed >= replenishment_period && !replenishment_period.is_zero() {
                    let periods = (elapsed.as_nanos() / replenishment_period.as_nanos()) as usize;
                    if periods > 0 {
                        let added = periods.saturating_mul(tokens_per_period);
                        entry.tokens = (entry.tokens.saturating_add(added)).min(token_limit);
                        let advance = replenishment_period * periods as u32;
                        entry.last_refill += advance;
                    }
                }

                if entry.tokens > 0 {
                    entry.tokens -= 1;
                    // Seconds until the bucket is full again.
                    let missing = token_limit - entry.tokens;
                    let periods = missing.div_ceil(tokens_per_period.max(1)) as u32;
                    let full_at = (replenishment_period * periods)
                        .saturating_sub(now.duration_since(entry.last_refill));
                    RateLimitLease::acquired()
                        .with_remaining(entry.tokens as u64, ceil_secs(full_at))
                } else {
                    let remaining =
                        replenishment_period.saturating_sub(now.duration_since(entry.last_refill));
                    let retry_after = remaining.as_secs().max(1);
                    RateLimitLease::rejected(Some(retry_after)).with_remaining(0, retry_after)
                }
            },
        )
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ConcurrencyOptions {
    pub permit_limit: usize,
}

impl ConcurrencyOptions {
    /// Allows at most `permit_limit` concurrent requests per partition.
    pub fn new(permit_limit: usize) -> Self {
        Self { permit_limit }
    }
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
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = active.entry(key.to_string()).or_insert(0);
        if *current < self.options.permit_limit {
            *current += 1;
            let store = self.active.clone();
            let partition = key.to_string();
            RateLimitLease::acquired_with_release(move || {
                let mut active = store
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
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

type TierFn = Arc<dyn Fn(&RequestContext) -> Option<String> + Send + Sync>;

/// Name of the [`TieredRateLimitPolicy::fallback`] tier in `RateLimit` headers.
pub const FALLBACK_RATE_LIMIT_TIER: &str = "fallback";

#[derive(Clone)]
pub struct RateLimitPolicy {
    kind: PolicyKind,
}

#[derive(Clone)]
enum PolicyKind {
    Single {
        limiter: Arc<dyn RateLimiter>,
        partition_key: Option<PartitionKeyFn>,
    },
    Tiered(Arc<TieredRateLimitPolicy>),
}

/// What one request acquired: the lease, and the tier and quota for `RateLimit` headers.
struct Acquired {
    lease: RateLimitLease,
    tier: Option<TierHeaders>,
}

/// A tier's limiter and its `RateLimit` header parts, prepared when the policy is built.
#[derive(Clone)]
struct Tier {
    limiter: Arc<dyn RateLimiter>,
    headers: Option<TierHeaders>,
}

#[derive(Clone)]
struct TierHeaders {
    /// The tier as a quoted structured-field string, `"pro"`.
    quoted: Arc<str>,
    /// The complete `RateLimit-Policy` value.
    policy: HeaderValue,
}

impl Tier {
    fn new(name: &str, limiter: Arc<dyn RateLimiter>) -> Self {
        let headers = limiter.quota().and_then(|quota| {
            let mut quoted = String::with_capacity(name.len() + 2);
            quoted.push('"');
            for c in name.chars().filter(|c| (' '..='~').contains(c)) {
                if c == '"' || c == '\\' {
                    quoted.push('\\');
                }
                quoted.push(c);
            }
            quoted.push('"');
            let policy = HeaderValue::from_str(&format!(
                "{quoted};q={};w={}",
                quota.limit,
                ceil_secs(quota.window)
            ))
            .ok()?;
            Some(TierHeaders {
                quoted: quoted.into(),
                policy,
            })
        });
        Self { limiter, headers }
    }
}

impl RateLimitPolicy {
    pub fn new<L: RateLimiter>(limiter: L) -> Self {
        Self {
            kind: PolicyKind::Single {
                limiter: Arc::new(limiter),
                partition_key: None,
            },
        }
    }

    /// A policy with a limit per tier, such as a customer's plan: `tier` names the
    /// request's tier (`None` for anonymous callers), and each tier has its own limiter,
    /// partitioned per caller. `rustnx-auth` adds `RateLimitPolicy::per_claim("plan")`,
    /// which reads the tier from a claim.
    ///
    /// ```ignore
    /// RateLimitPolicy::per_tier(|ctx| ctx.header("x-plan").map(str::to_string))
    ///     .limit("free", TokenBucketLimiter::per_minute(60))
    ///     .limit("pro", TokenBucketLimiter::per_minute(1_000))
    ///     .fallback(TokenBucketLimiter::per_minute(10))
    ///     .partition_by(|ctx| ctx.header("x-customer").map(str::to_string))
    /// ```
    pub fn per_tier<F>(tier: F) -> TieredRateLimitPolicy
    where
        F: Fn(&RequestContext) -> Option<String> + Send + Sync + 'static,
    {
        TieredRateLimitPolicy {
            tier: Arc::new(tier),
            limits: HashMap::new(),
            fallback: None,
            partition: None,
            warned: Arc::new(Mutex::new(std::collections::HashSet::new())),
        }
    }

    /// Partitions requests by `partition_key` instead of the client IP. On a tiered policy
    /// this is the caller within a tier, like [`TieredRateLimitPolicy::partition_by`].
    pub fn with_partition_key<F>(mut self, partition_key: F) -> Self
    where
        F: Fn(&RequestContext) -> String + Send + Sync + 'static,
    {
        match &mut self.kind {
            PolicyKind::Single {
                partition_key: key, ..
            } => *key = Some(Arc::new(partition_key)),
            PolicyKind::Tiered(tiered) => {
                let mut tiered = (**tiered).clone();
                tiered.partition = Some(Arc::new(move |ctx| Some(partition_key(ctx))));
                self.kind = PolicyKind::Tiered(Arc::new(tiered));
            }
        }
        self
    }

    fn acquire(&self, context: &RequestContext) -> Acquired {
        match &self.kind {
            PolicyKind::Single {
                limiter,
                partition_key,
            } => {
                let key = match partition_key {
                    Some(partition_key) => partition_key(context),
                    None => client_partition(context),
                };
                Acquired {
                    lease: limiter.acquire(&key),
                    tier: None,
                }
            }
            PolicyKind::Tiered(tiered) => tiered.acquire(context),
        }
    }

    /// Panics when a tiered policy has no fallback, naming the policy.
    fn validate(&self, name: &str) {
        if let PolicyKind::Tiered(tiered) = &self.kind {
            assert!(
                tiered.fallback.is_some(),
                "rate limit policy `{name}`: a tiered policy needs .fallback(...) for anonymous callers and unknown tiers"
            );
        }
    }
}

fn client_partition(context: &RequestContext) -> String {
    context
        .client_ip()
        .map(|ip| normalize_rate_limit_ip(&ip))
        .unwrap_or_else(|| "global".to_string())
}

/// A rate limit policy with one limiter per tier; see [`RateLimitPolicy::per_tier`]. Add it
/// with `add_policy` or `set_default_policy`.
#[derive(Clone)]
pub struct TieredRateLimitPolicy {
    tier: TierFn,
    limits: HashMap<String, Tier>,
    fallback: Option<Tier>,
    partition: Option<TierFn>,
    warned: Arc<Mutex<std::collections::HashSet<String>>>,
}

/// Unknown tiers logged at most once each, up to this many.
const MAX_WARNED_TIERS: usize = 1_000;

impl TieredRateLimitPolicy {
    /// The limit for requests in `tier`.
    pub fn limit<L: RateLimiter>(mut self, tier: impl Into<String>, limiter: L) -> Self {
        let tier = tier.into();
        let entry = Tier::new(&tier, Arc::new(limiter));
        self.limits.insert(tier, entry);
        self
    }

    /// The limit for anonymous callers and for tiers without a [`Self::limit`] (those are
    /// logged once as a warning). Required.
    pub fn fallback<L: RateLimiter>(mut self, limiter: L) -> Self {
        self.fallback = Some(Tier::new(FALLBACK_RATE_LIMIT_TIER, Arc::new(limiter)));
        self
    }

    /// The caller within a tier, such as the user id; each caller gets its own bucket.
    /// `None`, and the default, use the client IP.
    pub fn partition_by<F>(mut self, partition: F) -> Self
    where
        F: Fn(&RequestContext) -> Option<String> + Send + Sync + 'static,
    {
        self.partition = Some(Arc::new(partition));
        self
    }

    fn acquire(&self, context: &RequestContext) -> Acquired {
        let tier = match (self.tier)(context) {
            Some(name) => match self.limits.get(&name) {
                Some(tier) => tier,
                None => {
                    self.warn_unknown(&name);
                    self.fallback_tier()
                }
            },
            None => self.fallback_tier(),
        };
        let key = self
            .partition
            .as_ref()
            .and_then(|partition| partition(context))
            .unwrap_or_else(|| client_partition(context));
        Acquired {
            lease: tier.limiter.acquire(&key),
            tier: tier.headers.clone(),
        }
    }

    fn fallback_tier(&self) -> &Tier {
        self.fallback
            .as_ref()
            .expect("tiered rate limit policies are validated to have a fallback")
    }

    fn warn_unknown(&self, tier: &str) {
        let mut warned = self.warned.lock().unwrap_or_else(|p| p.into_inner());
        if warned.len() < MAX_WARNED_TIERS && warned.insert(tier.to_string()) {
            tracing::warn!(tier = %tier, "rate limit tier has no limit; using the fallback");
        }
    }
}

impl From<TieredRateLimitPolicy> for RateLimitPolicy {
    fn from(policy: TieredRateLimitPolicy) -> Self {
        Self {
            kind: PolicyKind::Tiered(Arc::new(policy)),
        }
    }
}

/// `RateLimit-Policy: "tier";q=limit;w=window` and `RateLimit: "tier";r=remaining;t=reset`,
/// per the IETF RateLimit header fields draft.
fn rate_limit_headers(
    headers: &mut http::HeaderMap,
    tier: &TierHeaders,
    remaining: Option<(u64, u64)>,
) {
    headers.insert(
        http::HeaderName::from_static("ratelimit-policy"),
        tier.policy.clone(),
    );
    if let Some((left, reset)) = remaining
        && let Ok(value) = HeaderValue::from_str(&format!("{};r={left};t={reset}", tier.quoted))
    {
        headers.insert(http::HeaderName::from_static("ratelimit"), value);
    }
}

fn normalize_rate_limit_ip(raw: &str) -> String {
    match crate::forwarded::normalize_ip(raw) {
        Some(IpAddr::V4(v4)) => v4.to_string(),
        Some(IpAddr::V6(v6)) => {
            let masked = Ipv6Addr::from(u128::from(v6) & (!0_u128 << 64));
            format!("{masked}/64")
        }
        None => raw.to_string(),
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

    /// Adds a fixed-window policy named `name`, configured on top of the
    /// [`FixedWindowOptions`] defaults.
    ///
    /// # Panics
    ///
    /// If `permit_limit` or `window` is left at zero.
    pub fn add_fixed_window_limiter(
        &mut self,
        name: impl Into<String>,
        configure: impl FnOnce(&mut FixedWindowOptions),
    ) -> &mut Self {
        let name = name.into();
        let mut options = FixedWindowOptions::default();
        configure(&mut options);
        require(&name, "permit_limit", options.permit_limit > 0);
        require(&name, "window", !options.window.is_zero());
        self.add_policy(name, RateLimitPolicy::new(FixedWindowLimiter::new(options)))
    }

    /// Adds a sliding-window policy named `name`, configured on top of the
    /// [`SlidingWindowOptions`] defaults.
    ///
    /// # Panics
    ///
    /// If `permit_limit`, `window` or `segments_per_window` is left at zero.
    pub fn add_sliding_window_limiter(
        &mut self,
        name: impl Into<String>,
        configure: impl FnOnce(&mut SlidingWindowOptions),
    ) -> &mut Self {
        let name = name.into();
        let mut options = SlidingWindowOptions::default();
        configure(&mut options);
        require(&name, "permit_limit", options.permit_limit > 0);
        require(&name, "window", !options.window.is_zero());
        require(
            &name,
            "segments_per_window",
            options.segments_per_window > 0,
        );
        self.add_policy(
            name,
            RateLimitPolicy::new(SlidingWindowLimiter::new(options)),
        )
    }

    /// Adds a token-bucket policy named `name`, configured on top of the
    /// [`TokenBucketOptions`] defaults.
    ///
    /// # Panics
    ///
    /// If `token_limit`, `tokens_per_period` or `replenishment_period` is left at zero.
    pub fn add_token_bucket_limiter(
        &mut self,
        name: impl Into<String>,
        configure: impl FnOnce(&mut TokenBucketOptions),
    ) -> &mut Self {
        let name = name.into();
        let mut options = TokenBucketOptions::default();
        configure(&mut options);
        require(&name, "token_limit", options.token_limit > 0);
        require(&name, "tokens_per_period", options.tokens_per_period > 0);
        require(
            &name,
            "replenishment_period",
            !options.replenishment_period.is_zero(),
        );
        self.add_policy(name, RateLimitPolicy::new(TokenBucketLimiter::new(options)))
    }

    /// Adds a concurrency policy named `name`, configured on top of the
    /// [`ConcurrencyOptions`] defaults.
    ///
    /// # Panics
    ///
    /// If `permit_limit` is left at zero.
    pub fn add_concurrency_limiter(
        &mut self,
        name: impl Into<String>,
        configure: impl FnOnce(&mut ConcurrencyOptions),
    ) -> &mut Self {
        let name = name.into();
        let mut options = ConcurrencyOptions::default();
        configure(&mut options);
        require(&name, "permit_limit", options.permit_limit > 0);
        self.add_policy(name, RateLimitPolicy::new(ConcurrencyLimiter::new(options)))
    }

    /// # Panics
    ///
    /// If a tiered policy has no fallback.
    pub fn set_default_policy(&mut self, policy: impl Into<RateLimitPolicy>) -> &mut Self {
        let policy = policy.into();
        policy.validate("default");
        self.default_policy = Some(policy);
        self
    }

    /// # Panics
    ///
    /// If a tiered policy has no fallback.
    pub fn add_policy(
        &mut self,
        name: impl Into<String>,
        policy: impl Into<RateLimitPolicy>,
    ) -> &mut Self {
        let name = name.into();
        let policy = policy.into();
        policy.validate(&name);
        self.policies.insert(name, policy);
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

/// Panics with the policy name and field when a rate-limit option was left unset.
fn require(policy: &str, field: &str, valid: bool) {
    assert!(
        valid,
        "rate limit policy `{policy}`: `{field}` must be greater than zero"
    );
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

            let Acquired { lease, tier } = policy.acquire(&context);
            let remaining = lease.remaining();

            if lease.is_acquired() {
                context.on_completed(move |_ctx| async move {
                    drop(lease);
                });
                let mut response = next.run(context).await?;
                if let Some(tier) = &tier {
                    rate_limit_headers(response.headers_mut(), tier, remaining);
                }
                Ok(response)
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
                if let Some(tier) = &tier {
                    rate_limit_headers(response.headers_mut(), tier, remaining);
                }

                Ok(response)
            }
        }
    })
}

#[cfg(test)]
mod tier_tests {
    use super::*;

    #[test]
    fn tier_names_are_quoted_and_cannot_inject_header_parameters() {
        let tier = Tier::new(
            "pro\";q=999999;w=1\r\nX-Evil: 1\\",
            Arc::new(TokenBucketLimiter::per_minute(10)),
        );
        let headers = tier.headers.expect("token buckets report a quota");
        assert_eq!(&*headers.quoted, r#""pro\";q=999999;w=1X-Evil: 1\\""#);
        assert_eq!(
            headers.policy.to_str().unwrap(),
            r#""pro\";q=999999;w=1X-Evil: 1\\";q=10;w=60"#
        );
    }
}
