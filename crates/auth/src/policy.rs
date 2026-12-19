use std::collections::HashMap;
use std::sync::Arc;

use rustnx_web::{
    EndpointFilterContext, FilterNext, RouteGroup, RouteHandlerBuilder, WebApplication, WebError,
    WebResponse, WebResult,
};

use crate::claims::ClaimsPrincipal;

pub(crate) const AUTH_RULE_METADATA_KEY: &str = "rustnx.auth.rule";

#[derive(Clone, Copy)]
pub(crate) struct AuthorizationMiddlewareMarker;

/// Reads the [`AuthorizeRule`] stored on an endpoint's [`rustnx_web::RouteMetadata`], if any.
pub fn endpoint_authorize_rule(metadata: &rustnx_web::RouteMetadata) -> Option<&AuthorizeRule> {
    metadata.get_metadata::<AuthorizeRule>(AUTH_RULE_METADATA_KEY)
}

/// Endpoint authorization rule stored in [`rustnx_web::RouteMetadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorizeRule {
    AllowAnonymous,
    RequireAuthorization {
        policy: Option<String>,
        roles: Vec<String>,
    },
}

/// A requirement evaluated as part of an [`AuthorizationPolicy`].
pub trait AuthorizationRequirement: Send + Sync {
    fn check(&self, user: &ClaimsPrincipal) -> bool;
}

struct AuthenticatedRequirement;
impl AuthorizationRequirement for AuthenticatedRequirement {
    fn check(&self, user: &ClaimsPrincipal) -> bool {
        user.is_authenticated
    }
}

struct RolesRequirement(Vec<String>);
impl AuthorizationRequirement for RolesRequirement {
    fn check(&self, user: &ClaimsPrincipal) -> bool {
        user.is_authenticated && self.0.iter().any(|r| user.is_in_role(r))
    }
}

struct ClaimRequirement {
    claim_type: String,
    value: Option<String>,
}
impl AuthorizationRequirement for ClaimRequirement {
    fn check(&self, user: &ClaimsPrincipal) -> bool {
        if !user.is_authenticated {
            return false;
        }
        match &self.value {
            Some(val) => user.has_claim(&self.claim_type, val),
            None => user.find_first(&self.claim_type).is_some(),
        }
    }
}

struct AssertionRequirement<F>(F);
impl<F> AuthorizationRequirement for AssertionRequirement<F>
where
    F: Fn(&ClaimsPrincipal) -> bool + Send + Sync,
{
    fn check(&self, user: &ClaimsPrincipal) -> bool {
        (self.0)(user)
    }
}

/// Named collection of [`AuthorizationRequirement`] checks.
#[derive(Clone, Default)]
pub struct AuthorizationPolicy {
    pub name: String,
    requirements: Vec<Arc<dyn AuthorizationRequirement>>,
    authentication_schemes: Vec<String>,
}

impl AuthorizationPolicy {
    pub fn builder(name: impl Into<String>) -> AuthorizationPolicyBuilder {
        AuthorizationPolicyBuilder {
            policy: Self {
                name: name.into(),
                requirements: Vec::new(),
                authentication_schemes: Vec::new(),
            },
        }
    }

    pub fn evaluate(&self, user: &ClaimsPrincipal) -> bool {
        self.requirements.iter().all(|req| req.check(user))
    }

    /// Schemes this policy authenticates with, challenges and forbids through (ASP.NET Core's
    /// `AuthorizationPolicy.AuthenticationSchemes`). Empty means the request's existing user and
    /// the default challenge/forbid schemes.
    pub fn authentication_schemes(&self) -> &[String] {
        &self.authentication_schemes
    }
}

/// Fluent builder for [`AuthorizationPolicy`].
pub struct AuthorizationPolicyBuilder {
    policy: AuthorizationPolicy,
}

impl AuthorizationPolicyBuilder {
    pub fn require_authenticated_user(mut self) -> Self {
        self.policy
            .requirements
            .push(Arc::new(AuthenticatedRequirement));
        self
    }

    pub fn require_role(self, role: impl Into<String>) -> Self {
        self.require_any_role([role])
    }

