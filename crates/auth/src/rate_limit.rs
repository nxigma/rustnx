//! Rate limits per claim, such as a customer's plan.

use rustnx_web::{RateLimitPolicy, TieredRateLimitPolicy};

use std::sync::Arc;

use rustnx_web::RequestContext;

use crate::claims::{ClaimsPrincipal, USER_ITEM_KEY};

/// Adds [`per_claim`](Self::per_claim) to [`RateLimitPolicy`].
pub trait ClaimRateLimitExt {
    /// A tiered policy whose tier is the authenticated user's `claim_type` claim, with one
    /// bucket per user (the `sub` claim) within each tier. Anonymous callers and plans
    /// without a limit use the fallback, partitioned by client IP:
    ///
    /// ```ignore
    /// use rustnx::auth::ClaimRateLimitExt;
    ///
    /// builder.add_rate_limiter(|rl| {
    ///     rl.add_policy("plans", RateLimitPolicy::per_claim("plan")
    ///         .limit("free", TokenBucketLimiter::per_minute(60))
    ///         .limit("pro", TokenBucketLimiter::per_minute(1_000))
    ///         .fallback(TokenBucketLimiter::per_minute(10)));
    /// });
    /// ```
    ///
    /// Run `use_authentication()` before `use_rate_limiter()` so the user is known. Change
    /// the caller with `.partition_by(...)`, such as an organization id claim.
    fn per_claim(claim_type: impl Into<String>) -> TieredRateLimitPolicy;
}

impl ClaimRateLimitExt for RateLimitPolicy {
    fn per_claim(claim_type: impl Into<String>) -> TieredRateLimitPolicy {
        let claim_type = claim_type.into();
        RateLimitPolicy::per_tier(move |ctx| {
            let user = authenticated_user(ctx)?;
            user.find_first(&claim_type).map(str::to_string)
        })
        .partition_by(|ctx| {
            let user = authenticated_user(ctx)?;
            user.subject().map(|sub| format!("user:{sub}"))
        })
    }
}

/// The signed-in user without cloning the principal (`ctx.user()` clones it).
fn authenticated_user(ctx: &RequestContext) -> Option<Arc<ClaimsPrincipal>> {
    ctx.get_item::<ClaimsPrincipal>(USER_ITEM_KEY)
        .filter(|user| user.is_authenticated)
}
