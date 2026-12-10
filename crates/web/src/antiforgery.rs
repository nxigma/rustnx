use std::fmt;
use std::sync::Arc;

use hmac::{Hmac, Mac};
use http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, PRAGMA};
use http::{HeaderValue, Method, StatusCode};
use rustnx_hosting::ServiceCollection;
use serde::Serialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::context::RequestContext;
use crate::cookie::{
    CookieOptions, SameSite, append_set_cookie, format_set_cookie, parse_cookie_values,
};
use crate::error::{WebError, WebResult};
use crate::filter::{EndpointFilter, EndpointFilterContext, FilterFuture, FilterNext};
use crate::metadata::{ProblemDetails, RouteMetadata};
use crate::middleware::{Middleware, Next, boxed_middleware};
use crate::response::Results;

type HmacSha256 = Hmac<Sha256>;

/// Default request header carrying the antiforgery request token.
pub const DEFAULT_ANTIFORGERY_HEADER_NAME: &str = "X-CSRF-Token";
/// Default form field name carrying the antiforgery request token.
pub const DEFAULT_ANTIFORGERY_FORM_FIELD_NAME: &str = "__RequestVerificationToken";
/// Default cookie name storing the antiforgery cookie token.
pub const DEFAULT_ANTIFORGERY_COOKIE_NAME: &str = "RustNX.Antiforgery";
/// Minimum required signing key length in bytes.
pub const MIN_ANTIFORGERY_KEY_BYTES: usize = 32;

const COOKIE_TOKEN_BYTES: usize = 32;
const HEX_TOKEN_LEN: usize = 64;

pub type SessionTokenResolver = Arc<dyn Fn(&RequestContext) -> Option<String> + Send + Sync>;

/// Endpoint metadata controlling antiforgery enforcement for a route or group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntiforgeryEndpointMetadata {
    Required,
    Disabled,
}

/// Returns the explicit antiforgery requirement metadata attached to an endpoint, if any.
pub fn endpoint_antiforgery_requirement(
    metadata: &RouteMetadata,
) -> Option<AntiforgeryEndpointMetadata> {
    metadata
        .get_typed_metadata::<AntiforgeryEndpointMetadata>()
        .copied()
}

/// Configuration for ASP.NET Core-style stateless HMAC antiforgery protection.
#[derive(Clone)]
#[non_exhaustive]
pub struct AntiforgeryOptions {
    pub key: Vec<u8>,
    pub cookie_name: String,
    pub use_host_prefix_on_https: bool,
    pub header_name: String,
    pub form_field_name: String,
    pub same_site: SameSite,
    pub http_only: bool,
    pub enforce_by_default: bool,
    pub session_cookie_name: Option<String>,
    pub session_resolver: Option<SessionTokenResolver>,
}

impl fmt::Debug for AntiforgeryOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AntiforgeryOptions")
            .field("key_len", &self.key.len())
            .field("cookie_name", &self.cookie_name)
            .field("use_host_prefix_on_https", &self.use_host_prefix_on_https)
            .field("header_name", &self.header_name)
            .field("form_field_name", &self.form_field_name)
            .field("same_site", &self.same_site)
            .field("http_only", &self.http_only)
            .field("enforce_by_default", &self.enforce_by_default)
            .field("session_cookie_name", &self.session_cookie_name)
            .field("has_session_resolver", &self.session_resolver.is_some())
            .finish()
    }
}

impl Default for AntiforgeryOptions {
    fn default() -> Self {
        Self {
            key: Vec::new(),
            cookie_name: DEFAULT_ANTIFORGERY_COOKIE_NAME.to_string(),
            use_host_prefix_on_https: true,
            header_name: DEFAULT_ANTIFORGERY_HEADER_NAME.to_string(),
            form_field_name: DEFAULT_ANTIFORGERY_FORM_FIELD_NAME.to_string(),
            same_site: SameSite::Strict,
            http_only: true,
            enforce_by_default: true,
            session_cookie_name: None,
            session_resolver: None,
        }
    }
}

impl AntiforgeryOptions {
    /// Creates options with the given signing key (must be at least 32 bytes).
    pub fn new(key: impl Into<Vec<u8>>) -> Self {
        Self {
            key: key.into(),
            ..Self::default()
        }
    }

