use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use std::time::{Duration, SystemTime};

use rustnx_hosting::{DiError, ServiceProvider};
use rustnx_web::RequestContext;

use crate::api_key_store::{ApiKey, ApiKeyCache, ApiKeyStore};
use crate::claims::ClaimsPrincipal;
use crate::scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult};

/// Default scheme name for API key authentication.
pub const API_KEY_SCHEME: &str = "ApiKey";

type ApiKeyValidator = Arc<
    dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<ClaimsPrincipal>> + Send>> + Send + Sync,
>;

type ServiceValidator = Arc<
    dyn Fn(String, ServiceProvider) -> Pin<Box<dyn Future<Output = Option<ClaimsPrincipal>> + Send>>
        + Send
        + Sync,
>;

type StoreResolver =
    Arc<dyn Fn(&ServiceProvider) -> Result<Arc<dyn ApiKeyStore>, DiError> + Send + Sync>;

/// How long [`ApiKeyOptions::with_store`] caches lookups unless changed.
pub const DEFAULT_API_KEY_CACHE_TTL: Duration = Duration::from_secs(60);

/// Configuration for [`ApiKeyHandler`], set in `add_api_key(|o| ...)`. A validator is
/// required ([`Self::with_validator`]).
#[derive(Clone)]
pub struct ApiKeyOptions {
    pub scheme_name: String,
    pub header_name: String,
    validator: Option<ApiKeyValidator>,
    service_validator: Option<ServiceValidator>,
    store: Option<StoreResolver>,
    key_tag: String,
    cache_ttl: Duration,
}

impl Default for ApiKeyOptions {
    fn default() -> Self {
        Self {
            scheme_name: API_KEY_SCHEME.to_string(),
            header_name: "X-Api-Key".to_string(),
            validator: None,
            service_validator: None,
            store: None,
            key_tag: String::new(),
            cache_ttl: DEFAULT_API_KEY_CACHE_TTL,
        }
    }
}

/// Compares two byte slices in constant time with respect to their contents when lengths match.
///
/// Use this inside [`ApiKeyOptions::with_validator`] validators (or compare fixed-length cryptographic hashes)
/// instead of `==` to mitigate timing side-channel leaks.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

impl ApiKeyOptions {
    /// Validates the API key header with `validator`, which returns the principal for a valid
    /// key.
    ///
    /// # Security
    ///
    /// When comparing an incoming key against an in-memory secret, use [`constant_time_eq`] (or
    /// compare fixed-length cryptographic digests in constant time) instead of `==`, which
    /// short-circuits on the first mismatched byte and can leak key bytes via timing side channels.
    pub fn with_validator<F, Fut>(&mut self, validator: F) -> &mut Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<ClaimsPrincipal>> + Send + 'static,
    {
        self.validator = Some(Arc::new(move |key| Box::pin(validator(key.to_string()))));
        self
    }

    /// Like [`Self::with_validator`], with the request's service provider (its DI scope when
    /// the application has scoped services), so the validator can resolve a `DbContext` or
    /// other services instead of building its own.
    pub fn with_service_validator<F, Fut>(&mut self, validator: F) -> &mut Self
    where
        F: Fn(String, ServiceProvider) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<ClaimsPrincipal>> + Send + 'static,
    {
        self.service_validator = Some(Arc::new(move |key, services| {
            Box::pin(validator(key, services))
        }));
        self
    }

    /// Validates keys with the [`ApiKeyStore`] `S`, resolved from the request's services
    /// (register it scoped to use the request's `DbContext`):
    ///
    /// ```ignore
    /// services.add_scoped(|ctx| Ok(DbKeys(ctx.get::<AppDb>()?)));
    /// services.add_authentication().add_api_key(|o| {
    ///     o.with_store::<DbKeys>().with_key_tag("rnx_live");
    /// });
    /// ```
    ///
    /// A key is looked up by its id (see [`ApiKey`]) and accepted when its SHA-256 matches
    /// the stored hash and it has not expired. Lookups, including unknown ids, are cached
    /// for [`Self::with_cache_ttl`] (default 60 s) in the [`ApiKeyCache`] singleton; call
    /// [`ApiKeyCache::invalidate`] when revoking a key.
    pub fn with_store<S: ApiKeyStore>(&mut self) -> &mut Self {
        self.store = Some(Arc::new(|services: &ServiceProvider| {
            services
                .get::<S>()
                .map(|store| store as Arc<dyn ApiKeyStore>)
        }));
        self
    }

