//! JWT Bearer authentication (ASP.NET Core's `AddJwtBearer`): static keys, JSON Web Key Sets,
//! and issuer discovery with rotating keys.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::HeaderValue;
use http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use rustnx_http::HttpClient;
use rustnx_web::{RequestContext, WebResponse};
use serde_json::{Map, Value};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::cookie::EventFuture;
use crate::jwks::{
    Clock, ConfigurationManager, DEFAULT_ASYMMETRIC_ALGORITHMS, DEFAULT_AUTOMATIC_REFRESH_INTERVAL,
    DEFAULT_REFRESH_INTERVAL, SigningConfiguration, metadata_address_for,
};
use crate::scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    cached_authenticate_result, challenge_failure_response,
};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Default scheme name for JWT Bearer authentication.
pub const JWT_BEARER_SCHEME: &str = "Bearer";

/// Minimum recommended HMAC-SHA256 secret length (256 bits per RFC 7518 Section 3.2).
pub const MIN_HS256_SECRET_BYTES: usize = 32;

/// Name under which [`JwtBearerOptions::save_token`] stores the bearer token.
pub const ACCESS_TOKEN_NAME: &str = "access_token";

#[derive(Clone)]
enum KeySource {
    /// No key source configured yet; fails validation.
    None,
    /// A key source that was rejected when configured (for example a short HS256 secret).
    Invalid(&'static str),
    Static {
        key: DecodingKey,
        algorithm: Algorithm,
    },
    KeySet(Arc<SigningConfiguration>),
    Metadata(String),
    Jwks(String),
}

/// Configuration for [`JwtBearerHandler`], usually set in `add_jwt_bearer(|o| ...)`.
///
/// Pick where signing keys come from (the last call wins):
///
/// - [`Self::with_authority`] / [`Self::with_metadata_address`]: OpenID Connect discovery; the
///   issuer and its rotating key set are fetched and cached (see [`crate::jwks`]).
/// - [`Self::with_jwks_uri`]: a rotating key set without discovery.
/// - [`Self::with_jwk_set`]: a fixed key set.
/// - [`Self::with_signing_key`] / [`Self::with_hs256_secret`]: one fixed key.
///
/// Without a key source the build fails. Key sets only accept asymmetric algorithms
/// ([`Self::valid_algorithms`]) and require an
/// audience unless [`Self::validate_audience`] is turned off.
#[derive(Clone)]
#[non_exhaustive]
pub struct JwtBearerOptions {
    pub scheme_name: String,
    /// Required `iss`. With discovery it defaults to the document's `issuer`.
    pub issuer: Option<String>,
    /// Required `aud`.
    pub audience: Option<String>,
    /// Whether `aud` is checked (default `true`). Without an `audience`, tokens that carry
    /// `aud` are rejected.
    pub validate_audience: bool,
    pub validate_exp: bool,
    pub validate_nbf: bool,
    pub leeway_secs: u64,
    pub role_claim: String,
    /// Algorithms accepted with key sets (default: RSA, RSA-PSS, ECDSA P-256/P-384, EdDSA).
    pub valid_algorithms: Vec<Algorithm>,
    /// Stores the bearer token in the ticket's properties as `access_token` (ASP.NET Core's
    /// `SaveToken`), for `ctx.get_token("access_token")`.
    pub save_token: bool,
    /// Adds `error_description` to `WWW-Authenticate` when a token is rejected (default `true`).
    pub include_error_details: bool,
    /// Requires `https` metadata and key set addresses (default `true`).
    pub require_https_metadata: bool,
    /// Scheduled key refresh interval (default 12 hours).
    pub automatic_refresh_interval: Duration,
    /// Minimum interval between refreshes for unknown keys or after a failure (default 5
    /// minutes).
    pub refresh_interval: Duration,
    pub events: JwtBearerEvents,
    keys: KeySource,
    http_client: Option<Arc<HttpClient>>,
    clock: Option<Clock>,
}

impl Default for JwtBearerOptions {
    fn default() -> Self {
        Self {
            scheme_name: JWT_BEARER_SCHEME.to_string(),
            issuer: None,
            audience: None,
            validate_audience: true,
            validate_exp: true,
            validate_nbf: true,
            leeway_secs: 0,
            role_claim: "role".to_string(),
            valid_algorithms: DEFAULT_ASYMMETRIC_ALGORITHMS.to_vec(),
            save_token: false,
            include_error_details: true,
            require_https_metadata: true,
            automatic_refresh_interval: DEFAULT_AUTOMATIC_REFRESH_INTERVAL,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            events: JwtBearerEvents::default(),
            keys: KeySource::None,
            http_client: None,
            clock: None,
        }
    }
}

impl JwtBearerOptions {
    /// Discovers the issuer and its signing keys from
    /// `{authority}/.well-known/openid-configuration` (ASP.NET Core's `Authority`).
    pub fn with_authority(&mut self, authority: impl AsRef<str>) -> &mut Self {
        self.with_metadata_address(metadata_address_for(authority.as_ref()))
    }