    pub fn require_any_role<I, S>(mut self, roles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let roles: Vec<String> = roles.into_iter().map(Into::into).collect();
        self.policy
            .requirements
            .push(Arc::new(RolesRequirement(roles)));
        self
    }

    pub fn require_claim(mut self, claim_type: impl Into<String>, value: Option<String>) -> Self {
        self.policy.requirements.push(Arc::new(ClaimRequirement {
            claim_type: claim_type.into(),
            value,
        }));
        self
    }

    pub fn require_assertion<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&ClaimsPrincipal) -> bool + Send + Sync + 'static,
    {
        self.policy
            .requirements
            .push(Arc::new(AssertionRequirement(predicate)));
        self
    }

    /// Authenticates requests evaluated by this policy with `schemes` (merging their principals)
    /// instead of the default authenticate scheme, and challenges/forbids through them.
    pub fn add_authentication_schemes<I, S>(mut self, schemes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for scheme in schemes {
            let scheme = scheme.into();
            if !self
                .policy
                .authentication_schemes
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&scheme))
            {
                self.policy.authentication_schemes.push(scheme);
            }
        }
        self
    }

    pub fn build(self) -> AuthorizationPolicy {
        self.policy
    }
}

/// Evaluates named policies and default authorization rules.
#[derive(Clone, Default)]
pub struct AuthorizationService {
    default_policy: AuthorizationPolicy,
    fallback_policy: Option<AuthorizationPolicy>,
    policies: HashMap<String, AuthorizationPolicy>,
}

impl AuthorizationService {
    pub fn new(
        default_policy: AuthorizationPolicy,
        policies: HashMap<String, AuthorizationPolicy>,
    ) -> Self {
        Self {
            default_policy,
            fallback_policy: None,
            policies,
        }
    }

    pub fn with_fallback_policy(mut self, policy: AuthorizationPolicy) -> Self {
        self.fallback_policy = Some(policy);
        self
    }

    pub fn policy(&self, name: &str) -> Option<&AuthorizationPolicy> {
        self.policies.get(name)
    }

    pub fn default_policy(&self) -> &AuthorizationPolicy {
        &self.default_policy
    }

    pub fn fallback_policy(&self) -> Option<&AuthorizationPolicy> {
        self.fallback_policy.as_ref()
    }

    /// Evaluates `rule` against `user`. Returns `Ok(())` if authorized,
    /// `Err(AuthorizationFailure::Unauthenticated)` or `Err(AuthorizationFailure::Forbidden)`.
    pub fn authorize(
        &self,
        user: &ClaimsPrincipal,
        policy_name: Option<&str>,
        roles: &[String],
    ) -> Result<(), AuthorizationFailure> {
        if !user.is_authenticated {
            return Err(AuthorizationFailure::Unauthenticated);
        }
        let policy = self.resolve_policy(policy_name)?;
        Self::evaluate_policy(user, policy, roles)
    }

    /// Returns the named policy, or the default policy when `policy_name` is `None`.
    pub fn resolve_policy(
        &self,
        policy_name: Option<&str>,
    ) -> Result<&AuthorizationPolicy, AuthorizationFailure> {
        match policy_name {
            Some(name) => self
                .policies
                .get(name)
                .ok_or_else(|| AuthorizationFailure::UnknownPolicy(name.to_string())),
            None => Ok(&self.default_policy),
        }
    }

    /// Evaluates an already resolved `policy` (plus any endpoint `roles`) against `user`.
    pub fn authorize_policy(
        &self,
        user: &ClaimsPrincipal,
        policy: &AuthorizationPolicy,
        roles: &[String],
    ) -> Result<(), AuthorizationFailure> {
        if !user.is_authenticated {
            return Err(AuthorizationFailure::Unauthenticated);
        }
        Self::evaluate_policy(user, policy, roles)
    }

    /// Evaluates the configured fallback policy when an endpoint has no explicit authorization
    /// metadata. Returns `Ok(())` when no fallback policy is configured.
    pub fn authorize_fallback(&self, user: &ClaimsPrincipal) -> Result<(), AuthorizationFailure> {
        let Some(policy) = &self.fallback_policy else {
            return Ok(());
        };
        if !user.is_authenticated {
            return Err(AuthorizationFailure::Unauthenticated);
        }
        Self::evaluate_policy(user, policy, &[])
    }

