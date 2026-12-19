use std::fmt::Write as _;
use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use http::{HeaderValue, StatusCode, header};
use rustnx_web::{
    Antiforgery, AntiforgeryTokenOptions, RequestContext, Results, WebError, WebResponse, WebResult,
};

use crate::claims::{AuthContextExt, ClaimsPrincipal};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default login path browser schemes redirect to on challenge.
pub const DEFAULT_LOGIN_PATH: &str = "/login";

/// Default path browser schemes redirect to on forbid.
pub const DEFAULT_ACCESS_DENIED_PATH: &str = "/access-denied";

/// Default query parameter carrying the return URL on browser redirects.
pub const DEFAULT_RETURN_URL_PARAMETER: &str = "ReturnUrl";

/// Boxed future returned by [`AuthenticationHandler::authenticate`].
pub type AuthFuture<'a> = Pin<Box<dyn Future<Output = AuthenticationResult> + Send + 'a>>;

/// Boxed future returned by handler lifecycle operations (`challenge`, `forbid`, `sign_in`,
/// `sign_out`).
pub type AuthResponseFuture<'a> = Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send + 'a>>;

/// Boxed future returned by [`AuthenticationHandler::handle_request`]: `Some(response)` ends the
/// request with that response, `None` lets it continue down the pipeline.
pub type HandleRequestFuture<'a> =
    Pin<Box<dyn Future<Output = WebResult<Option<WebResponse>>> + Send + 'a>>;

/// Result of attempting to authenticate an incoming request (ASP.NET Core's
/// `AuthenticateResult`).
#[derive(Debug, Clone)]
pub enum AuthenticationResult {
    /// Credentials were present and valid.
    Success(AuthenticationTicket),
    /// No credentials for this scheme were present on the request.
    NoResult,
    /// Credentials were present but invalid.
    Fail {
        /// Why authentication failed.
        message: String,
        /// Properties recovered before the failure (for example a remote handler's return URL).
        properties: Option<AuthenticationProperties>,
    },
}

impl AuthenticationResult {
    /// Succeeds with `ticket`.
    pub fn success(ticket: AuthenticationTicket) -> Self {
        Self::Success(ticket)
    }

    /// Succeeds with a ticket for `principal` issued by `scheme`, with empty properties.
    pub fn success_for(principal: ClaimsPrincipal, scheme: impl Into<String>) -> Self {
        Self::Success(AuthenticationTicket::new(
            principal,
            AuthenticationProperties::default(),
            scheme,
        ))
    }

    /// Fails with `message`.
    pub fn fail(message: impl Into<String>) -> Self {
        Self::Fail {
            message: message.into(),
            properties: None,
        }
    }

    /// Fails with `message`, keeping `properties`.
    pub fn fail_with_properties(
        message: impl Into<String>,
        properties: AuthenticationProperties,
    ) -> Self {
        Self::Fail {
            message: message.into(),
            properties: Some(properties),
        }
    }

    /// Whether authentication succeeded.
    pub fn succeeded(&self) -> bool {
        matches!(self, Self::Success(_))
    }

    /// Whether the scheme found no credentials.
    pub fn is_none(&self) -> bool {
        matches!(self, Self::NoResult)
    }

    /// The ticket, on success.
    pub fn ticket(&self) -> Option<&AuthenticationTicket> {
        match self {
            Self::Success(ticket) => Some(ticket),
            _ => None,
        }
    }

    /// The principal, on success.
    pub fn principal(&self) -> Option<&ClaimsPrincipal> {
        self.ticket().map(|ticket| &ticket.principal)
    }

    /// The ticket's properties on success, or the failure's properties if any.
    pub fn properties(&self) -> Option<&AuthenticationProperties> {
        match self {
            Self::Success(ticket) => Some(&ticket.properties),
            Self::Fail { properties, .. } => properties.as_ref(),
            Self::NoResult => None,
        }
    }