    /// Discovers the issuer and its signing keys from the discovery document at
    /// `metadata_address` (ASP.NET Core's `MetadataAddress`).
    pub fn with_metadata_address(&mut self, metadata_address: impl Into<String>) -> &mut Self {
        self.keys = KeySource::Metadata(metadata_address.into());
        self
    }

    /// Validates tokens with the rotating key set at `jwks_uri`, without discovery. Set the
    /// issuer with [`Self::with_issuer`].
    pub fn with_jwks_uri(&mut self, jwks_uri: impl Into<String>) -> &mut Self {
        self.keys = KeySource::Jwks(jwks_uri.into());
        self
    }

    /// Validates tokens with a fixed key set. Symmetric (`oct`) and encryption keys are ignored.
    pub fn with_jwk_set(&mut self, set: &JwkSet) -> &mut Self {
        self.keys = KeySource::KeySet(Arc::new(SigningConfiguration::from_jwk_set(set, None)));
        self
    }

    /// Validates tokens with one fixed key and algorithm (for example an RS256 or ES256 public
    /// key; ASP.NET Core's `IssuerSigningKey`).
    pub fn with_signing_key(
        &mut self,
        decoding_key: DecodingKey,
        algorithm: Algorithm,
    ) -> &mut Self {
        self.keys = KeySource::Static {
            key: decoding_key,
            algorithm,
        };
        self
    }

    /// Validates HS256 tokens signed with `secret`. A secret shorter than
    /// [`MIN_HS256_SECRET_BYTES`] fails the build.
    pub fn with_hs256_secret(&mut self, secret: impl AsRef<[u8]>) -> &mut Self {
        let secret = secret.as_ref();
        self.keys = if secret.len() < MIN_HS256_SECRET_BYTES {
            KeySource::Invalid("JWT bearer HS256 secret must be at least 32 bytes (256 bits)")
        } else {
            KeySource::Static {
                key: DecodingKey::from_secret(secret),
                algorithm: Algorithm::HS256,
            }
        };
        self
    }

    /// Names the scheme (default `"Bearer"`), for several JWT bearer schemes.
    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
        self
    }

    pub fn with_issuer(&mut self, issuer: impl Into<String>) -> &mut Self {
        self.issuer = Some(issuer.into());
        self
    }

    pub fn with_audience(&mut self, audience: impl Into<String>) -> &mut Self {
        self.audience = Some(audience.into());
        self
    }

    /// Turns audience validation on or off.
    pub fn with_validate_audience(&mut self, validate: bool) -> &mut Self {
        self.validate_audience = validate;
        self
    }

    /// Restricts the algorithms accepted with key sets.
    pub fn with_valid_algorithms(
        &mut self,
        algorithms: impl IntoIterator<Item = Algorithm>,
    ) -> &mut Self {
        self.valid_algorithms = algorithms.into_iter().collect();
        self
    }

    /// Stores the bearer token in the ticket (see [`Self::save_token`]).
    pub fn with_save_token(&mut self, save: bool) -> &mut Self {
        self.save_token = save;
        self
    }

