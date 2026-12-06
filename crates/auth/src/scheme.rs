use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rustnx_web::RequestContext;

use crate::claims::ClaimsPrincipal;

/// Boxed future returned by [`AuthenticationHandler::authenticate`].
pub type AuthFuture<'a> = Pin<Box<dyn Future<Output = AuthenticationResult> + Send + 'a>>;

/// Result of attempting to authenticate an incoming request.
#[derive(Debug, Clone)]
pub enum AuthenticationResult {
    /// Credentials were present and valid.
    Success(ClaimsPrincipal),
    /// No credentials for this scheme were present on the request.
    NoResult,
    /// Credentials were present but invalid.
    Fail(String),
}

/// Authenticates an incoming [`RequestContext`] for a named scheme (e.g. `"Bearer"`, `"ApiKey"`).
pub trait AuthenticationHandler: Send + Sync {
    /// Unique scheme name.
    fn name(&self) -> &str;

    /// Attempts to authenticate the request.
    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_>;
}

/// Coordinates registered [`AuthenticationHandler`] schemes during `use_authentication`.
#[derive(Clone, Default)]
pub struct AuthenticationService {
    default_scheme: Option<String>,
    handlers: Vec<Arc<dyn AuthenticationHandler>>,
}

impl AuthenticationService {
    pub fn new(
        default_scheme: Option<String>,
        handlers: Vec<Arc<dyn AuthenticationHandler>>,
    ) -> Self {
        Self {
            default_scheme,
            handlers,
        }
    }

    /// Returns the default challenge scheme name (e.g. `"Bearer"`).
    pub fn default_scheme(&self) -> Option<&str> {
        self.default_scheme.as_deref()
    }

    /// Runs registered authentication handlers and returns the first `Success` or `Fail`.
    pub async fn authenticate(&self, context: &RequestContext) -> AuthenticationResult {
        if let Some(default_name) = &self.default_scheme
            && let Some(handler) = self.handlers.iter().find(|h| h.name() == default_name)
        {
            let res = handler.authenticate(context).await;
            if !matches!(res, AuthenticationResult::NoResult) {
                return res;
            }
        }

        for handler in &self.handlers {
            if self.default_scheme.as_deref() == Some(handler.name()) {
                continue;
            }
            let res = handler.authenticate(context).await;
            if !matches!(res, AuthenticationResult::NoResult) {
                return res;
            }
        }

        AuthenticationResult::NoResult
    }
}
