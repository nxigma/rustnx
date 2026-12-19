//! OpenID Connect discovery and rotating JSON Web Key Sets (ASP.NET Core's
//! `ConfigurationManager<OpenIdConnectConfiguration>`).
//!
//! [`ConfigurationManager`] downloads an issuer's metadata and signing keys through
//! [`rustnx_http::HttpClient`] and keeps them cached:
//!
//! - Keys are refreshed every `automatic_refresh_interval` (or the response's `Cache-Control:
//!   max-age`, clamped between the two intervals), minus up to 10% random jitter so instances
//!   do not refresh in lockstep. Refreshes send `If-None-Match` and keep the cached keys on
//!   `304 Not Modified`.
//! - Only one refresh runs at a time. While it runs, other requests keep using the cached keys.
//! - A token signed with an unknown `kid` asks for a refresh, at most once per
//!   `refresh_interval`, so random key ids cannot make the server hammer the issuer.
//! - When a refresh fails, the last keys that were fetched successfully stay in use and the
//!   refresh is retried after `refresh_interval`.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::{HeaderMap, Request, StatusCode, header};
use jsonwebtoken::jwk::{
    AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyOperations, PublicKeyUse,
};
use jsonwebtoken::{Algorithm, DecodingKey};
use rustnx_http::HttpClient;
use serde::Deserialize;

/// Default interval between scheduled refreshes (ASP.NET Core's `AutomaticRefreshInterval`).
pub const DEFAULT_AUTOMATIC_REFRESH_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

/// Default minimum interval between refreshes triggered by unknown keys or after a failure
/// (ASP.NET Core's `RefreshInterval`).
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Path of the OpenID Connect discovery document, relative to the authority.
pub const OPENID_CONFIGURATION_PATH: &str = ".well-known/openid-configuration";

/// Algorithms accepted for keys from a JSON Web Key Set by default: asymmetric only, so a
/// public key can never be used as an HMAC secret.
pub const DEFAULT_ASYMMETRIC_ALGORITHMS: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Clock used for refresh scheduling (replaceable in tests).
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// The parts of an OpenID Connect discovery document RustNX uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct OpenIdConfiguration {
    pub issuer: Option<String>,
    pub jwks_uri: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub userinfo_endpoint: Option<String>,
    pub end_session_endpoint: Option<String>,
    #[serde(default)]
    pub id_token_signing_alg_values_supported: Vec<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Rsa,
    P256,
    P384,
    Ed25519,
}

impl KeyKind {
    fn supports(self, algorithm: Algorithm) -> bool {
        match self {
            Self::Rsa => matches!(
                algorithm,
                Algorithm::RS256
                    | Algorithm::RS384
                    | Algorithm::RS512
                    | Algorithm::PS256
                    | Algorithm::PS384
                    | Algorithm::PS512
            ),
            Self::P256 => algorithm == Algorithm::ES256,
            Self::P384 => algorithm == Algorithm::ES384,
            Self::Ed25519 => algorithm == Algorithm::EdDSA,
        }
    }
}

/// A public key that verifies token signatures.
#[derive(Clone)]
pub struct SigningKey {
    kid: Option<String>,
    algorithm: Option<Algorithm>,
    kind: KeyKind,
    key: DecodingKey,
}

