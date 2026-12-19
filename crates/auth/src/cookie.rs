//! Cookie authentication (ASP.NET Core's `AddCookie`): the authentication ticket is serialized,
//! encrypted and authenticated with Data Protection, and stored in a cookie (split into chunks
//! when it is too large for one).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use http::StatusCode;
use http::header::COOKIE;
use rustnx_web::{
    CookieOptions, DataProtectionClock, DataProtectionProvider, DataProtector, RequestContext,
    Results, SameSite, WebError, WebResponse, WebResult, append_set_cookie, format_set_cookie,
    parse_cookie_values,
};
use serde::{Deserialize, Serialize};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    DEFAULT_ACCESS_DENIED_PATH, DEFAULT_LOGIN_PATH, DEFAULT_RETURN_URL_PARAMETER, is_local_url,
    redirect_location, redirect_response,
};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default cookie authentication scheme name (ASP.NET Core's `CookieAuthenticationDefaults`).
pub const COOKIE_AUTHENTICATION_SCHEME: &str = "Cookies";

/// Default name of the authentication cookie.
pub const DEFAULT_COOKIE_NAME: &str = ".RustNX.Cookies";

/// Default lifetime of an authentication ticket (14 days, as in ASP.NET Core).
pub const DEFAULT_EXPIRE_TIME_SPAN: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Default logout path; `sign_out` there redirects to a local `ReturnUrl`.
pub const DEFAULT_LOGOUT_PATH: &str = "/logout";

/// Largest `name=value` a cookie may have; browsers drop larger cookies.
pub const MAX_COOKIE_SIZE: usize = 4096;

/// Default largest `name=value` per chunk (ASP.NET Core's `ChunkingCookieManager` default).
pub const DEFAULT_CHUNK_SIZE: usize = 4050;

/// Most chunks read from a request; a larger count is treated as no cookie.
const MAX_CHUNKS: usize = 64;

const CHUNK_COUNT_PREFIX: &str = "chunks-";
const PROTECTOR_PURPOSE: &str = "RustNX.Auth.Cookies.v1";
const X_REQUESTED_WITH: &str = "X-Requested-With";

/// Boxed future returned by async cookie events.
pub type EventFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

type ValidatePrincipalEvent = Arc<
    dyn Fn(CookieValidatePrincipalContext) -> EventFuture<CookieValidatePrincipalContext>
        + Send
        + Sync,
>;
type SigningInEvent =
    Arc<dyn Fn(CookieSigningInContext) -> EventFuture<CookieSigningInContext> + Send + Sync>;
type RedirectEvent = Arc<dyn Fn(&RequestContext, &str) -> WebResponse + Send + Sync>;

/// Hooks into cookie authentication (ASP.NET Core's `CookieAuthenticationEvents`).
#[derive(Clone, Default)]
pub struct CookieAuthenticationEvents {
    validate_principal: Option<ValidatePrincipalEvent>,
    signing_in: Option<SigningInEvent>,
    redirect_to_login: Option<RedirectEvent>,
    redirect_to_access_denied: Option<RedirectEvent>,
}

impl fmt::Debug for CookieAuthenticationEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieAuthenticationEvents")
            .field("validate_principal", &self.validate_principal.is_some())
            .field("signing_in", &self.signing_in.is_some())
            .field("redirect_to_login", &self.redirect_to_login.is_some())
            .field(
                "redirect_to_access_denied",
                &self.redirect_to_access_denied.is_some(),
            )
            .finish()
    }
}

