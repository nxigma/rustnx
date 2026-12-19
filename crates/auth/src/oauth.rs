//! OAuth 2.0 sign-in (ASP.NET Core's `AddOAuth`, `AddGoogle`, `AddMicrosoftAccount`, and the
//! `AddGitHub` community provider): the authorization code flow with PKCE against providers
//! that are not (or not only) OpenID Connect.
//!
//! Like OpenID Connect it is a *remote* scheme: its challenge redirects to the provider, and the
//! provider redirects back to [`OAuthOptions::callback_path`], where the handler redeems the
//! code, reads the user from the provider's API, turns it into claims with
//! [`OAuthOptions::claim_actions`], and signs the user in with a local scheme (usually cookies).
//! Unlike OpenID Connect there is no ID token: the user's identity is whatever the provider's
//! user endpoint returns for the access token.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::StatusCode;
use rustnx_http::HttpClient;
use rustnx_web::{
    DataProtectionProvider, RequestContext, SameSite, WebError, WebResponse, WebResult,
};
use serde_json::{Map, Value};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::context::service;
use crate::cookie::EventFuture;
use crate::jwks::Clock;
use crate::oidc::DEFAULT_REMOTE_AUTHENTICATION_TIMEOUT;
use crate::remote::{
    CallbackParameters, ClientAssertionKey, ClientAuthenticationMethod, ClientCredentials,
    Correlation, Failure, RedirectEvent, RemoteFailureContext, RemoteFailureEvent,
    RemoteRedirectContext, StateProtector, absolute_url, begin_callback, default_redirect_uri,
    expires_in, failure_response, get_json, pkce_challenge, random_token, sign_in_and_redirect,
    token_items, token_request, url_with_query, validate_callback_path,
};
use crate::scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    HandleRequestFuture, escape_data_string, redirect_response,
};
use crate::ticket::AuthenticationProperties;

/// Default scheme name for [`add_oauth`](crate::AuthenticationBuilder::add_oauth).
pub const OAUTH_SCHEME: &str = "OAuth";
/// Default scheme name for [`add_google`](crate::AuthenticationBuilder::add_google).
pub const GOOGLE_SCHEME: &str = "Google";
/// Default scheme name for
/// [`add_microsoft_account`](crate::AuthenticationBuilder::add_microsoft_account).
pub const MICROSOFT_ACCOUNT_SCHEME: &str = "Microsoft";
/// Default scheme name for [`add_github`](crate::AuthenticationBuilder::add_github).
pub const GITHUB_SCHEME: &str = "GitHub";

const CODE_VERIFIER_ITEM: &str = "code_verifier";

/// Context for redirects to the authorization endpoint.
pub type OAuthRedirectContext = RemoteRedirectContext;

/// Turns the provider's user JSON into claims (ASP.NET Core's `ClaimActions`).
///
/// Values become claims as text: strings as they are, numbers and booleans formatted, arrays as
/// one claim per element, and objects as JSON. Missing, `null`, and empty values add nothing.
#[derive(Clone, Default)]
pub struct ClaimActions(Vec<ClaimAction>);

type CustomClaim = Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>;

#[derive(Clone)]
enum ClaimAction {
    JsonKey {
        claim_type: String,
        key: String,
    },
    JsonSubKey {
        claim_type: String,
        key: String,
        sub_key: String,
    },
    Custom {
        claim_type: String,
        resolve: CustomClaim,
    },
    All,
}

impl ClaimAction {
    fn claim_type(&self) -> Option<&str> {
        match self {
            Self::JsonKey { claim_type, .. }
            | Self::JsonSubKey { claim_type, .. }
            | Self::Custom { claim_type, .. } => Some(claim_type),
            Self::All => None,
        }
    }
}

impl ClaimActions {
    /// `claim_type` from the top-level `json_key`.
    pub fn map_json_key(
        &mut self,
        claim_type: impl Into<String>,
        json_key: impl Into<String>,
    ) -> &mut Self {
        self.0.push(ClaimAction::JsonKey {
            claim_type: claim_type.into(),
            key: json_key.into(),
        });
        self
    }

