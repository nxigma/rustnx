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

/// Configuration for [`ApiKeyHandler`], set in `add_api_key(|o| ...)`. A validator is
/// required ([`Self::with_validator`]).
#[derive(Clone)]
pub struct ApiKeyOptions {
    pub scheme_name: String,
    pub header_name: String,
    validator: Option<ApiKeyValidator>,
}

impl Default for ApiKeyOptions {
    fn default() -> Self {
        Self {
            scheme_name: API_KEY_SCHEME.to_string(),
            header_name: "X-Api-Key".to_string(),
            validator: None,
        }
    }
}

/// Compares two byte slices in constant time with respect to their contents when lengths match.
///
/// Use this inside [`ApiKeyOptions::with_validator`] validators (or compare fixed-length cryptographic hashes)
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
    /// Validates the API key header with `validator`, which returns the principal for a valid
    /// key.
    ///
    /// # Security
    ///
    /// When comparing an incoming key against an in-memory secret, use [`constant_time_eq`] (or
    /// compare fixed-length cryptographic digests in constant time) instead of `==`, which
    /// short-circuits on the first mismatched byte and can leak key bytes via timing side channels.
    pub fn with_validator<F, Fut>(&mut self, validator: F) -> &mut Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<ClaimsPrincipal>> + Send + 'static,
    {
        self.validator = Some(Arc::new(move |key| Box::pin(validator(key.to_string()))));
        self
    }

    /// Reads the key from `header_name` (default `X-Api-Key`).
    pub fn with_header(&mut self, header_name: impl Into<String>) -> &mut Self {
        self.header_name = header_name.into();
        self
    }

    /// Names the scheme (default `"ApiKey"`).
    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
        self
    }

    /// Checks the options. `add_api_key` runs this when the application is built.
    pub fn validate(&self) -> Result<(), String> {
        if self.scheme_name.trim().is_empty() {
            return Err("API key scheme name must not be empty".to_string());
        }
        if self.header_name.trim().is_empty()
            || http::HeaderName::from_bytes(self.header_name.as_bytes()).is_err()
        {
            return Err(format!(
                "API key header name {:?} is invalid",
                self.header_name
            ));
        }
        if self.validator.is_none() {
            return Err("API key authentication needs with_validator(...)".to_string());
        }
        Ok(())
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
    /// Creates the handler, or the reason the options are invalid.
    pub fn new(options: ApiKeyOptions) -> Result<Self, String> {
        options.validate()?;
        Ok(Self { options })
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
            let Some(validator) = &self.options.validator else {
                return AuthenticationResult::NoResult;
            };
            match validator(&key).await {
                Some(principal) => {
                    AuthenticationResult::success_for(principal, &self.options.scheme_name)
                }
                None => AuthenticationResult::fail("invalid API key"),
            }
        })
    }
}