impl CookieAuthenticationEvents {
    /// Runs after a cookie's ticket was decrypted and is unexpired, on every authenticated
    /// request. Use it to re-check the user against the store (a security stamp, a disabled
    /// account): [`CookieValidatePrincipalContext::reject_principal`] signs the request out and
    /// deletes the cookie; replacing the principal with `should_renew` set rewrites the cookie.
    pub fn on_validate_principal<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(CookieValidatePrincipalContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = CookieValidatePrincipalContext> + Send + 'static,
    {
        self.validate_principal = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }

    /// Runs during `sign_in`, before the cookie is written. It may change the principal, the
    /// properties, or the cookie attributes.
    pub fn on_signing_in<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(CookieSigningInContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = CookieSigningInContext> + Send + 'static,
    {
        self.signing_in = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }

    /// Builds the challenge response from the login URL (login path plus `ReturnUrl`). The
    /// default is `302` to it, or `401` with a `Location` header for AJAX requests
    /// (`X-Requested-With: XMLHttpRequest`).
    pub fn on_redirect_to_login<F>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(&RequestContext, &str) -> WebResponse + Send + Sync + 'static,
    {
        self.redirect_to_login = Some(Arc::new(handler));
        self
    }

    /// Builds the forbid response from the access-denied URL. The default is `302` to it, or
    /// `403` with a `Location` header for AJAX requests.
    pub fn on_redirect_to_access_denied<F>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(&RequestContext, &str) -> WebResponse + Send + Sync + 'static,
    {
        self.redirect_to_access_denied = Some(Arc::new(handler));
        self
    }
}

/// State passed to [`CookieAuthenticationEvents::on_validate_principal`].
#[non_exhaustive]
pub struct CookieValidatePrincipalContext {
    /// The current request.
    pub request: RequestContext,
    /// The principal read from the cookie. Replace it to change the request's user.
    pub principal: ClaimsPrincipal,
    /// The ticket's properties.
    pub properties: AuthenticationProperties,
    should_renew: bool,
    rejected: bool,
}

impl CookieValidatePrincipalContext {
    /// Rejects the principal: the request is unauthenticated and the cookie is deleted.
    pub fn reject_principal(&mut self) {
        self.rejected = true;
    }

    /// Replaces the principal. Call [`Self::set_should_renew`] to persist it in the cookie.
    pub fn replace_principal(&mut self, principal: ClaimsPrincipal) {
        self.principal = principal;
    }

    /// Whether the cookie is re-issued with a fresh lifetime. Starts `true` when sliding
    /// expiration wants a renewal.
    pub fn should_renew(&self) -> bool {
        self.should_renew
    }

    /// Requests (or cancels) re-issuing the cookie.
    pub fn set_should_renew(&mut self, renew: bool) {
        self.should_renew = renew;
    }

    /// Whether [`Self::reject_principal`] was called.
    pub fn is_rejected(&self) -> bool {
        self.rejected
    }
}

/// State passed to [`CookieAuthenticationEvents::on_signing_in`].
#[non_exhaustive]
pub struct CookieSigningInContext {
    /// The current request.
    pub request: RequestContext,
    /// The principal being signed in.
    pub principal: ClaimsPrincipal,
    /// The ticket's properties, with `issued_utc` and `expires_utc` already filled in.
    pub properties: AuthenticationProperties,
    /// Attributes for the cookie about to be written.
    pub cookie_options: CookieOptions,
}

/// Options for [`CookieAuthenticationHandler`].
#[derive(Clone)]
#[non_exhaustive]
pub struct CookieAuthenticationOptions {
    /// Scheme name (default `"Cookies"`).
    pub scheme_name: String,
    /// Cookie name (default `.RustNX.Cookies`). A `__Host-` prefix requires `Secure`, `Path=/`
    /// and no `Domain`; `__Secure-` requires `Secure`.
    pub cookie_name: String,
    /// Cookie attributes. Defaults: `Path=/`, `HttpOnly`, `Secure`, `SameSite=Lax`.
    /// `max_age_secs` is ignored: persistent tickets set `Max-Age` from their expiry.
    pub cookie: CookieOptions,
    /// Ticket lifetime (default 14 days).
    pub expire_time_span: Duration,
    /// Re-issue the cookie with a fresh lifetime once more than half of it has passed
    /// (default `true`). A ticket with `allow_refresh == Some(false)` is never renewed.
    pub sliding_expiration: bool,
    /// Where unauthenticated browser requests are redirected (default `/login`). `sign_in` on
    /// this path redirects to a local `ReturnUrl`.
    pub login_path: String,
    /// Where `sign_out` redirects to a local `ReturnUrl` (default `/logout`).
    pub logout_path: String,
    /// Where forbidden browser requests are redirected (default `/access-denied`).
    pub access_denied_path: String,
    /// Query parameter that carries the return URL (default `ReturnUrl`).
    pub return_url_parameter: String,
    /// Largest `name=value` per cookie before the ticket is split into chunks (default 4050).
    /// `None` disables chunking: a ticket over 4096 bytes then fails `sign_in`.
    pub chunk_size: Option<usize>,
    /// Event hooks.
    pub events: CookieAuthenticationEvents,
    clock: DataProtectionClock,
}

impl Default for CookieAuthenticationOptions {
    fn default() -> Self {
        let mut cookie = CookieOptions::default();
        cookie.http_only = true;
        cookie.secure = true;
        cookie.same_site = Some(SameSite::Lax);
        Self {
            scheme_name: COOKIE_AUTHENTICATION_SCHEME.to_string(),
            cookie_name: DEFAULT_COOKIE_NAME.to_string(),
            cookie,
            expire_time_span: DEFAULT_EXPIRE_TIME_SPAN,
            sliding_expiration: true,
            login_path: DEFAULT_LOGIN_PATH.to_string(),
            logout_path: DEFAULT_LOGOUT_PATH.to_string(),
            access_denied_path: DEFAULT_ACCESS_DENIED_PATH.to_string(),
            return_url_parameter: DEFAULT_RETURN_URL_PARAMETER.to_string(),
            chunk_size: Some(DEFAULT_CHUNK_SIZE),
            events: CookieAuthenticationEvents::default(),
            clock: Arc::new(SystemTime::now),
        }
    }
}

impl fmt::Debug for CookieAuthenticationOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieAuthenticationOptions")
            .field("scheme_name", &self.scheme_name)
            .field("cookie_name", &self.cookie_name)
            .field("cookie", &self.cookie)
            .field("expire_time_span", &self.expire_time_span)
            .field("sliding_expiration", &self.sliding_expiration)
            .field("login_path", &self.login_path)
            .field("logout_path", &self.logout_path)
            .field("access_denied_path", &self.access_denied_path)
            .field("return_url_parameter", &self.return_url_parameter)
            .field("chunk_size", &self.chunk_size)
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

impl CookieAuthenticationOptions {
    /// Creates the default options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the scheme name.
    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
        self
    }

    /// Sets the cookie name.
    pub fn with_cookie_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.cookie_name = name.into();
        self
    }