    /// Allows `http` metadata addresses. Only for local development.
    pub fn with_require_https_metadata(&mut self, require: bool) -> &mut Self {
        self.require_https_metadata = require;
        self
    }

    /// Sets the scheduled and minimum key refresh intervals.
    pub fn with_refresh_intervals(&mut self, automatic: Duration, minimum: Duration) -> &mut Self {
        self.automatic_refresh_interval = automatic;
        self.refresh_interval = minimum;
        self
    }

    /// Fetches metadata and keys with `client` instead of the `HttpClient` registered in DI (or
    /// a default one).
    pub fn with_http_client(&mut self, client: Arc<HttpClient>) -> &mut Self {
        self.http_client = Some(client);
        self
    }

    /// Replaces the clock used for key refresh scheduling (for tests). Token lifetimes are
    /// checked against the system clock.
    pub fn with_clock<F>(&mut self, clock: F) -> &mut Self
    where
        F: Fn() -> SystemTime + Send + Sync + 'static,
    {
        self.clock = Some(Arc::new(clock));
        self
    }

    /// Configures [`JwtBearerEvents`].
    pub fn with_events(&mut self, configure: impl FnOnce(&mut JwtBearerEvents)) -> &mut Self {
        configure(&mut self.events);
        self
    }

    fn uses_key_set(&self) -> bool {
        matches!(
            self.keys,
            KeySource::KeySet(_) | KeySource::Metadata(_) | KeySource::Jwks(_)
        )
    }

    /// Checks the options. `add_jwt_bearer` runs this when the application is built.
    pub fn validate(&self) -> Result<(), String> {
        if self.scheme_name.trim().is_empty() {
            return Err("JWT bearer scheme name must not be empty".to_string());
        }
        match &self.keys {
            KeySource::None => {
                return Err(
                    "JWT bearer needs a signing key source: call with_authority(...), \
                     with_metadata_address(...), with_jwks_uri(...), with_jwk_set(...), \
                     with_signing_key(...), or with_hs256_secret(...)"
                        .to_string(),
                );
            }
            KeySource::Invalid(error) => return Err((*error).to_string()),
            _ => {}
        }
        if self.refresh_interval > self.automatic_refresh_interval {
            return Err(
                "JWT bearer refresh_interval must not exceed automatic_refresh_interval"
                    .to_string(),
            );
        }
        if self.uses_key_set() {
            if self.valid_algorithms.is_empty() {
                return Err("JWT bearer valid_algorithms must not be empty".to_string());
            }
            if let Some(alg) = self
                .valid_algorithms
                .iter()
                .find(|alg| matches!(alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512))
            {
                return Err(format!(
                    "JWT bearer key sets only accept asymmetric algorithms, not {alg:?}"
                ));
            }
            if self.validate_audience && self.audience.is_none() {
                return Err(
                    "JWT bearer with a key set requires an audience: call with_audience(...) \
                     (or with_validate_audience(false) if every token from this issuer is meant \
                     for this API)"
                        .to_string(),
                );
            }
        }
        if let KeySource::KeySet(set) = &self.keys
            && set.keys().is_empty()
        {
            return Err("JWT bearer key set has no usable signing keys".to_string());
        }
        Ok(())
    }
}

type MessageReceivedEvent =
    Arc<dyn Fn(JwtMessageReceivedContext) -> EventFuture<JwtMessageReceivedContext> + Send + Sync>;
type TokenValidatedEvent =
    Arc<dyn Fn(JwtTokenValidatedContext) -> EventFuture<JwtTokenValidatedContext> + Send + Sync>;
type AuthenticationFailedEvent = Arc<
    dyn Fn(JwtAuthenticationFailedContext) -> EventFuture<JwtAuthenticationFailedContext>
        + Send
        + Sync,
>;
type ChallengeEvent =
    Arc<dyn Fn(JwtChallengeContext) -> EventFuture<JwtChallengeContext> + Send + Sync>;

/// Hooks into JWT bearer authentication (ASP.NET Core's `JwtBearerEvents`).
#[derive(Clone, Default)]
pub struct JwtBearerEvents {
    message_received: Option<MessageReceivedEvent>,
    token_validated: Option<TokenValidatedEvent>,
    authentication_failed: Option<AuthenticationFailedEvent>,
    challenge: Option<ChallengeEvent>,
}