    fn evaluate_policy(
        user: &ClaimsPrincipal,
        policy: &AuthorizationPolicy,
        roles: &[String],
    ) -> Result<(), AuthorizationFailure> {
        if !policy.evaluate(user) {
            return Err(AuthorizationFailure::Forbidden);
        }

        if !roles.is_empty() && !roles.iter().any(|r| user.is_in_role(r)) {
            return Err(AuthorizationFailure::Forbidden);
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorizationFailure {
    Unauthenticated,
    Forbidden,
    UnknownPolicy(String),
}

fn validate_authorization_middleware(app: &WebApplication) -> WebResult<()> {
    let has_protected_endpoint = app.endpoints().iter().any(|info| {
        matches!(
            info.metadata()
                .get_metadata::<AuthorizeRule>(AUTH_RULE_METADATA_KEY),
            Some(AuthorizeRule::RequireAuthorization { .. })
        )
    });

    if has_protected_endpoint && !app.has_middleware::<AuthorizationMiddlewareMarker>() {
        return Err(WebError::Internal(
            "authorization metadata is configured on one or more endpoints, \
             but use_authorization() middleware was not registered"
                .to_string(),
        ));
    }

    Ok(())
}

async fn authorization_guard_filter(
    context: EndpointFilterContext,
    next: FilterNext,
) -> WebResult<WebResponse> {
    let requires_auth = matches!(
        context
            .context()
            .endpoint_metadata()
            .and_then(|meta| meta.get_metadata::<AuthorizeRule>(AUTH_RULE_METADATA_KEY)),
        Some(AuthorizeRule::RequireAuthorization { .. })
    );
    if requires_auth
        && context
            .context()
            .get_typed_item::<AuthorizationMiddlewareMarker>()
            .is_none()
    {
        return Err(WebError::Internal(
            "authorization is required for this endpoint, \
             but use_authorization() middleware was not registered"
                .to_string(),
        ));
    }
    next.run(context).await
}

/// Extension methods on [`RouteHandlerBuilder`] for endpoint authorization metadata.
pub trait AuthRouteHandlerBuilderExt {
    fn require_authorization(&mut self) -> &mut Self;
    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self;
    fn require_role(&mut self, role: impl Into<String>) -> &mut Self;
    fn allow_anonymous(&mut self) -> &mut Self;
}

impl AuthRouteHandlerBuilderExt for RouteHandlerBuilder<'_> {
    fn require_authorization(&mut self) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: Vec::new(),
            },
        )
    }

    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: Some(policy.into()),
                roles: Vec::new(),
            },
        )
    }

    fn require_role(&mut self, role: impl Into<String>) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: vec![role.into()],
            },
        )
    }

    fn allow_anonymous(&mut self) -> &mut Self {
        self.with_metadata(AUTH_RULE_METADATA_KEY, AuthorizeRule::AllowAnonymous)
    }
}

/// Extension methods on [`RouteGroup`] for group-level authorization metadata.
pub trait AuthRouteGroupExt {
    fn require_authorization(&mut self) -> &mut Self;
    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self;
    fn require_role(&mut self, role: impl Into<String>) -> &mut Self;
    fn allow_anonymous(&mut self) -> &mut Self;
}

impl AuthRouteGroupExt for RouteGroup<'_> {
    fn require_authorization(&mut self) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: Vec::new(),
            },
        )
    }

    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: Some(policy.into()),
                roles: Vec::new(),
            },
        )
    }

    fn require_role(&mut self, role: impl Into<String>) -> &mut Self {
        self.register_startup_check::<AuthorizationMiddlewareMarker, _>(
            validate_authorization_middleware,
        )
        .add_endpoint_filter(authorization_guard_filter)
        .with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: vec![role.into()],
            },
        )
    }

    fn allow_anonymous(&mut self) -> &mut Self {
        self.with_metadata(AUTH_RULE_METADATA_KEY, AuthorizeRule::AllowAnonymous)
    }
}