    /// The tag every key starts with, such as `rnx_live` for `rnx_live_<id>_<secret>`
    /// (default: none, `<id>_<secret>`). Keys with another tag fail without a lookup.
    pub fn with_key_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        self.key_tag = tag.into();
        self
    }

    /// How long store lookups stay cached (default 60 s). `Duration::ZERO` asks the store on
    /// every request.
    pub fn with_cache_ttl(&mut self, ttl: Duration) -> &mut Self {
        self.cache_ttl = ttl;
        self
    }

    /// Whether keys are validated with an [`ApiKeyStore`].
    pub(crate) fn uses_store(&self) -> bool {
        self.store.is_some()
    }

    /// Reads the key from `header_name` (default `X-Api-Key`).
    pub fn with_header(&mut self, header_name: impl Into<String>) -> &mut Self {
        self.header_name = header_name.into();
        self
    }

    /// Names the scheme (default `"ApiKey"`).
    pub fn with_scheme_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.scheme_name = name.into();
        self
    }

    /// Checks the options. `add_api_key` runs this when the application is built.
    pub fn validate(&self) -> Result<(), String> {
        if self.scheme_name.trim().is_empty() {
            return Err("API key scheme name must not be empty".to_string());
        }
        if self.header_name.trim().is_empty()
            || http::HeaderName::from_bytes(self.header_name.as_bytes()).is_err()
        {
            return Err(format!(
                "API key header name {:?} is invalid",
                self.header_name
            ));
        }
        let configured = [
            self.validator.is_some(),
            self.service_validator.is_some(),
            self.store.is_some(),
        ]
        .into_iter()
        .filter(|set| *set)
        .count();
        match configured {
            0 => Err(
                "API key authentication needs with_validator(...), with_service_validator(...), or with_store::<S>()"
                    .to_string(),
            ),
            1 => Ok(()),
            _ => Err(
                "API key authentication takes one of with_validator, with_service_validator, and with_store"
                    .to_string(),
            ),
        }
    }
}

/// Validates an API key header (default `X-Api-Key`).
///
/// Delegate validators should perform constant-time secret comparison (for example via
/// [`constant_time_eq`]).
pub struct ApiKeyHandler {
    options: ApiKeyOptions,
    cache: Arc<ApiKeyCache>,
}

impl ApiKeyHandler {
    /// Creates the handler, or the reason the options are invalid.
    pub fn new(options: ApiKeyOptions) -> Result<Self, String> {
        Self::with_cache(options, Arc::new(ApiKeyCache::default()))
    }

    pub(crate) fn with_cache(
        options: ApiKeyOptions,
        cache: Arc<ApiKeyCache>,
    ) -> Result<Self, String> {
        options.validate()?;
        Ok(Self { options, cache })
    }

    async fn validate_with_store(
        &self,
        resolve: &StoreResolver,
        key: &str,
        services: &ServiceProvider,
    ) -> AuthenticationResult {
        let scheme = &self.options.scheme_name;
        let Some(id) = ApiKey::id(key, &self.options.key_tag) else {
            return AuthenticationResult::fail("invalid API key");
        };
        let ttl = self.options.cache_ttl;
        let stored = match self.cache.get(scheme, id, ttl) {
            Some(cached) => cached,
            None => {
                let store = match resolve(services) {
                    Ok(store) => store,
                    Err(error) => {
                        tracing::error!(scheme = %scheme, error = %error, "API key store is not registered");
                        return AuthenticationResult::fail("API key store unavailable");
                    }
                };
                match store.find(id).await {
                    Ok(found) => {
                        self.cache.put(scheme, id, ttl, found.clone());
                        found
                    }
                    Err(error) => {
                        tracing::error!(scheme = %scheme, error = %error, "API key lookup failed");
                        return AuthenticationResult::fail("API key lookup failed");
                    }
                }
            }
        };
        let Some(stored) = stored else {
            return AuthenticationResult::fail("invalid API key");
        };
        // Verify before looking at expiry, so both failures take the same path.
        if !ApiKey::verify(key, &stored.hash) {
            return AuthenticationResult::fail("invalid API key");
        }
        if stored
            .expires_at
            .is_some_and(|expires_at| expires_at <= SystemTime::now())
        {
            return AuthenticationResult::fail("API key expired");
        }
        AuthenticationResult::success_for(stored.principal, scheme)
    }
}

impl AuthenticationHandler for ApiKeyHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_> {
        let key = context
            .headers()
            .get(&self.options.header_name)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let services = context.services().clone();

        Box::pin(async move {
            let Some(key) = key else {
                return AuthenticationResult::NoResult;
            };
            if let Some(resolve) = &self.options.store {
                return self.validate_with_store(resolve, &key, &services).await;
            }
            let principal = if let Some(validator) = &self.options.service_validator {
                validator(key, services).await
            } else if let Some(validator) = &self.options.validator {
                validator(&key).await
            } else {
                return AuthenticationResult::NoResult;
            };
            match principal {
                Some(principal) => {
                    AuthenticationResult::success_for(principal, &self.options.scheme_name)
                }
                None => AuthenticationResult::fail("invalid API key"),
            }
        })
    }
}
