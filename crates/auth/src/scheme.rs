use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::{HeaderValue, StatusCode, header};
use rustnx_web::{RequestContext, Results, WebError, WebResponse, WebResult};

use crate::claims::ClaimsPrincipal;
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default login path used by browser schemes when no redirect URI is supplied.
pub const DEFAULT_LOGIN_PATH: &str = "/login";

/// Boxed future returned by [`AuthenticationHandler::authenticate`].
pub type AuthFuture<'a> = Pin<Box<dyn Future<Output = AuthenticationResult> + Send + 'a>>;

/// Boxed future returned by handler lifecycle operations (`challenge`, `forbid`, `sign_in`,
/// `sign_out`).
pub type AuthResponseFuture<'a> = Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send + 'a>>;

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

    /// Whether this scheme is interactive/browser-oriented.
    ///
    /// Browser schemes default to a `302` redirect to the login path (or
    /// [`AuthenticationProperties::redirect_uri`]) for challenge and forbid responses. Other
    /// schemes default to Problem Details with a `WWW-Authenticate` header.
    fn is_browser_scheme(&self) -> bool {
        false
    }

    /// Challenges the request (typically an unauthenticated request to a protected endpoint).
    ///
    /// The default response is a `302` redirect for browser schemes and `401` Problem Details
    /// plus `WWW-Authenticate` otherwise.
    fn challenge<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let _ = context;
        let response = if self.is_browser_scheme() {
            browser_redirect_response(properties)
        } else {
            challenge_failure_response(self.name())
        };
        Box::pin(std::future::ready(Ok(response)))
    }

    /// Forbids the request (an authenticated request that failed authorization).
    ///
    /// The default response is a `302` redirect for browser schemes and `403` Problem Details
    /// otherwise. `WWW-Authenticate` is not sent: it only applies to `401` (RFC 9110 §11.6.1).
    fn forbid<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let _ = context;
        let response = if self.is_browser_scheme() {
            browser_redirect_response(properties)
        } else {
            forbid_failure_response()
        };
        Box::pin(std::future::ready(Ok(response)))
    }

    /// Signs a principal in for this scheme (for example, by writing an authentication cookie
    /// via [`RequestContext::on_starting`]).
    fn sign_in<'a>(
        &'a self,
        context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        let _ = (context, ticket);
        Box::pin(std::future::ready(Ok(Results::ok())))
    }

    /// Signs the current principal out for this scheme.
    fn sign_out<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let _ = (context, properties);
        Box::pin(std::future::ready(Ok(Results::ok())))
    }
}

/// Authentication lifecycle operations with independent default schemes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthenticationOperation {
    Authenticate,
    Challenge,
    Forbid,
    SignIn,
    SignOut,
}

impl AuthenticationOperation {
    fn label(self) -> &'static str {
        match self {
            Self::Authenticate => "authenticate",
            Self::Challenge => "challenge",
            Self::Forbid => "forbid",
            Self::SignIn => "sign_in",
            Self::SignOut => "sign_out",
        }
    }
}

/// Coordinates registered [`AuthenticationHandler`] schemes.
#[derive(Clone, Default)]
pub struct AuthenticationService {
    default_scheme: Option<String>,
    default_authenticate_scheme: Option<String>,
    default_challenge_scheme: Option<String>,
    default_forbid_scheme: Option<String>,
    default_sign_in_scheme: Option<String>,
    default_sign_out_scheme: Option<String>,
    handlers: Vec<Arc<dyn AuthenticationHandler>>,
}

impl AuthenticationService {
    pub fn new(
        default_scheme: Option<String>,
        handlers: Vec<Arc<dyn AuthenticationHandler>>,
    ) -> Self {
        Self {
            default_scheme,
            default_authenticate_scheme: None,
            default_challenge_scheme: None,
            default_forbid_scheme: None,
            default_sign_in_scheme: None,
            default_sign_out_scheme: None,
            handlers,
        }
    }