impl SigningKey {
    /// Converts a JWK into a signing key. Returns `None` for keys that cannot verify
    /// signatures: symmetric (`oct`) keys, encryption keys (`use: enc`), keys whose `key_ops`
    /// exclude `verify`, unsupported curves or algorithms, and malformed key material.
    pub fn from_jwk(jwk: &Jwk) -> Option<Self> {
        let common = &jwk.common;
        if matches!(common.public_key_use, Some(PublicKeyUse::Encryption)) {
            return None;
        }
        if let Some(ops) = &common.key_operations
            && !ops.iter().any(|op| matches!(op, KeyOperations::Verify))
        {
            return None;
        }
        let kind = match &jwk.algorithm {
            AlgorithmParameters::RSA(_) => KeyKind::Rsa,
            AlgorithmParameters::EllipticCurve(params) => match params.curve {
                EllipticCurve::P256 => KeyKind::P256,
                EllipticCurve::P384 => KeyKind::P384,
                _ => return None,
            },
            AlgorithmParameters::OctetKeyPair(params) => match params.curve {
                EllipticCurve::Ed25519 => KeyKind::Ed25519,
                _ => return None,
            },
            AlgorithmParameters::OctetKey(_) => return None,
        };
        let algorithm = match common.key_algorithm {
            Some(alg) => {
                let alg = Algorithm::from_str(&alg.to_string()).ok()?;
                if !kind.supports(alg) {
                    return None;
                }
                Some(alg)
            }
            None => None,
        };
        let key = DecodingKey::from_jwk(jwk).ok()?;
        Some(Self {
            kid: common.key_id.clone(),
            algorithm,
            kind,
            key,
        })
    }

    /// The key id (`kid`), if the key has one.
    pub fn kid(&self) -> Option<&str> {
        self.kid.as_deref()
    }

    /// The key's declared algorithm (`alg`), if any.
    pub fn algorithm(&self) -> Option<Algorithm> {
        self.algorithm
    }

    /// Whether this key may verify a token signed with `algorithm`.
    pub fn supports(&self, algorithm: Algorithm) -> bool {
        self.kind.supports(algorithm) && self.algorithm.is_none_or(|alg| alg == algorithm)
    }

    pub(crate) fn decoding_key(&self) -> &DecodingKey {
        &self.key
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// A snapshot of an issuer's signing configuration.
#[derive(Debug, Clone, Default)]
pub struct SigningConfiguration {
    issuer: Option<String>,
    metadata: Option<OpenIdConfiguration>,
    keys: Vec<SigningKey>,
}

impl SigningConfiguration {
    /// Builds a configuration from a key set, keeping only keys that can verify signatures.
    pub fn from_jwk_set(set: &JwkSet, issuer: Option<String>) -> Self {
        Self {
            issuer,
            metadata: None,
            keys: set.keys.iter().filter_map(SigningKey::from_jwk).collect(),
        }
    }

    /// The issuer tokens must carry: the discovery document's `issuer`, or the one given.
    pub fn issuer(&self) -> Option<&str> {
        self.issuer.as_deref()
    }

    /// The discovery document, when the configuration came from one.
    pub fn metadata(&self) -> Option<&OpenIdConfiguration> {
        self.metadata.as_ref()
    }

    /// The usable signing keys.
    pub fn keys(&self) -> &[SigningKey] {
        &self.keys
    }

    /// Keys that may verify a token with `kid` and `algorithm`. A token without `kid` may be
    /// verified by any compatible key.
    pub fn candidates<'a>(
        &'a self,
        kid: Option<&'a str>,
        algorithm: Algorithm,
    ) -> impl Iterator<Item = &'a SigningKey> + 'a {
        self.keys.iter().filter(move |key| {
            key.supports(algorithm) && kid.is_none_or(|kid| key.kid() == Some(kid))
        })
    }
}

/// A failure to obtain the signing configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationError(String);

impl ConfigurationError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigurationError {}

#[derive(Debug, Clone)]
enum Source {
    Metadata(String),
    Jwks { uri: String, issuer: Option<String> },
}

#[derive(Default)]
struct State {
    current: Option<Arc<SigningConfiguration>>,
    /// Bumped by every refresh attempt, so callers that waited for a refresh do not repeat it.
    generation: u64,
    /// A refresh is fetching right now.
    refreshing: bool,
    next_refresh: Option<SystemTime>,
    last_attempt: Option<SystemTime>,
    /// Last refresh asked for by an unknown key; rate-limits [`ConfigurationManager::request_refresh`]
    /// independently of scheduled refreshes (as ASP.NET Core does).
    last_requested_refresh: Option<SystemTime>,
    last_error: Option<ConfigurationError>,
    metadata: Option<(OpenIdConfiguration, Option<String>)>,
    jwks_etag: Option<(String, String)>,
}

/// Downloads and caches an issuer's signing configuration. See the [module docs](self).
pub struct ConfigurationManager {
    source: Source,
    client: Arc<HttpClient>,
    automatic_refresh_interval: Duration,
    refresh_interval: Duration,
    require_https: bool,
    clock: Clock,
    state: Mutex<State>,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl fmt::Debug for ConfigurationManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigurationManager")
            .field("source", &self.source)
            .field(
                "automatic_refresh_interval",
                &self.automatic_refresh_interval,
            )
            .field("refresh_interval", &self.refresh_interval)
            .finish_non_exhaustive()
    }
}

