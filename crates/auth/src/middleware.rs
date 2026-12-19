use std::collections::HashMap;
use std::sync::Arc;

use rustnx_hosting::{DiError, ServiceCollection};
use rustnx_web::{RequestContext, WebApplication};

use crate::api_key::{ApiKeyHandler, ApiKeyOptions};
use crate::claims::{AuthContextExt, ClaimsPrincipal};
use crate::jwt::{JwtBearerHandler, JwtBearerOptions};
use crate::policy::{
    AUTH_RULE_METADATA_KEY, AuthorizationFailure, AuthorizationMiddlewareMarker,
    AuthorizationPolicy, AuthorizationPolicyBuilder, AuthorizationService, AuthorizeRule,
};
use crate::scheme::{
    AuthenticationHandler, AuthenticationOperation, AuthenticationResult, AuthenticationService,
    challenge_failure_response, forbid_failure_response,
};
use crate::ticket::AuthenticationProperties;

/// Fluent builder for registering authentication schemes in DI.
pub struct AuthenticationBuilder<'a> {
    services: &'a mut ServiceCollection,
}

struct RegisteredScheme {
    handler: Arc<dyn AuthenticationHandler>,
    is_default: bool,
}

struct RegisteredOperationDefault {
    operation: Option<AuthenticationOperation>,
    scheme: String,
}

impl<'a> AuthenticationBuilder<'a> {
    /// Registers a custom [`AuthenticationHandler`] scheme.
    pub fn add_scheme<H>(self, handler: H, make_default: bool) -> Self
    where
        H: AuthenticationHandler + 'static,
    {
        self.services.add_instance(RegisteredScheme {
            handler: Arc::new(handler),
            is_default: make_default,
        });
        self
    }

    /// Registers [`JwtBearerHandler`] (`"Bearer"`).
    pub fn add_jwt_bearer(self, options: JwtBearerOptions) -> Self {
        self.add_scheme(JwtBearerHandler::new(options), true)
    }

    /// Registers [`ApiKeyHandler`] (`"ApiKey"`).
    pub fn add_api_key(self, options: ApiKeyOptions) -> Self {
        self.add_scheme(ApiKeyHandler::new(options), false)
    }

    /// Sets the overall default scheme used by operations without an override.
    pub fn set_default_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(None, scheme)
    }

    /// Overrides the default scheme used by authentication.
    pub fn set_default_authenticate_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(Some(AuthenticationOperation::Authenticate), scheme)
    }

    /// Overrides the default scheme used by challenges.
    pub fn set_default_challenge_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(Some(AuthenticationOperation::Challenge), scheme)
    }

    /// Overrides the default scheme used by forbids.
    pub fn set_default_forbid_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(Some(AuthenticationOperation::Forbid), scheme)
    }

    /// Overrides the default scheme used by sign-in.
    pub fn set_default_sign_in_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(Some(AuthenticationOperation::SignIn), scheme)
    }

    /// Overrides the default scheme used by sign-out.
    pub fn set_default_sign_out_scheme(self, scheme: impl Into<String>) -> Self {
        self.register_default(Some(AuthenticationOperation::SignOut), scheme)
    }

    fn register_default(
        self,
        operation: Option<AuthenticationOperation>,
        scheme: impl Into<String>,
    ) -> Self {
        self.services.add_instance(RegisteredOperationDefault {
            operation,
            scheme: scheme.into(),
        });
        self
    }

    pub fn services(self) -> &'a mut ServiceCollection {
        self.services
    }
}

/// Fluent builder for registering authorization policies in DI.
pub struct AuthorizationBuilder<'a> {
    services: &'a mut ServiceCollection,
}

enum AuthzRegistration {
    Named(AuthorizationPolicy),
    Default(AuthorizationPolicy),
    Fallback(AuthorizationPolicy),
}

impl<'a> AuthorizationBuilder<'a> {
    /// Registers a named [`AuthorizationPolicy`].
    pub fn add_policy<F>(self, name: impl Into<String>, configure: F) -> Self
    where
        F: FnOnce(AuthorizationPolicyBuilder) -> AuthorizationPolicyBuilder,
    {
        let name = name.into();
        let policy = configure(AuthorizationPolicy::builder(name)).build();
        self.services.add_instance(AuthzRegistration::Named(policy));
        self
    }