impl JwtBearerEvents {
    /// Runs before the token is read. It may supply the token from somewhere other than the
    /// `Authorization` header (for example an `access_token` query parameter for WebSockets),
    /// or decide the result.
    pub fn on_message_received<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(JwtMessageReceivedContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JwtMessageReceivedContext> + Send + 'static,
    {
        self.message_received = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }

    /// Runs after the token is validated. It may add claims, replace the principal, or reject
    /// the token (for example a revoked token id).
    pub fn on_token_validated<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(JwtTokenValidatedContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JwtTokenValidatedContext> + Send + 'static,
    {
        self.token_validated = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }

    /// Runs when a presented token is rejected.
    pub fn on_authentication_failed<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(JwtAuthenticationFailedContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JwtAuthenticationFailedContext> + Send + 'static,
    {
        self.authentication_failed = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }

    /// Runs before the `401` challenge is written. It may change the `WWW-Authenticate` error
    /// or answer with its own response.
    pub fn on_challenge<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(JwtChallengeContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JwtChallengeContext> + Send + 'static,
    {
        self.challenge = Some(Arc::new(move |context| Box::pin(handler(context))));
        self
    }
}

/// Context for [`JwtBearerEvents::on_message_received`].
pub struct JwtMessageReceivedContext {
    pub request: RequestContext,
    /// The token from `Authorization: Bearer`, if any. Set it to use another source.
    pub token: Option<String>,
    result: Option<AuthenticationResult>,
}

impl JwtMessageReceivedContext {
    /// Ends authentication with a failure.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.result = Some(AuthenticationResult::fail(message));
    }

    /// Ends authentication without a result (as if no token was sent).
    pub fn no_result(&mut self) {
        self.result = Some(AuthenticationResult::NoResult);
    }
}

/// Context for [`JwtBearerEvents::on_token_validated`].
pub struct JwtTokenValidatedContext {
    pub request: RequestContext,
    pub principal: ClaimsPrincipal,
    pub properties: AuthenticationProperties,
    /// The validated token.
    pub token: String,
    result: Option<AuthenticationResult>,
}

impl JwtTokenValidatedContext {
    /// Rejects the token.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.result = Some(AuthenticationResult::fail(message));
    }
}

/// Context for [`JwtBearerEvents::on_authentication_failed`].
pub struct JwtAuthenticationFailedContext {
    pub request: RequestContext,
    pub error: JwtBearerError,
    result: Option<AuthenticationResult>,
}

impl JwtAuthenticationFailedContext {
    /// Accepts the request as `principal` anyway.
    pub fn success(&mut self, principal: ClaimsPrincipal, scheme: impl Into<String>) {
        self.result = Some(AuthenticationResult::success_for(principal, scheme));
    }

    /// Treats the request as anonymous instead of failed.
    pub fn no_result(&mut self) {
        self.result = Some(AuthenticationResult::NoResult);
    }
}

/// Context for [`JwtBearerEvents::on_challenge`].
pub struct JwtChallengeContext {
    pub request: RequestContext,
    pub properties: AuthenticationProperties,
    /// The authentication failure that led to the challenge, if a token was rejected.
    pub authentication_failure: Option<String>,
    /// `error` in `WWW-Authenticate` (`invalid_token` when a token was rejected).
    pub error: Option<String>,
    /// `error_description` in `WWW-Authenticate`.
    pub error_description: Option<String>,
    response: Option<WebResponse>,
}

impl JwtChallengeContext {
    /// Answers the challenge with `response` instead of the default `401`.
    pub fn handle_response(&mut self, response: WebResponse) {
        self.response = Some(response);
    }
}

/// Why a bearer token was rejected. `Display` gives the description sent as
/// `error_description`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum JwtBearerError {
    Malformed,
    AlgorithmNotAllowed,
    SigningKeyNotFound,
    InvalidSignature,
    Expired,
    NotYetValid,
    InvalidIssuer,
    InvalidAudience,
    MissingClaim(String),
    /// The issuer's keys could not be fetched (details are logged, not sent).
    KeysUnavailable(String),
    Invalid(String),
}

impl fmt::Display for JwtBearerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("The token is malformed."),
            Self::AlgorithmNotAllowed => f.write_str("The signing algorithm is not allowed."),
            Self::SigningKeyNotFound => f.write_str("The signature key was not found."),
            Self::InvalidSignature => f.write_str("The signature is invalid."),
            Self::Expired => f.write_str("The token expired."),
            Self::NotYetValid => f.write_str("The token is not valid yet."),
            Self::InvalidIssuer => f.write_str("The issuer is invalid."),
            Self::InvalidAudience => f.write_str("The audience is invalid."),
            Self::MissingClaim(claim) => write!(f, "The token has no '{claim}' claim."),
            Self::KeysUnavailable(_) => f.write_str("The signing keys could not be retrieved."),
            Self::Invalid(_) => f.write_str("The token is invalid."),
        }
    }
}