    /// The failure message, on failure.
    pub fn failure(&self) -> Option<&str> {
        match self {
            Self::Fail { message, .. } => Some(message),
            _ => None,
        }
    }
}

/// Authenticates an incoming [`RequestContext`] for a named scheme (e.g. `"Bearer"`, `"ApiKey"`).
pub trait AuthenticationHandler: Send + Sync {
    /// Unique scheme name.
    fn name(&self) -> &str;

    /// Attempts to authenticate the request.
    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_>;

    /// Whether this scheme is interactive/browser-oriented.
    ///
    /// Browser schemes redirect (`302`) to [`Self::login_path`] on challenge and to
    /// [`Self::access_denied_path`] on forbid. Other schemes return Problem Details: `401` with
    /// `WWW-Authenticate`, or `403`.
    fn is_browser_scheme(&self) -> bool {
        false
    }

    /// Where a browser challenge redirects to.
    fn login_path(&self) -> &str {
        DEFAULT_LOGIN_PATH
    }

    /// Where a browser forbid redirects to.
    fn access_denied_path(&self) -> &str {
        DEFAULT_ACCESS_DENIED_PATH
    }

    /// Query parameter that carries the return URL on browser redirects.
    fn return_url_parameter(&self) -> &str {
        DEFAULT_RETURN_URL_PARAMETER
    }

    /// Whether [`Self::handle_request`] should run on every request (ASP.NET Core's
    /// `IAuthenticationRequestHandler`). Remote schemes such as OpenID Connect use it to answer
    /// their callback path.
    fn handles_requests(&self) -> bool {
        false
    }

    /// Gives the scheme a chance to answer the request before authentication runs. Only called
    /// when [`Self::handles_requests`] returns `true`. Return `Some(response)` to end the request.
    fn handle_request<'a>(&'a self, context: &'a RequestContext) -> HandleRequestFuture<'a> {
        let _ = context;
        Box::pin(ready(Ok(None)))
    }

    /// Challenges the request (typically an unauthenticated request to a protected endpoint).
    ///
    /// Browser schemes redirect to [`Self::login_path`] with the return URL
    /// ([`AuthenticationProperties::redirect_uri`], or the current URL). Other schemes return
    /// `401` Problem Details plus `WWW-Authenticate`.
    fn challenge<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let response = if self.is_browser_scheme() {
            browser_redirect_response(
                context,
                properties,
                self.login_path(),
                self.return_url_parameter(),
            )
        } else {
            challenge_failure_response(self.name())
        };
        Box::pin(ready(Ok(response)))
    }

    /// Forbids the request (an authenticated request that failed authorization).
    ///
    /// Browser schemes redirect to [`Self::access_denied_path`] with the return URL. Other
    /// schemes return `403` Problem Details. `WWW-Authenticate` is not sent: it only applies to
    /// `401` (RFC 9110 §11.6.1).
    fn forbid<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let response = if self.is_browser_scheme() {
            browser_redirect_response(
                context,
                properties,
                self.access_denied_path(),
                self.return_url_parameter(),
            )
        } else {
            forbid_failure_response()
        };
        Box::pin(ready(Ok(response)))
    }

    /// Signs a principal in for this scheme (for example, by writing an authentication cookie
    /// via [`RequestContext::on_starting`]).
    ///
    /// Schemes that cannot sign in (such as bearer tokens) keep the default, which fails.
    fn sign_in<'a>(
        &'a self,
        context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        let _ = (context, ticket);
        Box::pin(ready(Err(unsupported(self.name(), "sign_in"))))
    }

    /// Signs the current principal out for this scheme.
    ///
    /// Schemes that cannot sign out keep the default, which fails.
    fn sign_out<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let _ = (context, properties);
        Box::pin(ready(Err(unsupported(self.name(), "sign_out"))))
    }
}

