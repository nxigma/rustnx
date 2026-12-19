//! OpenID Connect sign-in (ASP.NET Core's `AddOpenIdConnect`): authorization code flow with
//! PKCE, discovery, ID token validation, and federated sign-out.
//!
//! The scheme is a *remote* scheme: it never authenticates requests itself. Its challenge
//! redirects the browser to the identity provider; the provider redirects back to
//! [`OpenIdConnectOptions::callback_path`], where the handler exchanges the code, validates the
//! ID token, and signs the user in with a local scheme (usually cookies).

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use http::{Request, StatusCode};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header};
use rustnx_http::HttpClient;
use rustnx_web::{
    DataProtectionProvider, RequestContext, Results, SameSite, WebError, WebResponse, WebResult,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::context::service;
use crate::cookie::EventFuture;
use crate::jwks::{
    Clock, ConfigurationManager, DEFAULT_ASYMMETRIC_ALGORITHMS, DEFAULT_AUTOMATIC_REFRESH_INTERVAL,
    DEFAULT_REFRESH_INTERVAL, OpenIdConfiguration, metadata_address_for,
};
use crate::jwt::{TokenValidator, claims_to_principal, is_hmac};
use crate::remote::{
    CallbackParameters, Correlation, StateProtector, absolute_url, form_body, pkce_challenge,
    random_token, url_with_query,
};
use crate::scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    DEFAULT_RETURN_URL_PARAMETER, HandleRequestFuture, escape_data_string, is_local_url,
    redirect_location, redirect_response,
};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default scheme name for OpenID Connect.
pub const OPENID_CONNECT_SCHEME: &str = "OpenIdConnect";

/// Default path the identity provider redirects back to after sign-in.
pub const DEFAULT_CALLBACK_PATH: &str = "/signin-oidc";

/// Default path the identity provider redirects back to after sign-out.
pub const DEFAULT_SIGNED_OUT_CALLBACK_PATH: &str = "/signout-callback-oidc";

/// Default lifetime of a sign-in round trip (correlation cookie).
pub const DEFAULT_REMOTE_AUTHENTICATION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Default allowed clock skew when validating ID tokens.
pub const DEFAULT_TOKEN_CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);

const NONCE_ITEM: &str = ".nonce";
const CODE_VERIFIER_ITEM: &str = "code_verifier";

/// Protocol claims removed from the ID token before it becomes the user's identity (ASP.NET
/// Core's default `ClaimActions`).
const PROTOCOL_CLAIMS: &[&str] = &[
    "nonce", "aud", "azp", "acr", "iss", "iat", "nbf", "exp", "at_hash", "c_hash", "ipaddr",
    "platf", "ver",
];

/// How the client authenticates at the token endpoint (RFC 6749 §2.3.1, RFC 7523 §2.2,
/// OpenID Connect Core §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientAuthenticationMethod {
    /// `private_key_jwt` when a client assertion key is set; otherwise `client_secret_post`
    /// unless the discovery document's `token_endpoint_auth_methods_supported` lists only
    /// `client_secret_basic`.
    #[default]
    Auto,
    /// `client_id` and `client_secret` in the form body.
    ClientSecretPost,
    /// `Authorization: Basic` with the form-encoded `client_id` and `client_secret`.
    ClientSecretBasic,
    /// A JWT assertion signed with the client secret (HMAC); the secret is never sent.
    ClientSecretJwt,
    /// A JWT assertion signed with the client's private key
    /// ([`OpenIdConnectOptions::with_client_assertion_key`]); no shared secret is needed.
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

/// How the identity provider returns the authorization response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpenIdConnectResponseMode {
    /// A redirect with the code in the query string. Correlation cookies use `SameSite=Lax`.
    #[default]
    Query,
    /// An auto-submitted cross-site `POST` (ASP.NET Core's default). Correlation cookies need
    /// `SameSite=None; Secure`, so the app must be served over HTTPS.
    FormPost,
}