    /// Overrides the default scheme used for authentication.
    pub fn with_default_authenticate_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.default_authenticate_scheme = Some(scheme.into());
        self
    }

    /// Overrides the default scheme used for challenges.
    pub fn with_default_challenge_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.default_challenge_scheme = Some(scheme.into());
        self
    }

    /// Overrides the default scheme used for forbids.
    pub fn with_default_forbid_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.default_forbid_scheme = Some(scheme.into());
        self
    }

    /// Overrides the default scheme used for sign-in.
    pub fn with_default_sign_in_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.default_sign_in_scheme = Some(scheme.into());
        self
    }

    /// Overrides the default scheme used for sign-out.
    pub fn with_default_sign_out_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.default_sign_out_scheme = Some(scheme.into());
        self
    }

    /// Returns the overall default scheme name.
    pub fn default_scheme(&self) -> Option<&str> {
        self.default_scheme.as_deref()
    }

    /// Returns the default authentication scheme (falling back to [`Self::default_scheme`]).
    pub fn default_authenticate_scheme(&self) -> Option<&str> {
        self.default_authenticate_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Returns the default challenge scheme (falling back to [`Self::default_scheme`]).
    pub fn default_challenge_scheme(&self) -> Option<&str> {
        self.default_challenge_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Returns the default forbid scheme (falling back to [`Self::default_scheme`]).
    pub fn default_forbid_scheme(&self) -> Option<&str> {
        self.default_forbid_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Returns the default sign-in scheme (falling back to [`Self::default_scheme`]).
    pub fn default_sign_in_scheme(&self) -> Option<&str> {
        self.default_sign_in_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Returns the default sign-out scheme (falling back to [`Self::default_scheme`]).
    pub fn default_sign_out_scheme(&self) -> Option<&str> {
        self.default_sign_out_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Looks up a registered scheme by name (ASCII case-insensitive).
    pub fn scheme(&self, name: &str) -> Option<&Arc<dyn AuthenticationHandler>> {
        self.handlers
            .iter()
            .find(|handler| handler.name().eq_ignore_ascii_case(name))
    }

    /// Iterates over the registered scheme names in registration order.
    pub fn schemes(&self) -> impl Iterator<Item = &str> {
        self.handlers.iter().map(|handler| handler.name())
    }

    /// Validates scheme names and per-operation defaults.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen: Vec<&str> = Vec::with_capacity(self.handlers.len());
        for handler in &self.handlers {
            let name = handler.name();
            if name.trim().is_empty() {
                return Err("authentication scheme name must not be empty".to_string());
            }
            if seen
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                return Err(format!("duplicate authentication scheme '{name}'"));
            }
            seen.push(name);
        }

        if let Some(name) = self.default_scheme.as_deref()
            && self.scheme(name).is_none()
        {
            return Err(format!("default scheme '{name}' is not registered"));
        }

        for (operation, scheme) in [
            (
                AuthenticationOperation::Authenticate,
                self.default_authenticate_scheme.as_deref(),
            ),
            (
                AuthenticationOperation::Challenge,
                self.default_challenge_scheme.as_deref(),
            ),
            (
                AuthenticationOperation::Forbid,
                self.default_forbid_scheme.as_deref(),
            ),
            (
                AuthenticationOperation::SignIn,
                self.default_sign_in_scheme.as_deref(),
            ),
            (
                AuthenticationOperation::SignOut,
                self.default_sign_out_scheme.as_deref(),
            ),
        ] {
            if let Some(name) = scheme
                && self.scheme(name).is_none()
            {
                return Err(format!(
                    "default {} scheme '{name}' is not registered",
                    operation.label()
                ));
            }
        }
        Ok(())
    }

    /// Runs registered authentication handlers and returns the first `Success` or `Fail`.
    ///
    /// The default authentication scheme is tried first, then the remaining schemes in
    /// registration order.
    pub async fn authenticate(&self, context: &RequestContext) -> AuthenticationResult {
        let preferred = self.default_authenticate_scheme();
        if let Some(name) = preferred
            && let Some(handler) = self.scheme(name)
        {
            let res = handler.authenticate(context).await;
            if !matches!(res, AuthenticationResult::NoResult) {
                return res;
            }
        }

        for handler in &self.handlers {
            if preferred.is_some_and(|name| name.eq_ignore_ascii_case(handler.name())) {
                continue;
            }
            let res = handler.authenticate(context).await;
            if !matches!(res, AuthenticationResult::NoResult) {
                return res;
            }
        }

        AuthenticationResult::NoResult
    }

    /// Authenticates using a specific scheme, or the default authenticate scheme when `scheme`
    /// is `None`.
    pub async fn authenticate_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
    ) -> WebResult<AuthenticationResult> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::Authenticate)?;
        Ok(handler.authenticate(context).await)
    }

    /// Challenges using the default challenge scheme.
    pub async fn challenge(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        self.challenge_with_scheme(context, None, properties).await
    }

    /// Challenges using `scheme`, or the default challenge scheme when `scheme` is `None`.
    pub async fn challenge_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::Challenge)?;
        handler.challenge(context, properties).await
    }

    /// Forbids using the default forbid scheme.
    pub async fn forbid(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        self.forbid_with_scheme(context, None, properties).await
    }

    /// Forbids using `scheme`, or the default forbid scheme when `scheme` is `None`.
    pub async fn forbid_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::Forbid)?;
        handler.forbid(context, properties).await
    }

    /// Signs a ticket in using the default sign-in scheme.
    pub async fn sign_in(
        &self,
        context: &RequestContext,
        ticket: AuthenticationTicket,
    ) -> WebResult<WebResponse> {
        self.sign_in_with_scheme(context, None, ticket).await
    }

    /// Signs a ticket in using `scheme`, or the default sign-in scheme when `scheme` is `None`.
    pub async fn sign_in_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
        mut ticket: AuthenticationTicket,
    ) -> WebResult<WebResponse> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::SignIn)?;
        if ticket.authentication_scheme.is_none() {
            ticket.authentication_scheme = Some(handler.name().to_string());
        }
        handler.sign_in(context, &ticket).await
    }

    /// Signs out using the default sign-out scheme.
    pub async fn sign_out(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        self.sign_out_with_scheme(context, None, properties).await
    }

    /// Signs out using `scheme`, or the default sign-out scheme when `scheme` is `None`.
    pub async fn sign_out_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::SignOut)?;
        handler.sign_out(context, properties).await
    }

    fn configured_default(&self, operation: AuthenticationOperation) -> Option<&str> {
        match operation {
            AuthenticationOperation::Authenticate => self.default_authenticate_scheme(),
            AuthenticationOperation::Challenge => self.default_challenge_scheme(),
            AuthenticationOperation::Forbid => self.default_forbid_scheme(),
            AuthenticationOperation::SignIn => self.default_sign_in_scheme(),
            AuthenticationOperation::SignOut => self.default_sign_out_scheme(),
        }
    }

    fn resolve_handler(
        &self,
        scheme: Option<&str>,
        operation: AuthenticationOperation,
    ) -> WebResult<&Arc<dyn AuthenticationHandler>> {
        let name = scheme
            .or_else(|| self.configured_default(operation))
            .ok_or_else(|| {
                WebError::Internal(format!(
                    "no default {} scheme is configured",
                    operation.label()
                ))
            })?;
        self.scheme(name).ok_or_else(|| {
            WebError::Internal(format!("authentication scheme '{name}' is not registered"))
        })
    }
}

fn browser_redirect_response(properties: &AuthenticationProperties) -> WebResponse {
    let location = properties
        .redirect_uri
        .as_deref()
        .filter(|uri| !uri.is_empty())
        .unwrap_or(DEFAULT_LOGIN_PATH);
    let location = HeaderValue::from_str(location)
        .unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_LOGIN_PATH));
    let mut response = Results::status(StatusCode::FOUND);
    response.headers_mut().insert(header::LOCATION, location);
    response
}

pub(crate) fn challenge_failure_response(scheme: &str) -> WebResponse {
    let mut response = Results::problem(
        StatusCode::UNAUTHORIZED,
        "Unauthorized",
        "Authentication is required to access this resource.",
    );
    attach_www_authenticate(&mut response, scheme);
    response
}

pub(crate) fn forbid_failure_response() -> WebResponse {
    Results::problem(
        StatusCode::FORBIDDEN,
        "Forbidden",
        "You do not have permission to access this resource.",
    )
}

fn attach_www_authenticate(response: &mut WebResponse, scheme: &str) {
    if let Ok(value) = HeaderValue::from_str(scheme) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
}
