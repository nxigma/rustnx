//! Building blocks shared by the remote authentication schemes, OpenID Connect and OAuth
//! (ASP.NET Core's `RemoteAuthenticationHandler`): correlation cookies, protected `state`, PKCE,
//! client authentication at the token endpoint, remote failures, and the final local sign-in.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{Method, Request, StatusCode};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rustnx_http::HttpClient;
use rustnx_web::{
    CookieOptions, DataProtectionProvider, DataProtector, RequestContext, Results, SameSite,
    WebResponse, format_set_cookie,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::claims::ClaimsPrincipal;
use crate::context::service;
use crate::cookie::{EventFuture, query_value, request_cookie, set_pending_cookies};
use crate::jwt::is_hmac;
use crate::scheme::{
    DEFAULT_RETURN_URL_PARAMETER, escape_data_string, is_local_url, redirect_location,
    redirect_response,
};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Sent as `User-Agent` to provider APIs (GitHub rejects requests without one).
const USER_AGENT_VALUE: &str = concat!("RustNX/", env!("CARGO_PKG_VERSION"));

/// How the client authenticates at the token endpoint (RFC 6749 §2.3.1, RFC 7523 §2.2,
/// OpenID Connect Core §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientAuthenticationMethod {
    /// `private_key_jwt` when a client assertion key is set; otherwise `client_secret_post`
    /// (for OpenID Connect, `client_secret_basic` when discovery's
    /// `token_endpoint_auth_methods_supported` lists only that).
    #[default]
    Auto,
    /// `client_id` and `client_secret` in the form body.
    ClientSecretPost,
    /// `Authorization: Basic` with the form-encoded `client_id` and `client_secret`.
    ClientSecretBasic,
    /// A JWT assertion signed with the client secret (HMAC); the secret is never sent.
    ClientSecretJwt,
    /// A JWT assertion signed with the client's private key ([`ClientAssertionKey`]); no shared
    /// secret is needed.
    PrivateKeyJwt,
}

/// The private key that signs `private_key_jwt` client assertions. Register its public key
/// (or a JWKS URL serving it) with the identity provider.
#[derive(Clone)]
pub struct ClientAssertionKey {
    key: EncodingKey,
    algorithm: Algorithm,
    kid: Option<String>,
}

impl ClientAssertionKey {
    /// `key` signs with `algorithm` (RS*, PS*, ES256, ES384, or EdDSA); `kid` names it in the
    /// provider's registration.
    pub fn new(key: EncodingKey, algorithm: Algorithm, kid: Option<String>) -> Self {
        Self {
            key,
            algorithm,
            kid,
        }
    }
}

/// Lifetime of a client assertion.
const CLIENT_ASSERTION_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// `client_assertion_type` for JWT client authentication (RFC 7523 §2.2).
const JWT_BEARER_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// A client's credentials for the token endpoint.
pub(crate) struct ClientCredentials<'a> {
    pub(crate) client_id: &'a str,
    pub(crate) secret: Option<&'a str>,
    pub(crate) key: Option<&'a ClientAssertionKey>,
}