/// Configuration for [`OpenIdConnectHandler`].
#[derive(Clone)]
#[non_exhaustive]
pub struct OpenIdConnectOptions {
    pub scheme_name: String,
    /// The issuer; discovery is read from `{authority}/.well-known/openid-configuration`.
    pub authority: Option<String>,
    /// An explicit discovery document address (instead of `authority`).
    pub metadata_address: Option<String>,
    pub client_id: String,
    /// Sent to the token endpoint (`client_secret_post`). Public clients omit it and rely on
    /// PKCE.
    pub client_secret: Option<String>,
    /// How the client authenticates to the token endpoint (default: from discovery).
    pub client_authentication: ClientAuthenticationMethod,
    /// Signs `private_key_jwt` client assertions.
    pub client_assertion_key: Option<ClientAssertionKey>,
    /// Scopes requested; must include `openid`.
    pub scopes: Vec<String>,
    pub callback_path: String,
    pub signed_out_callback_path: String,
    /// Where the browser lands after sign-out when no redirect URI was given.
    pub signed_out_redirect_uri: String,
    /// Local scheme that persists the signed-in user (default: the default sign-in scheme).
    pub sign_in_scheme: Option<String>,
    /// Where `error=access_denied` (the user declined) redirects, with the return URL. Without
    /// it, it is a remote failure.
    pub access_denied_path: Option<String>,
    pub response_mode: OpenIdConnectResponseMode,
    /// Sends a PKCE `S256` challenge (default `true`).
    pub use_pkce: bool,
    /// Stores `id_token`, `access_token`, `refresh_token`, `token_type`, and `expires_at` in the
    /// sign-in ticket, for `ctx.get_token(...)`.
    pub save_tokens: bool,
    /// Adds claims from the userinfo endpoint (default `false`).
    pub get_claims_from_user_info_endpoint: bool,
    pub require_https_metadata: bool,
    pub remote_authentication_timeout: Duration,
    pub token_clock_skew: Duration,
    pub role_claim: String,
    pub automatic_refresh_interval: Duration,
    pub refresh_interval: Duration,
    pub events: OpenIdConnectEvents,
    http_client: Option<Arc<HttpClient>>,
    clock: Option<Clock>,
}

impl Default for OpenIdConnectOptions {
    fn default() -> Self {
        Self {
            scheme_name: OPENID_CONNECT_SCHEME.to_string(),
            authority: None,
            metadata_address: None,
            client_id: String::new(),
            client_secret: None,
            client_authentication: ClientAuthenticationMethod::Auto,
            client_assertion_key: None,
            scopes: vec!["openid".to_string(), "profile".to_string()],
            callback_path: DEFAULT_CALLBACK_PATH.to_string(),
            signed_out_callback_path: DEFAULT_SIGNED_OUT_CALLBACK_PATH.to_string(),
            signed_out_redirect_uri: "/".to_string(),
            sign_in_scheme: None,
            access_denied_path: None,
            response_mode: OpenIdConnectResponseMode::Query,
            use_pkce: true,
            save_tokens: false,
            get_claims_from_user_info_endpoint: false,
            require_https_metadata: true,
            remote_authentication_timeout: DEFAULT_REMOTE_AUTHENTICATION_TIMEOUT,
            token_clock_skew: DEFAULT_TOKEN_CLOCK_SKEW,
            role_claim: "role".to_string(),
            automatic_refresh_interval: DEFAULT_AUTOMATIC_REFRESH_INTERVAL,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            events: OpenIdConnectEvents::default(),
            http_client: None,
            clock: None,
        }
    }
}

