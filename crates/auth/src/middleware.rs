use std::collections::HashMap;
use std::sync::Arc;

use rustnx_hosting::{DiError, ResolveContext, ServiceCollection};
use rustnx_web::{
    DataProtectionProvider, RequestContext, WebApplication, WebError, WebResponse, WebResult,
};

use crate::api_key::{ApiKeyHandler, ApiKeyOptions};
use crate::claims::{AuthContextExt, ClaimsPrincipal};
use crate::cookie::{CookieAuthenticationHandler, CookieAuthenticationOptions};
use crate::jwt::{JwtBearerHandler, JwtBearerOptions};
use crate::oauth::{OAuthHandler, OAuthOptions};
use crate::oidc::{OpenIdConnectHandler, OpenIdConnectOptions};
use crate::policy::{
    AUTH_RULE_METADATA_KEY, AuthorizationFailure, AuthorizationMiddlewareMarker,
    AuthorizationPolicy, AuthorizationPolicyBuilder, AuthorizationService, AuthorizeRule,
};
use crate::scheme::{
    AuthenticationHandler, AuthenticationOperation, AuthenticationResult, AuthenticationService,
    challenge_failure_response, forbid_failure_response,
};
use crate::ticket::AuthenticationProperties;
use rustnx_http::HttpClient;

/// Fluent builder for registering authentication schemes in DI.
pub struct AuthenticationBuilder<'a> {
    services: &'a mut ServiceCollection,
}