impl ClientCredentials<'_> {
    /// `method` with `Auto` resolved when there is no discovery document: `private_key_jwt`
    /// with a key, `client_secret_post` with a secret, else `None` (a public client).
    pub(crate) fn resolve(
        &self,
        method: ClientAuthenticationMethod,
    ) -> Option<ClientAuthenticationMethod> {
        match method {
            ClientAuthenticationMethod::Auto if self.key.is_some() => {
                Some(ClientAuthenticationMethod::PrivateKeyJwt)
            }
            ClientAuthenticationMethod::Auto if self.secret.is_some() => {
                Some(ClientAuthenticationMethod::ClientSecretPost)
            }
            ClientAuthenticationMethod::Auto => None,
            method => Some(method),
        }
    }

    /// Checks that `method` has the credential it needs.
    pub(crate) fn validate(&self, method: ClientAuthenticationMethod) -> Result<(), &'static str> {
        match method {
            ClientAuthenticationMethod::ClientSecretPost
            | ClientAuthenticationMethod::ClientSecretBasic
            | ClientAuthenticationMethod::ClientSecretJwt
                if self.secret.is_none() =>
            {
                return Err("this client authentication method needs client_secret");
            }
            ClientAuthenticationMethod::PrivateKeyJwt if self.key.is_none() => {
                return Err("private_key_jwt needs with_client_assertion_key(...)");
            }
            _ => {}
        }
        if self.key.is_some_and(|key| is_hmac(key.algorithm)) {
            return Err(
                "the client assertion key must be asymmetric; use ClientSecretJwt for HMAC",
            );
        }
        Ok(())
    }

    /// Adds the credentials for `method` to a token request: form fields, or the returned
    /// `Authorization` header value.
    pub(crate) fn apply(
        &self,
        method: Option<ClientAuthenticationMethod>,
        token_endpoint: &str,
        now: SystemTime,
        form: &mut Vec<(&'static str, String)>,
    ) -> Result<Option<String>, String> {
        let secret = self.secret.unwrap_or_default();
        match method {
            None | Some(ClientAuthenticationMethod::Auto) => {}
            Some(ClientAuthenticationMethod::ClientSecretPost) => {
                form.push(("client_secret", secret.to_string()));
            }
            Some(ClientAuthenticationMethod::ClientSecretBasic) => {
                // RFC 6749 §2.3.1: both parts are form-encoded before Base64.
                let mut credentials = String::new();
                escape_data_string(&mut credentials, self.client_id);
                credentials.push(':');
                escape_data_string(&mut credentials, secret);
                return Ok(Some(format!("Basic {}", STANDARD.encode(credentials))));
            }
            Some(ClientAuthenticationMethod::ClientSecretJwt) => {
                let assertion = self.assertion(
                    token_endpoint,
                    now,
                    &EncodingKey::from_secret(secret.as_bytes()),
                    Header::new(Algorithm::HS256),
                )?;
                form.push((
                    "client_assertion_type",
                    JWT_BEARER_ASSERTION_TYPE.to_string(),
                ));
                form.push(("client_assertion", assertion));
            }
            Some(ClientAuthenticationMethod::PrivateKeyJwt) => {
                let key = self
                    .key
                    .ok_or("private_key_jwt needs a client assertion key")?;
                let mut header = Header::new(key.algorithm);
                header.kid = key.kid.clone();
                let assertion = self.assertion(token_endpoint, now, &key.key, header)?;
                form.push((
                    "client_assertion_type",
                    JWT_BEARER_ASSERTION_TYPE.to_string(),
                ));
                form.push(("client_assertion", assertion));
            }
        }
        Ok(None)
    }

    /// A client assertion JWT for `audience` (the token endpoint).
    fn assertion(
        &self,
        audience: &str,
        now: SystemTime,
        key: &EncodingKey,
        header: Header,
    ) -> Result<String, String> {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let claims = serde_json::json!({
            "iss": self.client_id,
            "sub": self.client_id,
            "aud": audience,
            "jti": random_token(32),
            "iat": now,
            "exp": now + CLIENT_ASSERTION_LIFETIME.as_secs(),
        });
        jsonwebtoken::encode(&header, &claims, key)
            .map_err(|error| format!("signing the client assertion failed: {error}"))
    }
}

