use std::collections::HashMap;
use std::sync::Arc;

use rustnx_web::{RouteGroup, RouteHandlerBuilder};

use crate::claims::ClaimsPrincipal;

pub(crate) const AUTH_RULE_METADATA_KEY: &str = "rustnx.auth.rule";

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
}

impl AuthorizationPolicy {
    pub fn builder(name: impl Into<String>) -> AuthorizationPolicyBuilder {
        AuthorizationPolicyBuilder {
            policy: Self {
                name: name.into(),
                requirements: Vec::new(),
            },
        }
    }

    pub fn evaluate(&self, user: &ClaimsPrincipal) -> bool {
        self.requirements.iter().all(|req| req.check(user))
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

    pub fn build(self) -> AuthorizationPolicy {
        self.policy
    }
}

/// Evaluates named policies and default authorization rules.
#[derive(Clone)]
pub struct AuthorizationService {
    default_policy: AuthorizationPolicy,
    policies: HashMap<String, AuthorizationPolicy>,
}

impl Default for AuthorizationService {
    fn default() -> Self {
        Self {
            default_policy: AuthorizationPolicy::builder("Default")
                .require_authenticated_user()
                .build(),
            policies: HashMap::new(),
        }
    }
}

impl AuthorizationService {
    pub fn new(
        default_policy: AuthorizationPolicy,
        policies: HashMap<String, AuthorizationPolicy>,
    ) -> Self {
        Self {
            default_policy,
            policies,
        }
    }

    pub fn policy(&self, name: &str) -> Option<&AuthorizationPolicy> {
        self.policies.get(name)
    }

    pub fn default_policy(&self) -> &AuthorizationPolicy {
        &self.default_policy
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

        let policy = match policy_name {
            Some(name) => self
                .policies
                .get(name)
                .ok_or_else(|| AuthorizationFailure::UnknownPolicy(name.to_string()))?,
            None => &self.default_policy,
        };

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

/// Extension methods on [`RouteHandlerBuilder`] for endpoint authorization metadata.
pub trait AuthRouteHandlerBuilderExt {
    fn require_authorization(&mut self) -> &mut Self;
    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self;
    fn require_role(&mut self, role: impl Into<String>) -> &mut Self;
    fn allow_anonymous(&mut self) -> &mut Self;
}

impl AuthRouteHandlerBuilderExt for RouteHandlerBuilder<'_> {
    fn require_authorization(&mut self) -> &mut Self {
        self.with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: Vec::new(),
            },
        )
    }

    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self {
        self.with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: Some(policy.into()),
                roles: Vec::new(),
            },
        )
    }

    fn require_role(&mut self, role: impl Into<String>) -> &mut Self {
        self.with_metadata(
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
        self.with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: None,
                roles: Vec::new(),
            },
        )
    }

    fn require_authorization_policy(&mut self, policy: impl Into<String>) -> &mut Self {
        self.with_metadata(
            AUTH_RULE_METADATA_KEY,
            AuthorizeRule::RequireAuthorization {
                policy: Some(policy.into()),
                roles: Vec::new(),
            },
        )
    }

    fn require_role(&mut self, role: impl Into<String>) -> &mut Self {
        self.with_metadata(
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