impl OpenIdConnectOptions {
    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
        self
    }

    pub fn with_authority(&mut self, authority: impl Into<String>) -> &mut Self {
        self.authority = Some(authority.into());
        self
    }

    pub fn with_metadata_address(&mut self, address: impl Into<String>) -> &mut Self {
        self.metadata_address = Some(address.into());
        self
    }

    pub fn with_client_id(&mut self, client_id: impl Into<String>) -> &mut Self {
        self.client_id = client_id.into();
        self
    }

    pub fn with_client_secret(&mut self, secret: impl Into<String>) -> &mut Self {
        self.client_secret = Some(secret.into());
        self
    }

    pub fn with_client_authentication(&mut self, method: ClientAuthenticationMethod) -> &mut Self {
        self.client_authentication = method;
        self
    }

    /// Authenticates to the token endpoint with `private_key_jwt` assertions signed by `key`.
    pub fn with_client_assertion_key(&mut self, key: ClientAssertionKey) -> &mut Self {
        self.client_assertion_key = Some(key);
        self
    }

    /// Adds a scope to request.
    pub fn with_scope(&mut self, scope: impl Into<String>) -> &mut Self {
        let scope = scope.into();
        if !self.scopes.contains(&scope) {
            self.scopes.push(scope);
        }
        self
    }

    pub fn with_callback_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.callback_path = path.into();
        self
    }

    pub fn with_signed_out_callback_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.signed_out_callback_path = path.into();
        self
    }

    pub fn with_signed_out_redirect_uri(&mut self, uri: impl Into<String>) -> &mut Self {
        self.signed_out_redirect_uri = uri.into();
        self
    }

    pub fn with_sign_in_scheme(&mut self, scheme: impl Into<String>) -> &mut Self {
        self.sign_in_scheme = Some(scheme.into());
        self
    }

    pub fn with_access_denied_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.access_denied_path = Some(path.into());
        self
    }

    pub fn with_response_mode(&mut self, mode: OpenIdConnectResponseMode) -> &mut Self {
        self.response_mode = mode;
        self
    }

    pub fn with_save_tokens(&mut self, save: bool) -> &mut Self {
        self.save_tokens = save;
        self
    }

    pub fn with_user_info(&mut self, enabled: bool) -> &mut Self {
        self.get_claims_from_user_info_endpoint = enabled;
        self
    }

    /// Allows `http` metadata. Only for local development.
    pub fn with_require_https_metadata(&mut self, require: bool) -> &mut Self {
        self.require_https_metadata = require;
        self
    }

    /// Talks to the identity provider with `client` instead of the `HttpClient` in DI.
    pub fn with_http_client(&mut self, client: Arc<HttpClient>) -> &mut Self {
        self.http_client = Some(client);
        self
    }

    /// Replaces the clock used for key refresh scheduling and `expires_at` (for tests).
    pub fn with_clock<F>(&mut self, clock: F) -> &mut Self
    where
        F: Fn() -> SystemTime + Send + Sync + 'static,
    {
        self.clock = Some(Arc::new(clock));
        self
    }

    fn metadata(&self) -> Option<String> {
        self.metadata_address
            .clone()
            .or_else(|| self.authority.as_deref().map(metadata_address_for))
    }

    /// Checks the options; `add_openid_connect` runs this when the application is built.
    pub fn validate(&self) -> Result<(), String> {
        let fail = |message: &str| Err(format!("OpenID Connect: {message}"));
        if self.scheme_name.trim().is_empty() {
            return fail("scheme name must not be empty");
        }
        if self.client_id.trim().is_empty() {
            return fail("client_id is required");
        }
        if self.metadata().is_none() {
            return fail("set authority or metadata_address");
        }
        if !self.scopes.iter().any(|scope| scope == "openid") {
            return fail("scopes must include \"openid\"");
        }
        for (name, path) in [
            ("callback_path", &self.callback_path),
            ("signed_out_callback_path", &self.signed_out_callback_path),
        ] {
            if !path.starts_with('/') || !is_local_url(path) || path.contains('?') {
                return Err(format!(
                    "OpenID Connect: {name} must be a local path such as \"/signin-oidc\""
                ));
            }
        }
        if self.callback_path == self.signed_out_callback_path {
            return fail("callback_path and signed_out_callback_path must differ");
        }
        if self.sign_in_scheme.as_deref() == Some(self.scheme_name.as_str()) {
            return fail("sign_in_scheme must be a local scheme such as cookies, not itself");
        }
        if !self.use_pkce && self.client_secret.is_none() && self.client_assertion_key.is_none() {
            return fail("a public client (no client_secret) must use PKCE");
        }
        match self.client_authentication {
            ClientAuthenticationMethod::ClientSecretPost
            | ClientAuthenticationMethod::ClientSecretBasic
            | ClientAuthenticationMethod::ClientSecretJwt
                if self.client_secret.is_none() =>
            {
                return fail("this client authentication method needs client_secret");
            }
            ClientAuthenticationMethod::PrivateKeyJwt if self.client_assertion_key.is_none() => {
                return fail("private_key_jwt needs with_client_assertion_key(...)");
            }
            _ => {}
        }
        if let Some(key) = &self.client_assertion_key
            && is_hmac(key.algorithm)
        {
            return fail(
                "the client assertion key must be asymmetric; use ClientSecretJwt for HMAC",
            );
        }
        if self.refresh_interval > self.automatic_refresh_interval {
            return fail("refresh_interval must not exceed automatic_refresh_interval");
        }
        Ok(())
    }
}

type RedirectEvent = Arc<
    dyn Fn(OpenIdConnectRedirectContext) -> EventFuture<OpenIdConnectRedirectContext> + Send + Sync,
>;
type TokenValidatedEvent = Arc<
    dyn Fn(OpenIdConnectTokenValidatedContext) -> EventFuture<OpenIdConnectTokenValidatedContext>
        + Send
        + Sync,
>;
type RemoteFailureEvent =
    Arc<dyn Fn(RemoteFailureContext) -> EventFuture<RemoteFailureContext> + Send + Sync>;

/// Hooks into OpenID Connect (ASP.NET Core's `OpenIdConnectEvents`).
#[derive(Clone, Default)]
pub struct OpenIdConnectEvents {
    redirect_to_identity_provider: Option<RedirectEvent>,
    redirect_to_identity_provider_for_sign_out: Option<RedirectEvent>,
    token_validated: Option<TokenValidatedEvent>,
    remote_failure: Option<RemoteFailureEvent>,
}

