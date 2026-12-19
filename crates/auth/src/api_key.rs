use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rustnx_web::RequestContext;

use crate::claims::ClaimsPrincipal;
use crate::scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult};

/// Default scheme name for API key authentication.
pub const API_KEY_SCHEME: &str = "ApiKey";

type ApiKeyValidator = Arc<
    dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<ClaimsPrincipal>> + Send>> + Send + Sync,
>;

/// Configuration for [`ApiKeyHandler`].
#[derive(Clone)]
pub struct ApiKeyOptions {
    pub scheme_name: String,
    pub header_name: String,
    validator: ApiKeyValidator,
}

/// Compares two byte slices in constant time with respect to their contents when lengths match.
///
/// Use this inside [`ApiKeyOptions::new`] validators (or compare fixed-length cryptographic hashes)
/// instead of `==` to mitigate timing side-channel leaks.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

impl ApiKeyOptions {
    /// Creates options validating the API key header with `validator`.
    ///
    /// # Security
    ///
    /// When comparing an incoming key against an in-memory secret, use [`constant_time_eq`] (or
    /// compare fixed-length cryptographic digests in constant time) instead of `==`, which
    /// short-circuits on the first mismatched byte and can leak key bytes via timing side channels.
    pub fn new<F, Fut>(validator: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<ClaimsPrincipal>> + Send + 'static,
    {
        Self {
            scheme_name: API_KEY_SCHEME.to_string(),
            header_name: "X-Api-Key".to_string(),
            validator: Arc::new(move |key| Box::pin(validator(key.to_string()))),
        }
    }

    pub fn with_header(mut self, header_name: impl Into<String>) -> Self {
        self.header_name = header_name.into();
        self
    }
}

/// Validates an API key header (default `X-Api-Key`).
///
/// Delegate validators should perform constant-time secret comparison (for example via
/// [`constant_time_eq`]).
pub struct ApiKeyHandler {
    options: ApiKeyOptions,
}

impl ApiKeyHandler {
    pub fn new(options: ApiKeyOptions) -> Self {
        Self { options }
    }
}

impl AuthenticationHandler for ApiKeyHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_> {
        let key = context
            .headers()
            .get(&self.options.header_name)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        Box::pin(async move {
            let Some(key) = key else {
                return AuthenticationResult::NoResult;
            };
            match (self.options.validator)(&key).await {
                Some(principal) => {
                    AuthenticationResult::success_for(principal, &self.options.scheme_name)
                }
                None => AuthenticationResult::fail("invalid API key"),
            }
        })
    }
}
