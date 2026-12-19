pub mod antiforgery;
pub mod api_key;
pub mod claims;
pub mod context;
pub mod cookie;
pub mod jwks;
pub mod jwt;
pub mod middleware;
pub mod policy;
pub mod scheme;
pub mod ticket;

pub use antiforgery::{AntiforgeryAuthExt, antiforgery_user_binding};
pub use api_key::{API_KEY_SCHEME, ApiKeyHandler, ApiKeyOptions, constant_time_eq};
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
pub use policy::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthorizationFailure, AuthorizationPolicy,
    AuthorizationPolicyBuilder, AuthorizationRequirement, AuthorizationService, AuthorizeRule,
    endpoint_authorize_rule,
};
pub use scheme::{
    AuthFuture, AuthResponseFuture, AuthenticationHandler, AuthenticationResult,
    AuthenticationService, DEFAULT_ACCESS_DENIED_PATH, DEFAULT_LOGIN_PATH,
    DEFAULT_RETURN_URL_PARAMETER, HandleRequestFuture, is_local_url,
};
pub use ticket::{AuthenticationParameters, AuthenticationProperties, AuthenticationTicket};