impl OpenIdConnectEvents {
    /// Runs before the browser is sent to the authorization endpoint. It may add parameters
    /// (`prompt`, `login_hint`, `acr_values`, ...) or answer with its own response (for
    /// example `401` for API calls).
    pub fn on_redirect_to_identity_provider<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(OpenIdConnectRedirectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OpenIdConnectRedirectContext> + Send + 'static,
    {
        self.redirect_to_identity_provider = Some(Arc::new(move |c| Box::pin(handler(c))));
        self
    }

    /// Runs before the browser is sent to the end-session endpoint.
    pub fn on_redirect_to_identity_provider_for_sign_out<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(OpenIdConnectRedirectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OpenIdConnectRedirectContext> + Send + 'static,
    {
        self.redirect_to_identity_provider_for_sign_out =
            Some(Arc::new(move |c| Box::pin(handler(c))));
        self
    }

    /// Runs after the ID token is validated, before the user is signed in. It may change the
    /// principal and properties or reject the sign-in.
    pub fn on_token_validated<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(OpenIdConnectTokenValidatedContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OpenIdConnectTokenValidatedContext> + Send + 'static,
    {
        self.token_validated = Some(Arc::new(move |c| Box::pin(handler(c))));
        self
    }

    /// Runs when the callback fails. Without a handled response the browser gets `400`
    /// Problem Details.
    pub fn on_remote_failure<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(RemoteFailureContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = RemoteFailureContext> + Send + 'static,
    {
        self.remote_failure = Some(Arc::new(move |c| Box::pin(handler(c))));
        self
    }
}

/// Context for redirects to the identity provider (sign-in and sign-out).
pub struct OpenIdConnectRedirectContext {
    pub request: RequestContext,
    /// Round-trip properties; protected into `state` after the event runs.
    pub properties: AuthenticationProperties,
    /// Query parameters of the redirect (without `state`).
    pub parameters: Vec<(String, String)>,
    response: Option<WebResponse>,
}

impl OpenIdConnectRedirectContext {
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

/// Tokens returned by the token endpoint.
#[derive(Debug, Clone, Default, Deserialize)]
#[non_exhaustive]
pub struct OpenIdConnectTokens {
    pub id_token: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_type: Option<String>,
    pub expires_in: Option<u64>,
}

/// Context for [`OpenIdConnectEvents::on_token_validated`].
pub struct OpenIdConnectTokenValidatedContext {
    pub request: RequestContext,
    pub principal: ClaimsPrincipal,
    pub properties: AuthenticationProperties,
    pub tokens: OpenIdConnectTokens,
    failure: Option<String>,
}

impl OpenIdConnectTokenValidatedContext {
    /// Rejects the sign-in.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.failure = Some(message.into());
    }
}

/// Context for [`OpenIdConnectEvents::on_remote_failure`].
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

struct Failure {
    message: String,
    properties: Option<Box<AuthenticationProperties>>,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            properties: None,
        }
    }

    fn with(message: impl Into<String>, properties: &AuthenticationProperties) -> Self {
        Self {
            message: message.into(),
            properties: Some(Box::new(properties.clone())),
        }
    }
}

#[derive(Deserialize)]
struct TokenError {
    error: Option<String>,
    error_description: Option<String>,
}

/// The OpenID Connect remote scheme. See the [module docs](self).
pub struct OpenIdConnectHandler {
    options: OpenIdConnectOptions,
    manager: Arc<ConfigurationManager>,
    client: Arc<HttpClient>,
    state: StateProtector,
    correlation: Correlation,
    validator: TokenValidator,
    clock: Clock,
}

impl OpenIdConnectHandler {
    /// Creates the handler. `client` is used when the options do not name one; without either,
    /// a default [`HttpClient`] is used.
    pub fn new(
        options: OpenIdConnectOptions,
        provider: &DataProtectionProvider,
        client: Option<Arc<HttpClient>>,
    ) -> Result<Self, String> {
        options.validate()?;
        let client = options
            .http_client
            .clone()
            .or(client)
            .unwrap_or_else(|| Arc::new(HttpClient::new()));
        let clock: Clock = options
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(SystemTime::now));
        let metadata = options.metadata().unwrap_or_default();
        let manager = ConfigurationManager::for_metadata_address(metadata, Arc::clone(&client))
            .with_automatic_refresh_interval(options.automatic_refresh_interval)
            .with_refresh_interval(options.refresh_interval)
            .with_require_https(options.require_https_metadata)
            .with_clock(Arc::clone(&clock));
        manager
            .validate()
            .map_err(|error| format!("OpenID Connect: {error}"))?;
        let correlation = Correlation {
            scheme: options.scheme_name.clone(),
            path: options.callback_path.clone(),
            same_site: match options.response_mode {
                OpenIdConnectResponseMode::Query => SameSite::Lax,
                OpenIdConnectResponseMode::FormPost => SameSite::None,
            },
            lifetime: options.remote_authentication_timeout,
        };
        // OpenID Connect Core §10.1: HS* ID tokens are keyed with the client secret, which only
        // this client and the provider know. Public clients accept asymmetric algorithms only.
        let mut valid_algorithms = DEFAULT_ASYMMETRIC_ALGORITHMS.to_vec();
        let symmetric_key = options.client_secret.as_ref().map(|secret| {
            valid_algorithms.extend([Algorithm::HS256, Algorithm::HS384, Algorithm::HS512]);
            DecodingKey::from_secret(secret.as_bytes())
        });
        let validator = TokenValidator {
            issuer: None,
            audience: Some(options.client_id.clone()),
            validate_audience: true,
            validate_exp: true,
            validate_nbf: true,
            leeway_secs: options.token_clock_skew.as_secs(),
            valid_algorithms,
            symmetric_key,
        };
        Ok(Self {
            state: StateProtector::new(provider, &options.scheme_name),
            options,
            manager: Arc::new(manager),
            client,
            correlation,
            validator,
            clock,
        })
    }

    /// The discovery and key cache.
    pub fn configuration_manager(&self) -> &Arc<ConfigurationManager> {
        &self.manager
    }

    async fn metadata(&self) -> Result<OpenIdConfiguration, String> {
        let configuration =
            self.manager.get_configuration().await.map_err(|error| {
                format!("the identity provider metadata is unavailable: {error}")
            })?;
        configuration
            .metadata()
            .cloned()
            .ok_or_else(|| "the identity provider metadata is unavailable".to_string())
    }

    async fn challenge_response(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let metadata = self.metadata().await.map_err(WebError::Internal)?;
        let endpoint = metadata.authorization_endpoint.clone().ok_or_else(|| {
            WebError::Internal(
                "OpenID Connect: the discovery document has no authorization_endpoint".to_string(),
            )
        })?;
        let mut properties = properties.clone();
        if properties.redirect_uri.as_deref().is_none_or(str::is_empty) {
            let current = context
                .uri()
                .path_and_query()
                .map_or("/", |value| value.as_str());
            properties.set_redirect_uri(current);
        }

        let nonce = random_token(32);
        properties.set_item(NONCE_ITEM, nonce.clone());
        let mut parameters = vec![
            ("client_id".to_string(), self.options.client_id.clone()),
            (
                "redirect_uri".to_string(),
                absolute_url(context, &self.options.callback_path),
            ),
            ("response_type".to_string(), "code".to_string()),
            ("scope".to_string(), self.options.scopes.join(" ")),
            ("nonce".to_string(), nonce),
        ];
        if self.options.use_pkce {
            let verifier = random_token(32);
            parameters.push(("code_challenge".to_string(), pkce_challenge(&verifier)));
            parameters.push(("code_challenge_method".to_string(), "S256".to_string()));
            properties.set_item(CODE_VERIFIER_ITEM, verifier);
        }
        if self.options.response_mode == OpenIdConnectResponseMode::FormPost {
            parameters.push(("response_mode".to_string(), "form_post".to_string()));
        }
        self.correlation.generate(context, &mut properties);

        let mut redirect = OpenIdConnectRedirectContext {
            request: context.clone(),
            properties,
            parameters,
            response: None,
        };
        if let Some(event) = &self.options.events.redirect_to_identity_provider {
            redirect = event(redirect).await;
            if let Some(response) = redirect.response {
                return Ok(response);
            }
        }
        let state = self.state.protect(&redirect.properties).ok_or_else(|| {
            WebError::Internal("OpenID Connect: protecting state failed".to_string())
        })?;
        redirect.parameters.push(("state".to_string(), state));
        let location = url_with_query(&endpoint, &redirect.parameters);
        Ok(redirect_response(StatusCode::FOUND, &location, "/"))
    }

    async fn handle_callback(&self, context: &RequestContext) -> WebResult<WebResponse> {
        match self.process_callback(context).await {
            Ok(response) => Ok(response),
            Err(failure) => {
                tracing::info!(scheme = %self.options.scheme_name, failure = %failure.message, "remote sign-in failed");
                let mut ctx = RemoteFailureContext {
                    request: context.clone(),
                    failure: failure.message,
                    properties: failure.properties.map(|properties| *properties),
                    response: None,
                };
                if let Some(event) = &self.options.events.remote_failure {
                    ctx = event(ctx).await;
                    if let Some(response) = ctx.response {
                        return Ok(response);
                    }
                }
                Ok(Results::problem(
                    StatusCode::BAD_REQUEST,
                    "Remote authentication failed",
                    &ctx.failure,
                ))
            }
        }
    }

    async fn process_callback(&self, context: &RequestContext) -> Result<WebResponse, Failure> {
        let parameters = CallbackParameters::read(context);
        let state = parameters
            .get("state")
            .ok_or_else(|| Failure::new("The state parameter is missing."))?;
        let mut properties = self
            .state
            .unprotect(&state)
            .ok_or_else(|| Failure::new("The state is invalid."))?;
        if !self.correlation.validate(context, &mut properties) {
            return Err(Failure::with("Correlation failed.", &properties));
        }

        if let Some(error) = parameters.get("error") {
            if error == "access_denied"
                && let Some(path) = &self.options.access_denied_path
            {
                let location =
                    redirect_location(context, &properties, path, DEFAULT_RETURN_URL_PARAMETER);
                return Ok(redirect_response(StatusCode::FOUND, &location, path));
            }
            let message = match parameters.get("error_description") {
                Some(description) => format!("{error}: {description}"),
                None => error,
            };
            return Err(Failure::with(message, &properties));
        }
        let code = parameters
            .get("code")
            .ok_or_else(|| Failure::with("The authorization code is missing.", &properties))?;
        let metadata = self
            .metadata()
            .await
            .map_err(|message| Failure::with(message, &properties))?;

        let tokens = self
            .redeem(context, &metadata, &code, &properties)
            .await
            .map_err(|message| Failure::with(message, &properties))?;
        let id_token = tokens
            .id_token
            .clone()
            .ok_or_else(|| Failure::with("The token response has no id_token.", &properties))?;
        let claims = self
            .validator
            .validate_remote(&self.manager, &id_token)
            .await
            .map_err(|error| {
                Failure::with(format!("The ID token is invalid: {error}"), &properties)
            })?;

        let expected_nonce = properties.remove_item(NONCE_ITEM);
        let nonce = claims.get("nonce").and_then(Value::as_str);
        if expected_nonce.is_none() || nonce != expected_nonce.as_deref() {
            return Err(Failure::with("The nonce is invalid.", &properties));
        }
        if let Some(azp) = claims.get("azp").and_then(Value::as_str)
            && azp != self.options.client_id
        {
            return Err(Failure::with("The ID token's azp is invalid.", &properties));
        }
        properties.remove_item(CODE_VERIFIER_ITEM);
        let subject = claims
            .get("sub")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::with("The ID token has no sub.", &properties))?
            .to_string();

        let mut principal = claims_to_principal(
            claims,
            &self.options.scheme_name,
            &self.options.role_claim,
            PROTOCOL_CLAIMS,
        );
        if self.options.get_claims_from_user_info_endpoint
            && let (Some(endpoint), Some(access_token)) =
                (&metadata.userinfo_endpoint, &tokens.access_token)
        {
            let user_info = self
                .user_info(endpoint, access_token)
                .await
                .map_err(|message| Failure::with(message, &properties))?;
            if user_info.get("sub").and_then(Value::as_str) != Some(subject.as_str()) {
                return Err(Failure::with(
                    "The userinfo sub does not match the ID token.",
                    &properties,
                ));
            }
            merge_claims(&mut principal, user_info, &self.options.role_claim);
        }
        if self.options.save_tokens {
            self.store_tokens(&mut properties, &tokens);
        }

        if let Some(event) = &self.options.events.token_validated {
            let validated = event(OpenIdConnectTokenValidatedContext {
                request: context.clone(),
                principal,
                properties,
                tokens,
                failure: None,
            })
            .await;
            if let Some(message) = validated.failure {
                return Err(Failure::with(message, &validated.properties));
            }
            principal = validated.principal;
            properties = validated.properties;
        }

        let redirect = local_or(properties.redirect_uri.as_deref(), "/");
        let service =
            service(context).map_err(|error| Failure::with(error.to_string(), &properties))?;
        let ticket =
            AuthenticationTicket::with_principal(principal).with_properties(properties.clone());
        service
            .sign_in_with_scheme(context, self.options.sign_in_scheme.as_deref(), ticket)
            .await
            .map_err(|error| Failure::with(error.to_string(), &properties))?;
        Ok(redirect_response(StatusCode::FOUND, &redirect, "/"))
    }