    /// Sets the ticket lifetime.
    pub fn with_expire_time_span(&mut self, span: Duration) -> &mut Self {
        self.expire_time_span = span;
        self
    }

    /// Enables or disables sliding expiration.
    pub fn with_sliding_expiration(&mut self, enabled: bool) -> &mut Self {
        self.sliding_expiration = enabled;
        self
    }

    /// Sets the login path.
    pub fn with_login_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.login_path = path.into();
        self
    }

    /// Sets the logout path.
    pub fn with_logout_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.logout_path = path.into();
        self
    }

    /// Sets the access-denied path.
    pub fn with_access_denied_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.access_denied_path = path.into();
        self
    }

    /// Sets the chunk size; `None` disables chunking.
    pub fn with_chunk_size(&mut self, chunk_size: Option<usize>) -> &mut Self {
        self.chunk_size = chunk_size;
        self
    }

    /// Replaces the clock used for issue, expiry and sliding decisions (for tests).
    pub fn with_clock<F>(&mut self, clock: F) -> &mut Self
    where
        F: Fn() -> SystemTime + Send + Sync + 'static,
    {
        self.clock = Arc::new(clock);
        self
    }

    /// Checks the options for values browsers reject or that weaken the cookie.
    pub fn validate(&self) -> Result<(), String> {
        if self.scheme_name.trim().is_empty() {
            return Err("cookie authentication scheme name must not be empty".to_string());
        }
        if self.cookie_name.is_empty()
            || !self
                .cookie_name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b))
        {
            return Err(format!(
                "cookie name '{}' is not a valid cookie token",
                self.cookie_name
            ));
        }
        if self.expire_time_span.is_zero() {
            return Err("cookie expire_time_span must be greater than zero".to_string());
        }
        let cookie = &self.cookie;
        if self.cookie_name.starts_with("__Host-")
            && (!cookie.secure || cookie.path != "/" || cookie.domain.is_some())
        {
            return Err(format!(
                "cookie '{}' uses the __Host- prefix, which requires Secure, Path=/ and no Domain",
                self.cookie_name
            ));
        }
        if self.cookie_name.starts_with("__Secure-") && !cookie.secure {
            return Err(format!(
                "cookie '{}' uses the __Secure- prefix, which requires Secure",
                self.cookie_name
            ));
        }
        if cookie.same_site == Some(SameSite::None) && !cookie.secure {
            return Err("SameSite=None cookies must be Secure".to_string());
        }
        for (label, path) in [
            ("login_path", &self.login_path),
            ("logout_path", &self.logout_path),
            ("access_denied_path", &self.access_denied_path),
        ] {
            if !is_local_url(path) {
                return Err(format!("cookie {label} '{path}' must be a local path"));
            }
        }
        if let Some(chunk_size) = self.chunk_size {
            // Room for the chunk name (`<name>C<nn>=`) plus some payload.
            let minimum = self.cookie_name.len() + 8 + 64;
            if chunk_size < minimum || chunk_size > MAX_COOKIE_SIZE {
                return Err(format!(
                    "cookie chunk_size must be between {minimum} and {MAX_COOKIE_SIZE} bytes"
                ));
            }
        }
        Ok(())
    }

    fn now(&self) -> SystemTime {
        (self.clock)()
    }
}