impl std::error::Error for JwtBearerError {}

fn map_error(error: jsonwebtoken::errors::Error) -> JwtBearerError {
    match error.kind() {
        ErrorKind::InvalidSignature => JwtBearerError::InvalidSignature,
        ErrorKind::ExpiredSignature => JwtBearerError::Expired,
        ErrorKind::ImmatureSignature => JwtBearerError::NotYetValid,
        ErrorKind::InvalidIssuer => JwtBearerError::InvalidIssuer,
        ErrorKind::InvalidAudience => JwtBearerError::InvalidAudience,
        ErrorKind::InvalidAlgorithm => JwtBearerError::AlgorithmNotAllowed,
        ErrorKind::MissingRequiredClaim(claim) => JwtBearerError::MissingClaim(claim.clone()),
        ErrorKind::InvalidToken
        | ErrorKind::Base64(_)
        | ErrorKind::Json(_)
        | ErrorKind::Utf8(_) => JwtBearerError::Malformed,
        _ => JwtBearerError::Invalid(error.to_string()),
    }
}

/// Helper for issuing HS256 JWT tokens (useful for auth services and integration tests).
pub fn issue_hs256_token(
    secret: impl AsRef<[u8]>,
    mut claims: Map<String, Value>,
    ttl_secs: u64,
) -> Result<String, jsonwebtoken::errors::Error> {
    if !claims.contains_key("exp") {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + ttl_secs;
        claims.insert("exp".to_string(), Value::from(exp));
    }
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_ref()),
    )
}

/// Validation rules shared by JWT bearer tokens and OpenID Connect ID tokens.
#[derive(Clone)]
pub(crate) struct TokenValidator {
    /// Required `iss`; falls back to the signing configuration's issuer (discovery).
    pub(crate) issuer: Option<String>,
    pub(crate) audience: Option<String>,
    pub(crate) validate_audience: bool,
    pub(crate) validate_exp: bool,
    pub(crate) validate_nbf: bool,
    pub(crate) leeway_secs: u64,
    /// Algorithms accepted with key sets.
    pub(crate) valid_algorithms: Vec<Algorithm>,
    /// Key for HMAC-signed tokens (OpenID Connect ID tokens signed with the client secret).
    /// Never taken from a key set.
    pub(crate) symmetric_key: Option<DecodingKey>,
}

impl TokenValidator {
    pub(crate) fn validation(&self, algorithm: Algorithm, issuer: Option<&str>) -> Validation {
        let mut validation = Validation::new(algorithm);
        validation.validate_exp = self.validate_exp;
        validation.validate_nbf = self.validate_nbf;
        validation.leeway = self.leeway_secs;
        let mut required = vec!["exp"];
        if let Some(issuer) = issuer {
            validation.set_issuer(&[issuer]);
            required.push("iss");
        }
        if !self.validate_audience {
            validation.validate_aud = false;
        } else if let Some(audience) = &self.audience {
            validation.set_audience(&[audience]);
            required.push("aud");
        }
        validation.set_required_spec_claims(&required);
        validation
    }