    /// The method actually used: `Auto` resolved against the options and discovery. `None`
    /// for a public client.
    fn client_authentication(
        &self,
        metadata: &OpenIdConfiguration,
    ) -> Option<ClientAuthenticationMethod> {
        match self.options.client_authentication {
            ClientAuthenticationMethod::Auto => {
                if self.options.client_assertion_key.is_some() {
                    return Some(ClientAuthenticationMethod::PrivateKeyJwt);
                }
                self.options.client_secret.as_ref()?;
                let supported = &metadata.token_endpoint_auth_methods_supported;
                let basic_only = !supported.is_empty()
                    && !supported.iter().any(|m| m == "client_secret_post")
                    && supported.iter().any(|m| m == "client_secret_basic");
                Some(if basic_only {
                    ClientAuthenticationMethod::ClientSecretBasic
                } else {
                    ClientAuthenticationMethod::ClientSecretPost
                })
            }
            method => Some(method),
        }
    }

    /// A client assertion JWT for `audience` (the token endpoint).
    fn client_assertion(
        &self,
        audience: &str,
        key: &EncodingKey,
        header: Header,
    ) -> Result<String, String> {
        let now = (self.clock)()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let claims = serde_json::json!({
            "iss": self.options.client_id,
            "sub": self.options.client_id,
            "aud": audience,
            "jti": random_token(32),
            "iat": now,
            "exp": now + CLIENT_ASSERTION_LIFETIME.as_secs(),
        });
        jsonwebtoken::encode(&header, &claims, key)
            .map_err(|error| format!("signing the client assertion failed: {error}"))
    }