    /// Overrides the default policy used by `.require_authorization()`.
    pub fn set_default_policy<F>(self, configure: F) -> Self
    where
        F: FnOnce(AuthorizationPolicyBuilder) -> AuthorizationPolicyBuilder,
    {
        let policy = configure(AuthorizationPolicy::builder("Default")).build();
        self.services
            .add_instance(AuthzRegistration::Default(policy));
        self
    }

    /// Sets a fallback policy evaluated for endpoints without explicit authorization metadata.
    pub fn set_fallback_policy<F>(self, configure: F) -> Self
    where
        F: FnOnce(AuthorizationPolicyBuilder) -> AuthorizationPolicyBuilder,
    {
        let policy = configure(AuthorizationPolicy::builder("Fallback")).build();
        self.services
            .add_instance(AuthzRegistration::Fallback(policy));
        self
    }

    pub fn services(self) -> &'a mut ServiceCollection {
        self.services
    }
}

/// Extension methods on [`ServiceCollection`] for registering authentication and authorization.
pub trait AuthServiceCollectionExt {
    fn add_authentication(&mut self) -> AuthenticationBuilder<'_>;
    fn add_authorization(&mut self) -> AuthorizationBuilder<'_>;
}

impl AuthServiceCollectionExt for ServiceCollection {
    fn add_authentication(&mut self) -> AuthenticationBuilder<'_> {
        self.add_singleton(|ctx| {
            let schemes = ctx.get_all::<RegisteredScheme>()?;
            let mut default_scheme = None;
            let mut handlers = Vec::with_capacity(schemes.len());
            for entry in schemes {
                if entry.is_default || default_scheme.is_none() {
                    default_scheme = Some(entry.handler.name().to_string());
                }
                handlers.push(Arc::clone(&entry.handler));
            }

            let mut default_authenticate_scheme = None;
            let mut default_challenge_scheme = None;
            let mut default_forbid_scheme = None;
            let mut default_sign_in_scheme = None;
            let mut default_sign_out_scheme = None;
            for entry in ctx.get_all::<RegisteredOperationDefault>()? {
                match entry.operation {
                    None => default_scheme = Some(entry.scheme.clone()),
                    Some(AuthenticationOperation::Authenticate) => {
                        default_authenticate_scheme = Some(entry.scheme.clone());
                    }
                    Some(AuthenticationOperation::Challenge) => {
                        default_challenge_scheme = Some(entry.scheme.clone());
                    }
                    Some(AuthenticationOperation::Forbid) => {
                        default_forbid_scheme = Some(entry.scheme.clone());
                    }
                    Some(AuthenticationOperation::SignIn) => {
                        default_sign_in_scheme = Some(entry.scheme.clone());
                    }
                    Some(AuthenticationOperation::SignOut) => {
                        default_sign_out_scheme = Some(entry.scheme.clone());
                    }
                }
            }

            let mut service = AuthenticationService::new(default_scheme, handlers);
            if let Some(scheme) = default_authenticate_scheme {
                service = service.with_default_authenticate_scheme(scheme);
            }
            if let Some(scheme) = default_challenge_scheme {
                service = service.with_default_challenge_scheme(scheme);
            }
            if let Some(scheme) = default_forbid_scheme {
                service = service.with_default_forbid_scheme(scheme);
            }
            if let Some(scheme) = default_sign_in_scheme {
                service = service.with_default_sign_in_scheme(scheme);
            }
            if let Some(scheme) = default_sign_out_scheme {
                service = service.with_default_sign_out_scheme(scheme);
            }
            service.validate().map_err(DiError::Configuration)?;
            Ok(service)
        });
        AuthenticationBuilder { services: self }
    }

    fn add_authorization(&mut self) -> AuthorizationBuilder<'_> {
        self.add_singleton(|ctx| {
            let regs = ctx.get_all::<AuthzRegistration>()?;
            let mut default_policy = AuthorizationPolicy::builder("Default")
                .require_authenticated_user()
                .build();
            let mut fallback_policy = None;
            let mut policies = HashMap::new();
            for reg in regs {
                match reg.as_ref() {
                    AuthzRegistration::Named(p) => {
                        policies.insert(p.name.clone(), p.clone());
                    }
                    AuthzRegistration::Default(p) => {
                        default_policy = p.clone();
                    }
                    AuthzRegistration::Fallback(p) => {
                        fallback_policy = Some(p.clone());
                    }
                }
            }
            let mut service = AuthorizationService::new(default_policy, policies);
            if let Some(fallback) = fallback_policy {
                service = service.with_fallback_policy(fallback);
            }
            Ok(service)
        });
        AuthorizationBuilder { services: self }
    }
}