    /// `claim_type` from `json_key.sub_key` (for example `picture.data.url` as
    /// `("picture", "picture", "data")` then a custom action, or `("country", "address",
    /// "country")`).
    pub fn map_json_sub_key(
        &mut self,
        claim_type: impl Into<String>,
        json_key: impl Into<String>,
        sub_key: impl Into<String>,
    ) -> &mut Self {
        self.0.push(ClaimAction::JsonSubKey {
            claim_type: claim_type.into(),
            key: json_key.into(),
            sub_key: sub_key.into(),
        });
        self
    }

    /// `claim_type` from a function of the whole user JSON; `None` adds nothing.
    pub fn map_custom_json<F>(&mut self, claim_type: impl Into<String>, resolve: F) -> &mut Self
    where
        F: Fn(&Value) -> Option<String> + Send + Sync + 'static,
    {
        self.0.push(ClaimAction::Custom {
            claim_type: claim_type.into(),
            resolve: Arc::new(resolve),
        });
        self
    }

    /// Every top-level key as a claim of the same name.
    pub fn map_all(&mut self) -> &mut Self {
        self.0.push(ClaimAction::All);
        self
    }

    /// Removes the actions that produce `claim_type`.
    pub fn delete_claim(&mut self, claim_type: &str) -> &mut Self {
        self.0
            .retain(|action| action.claim_type() != Some(claim_type));
        self
    }

