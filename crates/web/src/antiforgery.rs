use std::fmt;
use std::sync::{Arc, Mutex};

use hmac::{Hmac, Mac};
use http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, PRAGMA};
use http::{HeaderValue, Method, StatusCode};
use rustnx_hosting::{DiError, ServiceCollection};
use serde::Serialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::context::RequestContext;
use crate::cookie::{
    CookieOptions, SameSite, append_set_cookie, format_set_cookie, parse_cookie_values,
};
use crate::data_protection::{DataProtectionProvider, DataProtector};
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
const COOKIE_PURPOSE: &str = "RustNX.Antiforgery.CookieToken.v1";
const REQUEST_PURPOSE: &str = "RustNX.Antiforgery.RequestToken.v1";
/// Largest multipart header block scanned per part.
const MAX_MULTIPART_PART_HEADERS: usize = 8 * 1024;

/// How antiforgery tokens are produced and checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum AntiforgeryTokenFormat {
    /// A random hex cookie token and an HMAC-SHA256 request token keyed by
    /// [`AntiforgeryOptions::key`] (the default).
    #[default]
    Hmac,
    /// Both tokens encrypted and authenticated by the registered
    /// [`DataProtectionProvider`], like ASP.NET Core. No separate key is needed, keys rotate
    /// with the key ring, and every issued request token is different.
    DataProtection,
}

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
    pub token_format: AntiforgeryTokenFormat,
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
            .field("token_format", &self.token_format)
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
            token_format: AntiforgeryTokenFormat::Hmac,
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

    /// Produces tokens with the registered [`DataProtectionProvider`] instead of an HMAC key
    /// (see [`AntiforgeryTokenFormat::DataProtection`]). Requires `add_data_protection`.
    pub fn with_data_protection(&mut self) -> &mut Self {
        self.token_format = AntiforgeryTokenFormat::DataProtection;
        self
    }

    pub fn validate(&self) -> WebResult<()> {
        if self.token_format == AntiforgeryTokenFormat::Hmac
            && self.key.len() < MIN_ANTIFORGERY_KEY_BYTES
        {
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

/// Stateless antiforgery token issuer and validator (HMAC-SHA256 or Data Protection).
#[derive(Clone, Debug)]
pub struct Antiforgery {
    options: AntiforgeryOptions,
    protectors: Option<TokenProtectors>,
}

#[derive(Clone, Debug)]
struct TokenProtectors {
    cookie: DataProtector,
    request: DataProtector,
}

/// A cookie token read from the request: the raw cookie value and its 32-byte secret.
struct CookieToken {
    raw: String,
    secret: [u8; COOKIE_TOKEN_BYTES],
}

/// Tokens issued during the current request. Later calls reuse them, and one `on_starting`
/// hook writes the final cookie, so rotating and then re-reading tokens in the same request
/// never sends a cookie that does not match the returned request token.
struct IssuedTokens {
    cookie_name: String,
    cookie: String,
    token_set: AntiforgeryTokenSet,
    set_cookie: String,
}

#[derive(Default)]
struct IssuedTokensSlot(Mutex<Option<IssuedTokens>>);

impl Antiforgery {
    /// Creates an HMAC antiforgery service. Fails for invalid options or for
    /// [`AntiforgeryTokenFormat::DataProtection`] (use [`Self::with_data_protection`]).
    pub fn new(options: AntiforgeryOptions) -> WebResult<Self> {
        options.validate()?;
        if options.token_format == AntiforgeryTokenFormat::DataProtection {
            return Err(WebError::Internal(
                "AntiforgeryTokenFormat::DataProtection needs a DataProtectionProvider; \
                 use Antiforgery::with_data_protection"
                    .to_string(),
            ));
        }
        Ok(Self {
            options,
            protectors: None,
        })
    }

    /// Creates an antiforgery service whose tokens are protected by `provider`.
    pub fn with_data_protection(
        mut options: AntiforgeryOptions,
        provider: &DataProtectionProvider,
    ) -> WebResult<Self> {
        options.token_format = AntiforgeryTokenFormat::DataProtection;
        options.validate()?;
        Ok(Self {
            options,
            protectors: Some(TokenProtectors {
                cookie: provider.create_protector(COOKIE_PURPOSE),
                request: provider.create_protector(REQUEST_PURPOSE),
            }),
        })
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
    ///
    /// Within one request, a call without `rotate` or a `session_token` override returns the
    /// tokens already issued by an earlier call (for example by a rotation during sign-in), and
    /// only the last issued cookie is written.
    pub fn get_and_store_tokens_with(
        &self,
        ctx: &RequestContext,
        token_options: AntiforgeryTokenOptions,
    ) -> WebResult<AntiforgeryTokenSet> {
        let slot = issued_tokens_slot(ctx);
        let cookie_name = self.effective_cookie_name(ctx);
        {
            let issued = slot.0.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(issued) = issued.as_ref()
                && issued.cookie_name == cookie_name
                && !token_options.rotate
                && token_options.session_token.is_none()
            {
                return Ok(issued.token_set.clone());
            }
        }

        let (cookie, secret) = {
            let issued = slot.0.lock().unwrap_or_else(|p| p.into_inner());
            let reusable = if token_options.rotate {
                None
            } else {
                issued
                    .as_ref()
                    .filter(|issued| issued.cookie_name == cookie_name)
                    .and_then(|issued| self.parse_cookie_token(&issued.cookie))
                    .or_else(|| self.read_cookie(ctx, &cookie_name))
            };
            match reusable {
                Some(token) => (token.raw, token.secret),
                None => self.generate_cookie_token()?,
            }
        };

        let cookie_opts = CookieOptions {
            path: "/".to_string(),
            domain: None,
            http_only: self.options.http_only,
            secure: ctx.is_https(),
            same_site: Some(self.options.same_site),
            max_age_secs: None,
        };
        let set_cookie = format_set_cookie(&cookie_name, &cookie, &cookie_opts);

        let session_token = match token_options.session_token {
            Some(override_val) => override_val,
            None => self.resolve_session_token(ctx),
        };
        let request_token = self.issue_request_token(&cookie, &secret, session_token.as_deref())?;
        let token_set = AntiforgeryTokenSet {
            request_token,
            header_name: self.options.header_name.clone(),
            form_field_name: self.options.form_field_name.clone(),
        };

        *slot.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(IssuedTokens {
            cookie_name,
            cookie,
            token_set: token_set.clone(),
            set_cookie,
        });
        Ok(token_set)
    }

    /// Tokens issued earlier in this request, if any (for example by a rotation on sign-in).
    pub fn issued_tokens(&self, ctx: &RequestContext) -> Option<AntiforgeryTokenSet> {
        let slot = ctx.get_typed_item::<IssuedTokensSlot>()?;
        let issued = slot.0.lock().unwrap_or_else(|p| p.into_inner());
        issued.as_ref().map(|issued| issued.token_set.clone())
    }

    /// Validates that the incoming request carries a matching antiforgery cookie and request token
    /// (from the configured header or an `application/x-www-form-urlencoded` form field).
    pub fn is_request_valid(&self, ctx: &RequestContext) -> bool {
        let cookie_name = self.effective_cookie_name(ctx);
        let Some(cookie) = self.read_cookie(ctx, &cookie_name) else {
            return false;
        };
        let Some(provided_token) = self.read_request_token(ctx) else {
            return false;
        };
        let session_token = self.resolve_session_token(ctx);
        let provided = provided_token.trim();

        match &self.protectors {
            None => {
                let Some(provided_bytes) = decode_hex_32(provided) else {
                    return false;
                };
                let Ok(expected_mac) = self.sign_bytes(&cookie.raw, session_token.as_deref())
                else {
                    return false;
                };
                bool::from(provided_bytes.ct_eq(&expected_mac))
            }
            Some(protectors) => {
                let Ok(payload) = protectors.request.unprotect_str(provided) else {
                    return false;
                };
                if payload.len() < COOKIE_TOKEN_BYTES {
                    return false;
                }
                let (secret, session) = payload.split_at(COOKIE_TOKEN_BYTES);
                let expected_session = session_token.as_deref().unwrap_or_default().as_bytes();
                bool::from(secret.ct_eq(&cookie.secret) & session.ct_eq(expected_session))
            }
        }
    }

    fn generate_cookie_token(&self) -> WebResult<(String, [u8; COOKIE_TOKEN_BYTES])> {
        let mut secret = [0u8; COOKIE_TOKEN_BYTES];
        getrandom::getrandom(&mut secret).map_err(|err| {
            WebError::Internal(format!("failed to generate antiforgery token: {err}"))
        })?;
        let raw = match &self.protectors {
            None => encode_hex(&secret),
            Some(protectors) => protectors
                .cookie
                .protect_to_string(&secret)
                .map_err(|err| WebError::Internal(format!("protect antiforgery token: {err}")))?,
        };
        Ok((raw, secret))
    }

    fn parse_cookie_token(&self, value: &str) -> Option<CookieToken> {
        let secret = match &self.protectors {
            None => decode_hex_32(value)?,
            Some(protectors) => protectors
                .cookie
                .unprotect_str(value)
                .ok()?
                .try_into()
                .ok()?,
        };
        Some(CookieToken {
            raw: value.to_string(),
            secret,
        })
    }

    fn issue_request_token(
        &self,
        cookie: &str,
        secret: &[u8; COOKIE_TOKEN_BYTES],
        session_token: Option<&str>,
    ) -> WebResult<String> {
        match &self.protectors {
            None => self.sign(cookie, session_token),
            Some(protectors) => {
                let session = session_token.unwrap_or_default().as_bytes();
                let mut payload = Vec::with_capacity(COOKIE_TOKEN_BYTES + session.len());
                payload.extend_from_slice(secret);
                payload.extend_from_slice(session);
                protectors
                    .request
                    .protect_to_string(&payload)
                    .map_err(|err| WebError::Internal(format!("protect antiforgery token: {err}")))
            }
        }
    }

    fn read_request_token(&self, ctx: &RequestContext) -> Option<String> {
        if let Some(header_token) = ctx.header(&self.options.header_name) {
            return Some(header_token.to_string());
        }

        let content_type = ctx.header(CONTENT_TYPE.as_str())?;
        let media_type = content_type.split(';').next()?.trim();
        if media_type.eq_ignore_ascii_case("multipart/form-data") {
            let boundary = multipart_boundary(content_type)?;
            return multipart_field(ctx.body(), &boundary, &self.options.form_field_name);
        }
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

    fn read_cookie(&self, ctx: &RequestContext, cookie_name: &str) -> Option<CookieToken> {
        let raw_cookie = ctx.header(COOKIE.as_str())?;
        let values = parse_cookie_values(raw_cookie, cookie_name);
        if values.len() != 1 {
            return None;
        }
        self.parse_cookie_token(values[0])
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
        options.validate()?;
        match options.token_format {
            AntiforgeryTokenFormat::Hmac => {
                let service = Antiforgery::new(options)?;
                let filter = AntiforgeryFilter::new(Arc::new(service.clone()));
                self.add_singleton_instance(service);
                self.add_singleton_instance(filter);
            }
            AntiforgeryTokenFormat::DataProtection => {
                self.add_singleton(move |ctx| {
                    let provider =
                        ctx.get_optional::<DataProtectionProvider>()?
                            .ok_or_else(|| {
                                DiError::Configuration(
                                    "antiforgery with_data_protection() requires a \
                                     DataProtectionProvider; call add_data_protection(...) first"
                                        .to_string(),
                                )
                            })?;
                    Antiforgery::with_data_protection(options.clone(), &provider)
                        .map_err(|err| DiError::Configuration(err.to_string()))
                });
                self.add_singleton(|ctx| {
                    let service = ctx.get::<Antiforgery>()?;
                    Ok(AntiforgeryFilter::new(service))
                });
            }
        }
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

        // A rejected body ends in its own error (413 / 408 / 400) without calling the
        // endpoint; checking a form token in the empty body would mask it with a 403.
        if !should_enforce
            || context.is_body_rejected()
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

fn issued_tokens_slot(ctx: &RequestContext) -> Arc<IssuedTokensSlot> {
    if let Some(slot) = ctx.get_typed_item::<IssuedTokensSlot>() {
        return slot;
    }
    ctx.insert_typed_item(IssuedTokensSlot::default());
    let slot = ctx
        .get_typed_item::<IssuedTokensSlot>()
        .unwrap_or_else(|| Arc::new(IssuedTokensSlot::default()));
    let hook = Arc::clone(&slot);
    ctx.on_starting(move |response| {
        let issued = hook.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(issued) = issued.as_ref() {
            append_set_cookie(response, &issued.set_cookie);
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
                .headers_mut()
                .insert(PRAGMA, HeaderValue::from_static("no-cache"));
        }
    });
    slot
}

/// The `boundary` parameter of a `multipart/form-data` content type (quotes removed).
fn multipart_boundary(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|param| {
        let (name, value) = param.trim().split_once('=')?;
        if !name.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let value = value.trim().trim_matches('"');
        (!value.is_empty() && value.len() <= 70).then(|| value.to_string())
    })
}

/// The value of the single non-file form field `field` in a `multipart/form-data` body.
/// A duplicate field or a malformed body yields `None`.
fn multipart_field(body: &[u8], boundary: &str, field: &str) -> Option<String> {
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let mut position = find_bytes(body, delimiter, 0)? + delimiter.len();
    let mut matched: Option<String> = None;

    loop {
        // `--` after a delimiter closes the body.
        if body.get(position..position + 2) == Some(b"--") {
            return matched;
        }
        position = skip_crlf(body, position)?;
        let headers_end = find_bytes(body, b"\r\n\r\n", position)?;
        if headers_end - position > MAX_MULTIPART_PART_HEADERS {
            return None;
        }
        let headers = std::str::from_utf8(&body[position..headers_end]).ok()?;
        let content_start = headers_end + 4;
        let mut next_delimiter = Vec::with_capacity(delimiter.len() + 2);
        next_delimiter.extend_from_slice(b"\r\n");
        next_delimiter.extend_from_slice(delimiter);
        let content_end = find_bytes(body, &next_delimiter, content_start)?;

        if multipart_part_is_field(headers, field) {
            if matched.is_some() {
                return None;
            }
            matched = Some(String::from_utf8(body[content_start..content_end].to_vec()).ok()?);
        }
        position = content_end + next_delimiter.len();
    }
}

fn multipart_part_is_field(headers: &str, field: &str) -> bool {
    headers.split("\r\n").any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if !name.trim().eq_ignore_ascii_case("content-disposition") {
            return false;
        }
        let mut params = value.split(';').map(str::trim);
        if !params
            .next()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("form-data"))
        {
            return false;
        }
        let mut name_matches = false;
        for param in params {
            let Some((key, val)) = param.split_once('=') else {
                continue;
            };
            let val = val.trim().trim_matches('"');
            match key.trim().to_ascii_lowercase().as_str() {
                "name" => name_matches = val == field,
                "filename" | "filename*" => return false,
                _ => {}
            }
        }
        name_matches
    })
}

fn skip_crlf(body: &[u8], position: usize) -> Option<usize> {
    (body.get(position..position + 2) == Some(b"\r\n")).then_some(position + 2)
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}