/// Authenticates requests from an encrypted ticket cookie and writes or deletes that cookie on
/// sign-in and sign-out.
pub struct CookieAuthenticationHandler {
    options: CookieAuthenticationOptions,
    protector: DataProtector,
}

impl CookieAuthenticationHandler {
    /// Validates `options` and creates a handler whose protector is isolated by scheme name.
    pub fn new(
        options: CookieAuthenticationOptions,
        provider: &DataProtectionProvider,
    ) -> Result<Self, String> {
        options.validate()?;
        let protector = provider
            .create_protector(PROTECTOR_PURPOSE)
            .create_protector(options.scheme_name.clone());
        Ok(Self { options, protector })
    }

    /// The handler's options.
    pub fn options(&self) -> &CookieAuthenticationOptions {
        &self.options
    }

    fn chunk_name(&self, index: usize) -> String {
        format!("{}C{index}", self.options.cookie_name)
    }

    /// Number of chunks the request's cookie claims to have (0 when not chunked).
    fn request_chunk_count(&self, context: &RequestContext) -> usize {
        request_cookie(context, &self.options.cookie_name)
            .and_then(|value| parse_chunk_count(&value))
            .unwrap_or(0)
    }

    /// The protected ticket from the request, reassembling chunks. A missing chunk or an
    /// implausible chunk count reads as no cookie.
    fn read_cookie(&self, context: &RequestContext) -> Option<String> {
        let value = request_cookie(context, &self.options.cookie_name)?;
        if !value.starts_with(CHUNK_COUNT_PREFIX) {
            return Some(value);
        }
        let count = parse_chunk_count(&value)?;
        let mut joined = String::new();
        for index in 1..=count {
            joined.push_str(&request_cookie(context, &self.chunk_name(index))?);
        }
        Some(joined)
    }

