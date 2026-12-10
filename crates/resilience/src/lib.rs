//! Polly-modeled resilience pipelines for RustNX.
//!
//! Provides composable `Fallback`, `Retry` (with constant, linear, or exponential
//! backoff and jitter), per-key `TokenBucketRateLimiter`, `CircuitBreaker`
//! (sliding-window failure rate with `manual_trip` / `manual_reset` chaos
//! controls), and `Timeout` strategies integrated with
//! [`rustnx_hosting::CancellationToken`] and
//! [`rustnx_hosting::ServiceCollection`].

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::time::Instant as TokioInstant;

use rustnx_hosting::{CancellationToken, ServiceCollection};

pub type BoxResilienceFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type RetryPredicate<E> = Arc<dyn Fn(&ResilienceError<E>) -> bool + Send + Sync>;

/// Error returned by a [`ResiliencePipeline`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResilienceError<E> {
    /// The inner operation returned an application/domain error.
    Inner(E),
    /// The attempt exceeded the configured timeout duration.
    Timeout(Duration),
    /// The circuit breaker is currently open and rejected the call.
    CircuitOpen,
    /// Execution was cancelled via [`CancellationToken`].
    Cancelled,
}

impl<E> ResilienceError<E> {
    /// Returns the inner error if this failure came from the wrapped operation.
    pub fn into_inner(self) -> Option<E> {
        match self {
            Self::Inner(err) => Some(err),
            Self::Timeout(_) | Self::CircuitOpen | Self::Cancelled => None,
        }
    }

    /// Returns a reference to the inner error if present.
    pub fn as_inner(&self) -> Option<&E> {
        match self {
            Self::Inner(err) => Some(err),
            Self::Timeout(_) | Self::CircuitOpen | Self::Cancelled => None,
        }
    }
}

impl<E: fmt::Display> fmt::Display for ResilienceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inner(err) => write!(f, "{err}"),
            Self::Timeout(duration) => write!(f, "operation timed out after {duration:?}"),
            Self::CircuitOpen => write!(f, "circuit breaker is open"),
            Self::Cancelled => write!(f, "operation was cancelled"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for ResilienceError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inner(err) => Some(err),
            Self::Timeout(_) | Self::CircuitOpen | Self::Cancelled => None,
        }
    }
}

/// Per-attempt context passed to operations executed inside a [`ResiliencePipeline`].
#[derive(Clone, Debug)]
pub struct ResilienceContext {
    cancellation_token: CancellationToken,
    attempt: usize,
}

impl ResilienceContext {
    /// Cooperative cancellation token for the current attempt.
    ///
    /// Cancelled when the outer token is cancelled or when a per-attempt timeout elapses.
    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation_token
    }

    /// 1-based attempt number (`1` for initial attempt, `2` for first retry, ...).
    pub fn attempt(&self) -> usize {
        self.attempt
    }
}

/// Backoff curve used by [`RetryOptions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackoffKind {
    /// Always wait `base_delay`.
    Constant,
    /// Wait `base_delay * attempt`.
    Linear,
    /// Wait `base_delay * 2^(attempt - 1)` (default).
    #[default]
    Exponential,
}

/// Configuration for the retry strategy.
pub struct RetryOptions<E> {
    /// Total maximum attempts (including the initial attempt). Minimum `1`.
    pub max_attempts: usize,
    /// Backoff strategy between attempts.
    pub backoff: BackoffKind,
    /// Base delay before multiplying by backoff factor.
    pub base_delay: Duration,
    /// Upper bound for computed retry delays.
    pub max_delay: Duration,
    /// Whether to apply equal jitter (`[delay / 2, delay]`) to avoid thundering herds.
    pub jitter: bool,
    should_retry: Option<RetryPredicate<E>>,
}

impl<E> Clone for RetryOptions<E> {
    fn clone(&self) -> Self {
        Self {
            max_attempts: self.max_attempts,
            backoff: self.backoff,
            base_delay: self.base_delay,
            max_delay: self.max_delay,
            jitter: self.jitter,
            should_retry: self.should_retry.clone(),
        }
    }
}