    /// Decodes the header of a key set token and checks its algorithm is allowed.
    pub(crate) fn header(&self, token: &str) -> Result<Header, JwtBearerError> {
        let header = decode_header(token).map_err(|_| JwtBearerError::Malformed)?;
        if !self.valid_algorithms.contains(&header.alg) {
            return Err(JwtBearerError::AlgorithmNotAllowed);
        }
        Ok(header)
    }

    pub(crate) fn verify_with(
        &self,
        configuration: &SigningConfiguration,
        header: &Header,
        token: &str,
    ) -> Result<Map<String, Value>, JwtBearerError> {
        let issuer = self.issuer.as_deref().or(configuration.issuer());
        let validation = self.validation(header.alg, issuer);
        let mut error = JwtBearerError::SigningKeyNotFound;
        for key in configuration.candidates(header.kid.as_deref(), header.alg) {
            match decode::<Map<String, Value>>(token, key.decoding_key(), &validation) {
                Ok(data) => return Ok(data.claims),
                Err(e) if matches!(e.kind(), ErrorKind::InvalidSignature) => {
                    error = JwtBearerError::InvalidSignature;
                }
                Err(e) => return Err(map_error(e)),
            }
        }
        Err(error)
    }

    /// Validates `token` with the manager's keys, refreshing once for an unknown key.
    pub(crate) async fn validate_remote(
        &self,
        manager: &ConfigurationManager,
        token: &str,
    ) -> Result<Map<String, Value>, JwtBearerError> {
        let header = self.header(token)?;
        let configuration = manager
            .get_configuration()
            .await
            .map_err(|error| JwtBearerError::KeysUnavailable(error.to_string()))?;
        if is_hmac(header.alg) {
            let key = self
                .symmetric_key
                .as_ref()
                .ok_or(JwtBearerError::AlgorithmNotAllowed)?;
            let issuer = self.issuer.as_deref().or(configuration.issuer());
            return decode::<Map<String, Value>>(token, key, &self.validation(header.alg, issuer))
                .map(|data| data.claims)
                .map_err(map_error);
        }
        match self.verify_with(&configuration, &header, token) {
            // The key may have been rotated in since the last refresh.
            Err(JwtBearerError::SigningKeyNotFound) => match manager.request_refresh().await {
                Some(refreshed) => self.verify_with(&refreshed, &header, token),
                None => Err(JwtBearerError::SigningKeyNotFound),
            },
            result => result,
        }
    }
}

pub(crate) fn is_hmac(algorithm: Algorithm) -> bool {
    matches!(
        algorithm,
        Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512
    )
}

/// Converts JWT claims to a principal. Strings, numbers, and booleans become one claim; string
/// arrays become one claim per value (`role_claim`, `roles`, and `role` map to `role`). Claim
/// types in `skip` are dropped.
pub(crate) fn claims_to_principal(
    claims: Map<String, Value>,
    authentication_type: &str,
    role_claim: &str,
    skip: &[&str],
) -> ClaimsPrincipal {
    let mut converted = Vec::new();
    for (key, value) in claims {
        if skip.contains(&key.as_str()) {
            continue;
        }
        match value {
            Value::String(s) => converted.push(Claim::new(key, s)),
            Value::Number(n) => converted.push(Claim::new(key, n.to_string())),
            Value::Bool(b) => converted.push(Claim::new(key, b.to_string())),
            Value::Array(items) => {
                let is_role = key == role_claim || key == "roles" || key == "role";
                for item in items {
                    if let Some(s) = item.as_str() {
                        let claim_type = if is_role { "role" } else { key.as_str() };
                        converted.push(Claim::new(claim_type, s));
                    }
                }
            }
            _ => {}
        }
    }
    ClaimsPrincipal::authenticated(authentication_type, converted)
}

enum Keys {
    Static {
        key: DecodingKey,
        algorithm: Algorithm,
    },
    KeySet(Arc<SigningConfiguration>),
    Remote(Arc<ConfigurationManager>),
}

