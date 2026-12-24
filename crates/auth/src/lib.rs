#![doc = include_str!("../README.md")]

pub mod antiforgery;
pub mod api_key;
pub mod api_key_store;
pub mod claims;
pub mod context;
pub mod cookie;
pub mod jwks;
pub mod jwt;
pub mod middleware;
pub mod oauth;
pub mod oidc;
pub mod policy;
pub mod rate_limit;
pub mod remote;
pub mod scheme;
pub mod ticket;

pub use antiforgery::{AntiforgeryAuthExt, antiforgery_user_binding};
pub use api_key::{
    API_KEY_SCHEME, ApiKeyHandler, ApiKeyOptions, DEFAULT_API_KEY_CACHE_TTL, constant_time_eq,
};
pub use api_key_store::{
    ApiKey, ApiKeyCache, ApiKeyStore, ApiKeyStoreFuture, GeneratedApiKey, StoredApiKey,
};
pub use claims::{AuthContextExt, Claim, ClaimsPrincipal, FromUser};
pub use context::AuthenticationContextExt;
pub use cookie::{
    COOKIE_AUTHENTICATION_SCHEME, CookieAuthenticationEvents, CookieAuthenticationHandler,
    CookieAuthenticationOptions, CookieSigningInContext, CookieValidatePrincipalContext,
    DEFAULT_CHUNK_SIZE, DEFAULT_COOKIE_NAME, DEFAULT_EXPIRE_TIME_SPAN, DEFAULT_LOGOUT_PATH,
    EventFuture, MAX_COOKIE_SIZE,
};
pub use jsonwebtoken::jwk::JwkSet;
pub use jsonwebtoken::{Algorithm, DecodingKey};
pub use jwks::{
    ConfigurationError, ConfigurationManager, DEFAULT_ASYMMETRIC_ALGORITHMS,
    DEFAULT_AUTOMATIC_REFRESH_INTERVAL, DEFAULT_REFRESH_INTERVAL, OpenIdConfiguration,
    SigningConfiguration, SigningKey,
};
pub use jwt::{
    ACCESS_TOKEN_NAME, JWT_BEARER_SCHEME, JwtAuthenticationFailedContext, JwtBearerError,
    JwtBearerEvents, JwtBearerHandler, JwtBearerOptions, JwtChallengeContext,
    JwtMessageReceivedContext, JwtTokenValidatedContext, MIN_HS256_SECRET_BYTES, issue_hs256_token,
};
pub use middleware::{
    AuthServiceCollectionExt, AuthWebApplicationExt, AuthenticationBuilder, AuthorizationBuilder,
};
pub use oauth::{
    ClaimActions, GITHUB_SCHEME, GOOGLE_SCHEME, MICROSOFT_ACCOUNT_SCHEME, OAUTH_SCHEME,
    OAuthCreatingTicketContext, OAuthEvents, OAuthHandler, OAuthOptions, OAuthRedirectContext,
    OAuthTokens,
};
pub use oidc::{
    ClientAssertionKey, ClientAuthenticationMethod, DEFAULT_CALLBACK_PATH,
    DEFAULT_REMOTE_AUTHENTICATION_TIMEOUT, DEFAULT_SIGNED_OUT_CALLBACK_PATH,
    DEFAULT_TOKEN_CLOCK_SKEW, OPENID_CONNECT_SCHEME, OpenIdConnectEvents, OpenIdConnectHandler,
    OpenIdConnectOptions, OpenIdConnectRedirectContext, OpenIdConnectResponseMode,
    OpenIdConnectTokenValidatedContext, OpenIdConnectTokens, RemoteFailureContext,
};
pub use policy::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthorizationFailure, AuthorizationPolicy,
    AuthorizationPolicyBuilder, AuthorizationRequirement, AuthorizationService, AuthorizeRule,
    endpoint_authorize_rule,
};
pub use rate_limit::ClaimRateLimitExt;
pub use remote::{CORRELATION_COOKIE_PREFIX, RemoteRedirectContext};
pub use scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    AuthenticationService, DEFAULT_ACCESS_DENIED_PATH, DEFAULT_LOGIN_PATH,
    DEFAULT_RETURN_URL_PARAMETER, HandleRequestFuture, is_local_url,
};
pub use ticket::{AuthenticationParameters, AuthenticationProperties, AuthenticationTicket};