impl<E> fmt::Debug for RetryOptions<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryOptions")
            .field("max_attempts", &self.max_attempts)
            .field("backoff", &self.backoff)
            .field("base_delay", &self.base_delay)
            .field("max_delay", &self.max_delay)
            .field("jitter", &self.jitter)
            .finish()
    }
}

impl<E> Default for RetryOptions<E> {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            backoff: BackoffKind::Exponential,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(30),
            jitter: true,
            should_retry: None,
        }
    }
}

impl<E> RetryOptions<E> {
    /// Creates exponential backoff retry options with `max_attempts` total attempts.
    pub fn exponential(max_attempts: usize) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            backoff: BackoffKind::Exponential,
            ..Self::default()
        }
    }

    /// Creates constant-delay retry options with `max_attempts` total attempts.
    pub fn constant(max_attempts: usize, delay: Duration) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            backoff: BackoffKind::Constant,
            base_delay: delay,
            ..Self::default()
        }
    }

    /// Creates linear-backoff retry options with `max_attempts` total attempts.
    pub fn linear(max_attempts: usize, base_delay: Duration) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            backoff: BackoffKind::Linear,
            base_delay,
            ..Self::default()
        }
    }

    pub fn with_base_delay(mut self, delay: Duration) -> Self {
        self.base_delay = delay;
        self
    }

    pub fn with_max_delay(mut self, delay: Duration) -> Self {
        self.max_delay = delay;
        self
    }

    pub fn with_jitter(mut self, enabled: bool) -> Self {
        self.jitter = enabled;
        self
    }

    /// Sets a custom predicate deciding whether an error should trigger a retry.
    ///
    /// By default, `Inner(_)` and `Timeout(_)` are retried, while `CircuitOpen`
    /// and `Cancelled` are not.
    pub fn should_retry<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&ResilienceError<E>) -> bool + Send + Sync + 'static,
    {
        self.should_retry = Some(Arc::new(predicate));
        self
    }

    fn allows_retry(&self, err: &ResilienceError<E>) -> bool {
        match &self.should_retry {
            Some(predicate) => predicate(err),
            None => matches!(err, ResilienceError::Inner(_) | ResilienceError::Timeout(_)),
        }
    }

    fn delay_for_retry(&self, retry_index: usize) -> Duration {
        let raw = match self.backoff {
            BackoffKind::Constant => self.base_delay,
            BackoffKind::Linear => self.base_delay.saturating_mul(retry_index as u32),
            BackoffKind::Exponential => {
                let shift = (retry_index.saturating_sub(1)).min(30) as u32;
                self.base_delay.saturating_mul(1u32 << shift)
            }
        };
        let capped = raw.min(self.max_delay);
        if self.jitter {
            apply_equal_jitter(capped)
        } else {
            capped
        }
    }
}

fn apply_equal_jitter(delay: Duration) -> Duration {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    if delay.is_zero() {
        return Duration::ZERO;
    }
    let nanos = delay.as_nanos() as u64;
    let half = nanos / 2;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let rand_bits = RandomState::new().hash_one(seq);
    let jitter_part = if half == 0 { 0 } else { rand_bits % (half + 1) };
    Duration::from_nanos(half + jitter_part)
}

/// Lifecycle state of a [`CircuitBreakerHandle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

/// Snapshot of a circuit breaker's sliding-window metrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircuitBreakerMetrics {
    pub state: CircuitState,
    pub total_requests: usize,
    pub failed_requests: usize,
    pub failure_rate: f64,
}

/// Configuration for the circuit breaker strategy.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CircuitBreakerOptions {
    /// Failure ratio in `0.0..=1.0` required to trip the circuit.
    pub failure_threshold: f64,
    /// Minimum number of samples in the window before tripping is evaluated.
    pub minimum_throughput: usize,
    /// Sliding time window for outcome sampling.
    pub sampling_duration: Duration,
    /// Duration the circuit stays open before transitioning to `HalfOpen`.
    pub break_duration: Duration,
}

