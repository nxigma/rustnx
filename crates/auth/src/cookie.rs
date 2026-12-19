//! Cookie authentication (ASP.NET Core's `AddCookie`): the authentication ticket is serialized,
//! encrypted and authenticated with Data Protection, and stored in a cookie.

use std::fmt;
use std::future::ready;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use http::header::{COOKIE, LOCATION};
use http::{HeaderValue, StatusCode};
use rustnx_web::{
    CookieOptions, DataProtectionClock, DataProtectionProvider, DataProtector, RequestContext,
    Results, SameSite, WebError, WebResponse, WebResult, append_set_cookie, format_set_cookie,
    parse_cookie_values,
};
use serde::{Deserialize, Serialize};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    DEFAULT_ACCESS_DENIED_PATH, DEFAULT_LOGIN_PATH, DEFAULT_RETURN_URL_PARAMETER,
};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default cookie authentication scheme name (ASP.NET Core's `CookieAuthenticationDefaults`).
pub const COOKIE_AUTHENTICATION_SCHEME: &str = "Cookies";

/// Default name of the authentication cookie.
pub const DEFAULT_COOKIE_NAME: &str = ".RustNX.Cookies";

/// Default lifetime of an authentication ticket (14 days, as in ASP.NET Core).
pub const DEFAULT_EXPIRE_TIME_SPAN: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Largest `name=value` a cookie may have; browsers drop larger cookies.
pub const MAX_COOKIE_SIZE: usize = 4096;

const PROTECTOR_PURPOSE: &str = "RustNX.Auth.Cookies.v1";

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
    /// Where unauthenticated browser requests are redirected (default `/login`).
    pub login_path: String,
    /// Where forbidden browser requests are redirected (default `/access-denied`).
    pub access_denied_path: String,
    /// Query parameter that carries the return URL (default `ReturnUrl`).
    pub return_url_parameter: String,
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
            access_denied_path: DEFAULT_ACCESS_DENIED_PATH.to_string(),
            return_url_parameter: DEFAULT_RETURN_URL_PARAMETER.to_string(),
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
            .field("access_denied_path", &self.access_denied_path)
            .field("return_url_parameter", &self.return_url_parameter)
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

    /// Sets the access-denied path.
    pub fn with_access_denied_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.access_denied_path = path.into();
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
            ("access_denied_path", &self.access_denied_path),
        ] {
            if !path.starts_with('/') || path.starts_with("//") {
                return Err(format!("cookie {label} '{path}' must be a local path"));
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

    fn read_cookie(&self, context: &RequestContext) -> Option<String> {
        context
            .headers()
            .get_all(COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(|header| {
                parse_cookie_values(header, &self.options.cookie_name)
                    .into_iter()
                    .find(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
            })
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
    ) -> WebResult<()> {
        let payload = serde_json::to_vec(&StoredTicket::from_ticket(ticket))
            .map_err(|error| WebError::Internal(format!("serialize ticket: {error}")))?;
        let value = self
            .protector
            .protect_to_string(&payload)
            .map_err(|error| WebError::Internal(format!("protect ticket: {error}")))?;

        let size = self.options.cookie_name.len() + 1 + value.len();
        if size > MAX_COOKIE_SIZE {
            return Err(WebError::Internal(format!(
                "authentication cookie '{}' would be {size} bytes, over the {MAX_COOKIE_SIZE}-byte \
                 browser limit; store fewer or shorter claims in the ticket",
                self.options.cookie_name
            )));
        }

        let mut cookie = self.options.cookie.clone();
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
        let header = format_set_cookie(&self.options.cookie_name, &value, &cookie);
        set_pending_cookie(context, &self.options.cookie_name, header);
        Ok(())
    }

    fn delete_cookie(&self, context: &RequestContext) {
        let mut cookie = self.options.cookie.clone();
        cookie.max_age_secs = Some(0);
        let header = format_set_cookie(&self.options.cookie_name, "", &cookie);
        set_pending_cookie(context, &self.options.cookie_name, header);
    }

    /// Renews the ticket when more than half of its lifetime has passed (ASP.NET Core's
    /// sliding expiration rule). Returns whether it was renewed.
    fn slide(&self, properties: &mut AuthenticationProperties, now: SystemTime) -> bool {
        if !self.options.sliding_expiration || properties.allow_refresh == Some(false) {
            return false;
        }
        let (Some(issued), Some(expires)) = (properties.issued_utc, properties.expires_utc) else {
            return false;
        };
        let elapsed = now.duration_since(issued).unwrap_or_default();
        let remaining = expires.duration_since(now).unwrap_or_default();
        if remaining >= elapsed {
            return false;
        }
        let lifetime = expires.duration_since(issued).unwrap_or_default();
        properties.issued_utc = Some(now);
        properties.expires_utc = Some(now + lifetime);
        true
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
        let result = (|| {
            let Some(value) = self.read_cookie(context) else {
                return AuthenticationResult::NoResult;
            };
            let mut ticket = match self.decode(&value) {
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
            if self.slide(&mut ticket.properties, now)
                && let Err(error) = self.write_cookie(context, &ticket)
            {
                return AuthenticationResult::fail(error.to_string());
            }
            AuthenticationResult::success(ticket)
        })();
        Box::pin(ready(result))
    }

    fn sign_in<'a>(
        &'a self,
        context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        let now = self.options.now();
        let mut properties = ticket.properties.clone();
        let redirect = properties.redirect_uri.take();
        let issued = *properties.issued_utc.get_or_insert(now);
        properties
            .expires_utc
            .get_or_insert(issued + self.options.expire_time_span);

        let stored = AuthenticationTicket::new(
            ticket.principal.clone(),
            properties,
            self.options.scheme_name.clone(),
        );
        let result = self
            .write_cookie(context, &stored)
            .map(|()| redirect_or_ok(redirect.as_deref()));
        Box::pin(ready(result))
    }

    fn sign_out<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        self.delete_cookie(context);
        Box::pin(ready(Ok(redirect_or_ok(properties.redirect_uri()))))
    }
}

fn redirect_or_ok(redirect: Option<&str>) -> WebResponse {
    match redirect
        .filter(|uri| !uri.is_empty())
        .and_then(|uri| HeaderValue::from_str(uri).ok())
    {
        Some(location) => {
            let mut response = Results::status(StatusCode::FOUND);
            response.headers_mut().insert(LOCATION, location);
            response
        }
        None => Results::ok(),
    }
}

/// `Set-Cookie` headers the request will send, by cookie name. One `on_starting` hook writes
/// whatever is pending when the response starts, so a later sign-out in the same request
/// replaces an earlier sliding renewal or sign-in instead of racing it.
#[derive(Default)]
struct PendingCookies(Mutex<Vec<(String, String)>>);

fn set_pending_cookie(context: &RequestContext, name: &str, header: String) {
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
                for (_, header) in cookies {
                    append_set_cookie(response, &header);
                }
            });
            pending
        }
    };
    let mut cookies = pending.0.lock().unwrap_or_else(|p| p.into_inner());
    match cookies.iter_mut().find(|(existing, _)| existing == name) {
        Some((_, existing)) => *existing = header,
        None => cookies.push((name.to_string(), header)),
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