    /// Removes every action.
    pub fn clear(&mut self) -> &mut Self {
        self.0.clear();
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds the claims `user` yields to `principal`, skipping exact duplicates.
    pub fn apply(&self, user: &Value, principal: &mut ClaimsPrincipal) {
        let mut add = |claim_type: &str, value: &Value| {
            for text in claim_values(value) {
                let duplicate = principal
                    .claims
                    .iter()
                    .any(|claim| claim.claim_type == claim_type && claim.value == text);
                if !duplicate {
                    principal.claims.push(Claim::new(claim_type, text));
                }
            }
        };
        for action in &self.0 {
            match action {
                ClaimAction::JsonKey { claim_type, key } => {
                    if let Some(value) = user.get(key) {
                        add(claim_type, value);
                    }
                }
                ClaimAction::JsonSubKey {
                    claim_type,
                    key,
                    sub_key,
                } => {
                    if let Some(value) = user.get(key).and_then(|value| value.get(sub_key)) {
                        add(claim_type, value);
                    }
                }
                ClaimAction::Custom {
                    claim_type,
                    resolve,
                } => {
                    if let Some(value) = resolve(user) {
                        add(claim_type, &Value::String(value));
                    }
                }
                ClaimAction::All => {
                    if let Some(object) = user.as_object() {
                        for (key, value) in object {
                            add(key, value);
                        }
                    }
                }
            }
        }
    }
}

fn claim_values(value: &Value) -> Vec<String> {
    match value {
        Value::Null => Vec::new(),
        Value::String(text) if text.is_empty() => Vec::new(),
        Value::String(text) => vec![text.clone()],
        Value::Number(number) => vec![number.to_string()],
        Value::Bool(flag) => vec![flag.to_string()],
        Value::Array(items) => items.iter().flat_map(claim_values).collect(),
        Value::Object(_) => vec![value.to_string()],
    }
}

/// Configuration for [`OAuthHandler`], set in `add_oauth(|o| ...)` or a provider's
/// `add_google(|o| ...)`, `add_microsoft_account(|o| ...)`, `add_github(|o| ...)`.
#[derive(Clone)]
#[non_exhaustive]
pub struct OAuthOptions {
    pub scheme_name: String,
    pub client_id: String,
    /// Sent to the token endpoint. Public clients omit it and rely on PKCE.
    pub client_secret: Option<String>,
    /// How the client authenticates to the token endpoint (default: `private_key_jwt` with a
    /// key, else `client_secret_post`).
    pub client_authentication: ClientAuthenticationMethod,
    /// Signs `private_key_jwt` client assertions.
    pub client_assertion_key: Option<ClientAssertionKey>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    /// The provider API returning the user as JSON, called with the access token. Without it
    /// the principal has only what `on_creating_ticket` adds.
    pub user_information_endpoint: Option<String>,
    /// GitHub-style endpoint listing the user's addresses (`[{ email, primary, verified }]`),
    /// read when the user JSON has no `email`; the primary verified address is used.
    pub user_emails_endpoint: Option<String>,
    pub scopes: Vec<String>,
    /// Extra authorization request parameters (for example Google's `access_type=offline` or
    /// `prompt=select_account`).
    pub authorization_parameters: Vec<(String, String)>,
    /// Where the provider redirects back. Required; providers set `/signin-{provider}`.
    pub callback_path: String,
    /// Local scheme that persists the signed-in user (default: the default sign-in scheme).
    pub sign_in_scheme: Option<String>,
    /// Where `error=access_denied` (the user declined) redirects, with the return URL. Without
    /// it, it is a remote failure.
    pub access_denied_path: Option<String>,
    /// Sends a PKCE `S256` challenge (default `true`).
    pub use_pkce: bool,
    /// Stores `access_token`, `refresh_token`, `token_type`, and `expires_at` in the sign-in
    /// ticket, for `ctx.get_token(...)`.
    pub save_tokens: bool,
    pub claim_actions: ClaimActions,
    /// Requires `https` endpoints (default `true`).
    pub require_https_endpoints: bool,
    pub remote_authentication_timeout: Duration,
    pub events: OAuthEvents,
    http_client: Option<Arc<HttpClient>>,
    clock: Option<Clock>,
}

impl Default for OAuthOptions {
    fn default() -> Self {
        Self {
            scheme_name: OAUTH_SCHEME.to_string(),
            client_id: String::new(),
            client_secret: None,
            client_authentication: ClientAuthenticationMethod::Auto,
            client_assertion_key: None,
            authorization_endpoint: String::new(),
            token_endpoint: String::new(),
            user_information_endpoint: None,
            user_emails_endpoint: None,
            scopes: Vec::new(),
            authorization_parameters: Vec::new(),
            callback_path: String::new(),
            sign_in_scheme: None,
            access_denied_path: None,
            use_pkce: true,
            save_tokens: false,
            claim_actions: ClaimActions::default(),
            require_https_endpoints: true,
            remote_authentication_timeout: DEFAULT_REMOTE_AUTHENTICATION_TIMEOUT,
            events: OAuthEvents::default(),
            http_client: None,
            clock: None,
        }
    }
}

impl OAuthOptions {
    /// Google (ASP.NET Core `AddGoogle`): scheme `Google`, callback `/signin-google`, scopes
    /// `openid profile email`, claims `sub`, `name`, `given_name`, `family_name`, `email`,
    /// `email_verified`, `picture`. Register the callback URL in the Google Cloud console.
    pub fn google() -> Self {
        let mut options = Self {
            scheme_name: GOOGLE_SCHEME.to_string(),
            authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
            user_information_endpoint: Some(
                "https://openidconnect.googleapis.com/v1/userinfo".to_string(),
            ),
            scopes: ["openid", "profile", "email"].map(String::from).to_vec(),
            callback_path: "/signin-google".to_string(),
            ..Self::default()
        };
        options
            .claim_actions
            .map_json_key("sub", "sub")
            .map_json_key("name", "name")
            .map_json_key("given_name", "given_name")
            .map_json_key("family_name", "family_name")
            .map_json_key("email", "email")
            .map_json_key("email_verified", "email_verified")
            .map_json_key("picture", "picture");
        options
    }