impl Default for CircuitBreakerOptions {
    fn default() -> Self {
        Self {
            failure_threshold: 0.5,
            minimum_throughput: 5,
            sampling_duration: Duration::from_secs(30),
            break_duration: Duration::from_secs(30),
        }
    }
}

struct CircuitBreakerInner {
    options: CircuitBreakerOptions,
    state: CircuitState,
    isolated: bool,
    opened_at: Option<Instant>,
    half_open_in_flight: bool,
    samples: VecDeque<(Instant, bool)>,
}

impl CircuitBreakerInner {
    fn new(options: CircuitBreakerOptions) -> Self {
        Self {
            options,
            state: CircuitState::Closed,
            isolated: false,
            opened_at: None,
            half_open_in_flight: false,
            samples: VecDeque::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        let cutoff = now.checked_sub(self.options.sampling_duration);
        while let Some(&(ts, _)) = self.samples.front() {
            if cutoff.is_some_and(|c| ts < c) {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    fn current_state(&mut self, now: Instant) -> CircuitState {
        if self.isolated {
            return CircuitState::Open;
        }
        if self.state == CircuitState::Open
            && let Some(opened_at) = self.opened_at
            && now.duration_since(opened_at) >= self.options.break_duration
        {
            self.state = CircuitState::HalfOpen;
            self.half_open_in_flight = false;
        }
        self.state
    }

    fn before_call(&mut self, now: Instant) -> Result<bool, ()> {
        match self.current_state(now) {
            CircuitState::Closed => Ok(false),
            CircuitState::Open => Err(()),
            CircuitState::HalfOpen => {
                if self.half_open_in_flight {
                    Err(())
                } else {
                    self.half_open_in_flight = true;
                    Ok(true)
                }
            }
        }
    }

    fn record_outcome(&mut self, now: Instant, is_probe: bool, success: bool) {
        if self.isolated {
            return;
        }
        if is_probe {
            self.half_open_in_flight = false;
            if success {
                self.state = CircuitState::Closed;
                self.opened_at = None;
                self.samples.clear();
            } else {
                self.state = CircuitState::Open;
                self.opened_at = Some(now);
            }
            return;
        }

        if self.state != CircuitState::Closed {
            return;
        }

        self.prune(now);
        self.samples.push_back((now, success));

        let total = self.samples.len();
        if total >= self.options.minimum_throughput {
            let failures = self.samples.iter().filter(|&&(_, ok)| !ok).count();
            let rate = failures as f64 / total as f64;
            if rate >= self.options.failure_threshold {
                self.state = CircuitState::Open;
                self.opened_at = Some(now);
            }
        }
    }
}

/// Thread-safe handle to inspect and control a pipeline's circuit breaker.
///
/// Supports interactive chaos testing via [`CircuitBreakerHandle::manual_trip`]
/// and [`CircuitBreakerHandle::manual_reset`].
#[derive(Clone)]
pub struct CircuitBreakerHandle {
    inner: Arc<Mutex<CircuitBreakerInner>>,
}

impl CircuitBreakerHandle {
    fn new(options: CircuitBreakerOptions) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CircuitBreakerInner::new(options))),
        }
    }

    /// Returns the current circuit state (`Closed`, `Open`, or `HalfOpen`).
    pub fn state(&self) -> CircuitState {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.current_state(Instant::now())
    }

    /// Forces the circuit open immediately until [`CircuitBreakerHandle::manual_reset`] is called.
    ///
    /// Useful for chaos engineering and interactive Studio fault injection.
    pub fn manual_trip(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.isolated = true;
        inner.state = CircuitState::Open;
        inner.opened_at = Some(Instant::now());
        inner.half_open_in_flight = false;
    }

    /// Resets the circuit to `Closed`, clearing any manual trip and sampling window.
    pub fn manual_reset(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.isolated = false;
        inner.state = CircuitState::Closed;
        inner.opened_at = None;
        inner.half_open_in_flight = false;
        inner.samples.clear();
    }