/// Per-request cache of authentication results, keyed by scheme name.
///
/// ASP.NET Core handlers are created per request and remember their `AuthenticateAsync` result;
/// RustNX handlers are shared, so the result is kept on the request instead. This stops a scheme
/// from running twice when the middleware and an authorization policy both ask for it.
#[derive(Default)]
struct AuthenticateResultCache(Mutex<Vec<(String, AuthenticationResult)>>);

impl AuthenticateResultCache {
    fn get(&self, scheme: &str) -> Option<AuthenticationResult> {
        let entries = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        entries
            .iter()
            .find(|(name, _)| name == scheme)
            .map(|(_, result)| result.clone())
    }

    fn store(&self, scheme: &str, result: &AuthenticationResult) {
        let mut entries = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        match entries.iter_mut().find(|(name, _)| name == scheme) {
            Some((_, cached)) => *cached = result.clone(),
            None => entries.push((scheme.to_string(), result.clone())),
        }
    }

    fn forget(&self, scheme: &str) {
        let mut entries = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        entries.retain(|(name, _)| name != scheme);
    }
}

/// Runs `handler.authenticate` at most once per request; later calls reuse the result.
async fn authenticate_cached(
    context: &RequestContext,
    handler: &Arc<dyn AuthenticationHandler>,
) -> AuthenticationResult {
    let scheme = handler.name();
    let cache = match context.get_typed_item::<AuthenticateResultCache>() {
        Some(cache) => cache,
        None => {
            context.insert_typed_item(AuthenticateResultCache::default());
            match context.get_typed_item::<AuthenticateResultCache>() {
                Some(cache) => cache,
                None => return handler.authenticate(context).await,
            }
        }
    };
    if let Some(result) = cache.get(scheme) {
        return result;
    }
    let result = handler.authenticate(context).await;
    cache.store(scheme, &result);
    result
}

/// Drops a cached result after sign-in/sign-out changes what the scheme would return.
/// The result `scheme` already produced for this request, if it ran.
pub(crate) fn cached_authenticate_result(
    context: &RequestContext,
    scheme: &str,
) -> Option<AuthenticationResult> {
    context
        .get_typed_item::<AuthenticateResultCache>()
        .and_then(|cache| cache.get(scheme))
}

fn forget_cached_result(context: &RequestContext, scheme: &str) {
    if let Some(cache) = context.get_typed_item::<AuthenticateResultCache>() {
        cache.forget(scheme);
    }
}