    pub fn with_secret(&mut self, key: impl Into<Vec<u8>>) -> &mut Self {
        self.key = key.into();
        self
    }

    pub fn with_cookie_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.cookie_name = name.into();
        self
    }

    pub fn with_host_prefix_on_https(&mut self, enabled: bool) -> &mut Self {
        self.use_host_prefix_on_https = enabled;
        self
    }

    pub fn with_header_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.header_name = name.into();
        self
    }

    pub fn with_form_field_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.form_field_name = name.into();
        self
    }

    pub fn with_same_site(&mut self, same_site: SameSite) -> &mut Self {
        self.same_site = same_site;
        self
    }

    pub fn with_http_only(&mut self, http_only: bool) -> &mut Self {
        self.http_only = http_only;
        self
    }

    pub fn with_enforce_by_default(&mut self, enforce: bool) -> &mut Self {
        self.enforce_by_default = enforce;
        self
    }

    /// Binds antiforgery request tokens to the value of the named session cookie.
    pub fn with_session_cookie(&mut self, cookie_name: impl Into<String>) -> &mut Self {
        self.session_cookie_name = Some(cookie_name.into());
        self
    }

    /// Binds antiforgery request tokens to a custom session/user identifier resolved per request.
    pub fn with_session_resolver<F>(&mut self, resolver: F) -> &mut Self
    where
        F: Fn(&RequestContext) -> Option<String> + Send + Sync + 'static,
    {
        self.session_resolver = Some(Arc::new(resolver));
        self
    }

    pub fn validate(&self) -> WebResult<()> {
        if self.key.len() < MIN_ANTIFORGERY_KEY_BYTES {
            return Err(WebError::Internal(format!(
                "antiforgery signing key must be at least {MIN_ANTIFORGERY_KEY_BYTES} bytes"
            )));
        }
        if self.cookie_name.trim().is_empty() {
            return Err(WebError::Internal(
                "antiforgery cookie_name cannot be empty".to_string(),
            ));
        }
        if self.header_name.trim().is_empty() {
            return Err(WebError::Internal(
                "antiforgery header_name cannot be empty".to_string(),
            ));
        }
        if self.form_field_name.trim().is_empty() {
            return Err(WebError::Internal(
                "antiforgery form_field_name cannot be empty".to_string(),
            ));
        }
        Ok(())
    }
}

/// Options for [`Antiforgery::get_and_store_tokens_with`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct AntiforgeryTokenOptions {
    /// Forces a fresh random cookie token even if a valid cookie is already present.
    pub rotate: bool,
    /// Overrides the session token used for HMAC binding (`Some(None)` clears binding, e.g. on logout).
    pub session_token: Option<Option<String>>,
}

/// Antiforgery token pair returned to clients (typically from `GET /antiforgery` or login/logout).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AntiforgeryTokenSet {
    pub request_token: String,
    pub header_name: String,
    pub form_field_name: String,
}

/// Stateless HMAC-SHA256 antiforgery token issuer and validator.
#[derive(Clone, Debug)]
pub struct Antiforgery {
    options: AntiforgeryOptions,
}

impl Antiforgery {
    pub fn new(options: AntiforgeryOptions) -> WebResult<Self> {
        options.validate()?;
        Ok(Self { options })
    }

    pub fn options(&self) -> &AntiforgeryOptions {
        &self.options
    }

    pub fn effective_cookie_name(&self, ctx: &RequestContext) -> String {
        if self.options.use_host_prefix_on_https && ctx.is_https() {
            format!("__Host-{}", self.options.cookie_name)
        } else {
            self.options.cookie_name.clone()
        }
    }

    /// Issues (or reuses) the antiforgery cookie and returns the matching request token.
    ///
    /// Schedules `Set-Cookie`, `Cache-Control: no-store`, and `Pragma: no-cache` headers on the
    /// outgoing response via [`RequestContext::on_starting`].
    pub fn get_and_store_tokens(&self, ctx: &RequestContext) -> WebResult<AntiforgeryTokenSet> {
        self.get_and_store_tokens_with(ctx, AntiforgeryTokenOptions::default())
    }