    /// Exchanges the authorization code at the token endpoint.
    async fn redeem(
        &self,
        context: &RequestContext,
        metadata: &OpenIdConfiguration,
        code: &str,
        properties: &AuthenticationProperties,
    ) -> Result<OpenIdConnectTokens, String> {
        let endpoint = metadata
            .token_endpoint
            .as_deref()
            .ok_or("the discovery document has no token_endpoint")?;
        let redirect_uri = absolute_url(context, &self.options.callback_path);
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", self.options.client_id.as_str()),
        ];
        let mut basic = None;
        let assertion;
        let secret = self.options.client_secret.as_deref().unwrap_or_default();
        match self.client_authentication(metadata) {
            None => {}
            Some(ClientAuthenticationMethod::ClientSecretBasic) => {
                // RFC 6749 §2.3.1: both parts are form-encoded before Base64.
                let mut credentials = String::new();
                escape_data_string(&mut credentials, &self.options.client_id);
                credentials.push(':');
                escape_data_string(&mut credentials, secret);
                basic = Some(format!("Basic {}", STANDARD.encode(credentials)));
            }
            Some(ClientAuthenticationMethod::ClientSecretJwt) => {
                assertion = self.client_assertion(
                    endpoint,
                    &EncodingKey::from_secret(secret.as_bytes()),
                    Header::new(Algorithm::HS256),
                )?;
                form.push(("client_assertion_type", JWT_BEARER_ASSERTION_TYPE));
                form.push(("client_assertion", &assertion));
            }
            Some(ClientAuthenticationMethod::PrivateKeyJwt) => {
                let key = self
                    .options
                    .client_assertion_key
                    .as_ref()
                    .ok_or("private_key_jwt needs a client assertion key")?;
                let mut header = Header::new(key.algorithm);
                header.kid = key.kid.clone();
                assertion = self.client_assertion(endpoint, &key.key, header)?;
                form.push(("client_assertion_type", JWT_BEARER_ASSERTION_TYPE));
                form.push(("client_assertion", &assertion));
            }
            Some(_) => form.push(("client_secret", secret)),
        }
        if let Some(verifier) = properties.item(CODE_VERIFIER_ITEM) {
            form.push(("code_verifier", verifier));
        }
        let mut request = Request::builder()
            .method("POST")
            .uri(endpoint)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json");
        if let Some(basic) = basic {
            request = request.header(AUTHORIZATION, basic);
        }
        let request = request
            .body(Bytes::from(form_body(&form)))
            .map_err(|error| format!("invalid token endpoint: {error}"))?;
        let response = self
            .client
            .send(request)
            .await
            .map_err(|error| format!("the token request failed: {error}"))?;
        let status = response.status();
        let body = response.into_body();
        if !status.is_success() {
            let detail = serde_json::from_slice::<TokenError>(&body)
                .ok()
                .and_then(|error| match (error.error, error.error_description) {
                    (Some(error), Some(description)) => Some(format!("{error}: {description}")),
                    (Some(error), None) => Some(error),
                    _ => None,
                })
                .unwrap_or_else(|| status.to_string());
            return Err(format!("the token endpoint rejected the code ({detail})"));
        }
        serde_json::from_slice(&body).map_err(|error| format!("invalid token response: {error}"))
    }

    async fn user_info(
        &self,
        endpoint: &str,
        access_token: &str,
    ) -> Result<Map<String, Value>, String> {
        let request = Request::builder()
            .method("GET")
            .uri(endpoint)
            .header(AUTHORIZATION, format!("Bearer {access_token}"))
            .header(ACCEPT, "application/json")
            .body(Bytes::new())
            .map_err(|error| format!("invalid userinfo endpoint: {error}"))?;
        let response = self
            .client
            .send(request)
            .await
            .map_err(|error| format!("the userinfo request failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "the userinfo endpoint returned {}",
                response.status()
            ));
        }
        serde_json::from_slice(response.body())
            .map_err(|error| format!("invalid userinfo response: {error}"))
    }

    fn store_tokens(
        &self,
        properties: &mut AuthenticationProperties,
        tokens: &OpenIdConnectTokens,
    ) {
        let mut stored: Vec<(&str, String)> = Vec::new();
        for (name, value) in [
            ("id_token", &tokens.id_token),
            ("access_token", &tokens.access_token),
            ("refresh_token", &tokens.refresh_token),
            ("token_type", &tokens.token_type),
        ] {
            if let Some(value) = value {
                stored.push((name, value.clone()));
            }
        }
        if let Some(expires_in) = tokens.expires_in {
            stored.push((
                "expires_at",
                rfc3339((self.clock)() + Duration::from_secs(expires_in)),
            ));
        }
        properties.store_tokens(stored);
    }

    async fn sign_out_response(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let mut properties = properties.clone();
        if properties.redirect_uri.as_deref().is_none_or(str::is_empty) {
            properties.set_redirect_uri(self.options.signed_out_redirect_uri.clone());
        }
        let metadata = self.metadata().await.map_err(WebError::Internal)?;
        let Some(endpoint) = metadata.end_session_endpoint.clone() else {
            // The provider does not support RP-initiated logout: only the local sign-out runs.
            let redirect = local_or(properties.redirect_uri.as_deref(), "/");
            return Ok(redirect_response(StatusCode::FOUND, &redirect, "/"));
        };

        let mut parameters = vec![
            ("client_id".to_string(), self.options.client_id.clone()),
            (
                "post_logout_redirect_uri".to_string(),
                absolute_url(context, &self.options.signed_out_callback_path),
            ),
        ];
        // The ID token from the local session tells the provider who is signing out.
        if let Ok(service) = service(context)
            && let Ok(result) = service
                .authenticate_with_scheme(context, self.options.sign_in_scheme.as_deref())
                .await
            && let Some(id_token) = result.properties().and_then(|p| p.get_token("id_token"))
        {
            parameters.insert(0, ("id_token_hint".to_string(), id_token.to_string()));
        }

        let mut redirect = OpenIdConnectRedirectContext {
            request: context.clone(),
            properties,
            parameters,
            response: None,
        };
        if let Some(event) = &self
            .options
            .events
            .redirect_to_identity_provider_for_sign_out
        {
            redirect = event(redirect).await;
            if let Some(response) = redirect.response {
                return Ok(response);
            }
        }
        let state = self.state.protect(&redirect.properties).ok_or_else(|| {
            WebError::Internal("OpenID Connect: protecting state failed".to_string())
        })?;
        redirect.parameters.push(("state".to_string(), state));
        let location = url_with_query(&endpoint, &redirect.parameters);
        Ok(redirect_response(StatusCode::FOUND, &location, "/"))
    }

    /// The provider's redirect back after sign-out: continue to the redirect URI carried in
    /// `state`, else `signed_out_redirect_uri`.
    fn signed_out_callback(&self, context: &RequestContext) -> WebResponse {
        let parameters = CallbackParameters::read(context);
        let redirect = parameters
            .get("state")
            .and_then(|state| self.state.unprotect(&state))
            .and_then(|properties| properties.redirect_uri);
        let redirect = local_or(redirect.as_deref(), &self.options.signed_out_redirect_uri);
        redirect_response(StatusCode::FOUND, &redirect, "/")
    }
}

