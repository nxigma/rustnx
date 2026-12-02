pub mod api_key;
pub mod claims;
pub mod jwt;
pub mod middleware;
pub mod policy;
pub mod scheme;

pub use api_key::{API_KEY_SCHEME, ApiKeyHandler, ApiKeyOptions};
pub use claims::{AuthContextExt, Claim, ClaimsPrincipal, FromUser};
pub use jwt::{JWT_BEARER_SCHEME, JwtBearerHandler, JwtBearerOptions, issue_hs256_token};
pub use middleware::{
    AuthServiceCollectionExt, AuthWebApplicationExt, AuthenticationBuilder, AuthorizationBuilder,
};
pub use policy::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthorizationFailure, AuthorizationPolicy,
    AuthorizationPolicyBuilder, AuthorizationRequirement, AuthorizationService, AuthorizeRule,
};
pub use scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult, AuthenticationService};