    /// Returns a snapshot of the circuit breaker's current sliding-window metrics.
    pub fn metrics(&self) -> CircuitBreakerMetrics {
        let now = Instant::now();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = inner.current_state(now);
        inner.prune(now);
        let total_requests = inner.samples.len();
        let failed_requests = inner.samples.iter().filter(|&&(_, ok)| !ok).count();
        let failure_rate = if total_requests == 0 {
            0.0
        } else {
            failed_requests as f64 / total_requests as f64
        };
        CircuitBreakerMetrics {
            state,
            total_requests,
            failed_requests,
            failure_rate,
        }
    }
}

/// Default maximum number of keys tracked by a [`TokenBucketRateLimiter`].
pub const DEFAULT_RATE_LIMIT_PARTITIONS: usize = 10_000;

const DEFAULT_RATE_LIMIT_KEY: &str = "__default__";

const RATE_LIMIT_SHARDS: usize = 16;

/// Options for a per-key token bucket that paces outbound calls.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TokenBucketRateLimiterOptions {
    /// Maximum number of tokens (burst size) a key's bucket can hold.
    pub token_limit: usize,
    /// Tokens added to a bucket on each replenishment.
    pub tokens_per_period: usize,
    /// How often `tokens_per_period` tokens are added.
    pub replenishment_period: Duration,
    /// Maximum number of keys tracked before idle buckets are evicted.
    ///
    /// The cap is split across internal shards, so the effective total is
    /// approximately this value (within one shard's share per shard).
    pub max_entries: usize,
}

impl Default for TokenBucketRateLimiterOptions {
    fn default() -> Self {
        Self {
            token_limit: 100,
            tokens_per_period: 100,
            replenishment_period: Duration::from_secs(1),
            max_entries: DEFAULT_RATE_LIMIT_PARTITIONS,
        }
    }
}

impl TokenBucketRateLimiterOptions {
    /// A bucket holding up to `token_limit` tokens, refilled with `tokens_per_period`
    /// tokens every `replenishment_period`. Zero values are clamped to one.
    pub fn new(
        token_limit: usize,
        tokens_per_period: usize,
        replenishment_period: Duration,
    ) -> Self {
        Self {
            token_limit: token_limit.max(1),
            tokens_per_period: tokens_per_period.max(1),
            replenishment_period: replenishment_period.max(Duration::from_nanos(1)),
            ..Self::default()
        }
    }
}

/// Returned when an acquire future is cancelled before a token becomes available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimitCancelled;

impl fmt::Display for RateLimitCancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("rate limit acquire was cancelled")
    }
}

impl std::error::Error for RateLimitCancelled {}

struct TokenBucketEntry {
    tokens: usize,
    last_refill: TokioInstant,
    last_access: u64,
}

#[derive(Default)]
struct TokenBucketState {
    buckets: HashMap<String, TokenBucketEntry>,
    next_access: u64,
}

/// Async token bucket shared across keys, for pacing outbound requests per target.
///
/// The limiter is cheaply cloneable; clones share the same buckets.
pub struct TokenBucketRateLimiter {
    options: TokenBucketRateLimiterOptions,
    shards: Arc<[Mutex<TokenBucketState>]>,
}

impl Clone for TokenBucketRateLimiter {
    fn clone(&self) -> Self {
        Self {
            options: self.options.clone(),
            shards: Arc::clone(&self.shards),
        }
    }
}

impl TokenBucketRateLimiter {
    pub fn new(options: TokenBucketRateLimiterOptions) -> Self {
        let mut options = options;
        options.max_entries = options.max_entries.max(1);
        let shards = (0..RATE_LIMIT_SHARDS)
            .map(|_| Mutex::new(TokenBucketState::default()))
            .collect::<Vec<_>>();
        Self {
            options,
            shards: Arc::from(shards),
        }
    }