/// Posts a token request and returns the JSON response. Errors carry the provider's `error`
/// and `error_description`, including errors some providers (GitHub) return with `200 OK`.
pub(crate) async fn token_request(
    client: &HttpClient,
    endpoint: &str,
    form: &[(&'static str, String)],
    authorization: Option<String>,
) -> Result<Map<String, Value>, String> {
    let fields: Vec<(&str, &str)> = form.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let mut request = Request::builder()
        .method("POST")
        .uri(endpoint)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, USER_AGENT_VALUE);
    if let Some(authorization) = authorization {
        request = request.header(AUTHORIZATION, authorization);
    }
    let request = request
        .body(Bytes::from(form_body(&fields)))
        .map_err(|error| format!("invalid token endpoint: {error}"))?;
    let response = client
        .send(request)
        .await
        .map_err(|error| format!("the token request failed: {error}"))?;
    let status = response.status();
    let body = serde_json::from_slice::<Map<String, Value>>(response.body()).ok();
    let error = body.as_ref().and_then(|body| {
        let error = body.get("error").and_then(Value::as_str)?;
        Some(
            match body.get("error_description").and_then(Value::as_str) {
                Some(description) => format!("{error}: {description}"),
                None => error.to_string(),
            },
        )
    });
    match (status.is_success(), error, body) {
        (_, Some(error), _) => Err(format!("the token endpoint rejected the code ({error})")),
        (false, None, _) => Err(format!("the token endpoint rejected the code ({status})")),
        (true, None, Some(body)) => Ok(body),
        (true, None, None) => Err("invalid token response: not a JSON object".to_string()),
    }
}

/// `GET endpoint` with the access token, returning the JSON body (userinfo and provider APIs).
pub(crate) async fn get_json(
    client: &HttpClient,
    endpoint: &str,
    access_token: &str,
    what: &str,
) -> Result<Value, String> {
    let request = Request::builder()
        .method("GET")
        .uri(endpoint)
        .header(AUTHORIZATION, format!("Bearer {access_token}"))
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, USER_AGENT_VALUE)
        .body(Bytes::new())
        .map_err(|error| format!("invalid {what} endpoint: {error}"))?;
    let response = client
        .send(request)
        .await
        .map_err(|error| format!("the {what} request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the {what} endpoint returned {}",
            response.status()
        ));
    }
    serde_json::from_slice(response.body())
        .map_err(|error| format!("invalid {what} response: {error}"))
}

/// The token items stored with `save_tokens`: the given tokens, and `expires_at` (RFC 3339)
/// from `expires_in`.
pub(crate) fn token_items<'a>(
    tokens: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    expires_in: Option<u64>,
    now: SystemTime,
) -> Vec<(&'a str, String)> {
    let mut stored: Vec<(&str, String)> = tokens
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value.to_string())))
        .collect();
    if let Some(expires_in) = expires_in {
        stored.push(("expires_at", rfc3339(now + Duration::from_secs(expires_in))));
    }
    stored
}