/// Validates `Authorization: Bearer <token>` headers as JWTs.
pub struct JwtBearerHandler {
    options: JwtBearerOptions,
    validator: TokenValidator,
    keys: Keys,
}

impl JwtBearerHandler {
    /// Creates the handler. Discovery and key set addresses are fetched with the options'
    /// HTTP client, or a default [`HttpClient`].
    pub fn new(options: JwtBearerOptions) -> Result<Self, String> {
        Self::with_http_client(options, None)
    }

    /// Like [`Self::new`], fetching with `client` when the options do not name one.
    pub fn with_http_client(
        options: JwtBearerOptions,
        client: Option<Arc<HttpClient>>,
    ) -> Result<Self, String> {
        options.validate()?;
        let keys = match &options.keys {
            KeySource::Static { key, algorithm } => Keys::Static {
                key: key.clone(),
                algorithm: *algorithm,
            },
            KeySource::KeySet(set) => Keys::KeySet(Arc::clone(set)),
            KeySource::None | KeySource::Invalid(_) => {
                unreachable!("validate() rejects options without a usable key source")
            }
            KeySource::Metadata(address) => {
                let client = Self::client(&options, client);
                Self::remote(
                    &options,
                    ConfigurationManager::for_metadata_address(address.clone(), client),
                )?
            }
            KeySource::Jwks(uri) => {
                let client = Self::client(&options, client);
                Self::remote(
                    &options,
                    ConfigurationManager::for_jwks_uri(uri.clone(), options.issuer.clone(), client),
                )?
            }
        };
        let validator = TokenValidator {
            issuer: options.issuer.clone(),
            audience: options.audience.clone(),
            validate_audience: options.validate_audience,
            validate_exp: options.validate_exp,
            validate_nbf: options.validate_nbf,
            leeway_secs: options.leeway_secs,
            valid_algorithms: options.valid_algorithms.clone(),
            symmetric_key: None,
        };
        Ok(Self {
            options,
            validator,
            keys,
        })
    }

    fn client(options: &JwtBearerOptions, client: Option<Arc<HttpClient>>) -> Arc<HttpClient> {
        options
            .http_client
            .clone()
            .or(client)
            .unwrap_or_else(|| Arc::new(HttpClient::new()))
    }

    fn remote(options: &JwtBearerOptions, manager: ConfigurationManager) -> Result<Keys, String> {
        let mut manager = manager
            .with_automatic_refresh_interval(options.automatic_refresh_interval)
            .with_refresh_interval(options.refresh_interval)
            .with_require_https(options.require_https_metadata);
        if let Some(clock) = &options.clock {
            manager = manager.with_clock(Arc::clone(clock));
        }
        manager
            .validate()
            .map_err(|error| format!("JWT bearer: {error}"))?;
        Ok(Keys::Remote(Arc::new(manager)))
    }

    /// The configuration manager, when keys come from discovery or a key set address.
    pub fn configuration_manager(&self) -> Option<&Arc<ConfigurationManager>> {
        match &self.keys {
            Keys::Remote(manager) => Some(manager),
            _ => None,
        }
    }

    async fn validate_token(&self, token: &str) -> Result<Map<String, Value>, JwtBearerError> {
        match &self.keys {
            Keys::Static { key, algorithm } => {
                let validation = self
                    .validator
                    .validation(*algorithm, self.validator.issuer.as_deref());
                decode::<Map<String, Value>>(token, key, &validation)
                    .map(|data| data.claims)
                    .map_err(map_error)
            }
            Keys::KeySet(configuration) => {
                let header = self.validator.header(token)?;
                self.validator.verify_with(configuration, &header, token)
            }
            Keys::Remote(manager) => self.validator.validate_remote(manager, token).await,
        }
    }

    fn principal(&self, claims: Map<String, Value>) -> ClaimsPrincipal {
        claims_to_principal(
            claims,
            &self.options.scheme_name,
            &self.options.role_claim,
            &[],
        )
    }