    /// Microsoft accounts and Microsoft Entra ID (ASP.NET Core `AddMicrosoftAccount`): scheme
    /// `Microsoft`, callback `/signin-microsoft`, the `common` tenant (see
    /// [`Self::with_microsoft_tenant`]), scope `User.Read` on Microsoft Graph, claims `sub`
    /// (the Graph user id), `name`, `given_name`, `family_name`, `email` (`mail`, else
    /// `userPrincipalName`).
    pub fn microsoft_account() -> Self {
        let mut options = Self {
            scheme_name: MICROSOFT_ACCOUNT_SCHEME.to_string(),
            user_information_endpoint: Some("https://graph.microsoft.com/v1.0/me".to_string()),
            scopes: vec!["https://graph.microsoft.com/user.read".to_string()],
            callback_path: "/signin-microsoft".to_string(),
            ..Self::default()
        };
        options.with_microsoft_tenant("common");
        options
            .claim_actions
            .map_json_key("sub", "id")
            .map_json_key("name", "displayName")
            .map_json_key("given_name", "givenName")
            .map_json_key("family_name", "surname")
            .map_custom_json("email", |user| {
                ["mail", "userPrincipalName"]
                    .iter()
                    .find_map(|key| user.get(key).and_then(Value::as_str))
                    .filter(|email| !email.is_empty())
                    .map(str::to_string)
            });
        options
    }