fn unsupported(scheme: &str, operation: &str) -> WebError {
    WebError::Internal(format!(
        "authentication scheme '{scheme}' does not support {operation}"
    ))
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

/// Coordinates registered [`AuthenticationHandler`] schemes (ASP.NET Core's
/// `IAuthenticationService` plus its scheme provider).
///
/// Default schemes fall back like ASP.NET Core's `AuthenticationOptions`: forbid falls back to
/// the challenge default, sign-out to the sign-in default, and every operation to the overall
/// default scheme.
#[derive(Clone)]
pub struct AuthenticationService {
    default_scheme: Option<String>,
    default_authenticate_scheme: Option<String>,
    default_challenge_scheme: Option<String>,
    default_forbid_scheme: Option<String>,
    default_sign_in_scheme: Option<String>,
    default_sign_out_scheme: Option<String>,
    require_authenticated_sign_in: bool,
    rotate_antiforgery: bool,
    handlers: Vec<Arc<dyn AuthenticationHandler>>,
    request_handlers: Vec<Arc<dyn AuthenticationHandler>>,
}

impl Default for AuthenticationService {
    fn default() -> Self {
        Self::new(None, Vec::new())
    }
}

impl AuthenticationService {
    pub fn new(
        default_scheme: Option<String>,
        handlers: Vec<Arc<dyn AuthenticationHandler>>,
    ) -> Self {
        let request_handlers = handlers
            .iter()
            .filter(|handler| handler.handles_requests())
            .cloned()
            .collect();
        Self {
            default_scheme,
            default_authenticate_scheme: None,
            default_challenge_scheme: None,
            default_forbid_scheme: None,
            default_sign_in_scheme: None,
            default_sign_out_scheme: None,
            require_authenticated_sign_in: true,
            rotate_antiforgery: true,
            handlers,
            request_handlers,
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

    /// Whether [`Self::sign_in`] rejects unauthenticated principals (default `true`, like
    /// ASP.NET Core's `RequireAuthenticatedSignIn`).
    pub fn with_require_authenticated_sign_in(mut self, require: bool) -> Self {
        self.require_authenticated_sign_in = require;
        self
    }

    /// Whether a successful `sign_in` / `sign_out` rotates the antiforgery tokens when an
    /// [`Antiforgery`] service is registered (default `true`). Rotating stops a token issued
    /// before login (or to another user) from being replayed after it.
    pub fn with_rotate_antiforgery(mut self, rotate: bool) -> Self {
        self.rotate_antiforgery = rotate;
        self
    }

    /// Returns the overall default scheme name.
    pub fn default_scheme(&self) -> Option<&str> {
        self.default_scheme.as_deref()
    }

    /// Default authentication scheme, falling back to [`Self::default_scheme`].
    pub fn default_authenticate_scheme(&self) -> Option<&str> {
        self.default_authenticate_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Default challenge scheme, falling back to [`Self::default_scheme`].
    pub fn default_challenge_scheme(&self) -> Option<&str> {
        self.default_challenge_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Default forbid scheme, falling back to [`Self::default_challenge_scheme`].
    pub fn default_forbid_scheme(&self) -> Option<&str> {
        self.default_forbid_scheme
            .as_deref()
            .or_else(|| self.default_challenge_scheme())
    }

    /// Default sign-in scheme, falling back to [`Self::default_scheme`].
    pub fn default_sign_in_scheme(&self) -> Option<&str> {
        self.default_sign_in_scheme
            .as_deref()
            .or_else(|| self.default_scheme())
    }

    /// Default sign-out scheme, falling back to [`Self::default_sign_in_scheme`].
    pub fn default_sign_out_scheme(&self) -> Option<&str> {
        self.default_sign_out_scheme
            .as_deref()
            .or_else(|| self.default_sign_in_scheme())
    }

    /// Whether [`Self::sign_in`] rejects unauthenticated principals.
    pub fn require_authenticated_sign_in(&self) -> bool {
        self.require_authenticated_sign_in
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

    /// Schemes whose [`AuthenticationHandler::handle_request`] runs on every request.
    pub fn request_handlers(&self) -> impl Iterator<Item = &Arc<dyn AuthenticationHandler>> {
        self.request_handlers.iter()
    }

    /// Validates scheme names and default schemes.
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
                &self.default_authenticate_scheme,
            ),
            (
                AuthenticationOperation::Challenge,
                &self.default_challenge_scheme,
            ),
            (AuthenticationOperation::Forbid, &self.default_forbid_scheme),
            (
                AuthenticationOperation::SignIn,
                &self.default_sign_in_scheme,
            ),
            (
                AuthenticationOperation::SignOut,
                &self.default_sign_out_scheme,
            ),
        ] {
            if let Some(name) = scheme.as_deref()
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

    /// Authenticates with the default authenticate scheme only, as ASP.NET Core's
    /// authentication middleware does. Returns [`AuthenticationResult::NoResult`] when no
    /// default is configured; other schemes run only when asked for, for example through an
    /// authorization policy's authentication schemes.
    pub async fn authenticate(&self, context: &RequestContext) -> AuthenticationResult {
        match self
            .default_authenticate_scheme()
            .and_then(|name| self.scheme(name))
        {
            Some(handler) => authenticate_cached(context, handler).await,
            None => AuthenticationResult::NoResult,
        }
    }

    /// Authenticates using a specific scheme, or the default authenticate scheme when `scheme`
    /// is `None`.
    pub async fn authenticate_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
    ) -> WebResult<AuthenticationResult> {
        let handler = self.resolve_handler(scheme, AuthenticationOperation::Authenticate)?;
        Ok(authenticate_cached(context, handler).await)
    }

    /// Authenticates with each of `schemes` and merges the successful principals into one, in
    /// order (ASP.NET Core's policy evaluator). Returns `None` when no scheme succeeded.
    pub async fn authenticate_schemes<S: AsRef<str>>(
        &self,
        context: &RequestContext,
        schemes: &[S],
    ) -> WebResult<Option<ClaimsPrincipal>> {
        let mut merged: Option<ClaimsPrincipal> = None;
        for scheme in schemes {
            let result = self
                .authenticate_with_scheme(context, Some(scheme.as_ref()))
                .await?;
            if let AuthenticationResult::Success(ticket) = result {
                match merged.as_mut() {
                    Some(principal) => principal.claims.extend(ticket.principal.claims),
                    None => merged = Some(ticket.principal),
                }
            }
        }
        Ok(merged)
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

    /// Challenges with every scheme in `schemes`. The first scheme's response is returned with
    /// the other schemes' `WWW-Authenticate` values appended.
    pub async fn challenge_schemes<S: AsRef<str>>(
        &self,
        context: &RequestContext,
        schemes: &[S],
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let mut combined: Option<WebResponse> = None;
        for scheme in schemes {
            let response = self
                .challenge_with_scheme(context, Some(scheme.as_ref()), properties)
                .await?;
            match combined.as_mut() {
                Some(first) => {
                    for value in response.headers().get_all(header::WWW_AUTHENTICATE) {
                        first
                            .headers_mut()
                            .append(header::WWW_AUTHENTICATE, value.clone());
                    }
                }
                None => combined = Some(response),
            }
        }
        match combined {
            Some(response) => Ok(response),
            None => self.challenge(context, properties).await,
        }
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

    /// Forbids with every scheme in `schemes`, returning the first scheme's response.
    pub async fn forbid_schemes<S: AsRef<str>>(
        &self,
        context: &RequestContext,
        schemes: &[S],
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let mut first: Option<WebResponse> = None;
        for scheme in schemes {
            let response = self
                .forbid_with_scheme(context, Some(scheme.as_ref()), properties)
                .await?;
            first.get_or_insert(response);
        }
        match first {
            Some(response) => Ok(response),
            None => self.forbid(context, properties).await,
        }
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
    ///
    /// Fails when the principal is not authenticated (unless
    /// [`Self::with_require_authenticated_sign_in`] turned that off) or the scheme cannot sign
    /// in.
    pub async fn sign_in_with_scheme(
        &self,
        context: &RequestContext,
        scheme: Option<&str>,
        mut ticket: AuthenticationTicket,
    ) -> WebResult<WebResponse> {
        if self.require_authenticated_sign_in && !ticket.principal.is_authenticated {
            return Err(WebError::Internal(
                "sign_in requires an authenticated principal \
                 (see with_require_authenticated_sign_in)"
                    .to_string(),
            ));
        }
        let handler = self.resolve_handler(scheme, AuthenticationOperation::SignIn)?;
        if ticket.authentication_scheme.is_none() {
            ticket.authentication_scheme = Some(handler.name().to_string());
        }
        forget_cached_result(context, handler.name());
        let response = handler.sign_in(context, &ticket).await?;
        self.rotate_antiforgery_tokens(context, Some(&ticket.principal))?;
        Ok(response)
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
        forget_cached_result(context, handler.name());
        let response = handler.sign_out(context, properties).await?;
        self.rotate_antiforgery_tokens(context, None)?;
        Ok(response)
    }

    /// Issues a fresh antiforgery cookie and request token for the user who is now signed in
    /// (`Some`) or for an anonymous user (`None`). The tokens are available to the endpoint via
    /// `Antiforgery::issued_tokens` / `get_and_store_tokens`.
    fn rotate_antiforgery_tokens(
        &self,
        context: &RequestContext,
        principal: Option<&ClaimsPrincipal>,
    ) -> WebResult<()> {
        if !self.rotate_antiforgery {
            return Ok(());
        }
        let Some(antiforgery) = context.services().get_optional::<Antiforgery>()? else {
            return Ok(());
        };
        let mut options = AntiforgeryTokenOptions::default();
        options.rotate = true;
        match principal {
            // Resolve the binding as the new user: the session resolver reads the request's
            // user, which sign-in does not change.
            Some(principal) => {
                let previous = context.user();
                context.set_user(principal.clone());
                let result = antiforgery.get_and_store_tokens_with(context, options);
                context.set_user(previous);
                result?;
            }
            None => {
                options.session_token = Some(None);
                antiforgery.get_and_store_tokens_with(context, options)?;
            }
        }
        Ok(())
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

/// `302` to `path` with the return URL (the properties' redirect URI, or the current request's
/// path and query) in `parameter`, like ASP.NET Core's cookie handler.
fn browser_redirect_response(
    context: &RequestContext,
    properties: &AuthenticationProperties,
    path: &str,
    parameter: &str,
) -> WebResponse {
    let location = redirect_location(context, properties, path, parameter);
    redirect_response(StatusCode::FOUND, &location, path)
}

/// `path?parameter=<escaped return URL>`. The return URL is the properties' redirect URI, or
/// the current request's path and query.
pub(crate) fn redirect_location(
    context: &RequestContext,
    properties: &AuthenticationProperties,
    path: &str,
    parameter: &str,
) -> String {
    let return_url = properties
        .redirect_uri
        .as_deref()
        .filter(|uri| !uri.is_empty())
        .unwrap_or_else(|| {
            context
                .uri()
                .path_and_query()
                .map_or("/", |value| value.as_str())
        });

    let mut location = String::with_capacity(path.len() + parameter.len() + return_url.len() * 3);
    location.push_str(path);
    location.push(if path.contains('?') { '&' } else { '?' });
    location.push_str(parameter);
    location.push('=');
    escape_data_string(&mut location, return_url);
    location
}

/// A response with `status` and `Location: location` (falling back to `fallback`, then the
/// default login path, if `location` is not a valid header value).
pub(crate) fn redirect_response(status: StatusCode, location: &str, fallback: &str) -> WebResponse {
    let location = HeaderValue::from_str(location)
        .or_else(|_| HeaderValue::from_str(fallback))
        .unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_LOGIN_PATH));
    let mut response = Results::status(status);
    response.headers_mut().insert(header::LOCATION, location);
    response
}

/// Whether `url` is a local, host-relative URL that is safe to redirect to (ASP.NET Core's
/// `IsLocalUrl`): it starts with a single `/`, not `//` or `/\`, and has no control characters.
/// Absolute URLs such as `https://evil.example` are rejected.
pub fn is_local_url(url: &str) -> bool {
    let bytes = url.as_bytes();
    match bytes {
        [b'/'] => true,
        [b'/', b'/' | b'\\', ..] => false,
        [b'/', rest @ ..] => !rest.iter().any(u8::is_ascii_control),
        _ => false,
    }
}

/// Percent-encodes everything but RFC 3986 unreserved characters (.NET `Uri.EscapeDataString`).
pub(crate) fn escape_data_string(out: &mut String, value: &str) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

pub(crate) fn challenge_failure_response(scheme: &str) -> WebResponse {
    let mut response = Results::problem(
        StatusCode::UNAUTHORIZED,
        "Unauthorized",
        "Authentication is required to access this resource.",
    );
    if let Ok(value) = HeaderValue::from_str(scheme) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

pub(crate) fn forbid_failure_response() -> WebResponse {
    Results::problem(
        StatusCode::FORBIDDEN,
        "Forbidden",
        "You do not have permission to access this resource.",
    )
}