    fn decode(&self, value: &str) -> Result<AuthenticationTicket, &'static str> {
        let bytes = self
            .protector
            .unprotect_str(value)
            .map_err(|_| "unprotect ticket failed")?;
        let stored: StoredTicket =
            serde_json::from_slice(&bytes).map_err(|_| "ticket payload is malformed")?;
        Ok(stored.into_ticket(&self.options.scheme_name))
    }

    fn write_cookie(
        &self,
        context: &RequestContext,
        ticket: &AuthenticationTicket,
        cookie: &CookieOptions,
    ) -> WebResult<()> {
        let payload = serde_json::to_vec(&StoredTicket::from_ticket(ticket))
            .map_err(|error| WebError::Internal(format!("serialize ticket: {error}")))?;
        let value = self
            .protector
            .protect_to_string(&payload)
            .map_err(|error| WebError::Internal(format!("protect ticket: {error}")))?;

        let mut cookie = cookie.clone();
        cookie.max_age_secs = if ticket.properties.is_persistent {
            let remaining = ticket
                .properties
                .expires_utc
                .and_then(|expires| expires.duration_since(self.options.now()).ok())
                .unwrap_or_default();
            Some(i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX))
        } else {
            None
        };

        let name = &self.options.cookie_name;
        let size = name.len() + 1 + value.len();
        let mut headers = Vec::new();
        let written_chunks = match self.options.chunk_size {
            Some(chunk_size) if size > chunk_size => {
                // `value` is base64url (ASCII), so byte slicing never splits a character.
                let room = chunk_size - (name.len() + 1 + 1 + 3);
                let chunks: Vec<&str> = value
                    .as_bytes()
                    .chunks(room)
                    .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
                    .collect();
                if chunks.len() > MAX_CHUNKS {
                    return Err(WebError::Internal(format!(
                        "authentication cookie '{name}' would need {} chunks, over the limit of \
                         {MAX_CHUNKS}; store fewer claims in the ticket",
                        chunks.len()
                    )));
                }
                headers.push(format_set_cookie(
                    name,
                    &format!("{CHUNK_COUNT_PREFIX}{}", chunks.len()),
                    &cookie,
                ));
                for (index, chunk) in chunks.iter().enumerate() {
                    headers.push(format_set_cookie(
                        &self.chunk_name(index + 1),
                        chunk,
                        &cookie,
                    ));
                }
                chunks.len()
            }
            None if size > MAX_COOKIE_SIZE => {
                return Err(WebError::Internal(format!(
                    "authentication cookie '{name}' would be {size} bytes, over the \
                     {MAX_COOKIE_SIZE}-byte browser limit; enable chunking or store fewer \
                     claims in the ticket"
                )));
            }
            _ => {
                headers.push(format_set_cookie(name, &value, &cookie));
                0
            }
        };

        // Delete chunks left over from a larger cookie on the request.
        let mut expired = cookie.clone();
        expired.max_age_secs = Some(0);
        for index in written_chunks + 1..=self.request_chunk_count(context) {
            headers.push(format_set_cookie(&self.chunk_name(index), "", &expired));
        }

        set_pending_cookies(context, name, headers);
        Ok(())
    }

    fn delete_cookie(&self, context: &RequestContext) {
        let mut cookie = self.options.cookie.clone();
        cookie.max_age_secs = Some(0);
        let mut headers = vec![format_set_cookie(&self.options.cookie_name, "", &cookie)];
        for index in 1..=self.request_chunk_count(context) {
            headers.push(format_set_cookie(&self.chunk_name(index), "", &cookie));
        }
        set_pending_cookies(context, &self.options.cookie_name, headers);
    }

    /// Whether sliding expiration wants a renewal: more than half of the lifetime has passed
    /// (ASP.NET Core's rule).
    fn wants_renewal(&self, properties: &AuthenticationProperties, now: SystemTime) -> bool {
        if !self.options.sliding_expiration || properties.allow_refresh == Some(false) {
            return false;
        }
        let (Some(issued), Some(expires)) = (properties.issued_utc, properties.expires_utc) else {
            return false;
        };
        let elapsed = now.duration_since(issued).unwrap_or_default();
        let remaining = expires.duration_since(now).unwrap_or_default();
        remaining < elapsed
    }

    /// Restarts the ticket's lifetime at `now`, keeping its length.
    fn renew(&self, properties: &mut AuthenticationProperties, now: SystemTime) {
        let lifetime = match (properties.issued_utc, properties.expires_utc) {
            (Some(issued), Some(expires)) => expires
                .duration_since(issued)
                .unwrap_or(self.options.expire_time_span),
            _ => self.options.expire_time_span,
        };
        properties.issued_utc = Some(now);
        properties.expires_utc = Some(now + lifetime);
    }

    /// A local redirect target: the explicit `redirect_uri`, or the `ReturnUrl` query value
    /// when the request is on `path`. Anything not host-relative is dropped.
    fn local_redirect(
        &self,
        context: &RequestContext,
        explicit: Option<&str>,
        path: &str,
    ) -> Option<String> {
        let candidate = match explicit.filter(|uri| !uri.is_empty()) {
            Some(uri) => uri.to_string(),
            None if context.path() == path => {
                query_value(context.query(), &self.options.return_url_parameter)?
            }
            None => return None,
        };
        is_local_url(&candidate).then_some(candidate)
    }

    fn redirect(
        &self,
        context: &RequestContext,
        location: &str,
        event: Option<&RedirectEvent>,
        ajax_status: StatusCode,
    ) -> WebResponse {
        match event {
            Some(event) => event(context, location),
            None if is_ajax_request(context) => redirect_response(ajax_status, location, "/"),
            None => redirect_response(StatusCode::FOUND, location, "/"),
        }
    }
}