impl ConfigurationManager {
    /// Manages the configuration described by the discovery document at `metadata_address`
    /// (for example `https://login.example.com/.well-known/openid-configuration`).
    pub fn for_metadata_address(
        metadata_address: impl Into<String>,
        client: Arc<HttpClient>,
    ) -> Self {
        Self::new(Source::Metadata(metadata_address.into()), client)
    }

    /// Manages the key set at `jwks_uri` directly, without discovery. Tokens must then carry
    /// `issuer` when one is given.
    pub fn for_jwks_uri(
        jwks_uri: impl Into<String>,
        issuer: Option<String>,
        client: Arc<HttpClient>,
    ) -> Self {
        Self::new(
            Source::Jwks {
                uri: jwks_uri.into(),
                issuer,
            },
            client,
        )
    }

    fn new(source: Source, client: Arc<HttpClient>) -> Self {
        Self {
            source,
            client,
            automatic_refresh_interval: DEFAULT_AUTOMATIC_REFRESH_INTERVAL,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            require_https: true,
            clock: Arc::new(SystemTime::now),
            state: Mutex::new(State::default()),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Sets the scheduled refresh interval (default 12 hours).
    pub fn with_automatic_refresh_interval(mut self, interval: Duration) -> Self {
        self.automatic_refresh_interval = interval;
        self
    }

    /// Sets the minimum interval between unscheduled refreshes (default 5 minutes).
    pub fn with_refresh_interval(mut self, interval: Duration) -> Self {
        self.refresh_interval = interval;
        self
    }

    /// Whether metadata and key set addresses must use `https` (default `true`).
    pub fn with_require_https(mut self, require: bool) -> Self {
        self.require_https = require;
        self
    }

    /// Replaces the clock used for refresh scheduling (for tests).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Checks the configured addresses and intervals.
    pub fn validate(&self) -> Result<(), ConfigurationError> {
        let address = match &self.source {
            Source::Metadata(address) => address,
            Source::Jwks { uri, .. } => uri,
        };
        self.check_address(address)?;
        if self.refresh_interval > self.automatic_refresh_interval {
            return Err(ConfigurationError::new(
                "refresh_interval must not exceed automatic_refresh_interval",
            ));
        }
        Ok(())
    }

    fn check_address(&self, address: &str) -> Result<(), ConfigurationError> {
        let lower = address.to_ascii_lowercase();
        let https = lower.starts_with("https://");
        if !https && !lower.starts_with("http://") {
            return Err(ConfigurationError::new(format!(
                "'{address}' is not an absolute http(s) URL"
            )));
        }
        if self.require_https && !https {
            return Err(ConfigurationError::new(format!(
                "'{address}' must use https; disable require_https_metadata only in development"
            )));
        }
        Ok(())
    }

    fn now(&self) -> SystemTime {
        (self.clock)()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Returns the cached configuration, fetching it on first use and refreshing it when it is
    /// due. While another request refreshes, the cached configuration is returned without
    /// waiting.
    pub async fn get_configuration(&self) -> Result<Arc<SigningConfiguration>, ConfigurationError> {
        let now = self.now();
        let (current, due, generation, retry_blocked) = {
            let state = self.state();
            let due = state.next_refresh.is_none_or(|next| now >= next);
            let retry_blocked = state.current.is_none()
                && state
                    .last_attempt
                    .is_some_and(|at| now < at + self.refresh_interval.min(FIRST_FETCH_RETRY));
            (state.current.clone(), due, state.generation, retry_blocked)
        };
        match current {
            Some(current) if !due => Ok(current),
            Some(current) => match self.refresh_lock.try_lock() {
                Ok(_guard) => {
                    self.refresh_once(generation, None).await;
                    Ok(self.state().current.clone().unwrap_or(current))
                }
                Err(_) => Ok(current),
            },
            None => {
                if retry_blocked {
                    return Err(self.last_error());
                }
                let _guard = self.refresh_lock.lock().await;
                self.refresh_once(generation, None).await;
                let state = self.state();
                state.current.clone().ok_or_else(|| {
                    state
                        .last_error
                        .clone()
                        .unwrap_or_else(|| ConfigurationError::new("configuration unavailable"))
                })
            }
        }
    }

    /// Refreshes because a token used a key that is not cached (ASP.NET Core's
    /// `RequestRefresh`). Returns the new configuration, or `None` when a refresh ran less
    /// than `refresh_interval` ago. Concurrent callers share one refresh: a caller that arrives
    /// while a refresh is fetching waits for its result.
    pub async fn request_refresh(&self) -> Option<Arc<SigningConfiguration>> {
        let generation = {
            let state = self.state();
            if !state.refreshing && self.recently_requested(&state) {
                return None;
            }
            state.generation
        };
        let _guard = self.refresh_lock.lock().await;
        let previous_request = {
            let mut state = self.state();
            if state.generation != generation {
                // Another caller refreshed while this one waited.
                return state.current.clone();
            }
            if self.recently_requested(&state) {
                return None;
            }
            Some(state.last_requested_refresh.replace(self.now()))
        };
        self.refresh_once(generation, previous_request).await;
        self.state().current.clone()
    }

    fn recently_requested(&self, state: &State) -> bool {
        state
            .last_requested_refresh
            .is_some_and(|at| self.now() < at + self.refresh_interval)
    }

    fn last_error(&self) -> ConfigurationError {
        self.state()
            .last_error
            .clone()
            .unwrap_or_else(|| ConfigurationError::new("configuration unavailable"))
    }

    /// Runs one refresh unless another one finished since `generation` was read. The caller
    /// holds `refresh_lock`. `previous_request` is the `last_requested_refresh` an unknown-key
    /// refresh replaced, restored if this refresh is abandoned.
    async fn refresh_once(&self, generation: u64, previous_request: Option<Option<SystemTime>>) {
        let (metadata, jwks_etag, previous, previous_attempt) = {
            let mut state = self.state();
            if state.generation != generation {
                return;
            }
            let previous_attempt = state.last_attempt.replace(self.now());
            state.refreshing = true;
            (
                state.metadata.clone(),
                state.jwks_etag.clone(),
                state.current.clone(),
                previous_attempt,
            )
        };
        // If this future is dropped mid-fetch (the client disconnected), the guard clears
        // `refreshing` and gives back the attempt, so an abandoned refresh does not use up the
        // rate limit and delay a rotated-in key by `refresh_interval`.
        let mut guard = RefreshingGuard {
            manager: self,
            completed: false,
            previous_attempt,
            previous_request,
        };
        let result = self.fetch(metadata, jwks_etag, previous.as_deref()).await;
        guard.completed = true;
        let now = self.now();
        let mut state = self.state();
        state.generation += 1;
        match result {
            Ok(fetched) => {
                let interval = self.next_interval(fetched.max_age);
                state.next_refresh = Some(now + interval);
                state.metadata = fetched.metadata_cache;
                state.jwks_etag = fetched.jwks_etag;
                state.current = Some(Arc::new(fetched.configuration));
                state.last_error = None;
            }
            Err(error) => {
                tracing::warn!(error = %error, "refreshing signing keys failed; keeping the last known keys");
                // Keep the last known good configuration and retry after refresh_interval.
                state.next_refresh = Some(now + self.refresh_interval);
                state.last_error = Some(error);
            }
        }
    }

    fn next_interval(&self, max_age: Option<Duration>) -> Duration {
        let base = max_age
            .map(|max_age| max_age.clamp(self.refresh_interval, self.automatic_refresh_interval))
            .unwrap_or(self.automatic_refresh_interval);
        with_jitter(base, fastrand::f64())
    }

    async fn fetch(
        &self,
        metadata_cache: Option<(OpenIdConfiguration, Option<String>)>,
        jwks_etag: Option<(String, String)>,
        previous: Option<&SigningConfiguration>,
    ) -> Result<Fetched, ConfigurationError> {
        let mut max_age: Option<Duration> = None;
        let (metadata, metadata_cache, jwks_uri, issuer) = match &self.source {
            Source::Metadata(address) => {
                let cached_etag = metadata_cache
                    .as_ref()
                    .and_then(|(_, etag)| etag.as_deref());
                let document = self.get(address, cached_etag).await?;
                max_age = min_age(max_age, document.max_age);
                let (metadata, etag) = match (document.body, metadata_cache) {
                    (Some(body), _) => {
                        let metadata: OpenIdConfiguration =
                            serde_json::from_slice(&body).map_err(|error| {
                                ConfigurationError::new(format!(
                                    "invalid discovery document at '{address}': {error}"
                                ))
                            })?;
                        (metadata, document.etag)
                    }
                    (None, Some((metadata, etag))) => (metadata, etag),
                    (None, None) => {
                        return Err(ConfigurationError::new(format!(
                            "'{address}' answered 304 without a cached document"
                        )));
                    }
                };
                let jwks_uri = metadata.jwks_uri.clone().ok_or_else(|| {
                    ConfigurationError::new(format!(
                        "the discovery document at '{address}' has no jwks_uri"
                    ))
                })?;
                self.check_address(&jwks_uri)?;
                let issuer = metadata.issuer.clone();
                (
                    Some(metadata.clone()),
                    Some((metadata, etag)),
                    jwks_uri,
                    issuer,
                )
            }
            Source::Jwks { uri, issuer } => (None, None, uri.clone(), issuer.clone()),
        };

        // Only revalidate the key set when it comes from the same address.
        let etag = jwks_etag
            .as_ref()
            .filter(|(uri, _)| *uri == jwks_uri)
            .map(|(_, etag)| etag.as_str());
        let document = self.get(&jwks_uri, etag).await?;
        max_age = min_age(max_age, document.max_age);
        let (keys, etag) = match (document.body, previous) {
            (Some(body), _) => {
                let set: JwkSet = serde_json::from_slice(&body).map_err(|error| {
                    ConfigurationError::new(format!("invalid key set at '{jwks_uri}': {error}"))
                })?;
                let keys: Vec<SigningKey> =
                    set.keys.iter().filter_map(SigningKey::from_jwk).collect();
                (keys, document.etag)
            }
            (None, Some(previous)) => (previous.keys.clone(), etag.map(str::to_owned)),
            (None, None) => {
                return Err(ConfigurationError::new(format!(
                    "'{jwks_uri}' answered 304 without cached keys"
                )));
            }
        };
        if keys.is_empty() {
            return Err(ConfigurationError::new(format!(
                "the key set at '{jwks_uri}' has no usable signing keys"
            )));
        }
        Ok(Fetched {
            configuration: SigningConfiguration {
                issuer,
                metadata,
                keys,
            },
            metadata_cache,
            jwks_etag: etag.map(|etag| (jwks_uri, etag)),
            max_age,
        })
    }

    async fn get(&self, uri: &str, etag: Option<&str>) -> Result<Document, ConfigurationError> {
        let mut request = Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::ACCEPT, "application/json");
        if let Some(etag) = etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        let request = request
            .body(Bytes::new())
            .map_err(|error| ConfigurationError::new(format!("invalid URL '{uri}': {error}")))?;
        let response = self
            .client
            .send(request)
            .await
            .map_err(|error| ConfigurationError::new(format!("GET '{uri}' failed: {error}")))?;
        let max_age = cache_max_age(response.headers());
        match response.status() {
            StatusCode::NOT_MODIFIED if etag.is_some() => Ok(Document {
                body: None,
                etag: None,
                max_age,
            }),
            status if status.is_success() => {
                let etag = response
                    .headers()
                    .get(header::ETAG)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                Ok(Document {
                    body: Some(response.into_body()),
                    etag,
                    max_age,
                })
            }
            status => Err(ConfigurationError::new(format!(
                "GET '{uri}' returned {status}"
            ))),
        }
    }
}

struct RefreshingGuard<'a> {
    manager: &'a ConfigurationManager,
    completed: bool,
    previous_attempt: Option<SystemTime>,
    previous_request: Option<Option<SystemTime>>,
}

impl Drop for RefreshingGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.manager.state();
        state.refreshing = false;
        if !self.completed {
            state.last_attempt = self.previous_attempt;
            if let Some(previous) = self.previous_request {
                state.last_requested_refresh = previous;
            }
        }
    }
}