type SchemeFactory = Arc<
    dyn Fn(&mut ResolveContext<'_>) -> Result<Arc<dyn AuthenticationHandler>, DiError>
        + Send
        + Sync,
>;

struct RegisteredScheme {
    factory: SchemeFactory,
    is_default: bool,
}

enum AuthenticationSetting {
    DefaultScheme {
        operation: Option<AuthenticationOperation>,
        scheme: String,
    },
    RequireAuthenticatedSignIn(bool),
    RotateAntiforgery(bool),
}

impl<'a> AuthenticationBuilder<'a> {
    /// Registers a custom [`AuthenticationHandler`] scheme.
    pub fn add_scheme<H>(self, handler: H, make_default: bool) -> Self
    where
        H: AuthenticationHandler + 'static,
    {
        let handler: Arc<dyn AuthenticationHandler> = Arc::new(handler);
        self.add_scheme_factory_arc(Arc::new(move |_| Ok(Arc::clone(&handler))), make_default)
    }

    /// Registers a scheme whose handler is built from DI when the
    /// [`AuthenticationService`] is first resolved (at `build()`), so it can depend on other
    /// services. An error fails the build.
    pub fn add_scheme_factory<H, F>(self, factory: F, make_default: bool) -> Self
    where
        H: AuthenticationHandler + 'static,
        F: Fn(&mut ResolveContext<'_>) -> Result<H, DiError> + Send + Sync + 'static,
    {
        self.add_scheme_factory_arc(
            Arc::new(move |ctx| {
                factory(ctx).map(|handler| Arc::new(handler) as Arc<dyn AuthenticationHandler>)
            }),
            make_default,
        )
    }

    fn add_scheme_factory_arc(self, factory: SchemeFactory, make_default: bool) -> Self {
        self.services.add_instance(RegisteredScheme {
            factory,
            is_default: make_default,
        });
        self
    }

    /// Registers [`JwtBearerHandler`] (`"Bearer"` unless renamed), configured on top of
    /// [`JwtBearerOptions::default`] (ASP.NET Core `AddJwtBearer(options => ...)`):
    ///
    /// ```ignore
    /// services.add_authentication().add_jwt_bearer(|o| {
    ///     o.with_authority("https://login.example.com/tenant").with_audience("api");
    /// });
    /// ```
    ///
    /// Discovery and key set requests use the options' HTTP client, else the [`HttpClient`]
    /// registered in DI (`add_http_client`), else a default one. Options without a key source,
    /// or otherwise invalid, fail the build.
    pub fn add_jwt_bearer(self, configure: impl FnOnce(&mut JwtBearerOptions)) -> Self {
        let mut options = JwtBearerOptions::default();
        configure(&mut options);
        self.add_scheme_factory(
            move |ctx| {
                let client = ctx.get_optional::<HttpClient>()?;
                JwtBearerHandler::with_http_client(options.clone(), client)
                    .map_err(DiError::Configuration)
            },
            true,
        )
    }

    /// Registers [`CookieAuthenticationHandler`] (`"Cookies"` unless renamed), configured on top
    /// of [`CookieAuthenticationOptions::default`]. Requires a `DataProtectionProvider`
    /// (`add_data_protection`); invalid options or a missing provider fail the build.
    pub fn add_cookie_authentication(
        self,
        configure: impl FnOnce(&mut CookieAuthenticationOptions),
    ) -> Self {
        let mut options = CookieAuthenticationOptions::default();
        configure(&mut options);
        self.add_scheme_factory(
            move |ctx| {
                let provider = ctx
                    .get_optional::<DataProtectionProvider>()?
                    .ok_or_else(|| {
                        DiError::Configuration(
                            "cookie authentication requires a DataProtectionProvider; \
                         call services().add_data_protection(...) first"
                                .to_string(),
                        )
                    })?;
                CookieAuthenticationHandler::new(options.clone(), &provider)
                    .map_err(DiError::Configuration)
            },
            false,
        )
    }

    /// Registers [`OpenIdConnectHandler`] (`"OpenIdConnect"` unless renamed), configured on top
    /// of [`OpenIdConnectOptions::default`]. It is a remote scheme: make it the default
    /// challenge scheme and keep a local scheme (cookies) for authenticate and sign-in:
    ///
    /// ```ignore
    /// services.add_authentication()
    ///     .add_cookie_authentication(|_| {})
    ///     .add_openid_connect(|o| { o.with_authority(url).with_client_id("app"); })
    ///     .set_default_scheme("Cookies")
    ///     .set_default_challenge_scheme("OpenIdConnect");
    /// ```
    ///
    /// Requires a `DataProtectionProvider` (`add_data_protection`) for `state` and correlation.
    /// The identity provider is called with the options' HTTP client, else the [`HttpClient`] in
    /// DI, else a default one. Invalid options fail the build.
    pub fn add_openid_connect(self, configure: impl FnOnce(&mut OpenIdConnectOptions)) -> Self {
        let mut options = OpenIdConnectOptions::default();
        configure(&mut options);
        self.add_scheme_factory(
            move |ctx| {
                let provider = ctx
                    .get_optional::<DataProtectionProvider>()?
                    .ok_or_else(|| {
                        DiError::Configuration(
                            "OpenID Connect requires a DataProtectionProvider; \
                             call services().add_data_protection(...) first"
                                .to_string(),
                        )
                    })?;
                let client = ctx.get_optional::<HttpClient>()?;
                OpenIdConnectHandler::new(options.clone(), &provider, client)
                    .map_err(DiError::Configuration)
            },
            false,
        )
    }

    /// Registers a generic OAuth 2.0 [`OAuthHandler`] (ASP.NET Core `AddOAuth`), configured on
    /// top of [`OAuthOptions::default`]. Set the endpoints, client, callback path, and claim
    /// actions. Requires a `DataProtectionProvider`; invalid options fail the build.
    pub fn add_oauth(self, configure: impl FnOnce(&mut OAuthOptions)) -> Self {
        self.add_oauth_with(OAuthOptions::default(), configure)
    }

    /// Registers Google sign-in (ASP.NET Core `AddGoogle`), configured on top of
    /// [`OAuthOptions::google`]: set the client id and secret.
    pub fn add_google(self, configure: impl FnOnce(&mut OAuthOptions)) -> Self {
        self.add_oauth_with(OAuthOptions::google(), configure)
    }

    /// Registers Microsoft account / Entra ID sign-in (ASP.NET Core `AddMicrosoftAccount`),
    /// configured on top of [`OAuthOptions::microsoft_account`].
    pub fn add_microsoft_account(self, configure: impl FnOnce(&mut OAuthOptions)) -> Self {
        self.add_oauth_with(OAuthOptions::microsoft_account(), configure)
    }

    /// Registers GitHub sign-in, configured on top of [`OAuthOptions::github`].
    pub fn add_github(self, configure: impl FnOnce(&mut OAuthOptions)) -> Self {
        self.add_oauth_with(OAuthOptions::github(), configure)
    }

    fn add_oauth_with(
        self,
        mut options: OAuthOptions,
        configure: impl FnOnce(&mut OAuthOptions),
    ) -> Self {
        configure(&mut options);
        self.add_scheme_factory(
            move |ctx| {
                let provider = ctx
                    .get_optional::<DataProtectionProvider>()?
                    .ok_or_else(|| {
                        DiError::Configuration(format!(
                            "{} requires a DataProtectionProvider; \
                             call services().add_data_protection(...) first",
                            options.scheme_name
                        ))
                    })?;
                let client = ctx.get_optional::<HttpClient>()?;
                OAuthHandler::new(options.clone(), &provider, client)
                    .map_err(DiError::Configuration)
            },
            false,
        )
    }

    /// Registers [`ApiKeyHandler`] (`"ApiKey"` unless renamed), configured on top of
    /// [`ApiKeyOptions::default`]. A validator is required; invalid options fail the build.
    pub fn add_api_key(self, configure: impl FnOnce(&mut ApiKeyOptions)) -> Self {
        let mut options = ApiKeyOptions::default();
        configure(&mut options);
        if options.uses_store() {
            self.services
                .add_singleton(|_| Ok(crate::api_key_store::ApiKeyCache::default()));
        }
        self.add_scheme_factory(
            move |ctx| {
                let cache = if options.uses_store() {
                    ctx.get::<crate::api_key_store::ApiKeyCache>()?
                } else {
                    std::sync::Arc::new(crate::api_key_store::ApiKeyCache::default())
                };
                ApiKeyHandler::with_cache(options.clone(), cache).map_err(DiError::Configuration)
            },
            false,
        )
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

    /// Whether `sign_in` rejects unauthenticated principals (default `true`).
    pub fn set_require_authenticated_sign_in(self, require: bool) -> Self {
        self.services
            .add_instance(AuthenticationSetting::RequireAuthenticatedSignIn(require));
        self
    }

    /// Whether a successful `sign_in` / `sign_out` rotates antiforgery tokens when antiforgery
    /// is registered (default `true`).
    pub fn set_rotate_antiforgery(self, rotate: bool) -> Self {
        self.services
            .add_instance(AuthenticationSetting::RotateAntiforgery(rotate));
        self
    }

    fn register_default(
        self,
        operation: Option<AuthenticationOperation>,
        scheme: impl Into<String>,
    ) -> Self {
        self.services
            .add_instance(AuthenticationSetting::DefaultScheme {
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
                let handler = (entry.factory)(ctx)?;
                if entry.is_default || default_scheme.is_none() {
                    default_scheme = Some(handler.name().to_string());
                }
                handlers.push(handler);
            }

            let mut overrides: [Option<String>; 5] = Default::default();
            let mut require_authenticated_sign_in = true;
            let mut rotate_antiforgery = true;
            for entry in ctx.get_all::<AuthenticationSetting>()? {
                match entry.as_ref() {
                    AuthenticationSetting::DefaultScheme {
                        operation: None,
                        scheme,
                    } => default_scheme = Some(scheme.clone()),
                    AuthenticationSetting::DefaultScheme {
                        operation: Some(operation),
                        scheme,
                    } => overrides[*operation as usize] = Some(scheme.clone()),
                    AuthenticationSetting::RequireAuthenticatedSignIn(require) => {
                        require_authenticated_sign_in = *require;
                    }
                    AuthenticationSetting::RotateAntiforgery(rotate) => {
                        rotate_antiforgery = *rotate;
                    }
                }
            }

            let [authenticate, challenge, forbid, sign_in, sign_out] = overrides;
            let mut service = AuthenticationService::new(default_scheme, handlers)
                .with_require_authenticated_sign_in(require_authenticated_sign_in)
                .with_rotate_antiforgery(rotate_antiforgery);
            if let Some(scheme) = authenticate {
                service = service.with_default_authenticate_scheme(scheme);
            }
            if let Some(scheme) = challenge {
                service = service.with_default_challenge_scheme(scheme);
            }
            if let Some(scheme) = forbid {
                service = service.with_default_forbid_scheme(scheme);
            }
            if let Some(scheme) = sign_in {
                service = service.with_default_sign_in_scheme(scheme);
            }
            if let Some(scheme) = sign_out {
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
            let Some(service) = ctx.services().get_optional::<AuthenticationService>()? else {
                ctx.set_user(ClaimsPrincipal::anonymous());
                return next.run(ctx).await;
            };

            // Remote schemes (OIDC/OAuth callbacks) may answer the request themselves.
            for handler in service.request_handlers() {
                if let Some(response) = handler.handle_request(&ctx).await? {
                    return Ok(response);
                }
            }

            // Like ASP.NET Core, only the default authenticate scheme runs here; other schemes
            // run when an authorization policy asks for them.
            let user = match service.authenticate(&ctx).await {
                AuthenticationResult::Success(ticket) => ticket.principal,
                AuthenticationResult::NoResult | AuthenticationResult::Fail { .. } => {
                    ClaimsPrincipal::anonymous()
                }
            };
            ctx.set_user(user);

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

            let resolved = match &rule {
                Some(AuthorizeRule::RequireAuthorization { policy, roles }) => authz_service
                    .resolve_policy(policy.as_deref())
                    .map(|policy| (policy, roles.as_slice())),
                _ => match authz_service.fallback_policy() {
                    Some(policy) => Ok((policy, &[][..])),
                    None => return next.run(ctx).await,
                },
            };
            let (policy, roles) = match resolved {
                Ok(resolved) => resolved,
                Err(failure) => return Ok(authorization_configuration_error(&failure)),
            };

            // A policy with its own schemes authenticates with exactly those schemes and
            // replaces the request user with their merged principal.
            let schemes = policy.authentication_schemes();
            let user = if schemes.is_empty() {
                ctx.user()
            } else {
                let service = required_authentication_service(&ctx)?;
                let user = service
                    .authenticate_schemes(&ctx, schemes)
                    .await?
                    .unwrap_or_else(ClaimsPrincipal::anonymous);
                ctx.set_user(user.clone());
                user
            };

            match authz_service.authorize_policy(&user, policy, roles) {
                Ok(()) => next.run(ctx).await,
                // The authentication service is only resolved on the failure paths so the
                // success hot path pays for no extra DI lookup.
                Err(AuthorizationFailure::Unauthenticated) => {
                    let properties = AuthenticationProperties::default();
                    if !schemes.is_empty() {
                        let service = required_authentication_service(&ctx)?;
                        return service.challenge_schemes(&ctx, schemes, &properties).await;
                    }
                    match ctx.services().get_optional::<AuthenticationService>()? {
                        Some(service) if service.default_challenge_scheme().is_some() => {
                            service.challenge(&ctx, &properties).await
                        }
                        _ => Ok(challenge_failure_response("Bearer")),
                    }
                }
                Err(AuthorizationFailure::Forbidden) => {
                    let properties = AuthenticationProperties::default();
                    if !schemes.is_empty() {
                        let service = required_authentication_service(&ctx)?;
                        return service.forbid_schemes(&ctx, schemes, &properties).await;
                    }
                    match ctx.services().get_optional::<AuthenticationService>()? {
                        Some(service) if service.default_forbid_scheme().is_some() => {
                            service.forbid(&ctx, &properties).await
                        }
                        _ => Ok(forbid_failure_response()),
                    }
                }
                Err(failure) => Ok(authorization_configuration_error(&failure)),
            }
        })
    }
}

fn required_authentication_service(ctx: &RequestContext) -> WebResult<Arc<AuthenticationService>> {
    ctx.services()
        .get_optional::<AuthenticationService>()?
        .ok_or_else(|| {
            WebError::Internal(
                "an authorization policy names authentication schemes, \
                 but add_authentication() was not called"
                    .to_string(),
            )
        })
}

fn authorization_configuration_error(failure: &AuthorizationFailure) -> WebResponse {
    let detail = match failure {
        AuthorizationFailure::UnknownPolicy(name) => {
            format!("Unknown authorization policy '{name}'.")
        }
        other => format!("Authorization failed to evaluate: {other:?}."),
    };
    rustnx_web::Results::problem(
        http::StatusCode::INTERNAL_SERVER_ERROR,
        "Authorization Configuration Error",
        detail,
    )
}