/// `uri` when it is a local URL, else `fallback`. Redirect URIs often come from user input
/// (`?returnUrl=`), so absolute URLs are never followed after a remote round trip.
fn local_or(uri: Option<&str>, fallback: &str) -> String {
    uri.filter(|uri| is_local_url(uri))
        .unwrap_or(fallback)
        .to_string()
}

/// Adds userinfo claims the principal does not already have.
fn merge_claims(principal: &mut ClaimsPrincipal, user_info: Map<String, Value>, role_claim: &str) {
    let extra = claims_to_principal(user_info, "", role_claim, PROTOCOL_CLAIMS);
    for claim in extra.claims {
        let duplicate = principal.claims.iter().any(|existing| {
            existing.claim_type == claim.claim_type && existing.value == claim.value
        });
        if !duplicate {
            principal
                .claims
                .push(Claim::new(claim.claim_type, claim.value));
        }
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` (UTC).
fn rfc3339(time: SystemTime) -> String {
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

impl AuthenticationHandler for OpenIdConnectHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    /// Remote schemes do not authenticate requests; the sign-in scheme does.
    fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
        Box::pin(std::future::ready(AuthenticationResult::NoResult))
    }

    fn is_browser_scheme(&self) -> bool {
        true
    }

    fn handles_requests(&self) -> bool {
        true
    }

    fn handle_request<'a>(&'a self, context: &'a RequestContext) -> HandleRequestFuture<'a> {
        Box::pin(async move {
            let path = context.path();
            if path == self.options.callback_path {
                return self.handle_callback(context).await.map(Some);
            }
            if path == self.options.signed_out_callback_path {
                return Ok(Some(self.signed_out_callback(context)));
            }
            Ok(None)
        })
    }

    /// Redirects to the identity provider's authorization endpoint.
    fn challenge<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        Box::pin(self.challenge_response(context, properties))
    }

    /// Forbid is answered by the sign-in scheme (the user is already signed in locally).
    fn forbid<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        Box::pin(async move {
            service(context)?
                .forbid_with_scheme(context, self.options.sign_in_scheme.as_deref(), properties)
                .await
        })
    }

    /// Federated sign-out: redirects to the provider's end-session endpoint with
    /// `id_token_hint`. Sign out of the local scheme first (or in the same request).
    fn sign_out<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        Box::pin(self.sign_out_response(context, properties))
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
    fn validates_options() {
        let mut options = OpenIdConnectOptions::default();
        assert!(options.validate().unwrap_err().contains("client_id"));
        options.with_client_id("app");
        assert!(options.validate().unwrap_err().contains("authority"));
        options.with_authority("https://id.example.com");
        assert!(options.validate().is_ok());
        options.with_callback_path("https://evil.example/cb");
        assert!(options.validate().unwrap_err().contains("local path"));
        options.with_callback_path("/signin-oidc");
        options.use_pkce = false;
        assert!(options.validate().unwrap_err().contains("PKCE"));
        options.with_client_secret("secret");
        assert!(options.validate().is_ok());
        options.scopes = vec!["profile".to_string()];
        assert!(options.validate().unwrap_err().contains("openid"));
    }
}