    /// Issues or rotates the antiforgery cookie and returns the matching request token.
    pub fn get_and_store_tokens_with(
        &self,
        ctx: &RequestContext,
        token_options: AntiforgeryTokenOptions,
    ) -> WebResult<AntiforgeryTokenSet> {
        let cookie_name = self.effective_cookie_name(ctx);
        let cookie_token = if !token_options.rotate {
            self.read_cookie(ctx, &cookie_name)
        } else {
            None
        };
        let cookie_token = match cookie_token {
            Some(existing) => existing,
            None => generate_random_hex_token()?,
        };

        let cookie_opts = CookieOptions {
            path: "/".to_string(),
            domain: None,
            http_only: self.options.http_only,
            secure: ctx.is_https(),
            same_site: Some(self.options.same_site),
            max_age_secs: None,
        };
        let set_cookie = format_set_cookie(&cookie_name, &cookie_token, &cookie_opts);

        ctx.on_starting(move |response| {
            append_set_cookie(response, &set_cookie);
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
                .headers_mut()
                .insert(PRAGMA, HeaderValue::from_static("no-cache"));
        });

        let session_token = match token_options.session_token {
            Some(override_val) => override_val,
            None => self.resolve_session_token(ctx),
        };
        let request_token = self.sign(&cookie_token, session_token.as_deref())?;

        Ok(AntiforgeryTokenSet {
            request_token,
            header_name: self.options.header_name.clone(),
            form_field_name: self.options.form_field_name.clone(),
        })
    }

    /// Validates that the incoming request carries a matching antiforgery cookie and request token
    /// (from the configured header or an `application/x-www-form-urlencoded` form field).
    pub fn is_request_valid(&self, ctx: &RequestContext) -> bool {
        let cookie_name = self.effective_cookie_name(ctx);
        let Some(cookie_token) = self.read_cookie(ctx, &cookie_name) else {
            return false;
        };
        let Some(provided_token) = self.read_request_token(ctx) else {
            return false;
        };
        let Some(provided_bytes) = decode_hex_32(provided_token.trim()) else {
            return false;
        };

        let session_token = self.resolve_session_token(ctx);
        let Ok(expected_mac) = self.sign_bytes(&cookie_token, session_token.as_deref()) else {
            return false;
        };

        bool::from(provided_bytes.ct_eq(&expected_mac))
    }

    fn read_request_token(&self, ctx: &RequestContext) -> Option<String> {
        if let Some(header_token) = ctx.header(&self.options.header_name) {
            return Some(header_token.to_string());
        }

        let content_type = ctx.header(CONTENT_TYPE.as_str())?;
        let media_type = content_type.split(';').next()?.trim();
        if !media_type.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            return None;
        }

        let body_str = std::str::from_utf8(ctx.body()).ok()?;
        let mut matched: Option<String> = None;
        for pair in body_str.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode_form_component(raw_key)?;
            if key == self.options.form_field_name {
                if matched.is_some() {
                    return None;
                }
                matched = Some(decode_form_component(raw_val)?);
            }
        }
        matched
    }

    fn read_cookie(&self, ctx: &RequestContext, cookie_name: &str) -> Option<String> {
        let raw_cookie = ctx.header(COOKIE.as_str())?;
        let values = parse_cookie_values(raw_cookie, cookie_name);
        if values.len() != 1 {
            return None;
        }
        let value = values[0];
        if is_valid_hex_token(value) {
            Some(value.to_string())
        } else {
            None
        }
    }

    fn resolve_session_token(&self, ctx: &RequestContext) -> Option<String> {
        if let Some(resolver) = &self.options.session_resolver {
            return resolver(ctx);
        }
        if let Some(cookie_name) = &self.options.session_cookie_name {
            let raw_cookie = ctx.header(COOKIE.as_str())?;
            let values = parse_cookie_values(raw_cookie, cookie_name);
            if values.len() == 1 && !values[0].is_empty() {
                return Some(values[0].to_string());
            }
        }
        None
    }

    fn sign(&self, cookie_token: &str, session_token: Option<&str>) -> WebResult<String> {
        let mac = self.sign_bytes(cookie_token, session_token)?;
        Ok(encode_hex(&mac))
    }

    fn sign_bytes(&self, cookie_token: &str, session_token: Option<&str>) -> WebResult<[u8; 32]> {
        let mut mac = HmacSha256::new_from_slice(&self.options.key)
            .map_err(|err| WebError::Internal(format!("antiforgery HMAC init failed: {err}")))?;
        mac.update(cookie_token.as_bytes());
        mac.update(b":");
        if let Some(session) = session_token {
            mac.update(session.as_bytes());
        }
        let result = mac.finalize().into_bytes();
        let mut out = [0u8; 32];
        out.copy_from_slice(&result);
        Ok(out)
    }
}