/// `expires_in` as a number or a numeric string (some providers send strings).
pub(crate) fn expires_in(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` (UTC).
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// `uri` when it is a local URL, else `fallback`. Redirect URIs often come from user input
/// (`?returnUrl=`), so absolute URLs are never followed after a remote round trip.
pub(crate) fn local_or(uri: Option<&str>, fallback: &str) -> String {
    uri.filter(|uri| is_local_url(uri))
        .unwrap_or(fallback)
        .to_string()
}

/// Defaults the round trip's redirect URI to the current URL.
pub(crate) fn default_redirect_uri(
    context: &RequestContext,
    properties: &mut AuthenticationProperties,
) {
    if properties.redirect_uri.as_deref().is_none_or(str::is_empty) {
        let current = context
            .uri()
            .path_and_query()
            .map_or("/", |value| value.as_str());
        properties.set_redirect_uri(current);
    }
}

/// Context for redirects to the provider (sign-in, and OpenID Connect sign-out).
pub struct RemoteRedirectContext {
    pub request: RequestContext,
    /// Round-trip properties; protected into `state` after the event runs.
    pub properties: AuthenticationProperties,
    /// Query parameters of the redirect (without `state`).
    pub parameters: Vec<(String, String)>,
    pub(crate) response: Option<WebResponse>,
}

impl RemoteRedirectContext {
    pub(crate) fn new(
        request: &RequestContext,
        properties: AuthenticationProperties,
        parameters: Vec<(String, String)>,
    ) -> Self {
        Self {
            request: request.clone(),
            properties,
            parameters,
            response: None,
        }
    }

    /// Sets or replaces a query parameter.
    pub fn set_parameter(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        match self.parameters.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) => *existing = value,
            None => self.parameters.push((name, value)),
        }
    }

    /// Answers with `response` instead of redirecting.
    pub fn handle_response(&mut self, response: WebResponse) {
        self.response = Some(response);
    }
}

pub(crate) type RedirectEvent =
    Arc<dyn Fn(RemoteRedirectContext) -> EventFuture<RemoteRedirectContext> + Send + Sync>;

/// Context for the `on_remote_failure` events.
pub struct RemoteFailureContext {
    pub request: RequestContext,
    pub failure: String,
    /// The round-trip properties, when `state` could be read.
    pub properties: Option<AuthenticationProperties>,
    response: Option<WebResponse>,
}

impl RemoteFailureContext {
    /// Answers with `response` (for example a redirect to an error page).
    pub fn handle_response(&mut self, response: WebResponse) {
        self.response = Some(response);
    }
}

pub(crate) type RemoteFailureEvent =
    Arc<dyn Fn(RemoteFailureContext) -> EventFuture<RemoteFailureContext> + Send + Sync>;

/// Why a callback failed, with the round-trip properties when `state` was read.
pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) properties: Option<Box<AuthenticationProperties>>,
}

impl Failure {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            properties: None,
        }
    }

    pub(crate) fn with(message: impl Into<String>, properties: &AuthenticationProperties) -> Self {
        Self {
            message: message.into(),
            properties: Some(Box::new(properties.clone())),
        }
    }
}

/// Answers a failed callback: the `on_remote_failure` response, else `400` Problem Details.
pub(crate) async fn failure_response(
    scheme: &str,
    context: &RequestContext,
    failure: Failure,
    event: Option<&RemoteFailureEvent>,
) -> WebResponse {
    tracing::info!(scheme = %scheme, failure = %failure.message, "remote sign-in failed");
    let mut ctx = RemoteFailureContext {
        request: context.clone(),
        failure: failure.message,
        properties: failure.properties.map(|properties| *properties),
        response: None,
    };
    if let Some(event) = event {
        ctx = event(ctx).await;
        if let Some(response) = ctx.response {
            return response;
        }
    }
    Results::problem(
        StatusCode::BAD_REQUEST,
        "Remote authentication failed",
        &ctx.failure,
    )
}

/// Reads `state` and checks correlation; then `error` / `access_denied` handling. Returns the
/// round-trip properties, or the response to send (an access-denied redirect) or failure.
pub(crate) fn begin_callback(
    context: &RequestContext,
    parameters: &CallbackParameters<'_>,
    state: &StateProtector,
    correlation: &Correlation,
    access_denied_path: Option<&str>,
) -> Result<Result<AuthenticationProperties, WebResponse>, Failure> {
    let raw_state = parameters
        .get("state")
        .ok_or_else(|| Failure::new("The state parameter is missing."))?;
    let mut properties = state
        .unprotect(&raw_state)
        .ok_or_else(|| Failure::new("The state is invalid."))?;
    if !correlation.validate(context, &mut properties) {
        return Err(Failure::with("Correlation failed.", &properties));
    }
    if let Some(error) = parameters.get("error") {
        if error == "access_denied"
            && let Some(path) = access_denied_path
        {
            let location =
                redirect_location(context, &properties, path, DEFAULT_RETURN_URL_PARAMETER);
            return Ok(Err(redirect_response(StatusCode::FOUND, &location, path)));
        }
        let message = match parameters.get("error_description") {
            Some(description) => format!("{error}: {description}"),
            None => error,
        };
        return Err(Failure::with(message, &properties));
    }
    Ok(Ok(properties))
}

/// Signs `principal` in with the local `sign_in_scheme` and redirects to the (local) return
/// URL.
pub(crate) async fn sign_in_and_redirect(
    context: &RequestContext,
    sign_in_scheme: Option<&str>,
    principal: ClaimsPrincipal,
    properties: AuthenticationProperties,
) -> Result<WebResponse, Failure> {
    let redirect = local_or(properties.redirect_uri.as_deref(), "/");
    let service =
        service(context).map_err(|error| Failure::with(error.to_string(), &properties))?;
    let ticket =
        AuthenticationTicket::with_principal(principal).with_properties(properties.clone());
    service
        .sign_in_with_scheme(context, sign_in_scheme, ticket)
        .await
        .map_err(|error| Failure::with(error.to_string(), &properties))?;
    Ok(redirect_response(StatusCode::FOUND, &redirect, "/"))
}

/// Checks a callback path option.
pub(crate) fn validate_callback_path(scheme: &str, name: &str, path: &str) -> Result<(), String> {
    if !path.starts_with('/') || !is_local_url(path) || path.contains('?') {
        return Err(format!(
            "{scheme}: {name} must be a local path such as \"/signin-oidc\""
        ));
    }
    Ok(())
}

/// Prefix of correlation cookie names; the scheme and a random id follow.
pub const CORRELATION_COOKIE_PREFIX: &str = ".RustNX.Correlation.";

/// Properties item holding the correlation id.
const CORRELATION_ITEM: &str = ".xsrf";

/// A random URL-safe token with `bytes` bytes of entropy from the OS CSPRNG.
pub(crate) fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer).expect("the operating system random source failed");
    URL_SAFE_NO_PAD.encode(buffer)
}

/// The PKCE `S256` challenge for `verifier` (RFC 7636 §4.2).
pub(crate) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Protects [`AuthenticationProperties`] into the `state` parameter of a remote round trip.
#[derive(Clone)]
pub(crate) struct StateProtector(DataProtector);

impl StateProtector {
    pub(crate) fn new(provider: &DataProtectionProvider, scheme: &str) -> Self {
        Self(
            provider
                .create_protector("RustNX.Auth.Remote.State.v1")
                .create_protector(scheme),
        )
    }

    pub(crate) fn protect(&self, properties: &AuthenticationProperties) -> Option<String> {
        let json = serde_json::to_vec(properties).ok()?;
        self.0.protect_to_string(&json).ok()
    }

    pub(crate) fn unprotect(&self, state: &str) -> Option<AuthenticationProperties> {
        let json = self.0.unprotect_str(state).ok()?;
        serde_json::from_slice(&json).ok()
    }
}

/// Correlation cookie settings for one scheme.
#[derive(Clone, Debug)]
pub(crate) struct Correlation {
    pub(crate) scheme: String,
    /// The callback path the cookie is scoped to.
    pub(crate) path: String,
    /// `Lax` for query callbacks; `None` (with `Secure`) for cross-site `form_post` callbacks.
    pub(crate) same_site: SameSite,
    pub(crate) lifetime: Duration,
}

impl Correlation {
    fn cookie_name(&self, id: &str) -> String {
        format!("{CORRELATION_COOKIE_PREFIX}{}.{id}", self.scheme)
    }

    fn options(&self, context: &RequestContext, max_age: i64) -> CookieOptions {
        let mut options = CookieOptions::default();
        options.path = self.path.clone();
        options.http_only = true;
        options.secure = context.is_https() || self.same_site == SameSite::None;
        options.same_site = Some(self.same_site);
        options.max_age_secs = Some(max_age);
        options
    }

    /// Starts a round trip: stores a random id in `properties` and sets a cookie that only this
    /// browser will send back to the callback.
    pub(crate) fn generate(
        &self,
        context: &RequestContext,
        properties: &mut AuthenticationProperties,
    ) {
        let id = random_token(32);
        let name = self.cookie_name(&id);
        let max_age = i64::try_from(self.lifetime.as_secs()).unwrap_or(i64::MAX);
        let header = format_set_cookie(&name, "N", &self.options(context, max_age));
        properties.set_item(CORRELATION_ITEM, id);
        set_pending_cookies(context, &name, vec![header]);
    }

    /// Finishes a round trip: whether the browser sent the cookie named in `properties`. The
    /// id is removed from `properties` and the cookie deleted, so a `state` works only once.
    pub(crate) fn validate(
        &self,
        context: &RequestContext,
        properties: &mut AuthenticationProperties,
    ) -> bool {
        let Some(id) = properties.remove_item(CORRELATION_ITEM) else {
            return false;
        };
        let name = self.cookie_name(&id);
        let present = request_cookie(context, &name).as_deref() == Some("N");
        let header = format_set_cookie(&name, "", &self.options(context, 0));
        set_pending_cookies(context, &name, vec![header]);
        present
    }
}

/// `scheme://host{path}` for the current request (honouring forwarded headers).
pub(crate) fn absolute_url(context: &RequestContext, path: &str) -> String {
    let host = context.host().unwrap_or_else(|| "localhost".to_string());
    format!("{}://{host}{path}", context.scheme())
}

/// `base` with `parameters` appended as an encoded query string.
pub(crate) fn url_with_query(base: &str, parameters: &[(String, String)]) -> String {
    let mut url = String::from(base);
    let mut separator = if base.contains('?') { '&' } else { '?' };
    for (name, value) in parameters {
        url.push(separator);
        escape_data_string(&mut url, name);
        url.push('=');
        escape_data_string(&mut url, value);
        separator = '&';
    }
    url
}

/// An `application/x-www-form-urlencoded` body for `parameters`.
pub(crate) fn form_body(parameters: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (index, (name, value)) in parameters.iter().enumerate() {
        if index > 0 {
            body.push('&');
        }
        escape_data_string(&mut body, name);
        body.push('=');
        escape_data_string(&mut body, value);
    }
    body
}

/// The callback's protocol parameters: the urlencoded body of a `POST`, otherwise the query.
pub(crate) struct CallbackParameters<'a>(Option<&'a str>);