    /// Sets the maximum number of tracked keys.
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.options.max_entries = max_entries.max(1);
        self
    }

    /// Number of keys currently tracked across all shards.
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| lock_or_recover(shard).buckets.len())
            .sum()
    }

    /// Whether any keys are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.shards
            .iter()
            .all(|shard| lock_or_recover(shard).buckets.is_empty())
    }

    /// Consumes a token for `key` if one is available, without waiting.
    pub fn try_acquire(&self, key: &str) -> bool {
        self.try_acquire_at(key, TokioInstant::now()).is_none()
    }

    /// Waits until a token is available for `key`, then consumes it.
    pub async fn acquire(&self, key: &str) {
        loop {
            if let Some(wait) = self.try_acquire_at(key, TokioInstant::now()) {
                tokio::time::sleep(wait).await;
            } else {
                return;
            }
        }
    }

    /// Waits for a token for `key`, returning [`RateLimitCancelled`] if `token`
    /// is cancelled while waiting.
    pub async fn acquire_with_token(
        &self,
        key: &str,
        token: &CancellationToken,
    ) -> Result<(), RateLimitCancelled> {
        loop {
            if token.is_cancelled() {
                return Err(RateLimitCancelled);
            }
            match self.try_acquire_at(key, TokioInstant::now()) {
                None => return Ok(()),
                Some(wait) => {
                    tokio::select! {
                        biased;
                        () = token.cancelled() => return Err(RateLimitCancelled),
                        () = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }

    fn lock_shard(&self, key: &str) -> std::sync::MutexGuard<'_, TokenBucketState> {
        lock_or_recover(&self.shards[shard_index(key)])
    }

    fn shard_max_entries(&self) -> usize {
        self.options.max_entries.div_ceil(RATE_LIMIT_SHARDS).max(1)
    }

    fn try_acquire_at(&self, key: &str, now: TokioInstant) -> Option<Duration> {
        let options = &self.options;
        let max_entries = self.shard_max_entries();
        let mut state = self.lock_shard(key);
        state.next_access = state.next_access.wrapping_add(1);
        let access = state.next_access;

        if !state.buckets.contains_key(key) && state.buckets.len() >= max_entries {
            Self::evict(&mut state.buckets, options, now, max_entries);
        }

        let entry = match state.buckets.get_mut(key) {
            Some(entry) => entry,
            None => state
                .buckets
                .entry(key.to_string())
                .or_insert_with(|| TokenBucketEntry {
                    tokens: options.token_limit,
                    last_refill: now,
                    last_access: access,
                }),
        };
        entry.last_access = access;
        take_token(entry, options, now)
    }

    fn evict(
        buckets: &mut HashMap<String, TokenBucketEntry>,
        options: &TokenBucketRateLimiterOptions,
        now: TokioInstant,
        max_entries: usize,
    ) {
        buckets.retain(|_, entry| {
            refill_bucket(entry, options, now);
            entry.tokens < options.token_limit
        });
        while buckets.len() >= max_entries {
            let Some(key) = buckets
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            buckets.remove(&key);
        }
    }
}

fn shard_index(key: &str) -> usize {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in key.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash as usize) & (RATE_LIMIT_SHARDS - 1)
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn take_token(
    entry: &mut TokenBucketEntry,
    options: &TokenBucketRateLimiterOptions,
    now: TokioInstant,
) -> Option<Duration> {
    refill_bucket(entry, options, now);
    if entry.tokens > 0 {
        entry.tokens -= 1;
        return None;
    }
    let elapsed = now.saturating_duration_since(entry.last_refill);
    let period_nanos = options.replenishment_period.as_nanos();
    let remainder = elapsed.as_nanos() % period_nanos;
    let wait_nanos = (period_nanos - remainder).min(u64::MAX as u128) as u64;
    Some(Duration::from_nanos(wait_nanos).max(Duration::from_millis(1)))
}

fn refill_bucket(
    entry: &mut TokenBucketEntry,
    options: &TokenBucketRateLimiterOptions,
    now: TokioInstant,
) {
    let elapsed = now.saturating_duration_since(entry.last_refill);
    let period = options.replenishment_period;
    if elapsed < period {
        return;
    }
    let periods = (elapsed.as_nanos() / period.as_nanos()).min(u32::MAX as u128) as u32;
    if periods == 0 {
        return;
    }
    let added = (periods as usize).saturating_mul(options.tokens_per_period);
    entry.tokens = entry.tokens.saturating_add(added).min(options.token_limit);
    entry.last_refill += period * periods;
}

type FallbackFn<T, E> =
    Arc<dyn Fn(ResilienceError<E>) -> BoxResilienceFuture<Result<T, E>> + Send + Sync>;

/// Builder for [`ResiliencePipeline`].
pub struct ResiliencePipelineBuilder<T, E> {
    fallback: Option<FallbackFn<T, E>>,
    retry: Option<RetryOptions<E>>,
    circuit_breaker: Option<CircuitBreakerOptions>,
    rate_limiter: Option<TokenBucketRateLimiter>,
    timeout: Option<Duration>,
}

impl<T, E> Default for ResiliencePipelineBuilder<T, E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, E> ResiliencePipelineBuilder<T, E> {
    pub fn new() -> Self {
        Self {
            fallback: None,
            retry: None,
            circuit_breaker: None,
            rate_limiter: None,
            timeout: None,
        }
    }

    /// Configures a fallback handler invoked when the inner pipeline fails.
    pub fn with_fallback<F, Fut>(mut self, action: F) -> Self
    where
        F: Fn(ResilienceError<E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        self.fallback = Some(Arc::new(move |err| Box::pin(action(err))));
        self
    }

    /// Configures retry attempts with backoff and jitter.
    pub fn with_retry(mut self, options: RetryOptions<E>) -> Self {
        self.retry = Some(options);
        self
    }

    /// Configures a sliding-window circuit breaker.
    pub fn with_circuit_breaker(mut self, options: CircuitBreakerOptions) -> Self {
        self.circuit_breaker = Some(options);
        self
    }

    /// Configures a per-key token bucket that paces every attempt. Use
    /// [`ResiliencePipeline::execute_keyed`] to select the bucket key.
    pub fn with_rate_limiter(mut self, options: TokenBucketRateLimiterOptions) -> Self {
        self.rate_limiter = Some(TokenBucketRateLimiter::new(options));
        self
    }

    /// Configures a per-attempt timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Builds the immutable, cheaply cloneable [`ResiliencePipeline`].
    pub fn build(self) -> ResiliencePipeline<T, E> {
        ResiliencePipeline {
            fallback: self.fallback,
            retry: self.retry,
            circuit_breaker: self.circuit_breaker.map(CircuitBreakerHandle::new),
            rate_limiter: self.rate_limiter,
            timeout: self.timeout,
        }
    }
}

/// Composable resilience pipeline executing `Fallback -> Retry -> RateLimiter -> CircuitBreaker -> Timeout`.
pub struct ResiliencePipeline<T, E> {
    fallback: Option<FallbackFn<T, E>>,
    retry: Option<RetryOptions<E>>,
    circuit_breaker: Option<CircuitBreakerHandle>,
    rate_limiter: Option<TokenBucketRateLimiter>,
    timeout: Option<Duration>,
}

impl<T, E> Clone for ResiliencePipeline<T, E> {
    fn clone(&self) -> Self {
        Self {
            fallback: self.fallback.clone(),
            retry: self.retry.clone(),
            circuit_breaker: self.circuit_breaker.clone(),
            rate_limiter: self.rate_limiter.clone(),
            timeout: self.timeout,
        }
    }
}

impl<T, E> ResiliencePipeline<T, E>
where
    T: Send + 'static,
    E: Send + 'static,
{
    pub fn builder() -> ResiliencePipelineBuilder<T, E> {
        ResiliencePipelineBuilder::new()
    }

    /// Returns the [`CircuitBreakerHandle`] if a circuit breaker is configured.
    pub fn circuit_breaker(&self) -> Option<&CircuitBreakerHandle> {
        self.circuit_breaker.as_ref()
    }

    /// Returns the shared [`TokenBucketRateLimiter`] if a rate limiter is configured.
    pub fn rate_limiter(&self) -> Option<&TokenBucketRateLimiter> {
        self.rate_limiter.as_ref()
    }

    /// Executes `operation` through the configured resilience pipeline.
    pub async fn execute<F, Fut>(&self, operation: F) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        self.execute_inner(CancellationToken::new(), None, operation)
            .await
    }

    /// Executes `operation` through the configured pipeline, using `key` for the
    /// rate limiter's token bucket partition.
    pub async fn execute_keyed<F, Fut>(
        &self,
        key: impl Into<String>,
        operation: F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        let key = key.into();
        self.execute_inner(CancellationToken::new(), Some(key.as_str()), operation)
            .await
    }

    /// Executes `operation` through the configured pipeline with cooperative cancellation.
    pub async fn execute_with_token<F, Fut>(
        &self,
        token: CancellationToken,
        operation: F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        self.execute_inner(token, None, operation).await
    }

    /// Executes `operation` with cooperative cancellation and a rate limiter key.
    pub async fn execute_with_token_and_key<F, Fut>(
        &self,
        token: CancellationToken,
        key: impl Into<String>,
        operation: F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        let key = key.into();
        self.execute_inner(token, Some(key.as_str()), operation)
            .await
    }

    async fn execute_inner<F, Fut>(
        &self,
        token: CancellationToken,
        key: Option<&str>,
        mut operation: F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        let max_attempts = self.retry.as_ref().map_or(1, |r| r.max_attempts.max(1));
        let mut attempt = 0usize;

        let outcome = loop {
            if token.is_cancelled() {
                break Err(ResilienceError::Cancelled);
            }

            attempt += 1;
            let result = self
                .execute_attempt(attempt, key, &token, &mut operation)
                .await;
            match result {
                Ok(value) => break Ok(value),
                Err(err) => {
                    let can_retry = attempt < max_attempts
                        && !token.is_cancelled()
                        && self.retry.as_ref().is_some_and(|r| r.allows_retry(&err));
                    if !can_retry {
                        break Err(err);
                    }

                    if let Some(retry) = &self.retry {
                        let delay = retry.delay_for_retry(attempt);
                        if !delay.is_zero() {
                            tokio::select! {
                                biased;
                                () = token.cancelled() => break Err(ResilienceError::Cancelled),
                                () = tokio::time::sleep(delay) => {}
                            }
                        }
                    }
                }
            }
        };

        match outcome {
            Ok(value) => Ok(value),
            Err(err) => {
                if matches!(err, ResilienceError::Cancelled) {
                    return Err(err);
                }
                if let Some(fallback) = &self.fallback {
                    fallback(err).await.map_err(ResilienceError::Inner)
                } else {
                    Err(err)
                }
            }
        }
    }

    async fn execute_attempt<F, Fut>(
        &self,
        attempt: usize,
        key: Option<&str>,
        parent_token: &CancellationToken,
        operation: &mut F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut(ResilienceContext) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        if let Some(limiter) = &self.rate_limiter {
            let key = key.unwrap_or(DEFAULT_RATE_LIMIT_KEY);
            if limiter.acquire_with_token(key, parent_token).await.is_err() {
                return Err(ResilienceError::Cancelled);
            }
        }

        let is_probe = if let Some(cb) = &self.circuit_breaker {
            let mut inner = cb
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match inner.before_call(Instant::now()) {
                Ok(probe) => Some(probe),
                Err(()) => return Err(ResilienceError::CircuitOpen),
            }
        } else {
            None
        };

        let attempt_token = parent_token.child_token();
        let ctx = ResilienceContext {
            cancellation_token: attempt_token.clone(),
            attempt,
        };

        let fut = operation(ctx);
        let result = match self.timeout {
            Some(limit) => {
                let mut fut = std::pin::pin!(fut);
                tokio::select! {
                    biased;
                    () = attempt_token.cancelled() => Err(ResilienceError::Cancelled),
                    res = &mut fut => res.map_err(ResilienceError::Inner),
                    () = tokio::time::sleep(limit) => {
                        attempt_token.cancel();
                        Err(ResilienceError::Timeout(limit))
                    }
                }
            }
            None => {
                let mut fut = std::pin::pin!(fut);
                tokio::select! {
                    biased;
                    () = attempt_token.cancelled() => Err(ResilienceError::Cancelled),
                    res = &mut fut => res.map_err(ResilienceError::Inner),
                }
            }
        };

        if let (Some(cb), Some(probe)) = (&self.circuit_breaker, is_probe) {
            let success = result.is_ok();
            let mut inner = cb
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.record_outcome(Instant::now(), probe, success);
        }

        result
    }
}

/// Registry storing named [`ResiliencePipeline`] instances and [`CircuitBreakerHandle`]s.
#[derive(Clone, Default)]
pub struct ResilienceRegistry {
    pipelines: Arc<Mutex<HashMap<String, Arc<dyn Any + Send + Sync>>>>,
    breakers: Arc<Mutex<HashMap<String, CircuitBreakerHandle>>>,
}

impl ResilienceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert<T, E>(&self, name: impl Into<String>, pipeline: ResiliencePipeline<T, E>)
    where
        T: Send + Sync + 'static,
        E: Send + Sync + 'static,
    {
        let name = name.into();
        if let Some(breaker) = pipeline.circuit_breaker().cloned() {
            self.breakers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(name.clone(), breaker);
        }
        self.pipelines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(name, Arc::new(pipeline));
    }

    /// Resolves a named [`ResiliencePipeline<T, E>`].
    pub fn get<T, E>(&self, name: &str) -> Option<ResiliencePipeline<T, E>>
    where
        T: Send + Sync + 'static,
        E: Send + Sync + 'static,
    {
        self.pipelines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .and_then(|entry| entry.downcast_ref::<ResiliencePipeline<T, E>>().cloned())
    }

    /// Returns the [`CircuitBreakerHandle`] for a named pipeline, if configured.
    pub fn circuit_breaker(&self, name: &str) -> Option<CircuitBreakerHandle> {
        self.breakers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned()
    }

    /// Lists all registered named circuit breakers for Studio/diagnostics inspection.
    pub fn circuit_breakers(&self) -> Vec<(String, CircuitBreakerMetrics)> {
        let breakers = self
            .breakers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        breakers
            .into_iter()
            .map(|(name, handle)| (name, handle.metrics()))
            .collect()
    }
}