/// Endpoint filter enforcing antiforgery validation on unsafe HTTP methods.
#[derive(Clone, Debug)]
pub struct AntiforgeryFilter {
    antiforgery: Arc<Antiforgery>,
}

impl AntiforgeryFilter {
    pub fn new(antiforgery: Arc<Antiforgery>) -> Self {
        Self { antiforgery }
    }
}

impl EndpointFilter for AntiforgeryFilter {
    fn invoke(&self, context: EndpointFilterContext, next: FilterNext) -> FilterFuture {
        let antiforgery = self.antiforgery.clone();
        Box::pin(async move {
            let req = context.context();
            if is_safe_http_method(req.method()) || antiforgery.is_request_valid(req) {
                return next.run(context).await;
            }
            Ok(antiforgery_invalid_response(
                &antiforgery.options().header_name,
            ))
        })
    }
}

/// Extension trait to register [`Antiforgery`] and [`AntiforgeryFilter`] in a [`ServiceCollection`].
pub trait AntiforgeryServiceCollectionExt {
    /// Registers [`Antiforgery`] and [`AntiforgeryFilter`] with [`AntiforgeryOptions`]
    /// configured on top of the defaults. Fails if the resulting options are invalid.
    fn add_antiforgery(
        &mut self,
        configure: impl FnOnce(&mut AntiforgeryOptions),
    ) -> WebResult<&mut Self>;
}

impl AntiforgeryServiceCollectionExt for ServiceCollection {
    fn add_antiforgery(
        &mut self,
        configure: impl FnOnce(&mut AntiforgeryOptions),
    ) -> WebResult<&mut Self> {
        let mut options = AntiforgeryOptions::default();
        configure(&mut options);
        let service = Antiforgery::new(options)?;
        let filter = AntiforgeryFilter::new(Arc::new(service.clone()));
        self.add_singleton_instance(service);
        self.add_singleton_instance(filter);
        Ok(self)
    }
}

pub(crate) fn antiforgery_middleware() -> Middleware {
    boxed_middleware(|context: RequestContext, next: Next| async move {
        let antiforgery = context.services().get::<Antiforgery>().map_err(|_| {
            WebError::Internal(
                "Antiforgery service is not registered; call builder.add_antiforgery(...) or services.add_antiforgery(...)"
                    .to_string(),
            )
        })?;

        let metadata = context
            .endpoint_metadata()
            .and_then(|meta| meta.get_typed_metadata::<AntiforgeryEndpointMetadata>());

        let should_enforce = match metadata {
            Some(AntiforgeryEndpointMetadata::Disabled) => false,
            Some(AntiforgeryEndpointMetadata::Required) => true,
            None => antiforgery.options().enforce_by_default,
        };

        if !should_enforce
            || is_safe_http_method(context.method())
            || antiforgery.is_request_valid(&context)
        {
            return next.run(context).await;
        }

        Ok(antiforgery_invalid_response(
            &antiforgery.options().header_name,
        ))
    })
}

fn is_safe_http_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

fn antiforgery_invalid_response(header_name: &str) -> crate::response::WebResponse {
    let mut problem = ProblemDetails::new(StatusCode::FORBIDDEN, "Invalid antiforgery token")
        .with_detail(format!(
            "Missing or invalid antiforgery cookie and {header_name} header."
        ));
    problem.extensions.insert(
        "code".to_string(),
        serde_json::Value::String("antiforgery.invalid".to_string()),
    );
    Results::problem_details(problem)
}

fn generate_random_hex_token() -> WebResult<String> {
    let mut bytes = [0u8; COOKIE_TOKEN_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|err| {
        WebError::Internal(format!("failed to generate antiforgery token: {err}"))
    })?;
    Ok(encode_hex(&bytes))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_valid_hex_token(value: &str) -> bool {
    value.len() == HEX_TOKEN_LEN
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn decode_hex_32(value: &str) -> Option<[u8; 32]> {
    if !is_valid_hex_token(value) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn decode_form_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_nibble_any(bytes[i + 1])?;
                let lo = hex_nibble_any(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble_any(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}