/// Extension methods on [`WebApplication`] to enable authentication and authorization middleware.
pub trait AuthWebApplicationExt {
    /// Runs [`AuthenticationService`] on every request and attaches [`ClaimsPrincipal`] to [`RequestContext`].
    fn use_authentication(&mut self) -> &mut Self;

    /// Enforces [`AuthorizeRule`] endpoint metadata against the current [`ClaimsPrincipal`].
    fn use_authorization(&mut self) -> &mut Self;
}

impl AuthWebApplicationExt for WebApplication {
    fn use_authentication(&mut self) -> &mut Self {
        self.use_middleware(|ctx: RequestContext, next| async move {
            let auth_service = ctx
                .services()
                .get_optional::<AuthenticationService>()?
                .unwrap_or_default();

            match auth_service.authenticate(&ctx).await {
                AuthenticationResult::Success(principal) => {
                    ctx.set_user(principal);
                }
                AuthenticationResult::NoResult | AuthenticationResult::Fail(_) => {
                    ctx.set_user(ClaimsPrincipal::anonymous());
                }
            }

            next.run(ctx).await
        })
    }

    fn use_authorization(&mut self) -> &mut Self {
        self.mark_middleware::<AuthorizationMiddlewareMarker>();
        self.use_middleware(|ctx: RequestContext, next| async move {
            ctx.insert_typed_item(AuthorizationMiddlewareMarker);

            let rule = ctx
                .endpoint_metadata()
                .and_then(|meta| meta.get_metadata::<AuthorizeRule>(AUTH_RULE_METADATA_KEY))
                .cloned();

            if matches!(rule, Some(AuthorizeRule::AllowAnonymous)) {
                return next.run(ctx).await;
            }

            let authz_service = ctx
                .services()
                .get_optional::<AuthorizationService>()?
                .unwrap_or_default();

            let user = ctx.user();
            let outcome = match rule {
                Some(AuthorizeRule::RequireAuthorization { policy, roles }) => {
                    authz_service.authorize(&user, policy.as_deref(), &roles)
                }
                _ => {
                    if authz_service.fallback_policy().is_none() {
                        return next.run(ctx).await;
                    }
                    authz_service.authorize_fallback(&user)
                }
            };

            match outcome {
                Ok(()) => next.run(ctx).await,
                // The authentication service is only resolved on the failure paths so the
                // success hot path pays for no extra DI lookup.
                Err(AuthorizationFailure::Unauthenticated) => {
                    let service = ctx.services().get_optional::<AuthenticationService>()?;
                    match service.as_deref() {
                        Some(service) if service.default_challenge_scheme().is_some() => {
                            service
                                .challenge(&ctx, &AuthenticationProperties::default())
                                .await
                        }
                        _ => Ok(challenge_failure_response("Bearer")),
                    }
                }
                Err(AuthorizationFailure::Forbidden) => {
                    let service = ctx.services().get_optional::<AuthenticationService>()?;
                    match service.as_deref() {
                        Some(service) if service.default_forbid_scheme().is_some() => {
                            service
                                .forbid(&ctx, &AuthenticationProperties::default())
                                .await
                        }
                        _ => Ok(forbid_failure_response()),
                    }
                }
                Err(AuthorizationFailure::UnknownPolicy(name)) => Ok(rustnx_web::Results::problem(
                    http::StatusCode::INTERNAL_SERVER_ERROR,
                    "Authorization Configuration Error",
                    format!("Unknown authorization policy '{name}'."),
                )),
            }
        })
    }
}
