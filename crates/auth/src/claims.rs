use rustnx_web::{FromRequest, RequestContext, WebResult};
use serde::Serialize;

pub(crate) const USER_ITEM_KEY: &str = "rustnx.auth.user";

/// A single identity claim (`type` and `value`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claim {
    #[serde(rename = "type")]
    pub claim_type: String,
    pub value: String,
}

impl Claim {
    pub fn new(claim_type: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            claim_type: claim_type.into(),
            value: value.into(),
        }
    }
}

/// Represents the authenticated (or anonymous) security principal for the current request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimsPrincipal {
    pub is_authenticated: bool,
    pub authentication_type: Option<String>,
    pub claims: Vec<Claim>,
}

impl Default for ClaimsPrincipal {
    fn default() -> Self {
        Self::anonymous()
    }
}

impl ClaimsPrincipal {
    /// Creates an unauthenticated anonymous principal.
    pub fn anonymous() -> Self {
        Self {
            is_authenticated: false,
            authentication_type: None,
            claims: Vec::new(),
        }
    }

    /// Creates an authenticated principal for `authentication_type` with `claims`.
    pub fn authenticated(authentication_type: impl Into<String>, claims: Vec<Claim>) -> Self {
        Self {
            is_authenticated: true,
            authentication_type: Some(authentication_type.into()),
            claims,
        }
    }

    /// Returns the `sub` claim value, if present.
    pub fn subject(&self) -> Option<&str> {
        self.find_first("sub")
    }

    /// Returns the `name` (or `preferred_username` / `sub`) claim value, if present.
    pub fn name(&self) -> Option<&str> {
        self.find_first("name")
            .or_else(|| self.find_first("preferred_username"))
            .or_else(|| self.subject())
    }

    /// Returns the first claim value matching `claim_type` (case-insensitive).
    pub fn find_first(&self, claim_type: &str) -> Option<&str> {
        self.claims
            .iter()
            .find(|c| c.claim_type.eq_ignore_ascii_case(claim_type))
            .map(|c| c.value.as_str())
    }

    /// Returns all role claim values (`role` or `roles`).
    pub fn roles(&self) -> Vec<&str> {
        self.claims
            .iter()
            .filter(|c| {
                c.claim_type.eq_ignore_ascii_case("role")
                    || c.claim_type.eq_ignore_ascii_case("roles")
            })
            .map(|c| c.value.as_str())
            .collect()
    }

    /// Returns `true` if the principal is authenticated and has `role`.
    pub fn is_in_role(&self, role: &str) -> bool {
        self.is_authenticated && self.roles().contains(&role)
    }

    /// Returns `true` if the principal is authenticated and has claim `(claim_type, value)`.
    pub fn has_claim(&self, claim_type: &str, value: &str) -> bool {
        self.is_authenticated
            && self
                .claims
                .iter()
                .any(|c| c.claim_type.eq_ignore_ascii_case(claim_type) && c.value == value)
    }
}

/// Extension methods for reading and setting [`ClaimsPrincipal`] on [`RequestContext`].
pub trait AuthContextExt {
    /// Returns the current [`ClaimsPrincipal`] (or [`ClaimsPrincipal::anonymous`] if none).
    fn user(&self) -> ClaimsPrincipal;

    /// Attaches a [`ClaimsPrincipal`] to the current request context.
    fn set_user(&self, principal: ClaimsPrincipal);
}

impl AuthContextExt for RequestContext {
    fn user(&self) -> ClaimsPrincipal {
        self.get_item::<ClaimsPrincipal>(USER_ITEM_KEY)
            .map(|p| (*p).clone())
            .unwrap_or_default()
    }

    fn set_user(&self, principal: ClaimsPrincipal) {
        self.insert_item(USER_ITEM_KEY, principal);
    }
}

/// Declarative extractor for the current [`ClaimsPrincipal`] in route handlers.
#[derive(Debug, Clone)]
pub struct FromUser(pub ClaimsPrincipal);

impl FromRequest for FromUser {
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        Ok(Self(context.user()))
    }
}