impl AuthenticationHandler for CookieAuthenticationHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    fn is_browser_scheme(&self) -> bool {
        true
    }

    fn login_path(&self) -> &str {
        &self.options.login_path
    }

    fn access_denied_path(&self) -> &str {
        &self.options.access_denied_path
    }

    fn return_url_parameter(&self) -> &str {
        &self.options.return_url_parameter
    }

    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_> {
        let context = context.clone();
        Box::pin(async move {
            let Some(value) = self.read_cookie(&context) else {
                return AuthenticationResult::NoResult;
            };
            let ticket = match self.decode(&value) {
                Ok(ticket) => ticket,
                Err(message) => return AuthenticationResult::fail(message),
            };

            let now = self.options.now();
            if ticket
                .properties
                .expires_utc
                .is_some_and(|expires| expires <= now)
            {
                return AuthenticationResult::fail("ticket expired");
            }

            let mut renew = self.wants_renewal(&ticket.properties, now);
            let (mut principal, mut properties) = (ticket.principal, ticket.properties);
            if let Some(event) = &self.options.events.validate_principal {
                let validated = event(CookieValidatePrincipalContext {
                    request: context.clone(),
                    principal,
                    properties,
                    should_renew: renew,
                    rejected: false,
                })
                .await;
                if validated.rejected {
                    self.delete_cookie(&context);
                    return AuthenticationResult::fail("principal rejected");
                }
                (principal, properties, renew) = (
                    validated.principal,
                    validated.properties,
                    validated.should_renew,
                );
            }

            let mut ticket =
                AuthenticationTicket::new(principal, properties, self.options.scheme_name.clone());
            if renew {
                self.renew(&mut ticket.properties, now);
                if let Err(error) = self.write_cookie(&context, &ticket, &self.options.cookie) {
                    return AuthenticationResult::fail(error.to_string());
                }
            }
            AuthenticationResult::success(ticket)
        })
    }

    fn challenge<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let location = redirect_location(
            context,
            properties,
            &self.options.login_path,
            &self.options.return_url_parameter,
        );
        let response = self.redirect(
            context,
            &location,
            self.options.events.redirect_to_login.as_ref(),
            StatusCode::UNAUTHORIZED,
        );
        Box::pin(std::future::ready(Ok(response)))
    }

    fn forbid<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let location = redirect_location(
            context,
            properties,
            &self.options.access_denied_path,
            &self.options.return_url_parameter,
        );
        let response = self.redirect(
            context,
            &location,
            self.options.events.redirect_to_access_denied.as_ref(),
            StatusCode::FORBIDDEN,
        );
        Box::pin(std::future::ready(Ok(response)))
    }

    fn sign_in<'a>(
        &'a self,
        context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        Box::pin(async move {
            let now = self.options.now();
            let mut properties = ticket.properties.clone();
            let redirect = self.local_redirect(
                context,
                properties.redirect_uri.take().as_deref(),
                &self.options.login_path,
            );
            let issued = *properties.issued_utc.get_or_insert(now);
            properties
                .expires_utc
                .get_or_insert(issued + self.options.expire_time_span);

            let mut principal = ticket.principal.clone();
            let mut cookie = self.options.cookie.clone();
            if let Some(event) = &self.options.events.signing_in {
                let signing_in = event(CookieSigningInContext {
                    request: context.clone(),
                    principal,
                    properties,
                    cookie_options: cookie,
                })
                .await;
                (principal, properties, cookie) = (
                    signing_in.principal,
                    signing_in.properties,
                    signing_in.cookie_options,
                );
            }

            let stored =
                AuthenticationTicket::new(principal, properties, self.options.scheme_name.clone());
            self.write_cookie(context, &stored, &cookie)?;
            Ok(redirect_or_ok(redirect.as_deref()))
        })
    }

    fn sign_out<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        self.delete_cookie(context);
        let redirect = self.local_redirect(
            context,
            properties.redirect_uri(),
            &self.options.logout_path,
        );
        Box::pin(std::future::ready(Ok(redirect_or_ok(redirect.as_deref()))))
    }
}

fn redirect_or_ok(redirect: Option<&str>) -> WebResponse {
    match redirect {
        Some(location) => redirect_response(StatusCode::FOUND, location, "/"),
        None => Results::ok(),
    }
}

/// ASP.NET Core's `IsAjaxRequest`: `X-Requested-With: XMLHttpRequest`, as a header or query
/// parameter.
fn is_ajax_request(context: &RequestContext) -> bool {
    context
        .headers()
        .get(X_REQUESTED_WITH)
        .is_some_and(|value| value == "XMLHttpRequest")
        || query_value(context.query(), X_REQUESTED_WITH).as_deref() == Some("XMLHttpRequest")
}

pub(crate) fn request_cookie(context: &RequestContext, name: &str) -> Option<String> {
    context
        .headers()
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|header| {
            parse_cookie_values(header, name)
                .into_iter()
                .find(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        })
}