/// Without any configuration, a failed first fetch is retried after at most this long.
const FIRST_FETCH_RETRY: Duration = Duration::from_secs(30);

struct Document {
    body: Option<Bytes>,
    etag: Option<String>,
    max_age: Option<Duration>,
}

struct Fetched {
    configuration: SigningConfiguration,
    metadata_cache: Option<(OpenIdConfiguration, Option<String>)>,
    jwks_etag: Option<(String, String)>,
    max_age: Option<Duration>,
}

fn min_age(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// `max-age` from `Cache-Control`; `no-cache` / `no-store` count as zero.
fn cache_max_age(headers: &HeaderMap) -> Option<Duration> {
    let mut max_age = None;
    for value in headers.get_all(header::CACHE_CONTROL) {
        let Ok(value) = value.to_str() else { continue };
        for directive in value.split(',') {
            let directive = directive.trim();
            let lower = directive.to_ascii_lowercase();
            if lower == "no-cache" || lower == "no-store" {
                return Some(Duration::ZERO);
            }
            if let Some(seconds) = lower.strip_prefix("max-age=")
                && let Ok(seconds) = seconds.trim_matches('"').parse::<u64>()
            {
                max_age = Some(Duration::from_secs(seconds));
            }
        }
    }
    max_age
}

/// Shortens `interval` by up to 10% (`random` in `[0, 1)`).
fn with_jitter(interval: Duration, random: f64) -> Duration {
    interval.saturating_sub(interval.mul_f64(0.1 * random.clamp(0.0, 1.0)))
}

/// The discovery address for `authority` (`{authority}/.well-known/openid-configuration`).
pub fn metadata_address_for(authority: &str) -> String {
    format!(
        "{}/{OPENID_CONFIGURATION_PATH}",
        authority.trim_end_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn parses_cache_control() {
        let mut headers = HeaderMap::new();
        assert_eq!(cache_max_age(&headers), None);
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, Max-Age=600"),
        );
        assert_eq!(cache_max_age(&headers), Some(Duration::from_secs(600)));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("max-age=60, no-cache"),
        );
        assert_eq!(cache_max_age(&headers), Some(Duration::ZERO));
    }

    #[test]
    fn jitter_shortens_by_at_most_ten_percent() {
        let hour = Duration::from_secs(3600);
        assert_eq!(with_jitter(hour, 0.0), hour);
        assert_eq!(with_jitter(hour, 0.5), Duration::from_secs(3420));
        assert!(with_jitter(hour, 0.999_999) > Duration::from_secs(3239));
    }

    #[test]
    fn builds_the_discovery_address() {
        assert_eq!(
            metadata_address_for("https://id.example.com/tenant/"),
            "https://id.example.com/tenant/.well-known/openid-configuration"
        );
    }
}