/// Builder passed to [`ResilienceServiceCollectionExt::add_resilience`].
pub struct ResilienceBuilder<'a> {
    services: &'a mut ServiceCollection,
    registry: ResilienceRegistry,
}

impl<'a> ResilienceBuilder<'a> {
    /// Registers a typed [`ResiliencePipeline<T, E>`] singleton in DI.
    pub fn add_pipeline<T, E, F>(&mut self, configure: F) -> &mut Self
    where
        T: Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce(ResiliencePipelineBuilder<T, E>) -> ResiliencePipelineBuilder<T, E>,
    {
        let pipeline = configure(ResiliencePipeline::builder()).build();
        self.services.add_instance(pipeline);
        self
    }

    /// Registers a named [`ResiliencePipeline<T, E>`] in [`ResilienceRegistry`].
    pub fn add_named_pipeline<T, E, F>(
        &mut self,
        name: impl Into<String>,
        configure: F,
    ) -> &mut Self
    where
        T: Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce(ResiliencePipelineBuilder<T, E>) -> ResiliencePipelineBuilder<T, E>,
    {
        let pipeline = configure(ResiliencePipeline::builder()).build();
        self.registry.insert(name, pipeline);
        self
    }
}

/// Extension methods on [`ServiceCollection`] for registering resilience pipelines.
pub trait ResilienceServiceCollectionExt {
    fn add_resilience(&mut self, configure: impl FnOnce(&mut ResilienceBuilder<'_>)) -> &mut Self;
}

impl ResilienceServiceCollectionExt for ServiceCollection {
    fn add_resilience(&mut self, configure: impl FnOnce(&mut ResilienceBuilder<'_>)) -> &mut Self {
        let registry = ResilienceRegistry::new();
        let mut builder = ResilienceBuilder {
            services: self,
            registry: registry.clone(),
        };
        configure(&mut builder);
        self.add_instance(registry);
        self
    }
}