    async fn run(&self, context: &RequestContext) -> AuthenticationResult {
        let events = &self.options.events;
        let mut token = bearer_token(context);
        if let Some(event) = &events.message_received {
            let received = event(JwtMessageReceivedContext {
                request: context.clone(),
                token,
                result: None,
            })
            .await;
            if let Some(result) = received.result {
                return result;
            }
            token = received.token.filter(|token| !token.is_empty());
        }
        let Some(token) = token else {
            return AuthenticationResult::NoResult;
        };

        let claims = match self.validate_token(&token).await {
            Ok(claims) => claims,
            Err(error) => {
                if let JwtBearerError::KeysUnavailable(detail) = &error {
                    tracing::warn!(
                        scheme = %self.options.scheme_name,
                        error = %detail,
                        "JWT signing keys unavailable"
                    );
                }
                if let Some(event) = &events.authentication_failed {
                    let failed = event(JwtAuthenticationFailedContext {
                        request: context.clone(),
                        error: error.clone(),
                        result: None,
                    })
                    .await;
                    if let Some(result) = failed.result {
                        return result;
                    }
                }
                return AuthenticationResult::fail(error.to_string());
            }
        };

        let mut principal = self.principal(claims);
        let mut properties = AuthenticationProperties::new();
        if self.options.save_token {
            properties.store_tokens([(ACCESS_TOKEN_NAME, token.as_str())]);
        }
        if let Some(event) = &events.token_validated {
            let validated = event(JwtTokenValidatedContext {
                request: context.clone(),
                principal,
                properties,
                token,
                result: None,
            })
            .await;
            if let Some(result) = validated.result {
                return result;
            }
            principal = validated.principal;
            properties = validated.properties;
        }
        AuthenticationResult::success(AuthenticationTicket::new(
            principal,
            properties,
            &self.options.scheme_name,
        ))
    }
}

fn bearer_token(context: &RequestContext) -> Option<String> {
    let raw = context.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// `Bearer` plus RFC 6750 `error` / `error_description` parameters.
fn bearer_challenge(error: Option<&str>, description: Option<&str>) -> HeaderValue {
    let mut value = String::from("Bearer");
    let mut separator = " ";
    for (name, param) in [("error", error), ("error_description", description)] {
        if let Some(param) = param {
            let escaped = param.replace('\\', "\\\\").replace('"', "\\\"");
            value.push_str(&format!("{separator}{name}=\"{escaped}\""));
            separator = ", ";
        }
    }
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("Bearer"))
}

impl AuthenticationHandler for JwtBearerHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_> {
        let context = context.clone();
        Box::pin(async move { self.run(&context).await })
    }

    /// `401` with `WWW-Authenticate: Bearer`, plus `error="invalid_token"` and an
    /// `error_description` when a presented token was rejected (RFC 6750 §3).
    fn challenge<'a>(
        &'a self,
        context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        Box::pin(async move {
            let result = match cached_authenticate_result(context, self.name()) {
                Some(result) => result,
                None => self.run(context).await,
            };
            let failure = result.failure().map(str::to_owned);
            let mut challenge = JwtChallengeContext {
                request: context.clone(),
                properties: properties.clone(),
                error: failure.as_ref().map(|_| "invalid_token".to_string()),
                error_description: failure
                    .clone()
                    .filter(|_| self.options.include_error_details),
                authentication_failure: failure,
                response: None,
            };
            if let Some(event) = &self.options.events.challenge {
                challenge = event(challenge).await;
                if let Some(response) = challenge.response {
                    return Ok(response);
                }
            }
            let mut response = challenge_failure_response(JWT_BEARER_SCHEME);
            response.headers_mut().insert(
                WWW_AUTHENTICATE,
                bearer_challenge(
                    challenge.error.as_deref(),
                    challenge.error_description.as_deref(),
                ),
            );
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc6750_challenges() {
        assert_eq!(bearer_challenge(None, None), "Bearer");
        assert_eq!(
            bearer_challenge(Some("invalid_token"), Some("The \"token\" expired.")),
            "Bearer error=\"invalid_token\", error_description=\"The \\\"token\\\" expired.\""
        );
        // Values that cannot be a header fall back to the bare scheme.
        assert_eq!(bearer_challenge(Some("x"), Some("line\nbreak")), "Bearer");
    }
}