fn parse_chunk_count(value: &str) -> Option<usize> {
    value
        .strip_prefix(CHUNK_COUNT_PREFIX)?
        .parse::<usize>()
        .ok()
        .filter(|count| (1..=MAX_CHUNKS).contains(count))
}

/// The first value of `name` (ASCII case-insensitive) in a raw query string, percent-decoded
/// with `+` as a space. Invalid UTF-8 reads as absent.
pub(crate) fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key)?;
        key.eq_ignore_ascii_case(name)
            .then(|| percent_decode(value))
            .flatten()
    })
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `Set-Cookie` headers the request will send, grouped by logical cookie (base name). One
/// `on_starting` hook writes whatever is pending when the response starts, so a later sign-out
/// in the same request replaces an earlier sliding renewal or sign-in instead of racing it.
#[derive(Default)]
struct PendingCookies(Mutex<Vec<(String, Vec<String>)>>);

pub(crate) fn set_pending_cookies(context: &RequestContext, name: &str, headers: Vec<String>) {
    let pending = match context.get_typed_item::<PendingCookies>() {
        Some(pending) => pending,
        None => {
            context.insert_typed_item(PendingCookies::default());
            let Some(pending) = context.get_typed_item::<PendingCookies>() else {
                return;
            };
            let hook = Arc::clone(&pending);
            context.on_starting(move |response| {
                let cookies =
                    std::mem::take(&mut *hook.0.lock().unwrap_or_else(|p| p.into_inner()));
                for header in cookies.into_iter().flat_map(|(_, headers)| headers) {
                    append_set_cookie(response, &header);
                }
            });
            pending
        }
    };
    let mut cookies = pending.0.lock().unwrap_or_else(|p| p.into_inner());
    match cookies.iter_mut().find(|(existing, _)| existing == name) {
        Some((_, existing)) => *existing = headers,
        None => cookies.push((name.to_string(), headers)),
    }
}

/// Compact serialized ticket. The scheme is not stored: the protector's purpose chain already
/// binds the payload to one scheme.
#[derive(Serialize, Deserialize)]
struct StoredTicket {
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    authentication_type: Option<String>,
    #[serde(rename = "c", default)]
    claims: Vec<(String, String)>,
    #[serde(rename = "p", default)]
    properties: AuthenticationProperties,
}

impl StoredTicket {
    fn from_ticket(ticket: &AuthenticationTicket) -> Self {
        let mut properties = ticket.properties.clone();
        properties.redirect_uri = None;
        Self {
            authentication_type: ticket.principal.authentication_type.clone(),
            claims: ticket
                .principal
                .claims
                .iter()
                .map(|claim| (claim.claim_type.clone(), claim.value.clone()))
                .collect(),
            properties,
        }
    }

    fn into_ticket(self, scheme: &str) -> AuthenticationTicket {
        let claims = self
            .claims
            .into_iter()
            .map(|(claim_type, value)| Claim::new(claim_type, value))
            .collect();
        let principal = ClaimsPrincipal::authenticated(
            self.authentication_type
                .unwrap_or_else(|| scheme.to_string()),
            claims,
        );
        AuthenticationTicket::new(principal, self.properties, scheme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_decoded_and_matched_case_insensitively() {
        let query = Some("a=1&returnurl=%2Forders%3Fx%3D1&b=two+words&bad=%zz");
        assert_eq!(
            query_value(query, "ReturnUrl").as_deref(),
            Some("/orders?x=1")
        );
        assert_eq!(query_value(query, "b").as_deref(), Some("two words"));
        assert_eq!(query_value(query, "bad").as_deref(), Some("%zz"));
        assert_eq!(query_value(query, "missing"), None);
        assert_eq!(query_value(Some("flag"), "flag").as_deref(), Some(""));
        assert_eq!(query_value(Some("x=%E2%82%AC"), "x").as_deref(), Some("€"));
        assert_eq!(query_value(Some("x=%FF"), "x"), None);
        assert_eq!(query_value(Some("x=%4"), "x").as_deref(), Some("%4"));
    }

    #[test]
    fn chunk_counts_are_bounded() {
        assert_eq!(parse_chunk_count("chunks-3"), Some(3));
        assert_eq!(parse_chunk_count("chunks-0"), None);
        assert_eq!(parse_chunk_count("chunks-65"), None);
        assert_eq!(parse_chunk_count("chunks-x"), None);
        assert_eq!(parse_chunk_count("abc"), None);
    }
}
