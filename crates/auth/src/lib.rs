pub mod api_key;
pub mod claims;
pub mod jwt;
pub mod middleware;
pub mod policy;
pub mod scheme;

pub use api_key::{API_KEY_SCHEME, ApiKeyHandler, ApiKeyOptions, constant_time_eq};
pub use claims::{AuthContextExt, Claim, ClaimsPrincipal, FromUser};
pub use jwt::{
    JWT_BEARER_SCHEME, JwtBearerHandler, JwtBearerOptions, MIN_HS256_SECRET_BYTES,
    issue_hs256_token,
};
pub use middleware::{
    AuthServiceCollectionExt, AuthWebApplicationExt, AuthenticationBuilder, AuthorizationBuilder,
};
pub use policy::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthorizationFailure, AuthorizationPolicy,
    AuthorizationPolicyBuilder, AuthorizationRequirement, AuthorizationService, AuthorizeRule,
    endpoint_authorize_rule,
};
pub use scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult, AuthenticationService};