impl<'a> CallbackParameters<'a> {
    pub(crate) fn read(context: &'a RequestContext) -> Self {
        let is_form = context.method() == Method::POST
            && context
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value.split(';').next().is_some_and(|mime| {
                        mime.trim()
                            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                    })
                });
        if is_form {
            Self(std::str::from_utf8(context.body()).ok())
        } else {
            Self(context.query())
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<String> {
        query_value(self.0, name).filter(|value| !value.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc3339_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            rfc3339(UNIX_EPOCH + Duration::from_secs(1_709_251_199)),
            "2024-02-29T23:59:59Z"
        );
        assert_eq!(
            rfc3339(UNIX_EPOCH + Duration::from_secs(4_102_444_800)),
            "2100-01-01T00:00:00Z"
        );
    }

    #[test]
    fn reads_expires_in_as_number_or_string() {
        assert_eq!(expires_in(Some(&serde_json::json!(3600))), Some(3600));
        assert_eq!(expires_in(Some(&serde_json::json!("3600"))), Some(3600));
        assert_eq!(expires_in(Some(&serde_json::json!(null))), None);
        assert_eq!(expires_in(None), None);
    }

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_tokens_are_url_safe_and_distinct() {
        let a = random_token(32);
        assert_eq!(a.len(), 43);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(a, random_token(32));
    }

    #[test]
    fn builds_query_strings() {
        let params = vec![
            ("scope".to_string(), "openid profile".to_string()),
            ("redirect_uri".to_string(), "https://app/cb".to_string()),
        ];
        assert_eq!(
            url_with_query("https://id/authorize", &params),
            "https://id/authorize?scope=openid%20profile&redirect_uri=https%3A%2F%2Fapp%2Fcb"
        );
        assert_eq!(
            url_with_query("https://id/authorize?tenant=x", &params[..1]),
            "https://id/authorize?tenant=x&scope=openid%20profile"
        );
        assert_eq!(form_body(&[("a", "1 2"), ("b", "&")]), "a=1%202&b=%26");
    }
}