    /// GitHub (the `AddGitHub` community provider): scheme `GitHub`, callback `/signin-github`,
    /// scopes `read:user user:email`, claims `sub` (the numeric user id), `name` (the display
    /// name, else the login), `preferred_username` (the login), `email` (from
    /// `/user/emails` when the profile hides it), `picture`, and `urn:github:url`.
    pub fn github() -> Self {
        let mut options = Self {
            scheme_name: GITHUB_SCHEME.to_string(),
            authorization_endpoint: "https://github.com/login/oauth/authorize".to_string(),
            token_endpoint: "https://github.com/login/oauth/access_token".to_string(),
            user_information_endpoint: Some("https://api.github.com/user".to_string()),
            user_emails_endpoint: Some("https://api.github.com/user/emails".to_string()),
            scopes: ["read:user", "user:email"].map(String::from).to_vec(),
            callback_path: "/signin-github".to_string(),
            ..Self::default()
        };
        options
            .claim_actions
            .map_json_key("sub", "id")
            .map_custom_json("name", |user| {
                ["name", "login"]
                    .iter()
                    .find_map(|key| user.get(key).and_then(Value::as_str))
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
            .map_json_key("preferred_username", "login")
            .map_json_key("email", "email")
            .map_json_key("picture", "avatar_url")
            .map_json_key("urn:github:url", "html_url");
        options
    }

    /// Uses the Microsoft Entra tenant `tenant`: `common` (default), `organizations`,
    /// `consumers`, a tenant id, or a domain such as `contoso.onmicrosoft.com`.
    pub fn with_microsoft_tenant(&mut self, tenant: &str) -> &mut Self {
        let mut base = String::from("https://login.microsoftonline.com/");
        escape_data_string(&mut base, tenant);
        self.authorization_endpoint = format!("{base}/oauth2/v2.0/authorize");
        self.token_endpoint = format!("{base}/oauth2/v2.0/token");
        self
    }

    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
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

    pub fn with_authorization_endpoint(&mut self, endpoint: impl Into<String>) -> &mut Self {
        self.authorization_endpoint = endpoint.into();
        self
    }

    pub fn with_token_endpoint(&mut self, endpoint: impl Into<String>) -> &mut Self {
        self.token_endpoint = endpoint.into();
        self
    }

    pub fn with_user_information_endpoint(&mut self, endpoint: impl Into<String>) -> &mut Self {
        self.user_information_endpoint = Some(endpoint.into());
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

    /// Adds a parameter to every authorization request.
    pub fn with_authorization_parameter(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> &mut Self {
        self.authorization_parameters
            .push((name.into(), value.into()));
        self
    }

    pub fn with_callback_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.callback_path = path.into();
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

    pub fn with_pkce(&mut self, enabled: bool) -> &mut Self {
        self.use_pkce = enabled;
        self
    }

    pub fn with_save_tokens(&mut self, save: bool) -> &mut Self {
        self.save_tokens = save;
        self
    }

    /// Configures [`ClaimActions`].
    pub fn with_claim_actions(&mut self, configure: impl FnOnce(&mut ClaimActions)) -> &mut Self {
        configure(&mut self.claim_actions);
        self
    }

    /// Configures [`OAuthEvents`].
    pub fn with_events(&mut self, configure: impl FnOnce(&mut OAuthEvents)) -> &mut Self {
        configure(&mut self.events);
        self
    }

    /// Allows `http` endpoints. Only for local development.
    pub fn with_require_https_endpoints(&mut self, require: bool) -> &mut Self {
        self.require_https_endpoints = require;
        self
    }

    /// Calls the provider with `client` instead of the `HttpClient` registered in DI (or a
    /// default one).
    pub fn with_http_client(&mut self, client: Arc<HttpClient>) -> &mut Self {
        self.http_client = Some(client);
        self
    }

    /// Replaces the clock used for `expires_at` and client assertions (for tests).
    pub fn with_clock<F>(&mut self, clock: F) -> &mut Self
    where
        F: Fn() -> SystemTime + Send + Sync + 'static,
    {
        self.clock = Some(Arc::new(clock));
        self
    }

    fn credentials(&self) -> ClientCredentials<'_> {
        ClientCredentials {
            client_id: &self.client_id,
            secret: self.client_secret.as_deref(),
            key: self.client_assertion_key.as_ref(),
        }
    }

    /// Checks the options; the `add_*` methods run this when the application is built.
    pub fn validate(&self) -> Result<(), String> {
        let scheme = if self.scheme_name.trim().is_empty() {
            return Err("OAuth: scheme name must not be empty".to_string());
        } else {
            self.scheme_name.as_str()
        };
        let fail = |message: &str| Err(format!("{scheme}: {message}"));
        if self.client_id.trim().is_empty() {
            return fail("client_id is required");
        }
        for (name, endpoint) in [
            ("authorization_endpoint", Some(&self.authorization_endpoint)),
            ("token_endpoint", Some(&self.token_endpoint)),
            (
                "user_information_endpoint",
                self.user_information_endpoint.as_ref(),
            ),
            ("user_emails_endpoint", self.user_emails_endpoint.as_ref()),
        ] {
            let Some(endpoint) = endpoint else { continue };
            let scheme_ok = endpoint.starts_with("https://")
                || (!self.require_https_endpoints && endpoint.starts_with("http://"));
            if endpoint.is_empty() {
                return Err(format!("{scheme}: {name} is required"));
            }
            if !scheme_ok || endpoint.parse::<http::Uri>().is_err() {
                return Err(format!(
                    "{scheme}: {name} must be an absolute https URL (got {endpoint:?})"
                ));
            }
        }
        if self.callback_path.is_empty() {
            return fail("callback_path is required, such as \"/signin-provider\"");
        }
        validate_callback_path(scheme, "callback_path", &self.callback_path)?;
        if self.sign_in_scheme.as_deref() == Some(scheme) {
            return fail("sign_in_scheme must be a local scheme such as cookies, not itself");
        }
        if !self.use_pkce && self.client_secret.is_none() && self.client_assertion_key.is_none() {
            return fail("a public client (no client_secret) must use PKCE");
        }
        self.credentials()
            .validate(self.client_authentication)
            .or_else(fail)
    }
}

type CreatingTicketEvent = Arc<
    dyn Fn(OAuthCreatingTicketContext) -> EventFuture<OAuthCreatingTicketContext> + Send + Sync,
>;

/// Hooks into OAuth sign-in (ASP.NET Core's `OAuthEvents`).
#[derive(Clone, Default)]
pub struct OAuthEvents {
    redirect_to_authorization_endpoint: Option<RedirectEvent>,
    creating_ticket: Option<CreatingTicketEvent>,
    remote_failure: Option<RemoteFailureEvent>,
}

impl OAuthEvents {
    /// Runs before the browser is sent to the authorization endpoint. It may add parameters
    /// (`prompt`, `login_hint`, ...) or answer with its own response (for example `401` for
    /// API calls).
    pub fn on_redirect_to_authorization_endpoint<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(OAuthRedirectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OAuthRedirectContext> + Send + 'static,
    {
        self.redirect_to_authorization_endpoint = Some(Arc::new(move |c| Box::pin(handler(c))));
        self
    }

    /// Runs after the claim actions, before the user is signed in. It may call the provider
    /// with the access token, change the principal and properties, or reject the sign-in.
    pub fn on_creating_ticket<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(OAuthCreatingTicketContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = OAuthCreatingTicketContext> + Send + 'static,
    {
        self.creating_ticket = Some(Arc::new(move |c| Box::pin(handler(c))));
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

/// The token endpoint's response.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OAuthTokens {
    pub access_token: String,
    pub token_type: Option<String>,
    pub refresh_token: Option<String>,
    /// Seconds.
    pub expires_in: Option<u64>,
    /// The whole response, for provider-specific fields.
    pub response: Map<String, Value>,
}

/// Context for [`OAuthEvents::on_creating_ticket`].
pub struct OAuthCreatingTicketContext {
    pub request: RequestContext,
    pub principal: ClaimsPrincipal,
    pub properties: AuthenticationProperties,
    pub tokens: OAuthTokens,
    /// The user JSON from the user information endpoint (`{}` without one).
    pub user: Value,
    /// The client the handler calls the provider with.
    pub http_client: Arc<HttpClient>,
    failure: Option<String>,
}

impl OAuthCreatingTicketContext {
    /// Rejects the sign-in.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.failure = Some(message.into());
    }
}

/// The OAuth remote scheme. See the [module docs](self).
pub struct OAuthHandler {
    options: OAuthOptions,
    client: Arc<HttpClient>,
    state: StateProtector,
    correlation: Correlation,
    clock: Clock,
}

impl OAuthHandler {
    /// Creates the handler. `client` is used when the options do not name one; without either,
    /// a default [`HttpClient`] is used.
    pub fn new(
        options: OAuthOptions,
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
        let correlation = Correlation {
            scheme: options.scheme_name.clone(),
            path: options.callback_path.clone(),
            same_site: SameSite::Lax,
            lifetime: options.remote_authentication_timeout,
        };
        Ok(Self {
            state: StateProtector::new(provider, &options.scheme_name),
            options,
            client,
            correlation,
            clock,
        })
    }

    async fn challenge_response(
        &self,
        context: &RequestContext,
        properties: &AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        let mut properties = properties.clone();
        default_redirect_uri(context, &mut properties);
        let mut parameters = vec![
            ("client_id".to_string(), self.options.client_id.clone()),
            ("scope".to_string(), self.options.scopes.join(" ")),
            ("response_type".to_string(), "code".to_string()),
            (
                "redirect_uri".to_string(),
                absolute_url(context, &self.options.callback_path),
            ),
        ];
        parameters.extend(self.options.authorization_parameters.iter().cloned());
        if self.options.use_pkce {
            let verifier = random_token(32);
            parameters.push(("code_challenge".to_string(), pkce_challenge(&verifier)));
            parameters.push(("code_challenge_method".to_string(), "S256".to_string()));
            properties.set_item(CODE_VERIFIER_ITEM, verifier);
        }
        self.correlation.generate(context, &mut properties);

        let mut redirect = RemoteRedirectContext::new(context, properties, parameters);
        if let Some(event) = &self.options.events.redirect_to_authorization_endpoint {
            redirect = event(redirect).await;
            if let Some(response) = redirect.response {
                return Ok(response);
            }
        }
        let state = self.state.protect(&redirect.properties).ok_or_else(|| {
            WebError::Internal(format!(
                "{}: protecting state failed",
                self.options.scheme_name
            ))
        })?;
        redirect.parameters.push(("state".to_string(), state));
        let location = url_with_query(&self.options.authorization_endpoint, &redirect.parameters);
        Ok(redirect_response(StatusCode::FOUND, &location, "/"))
    }

    async fn handle_callback(&self, context: &RequestContext) -> WebResponse {
        match self.process_callback(context).await {
            Ok(response) => response,
            Err(failure) => {
                failure_response(
                    &self.options.scheme_name,
                    context,
                    failure,
                    self.options.events.remote_failure.as_ref(),
                )
                .await
            }
        }
    }

    async fn process_callback(&self, context: &RequestContext) -> Result<WebResponse, Failure> {
        let parameters = CallbackParameters::read(context);
        let mut properties = match begin_callback(
            context,
            &parameters,
            &self.state,
            &self.correlation,
            self.options.access_denied_path.as_deref(),
        )? {
            Ok(properties) => properties,
            Err(response) => return Ok(response),
        };
        let code = parameters
            .get("code")
            .ok_or_else(|| Failure::with("The authorization code is missing.", &properties))?;
        let tokens = self
            .redeem(context, &code, &properties)
            .await
            .map_err(|message| Failure::with(message, &properties))?;
        properties.remove_item(CODE_VERIFIER_ITEM);

        let user = self
            .user(&tokens.access_token)
            .await
            .map_err(|message| Failure::with(message, &properties))?;
        let mut principal =
            ClaimsPrincipal::authenticated(self.options.scheme_name.clone(), Vec::new());
        self.options.claim_actions.apply(&user, &mut principal);
        if self.options.save_tokens {
            properties.store_tokens(token_items(
                [
                    ("access_token", Some(tokens.access_token.as_str())),
                    ("refresh_token", tokens.refresh_token.as_deref()),
                    ("token_type", tokens.token_type.as_deref()),
                ],
                tokens.expires_in,
                (self.clock)(),
            ));
        }

        if let Some(event) = &self.options.events.creating_ticket {
            let created = event(OAuthCreatingTicketContext {
                request: context.clone(),
                principal,
                properties,
                tokens,
                user,
                http_client: Arc::clone(&self.client),
                failure: None,
            })
            .await;
            if let Some(message) = created.failure {
                return Err(Failure::with(message, &created.properties));
            }
            principal = created.principal;
            properties = created.properties;
        }
        sign_in_and_redirect(
            context,
            self.options.sign_in_scheme.as_deref(),
            principal,
            properties,
        )
        .await
    }

    /// Exchanges the authorization code at the token endpoint.
    async fn redeem(
        &self,
        context: &RequestContext,
        code: &str,
        properties: &AuthenticationProperties,
    ) -> Result<OAuthTokens, String> {
        let endpoint = &self.options.token_endpoint;
        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            (
                "redirect_uri",
                absolute_url(context, &self.options.callback_path),
            ),
            ("client_id", self.options.client_id.clone()),
        ];
        let credentials = self.options.credentials();
        let authorization = credentials.apply(
            credentials.resolve(self.options.client_authentication),
            endpoint,
            (self.clock)(),
            &mut form,
        )?;
        if let Some(verifier) = properties.item(CODE_VERIFIER_ITEM) {
            form.push(("code_verifier", verifier.to_string()));
        }
        let response = token_request(&self.client, endpoint, &form, authorization).await?;
        let text = |name: &str| {
            response
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Ok(OAuthTokens {
            access_token: text("access_token").ok_or("the token response has no access_token")?,
            token_type: text("token_type"),
            refresh_token: text("refresh_token"),
            expires_in: expires_in(response.get("expires_in")),
            response,
        })
    }

    /// The user JSON, with the primary verified email filled in from `user_emails_endpoint`
    /// when the profile has none.
    async fn user(&self, access_token: &str) -> Result<Value, String> {
        let Some(endpoint) = &self.options.user_information_endpoint else {
            return Ok(Value::Object(Map::new()));
        };
        let mut user = get_json(&self.client, endpoint, access_token, "user information").await?;
        if !user.is_object() {
            return Err("invalid user information response: not a JSON object".to_string());
        }
        let has_email = user
            .get("email")
            .and_then(Value::as_str)
            .is_some_and(|email| !email.is_empty());
        if !has_email && let Some(endpoint) = &self.options.user_emails_endpoint {
            let emails = get_json(&self.client, endpoint, access_token, "user emails").await?;
            let primary = emails.as_array().and_then(|emails| {
                emails.iter().find(|email| {
                    email.get("primary") == Some(&Value::Bool(true))
                        && email.get("verified") == Some(&Value::Bool(true))
                })
            });
            if let Some(email) = primary.and_then(|email| email.get("email")).cloned() {
                user["email"] = email;
            }
        }
        Ok(user)
    }
}

impl AuthenticationHandler for OAuthHandler {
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
            if context.path() == self.options.callback_path {
                return Ok(Some(self.handle_callback(context).await));
            }
            Ok(None)
        })
    }

    /// Redirects to the provider's authorization endpoint.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn principal() -> ClaimsPrincipal {
        ClaimsPrincipal::authenticated("Test", Vec::new())
    }

    #[test]
    fn claim_actions_map_values() {
        let user = json!({
            "id": 42, "name": "Ada", "admin": true, "empty": "", "missing": null,
            "groups": ["a", "b", 3], "address": { "country": "ID", "city": "Bandung" },
        });
        let mut actions = ClaimActions::default();
        actions
            .map_json_key("sub", "id")
            .map_json_key("name", "name")
            .map_json_key("admin", "admin")
            .map_json_key("empty", "empty")
            .map_json_key("missing", "missing")
            .map_json_key("absent", "absent")
            .map_json_key("group", "groups")
            .map_json_sub_key("country", "address", "country")
            .map_custom_json("display", |user| {
                user["name"].as_str().map(|name| format!("Dr. {name}"))
            })
            .map_json_key("name", "name");
        let mut p = principal();
        actions.apply(&user, &mut p);
        let claims: Vec<(&str, &str)> = p
            .claims
            .iter()
            .map(|c| (c.claim_type.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(
            claims,
            [
                ("sub", "42"),
                ("name", "Ada"),
                ("admin", "true"),
                ("group", "a"),
                ("group", "b"),
                ("group", "3"),
                ("country", "ID"),
                ("display", "Dr. Ada"),
            ]
        );

        actions.delete_claim("group").delete_claim("display");
        let mut p = principal();
        actions.apply(&user, &mut p);
        assert!(p.find_first("group").is_none() && p.find_first("display").is_none());

        let mut all = ClaimActions::default();
        all.map_all();
        let mut p = principal();
        all.apply(&user, &mut p);
        assert_eq!(
            p.find_first("address"),
            Some(r#"{"city":"Bandung","country":"ID"}"#)
        );
    }

    #[test]
    fn provider_presets_are_valid_once_a_client_is_set() {
        for mut options in [
            OAuthOptions::google(),
            OAuthOptions::microsoft_account(),
            OAuthOptions::github(),
        ] {
            assert!(options.validate().unwrap_err().contains("client_id"));
            options.with_client_id("id").with_client_secret("secret");
            options.validate().unwrap();
        }
        let mut microsoft = OAuthOptions::microsoft_account();
        microsoft.with_microsoft_tenant("contoso.onmicrosoft.com");
        assert_eq!(
            microsoft.token_endpoint,
            "https://login.microsoftonline.com/contoso.onmicrosoft.com/oauth2/v2.0/token"
        );
    }

    #[test]
    fn validates_options() {
        let base = || {
            let mut options = OAuthOptions::default();
            options
                .with_client_id("app")
                .with_client_secret("secret")
                .with_authorization_endpoint("https://id.test/authorize")
                .with_token_endpoint("https://id.test/token")
                .with_callback_path("/signin-test");
            options
        };
        base().validate().unwrap();
        type Tweak = fn(&mut OAuthOptions);
        let cases: [(Tweak, &str); 7] = [
            (|o| o.callback_path.clear(), "callback_path is required"),
            (
                |o| o.callback_path = "https://evil.test/cb".into(),
                "local path",
            ),
            (|o| o.token_endpoint.clear(), "token_endpoint is required"),
            (
                |o| o.authorization_endpoint = "http://id.test/authorize".into(),
                "absolute https URL",
            ),
            (
                |o| {
                    o.with_sign_in_scheme("OAuth");
                },
                "not itself",
            ),
            (
                |o| {
                    o.client_secret = None;
                    o.use_pkce = false;
                },
                "must use PKCE",
            ),
            (
                |o| {
                    o.client_secret = None;
                    o.with_client_authentication(ClientAuthenticationMethod::ClientSecretBasic);
                },
                "needs client_secret",
            ),
        ];
        for (tweak, expected) in cases {
            let mut options = base();
            tweak(&mut options);
            let error = options.validate().unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
        // http is allowed for local development when opted in.
        let mut options = base();
        options
            .with_authorization_endpoint("http://localhost:9000/authorize")
            .with_require_https_endpoints(false);
        options.validate().unwrap();
    }
}
