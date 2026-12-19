//! Antiforgery (CSRF) integration: bind request tokens to the authenticated user and rotate
//! them when the user signs in or out.

use rustnx_web::AntiforgeryOptions;

use crate::claims::{AuthContextExt, ClaimsPrincipal};

/// Claim types that uniquely identify a user, in order of preference (ASP.NET Core's
/// `DefaultClaimUidExtractor`).
const UNIQUE_CLAIM_TYPES: &[&str] = &[
    "sub",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
    "upn",
];

/// The value antiforgery request tokens are bound to for `principal`: `None` for anonymous
/// users, otherwise the authentication type plus the first unique identifier claim (`sub`,
/// `nameidentifier`, `upn`), or every claim when none is present.
///
/// It does not depend on the authentication cookie's bytes, so sliding renewals and chunking do
/// not invalidate tokens, while a different user (or none) does.
pub fn antiforgery_user_binding(principal: &ClaimsPrincipal) -> Option<String> {
    if !principal.is_authenticated {
        return None;
    }
    let mut binding = principal.authentication_type.clone().unwrap_or_default();
    binding.push('\n');
    match UNIQUE_CLAIM_TYPES
        .iter()
        .find_map(|claim_type| principal.find_first(claim_type).map(|v| (claim_type, v)))
    {
        Some((claim_type, value)) => {
            binding.push_str(claim_type);
            binding.push('\n');
            binding.push_str(value);
        }
        None => {
            let mut claims: Vec<_> = principal
                .claims
                .iter()
                .map(|claim| format!("{}={}", claim.claim_type, claim.value))
                .collect();
            claims.sort_unstable();
            binding.push_str(&claims.join("\n"));
        }
    }
    Some(binding)
}

/// Authentication-aware settings for [`AntiforgeryOptions`].
pub trait AntiforgeryAuthExt {
    /// Binds request tokens to the authenticated user ([`antiforgery_user_binding`]) instead
    /// of a raw session cookie. Register `use_antiforgery()` after `use_authentication()` so the
    /// user is known when tokens are validated.
    fn bind_to_authenticated_user(&mut self) -> &mut Self;
}

impl AntiforgeryAuthExt for AntiforgeryOptions {
    fn bind_to_authenticated_user(&mut self) -> &mut Self {
        self.with_session_resolver(|ctx| antiforgery_user_binding(&ctx.user()))
    }
}
