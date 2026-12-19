//! Building blocks for remote authentication schemes such as OpenID Connect (ASP.NET Core's
//! `RemoteAuthenticationHandler`): correlation cookies, protected `state`, PKCE, and absolute
//! callback URLs.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use http::header::CONTENT_TYPE;
use rustnx_web::{
    CookieOptions, DataProtectionProvider, DataProtector, RequestContext, SameSite,
    format_set_cookie,
};
use sha2::{Digest, Sha256};

use crate::cookie::{query_value, request_cookie, set_pending_cookies};
use crate::scheme::escape_data_string;
use crate::ticket::AuthenticationProperties;

/// Prefix of correlation cookie names; the scheme and a random id follow.
pub const CORRELATION_COOKIE_PREFIX: &str = ".RustNX.Correlation.";

/// Properties item holding the correlation id.
const CORRELATION_ITEM: &str = ".xsrf";

/// A random URL-safe token with `bytes` bytes of entropy from the OS CSPRNG.
pub(crate) fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer).expect("the operating system random source failed");
    URL_SAFE_NO_PAD.encode(buffer)
}

/// The PKCE `S256` challenge for `verifier` (RFC 7636 §4.2).
pub(crate) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Protects [`AuthenticationProperties`] into the `state` parameter of a remote round trip.
#[derive(Clone)]
pub(crate) struct StateProtector(DataProtector);

impl StateProtector {
    pub(crate) fn new(provider: &DataProtectionProvider, scheme: &str) -> Self {
        Self(
            provider
                .create_protector("RustNX.Auth.Remote.State.v1")
                .create_protector(scheme),
        )
    }

    pub(crate) fn protect(&self, properties: &AuthenticationProperties) -> Option<String> {
        let json = serde_json::to_vec(properties).ok()?;
        self.0.protect_to_string(&json).ok()
    }

    pub(crate) fn unprotect(&self, state: &str) -> Option<AuthenticationProperties> {
        let json = self.0.unprotect_str(state).ok()?;
        serde_json::from_slice(&json).ok()
    }
}

/// Correlation cookie settings for one scheme.
#[derive(Clone, Debug)]
pub(crate) struct Correlation {
    pub(crate) scheme: String,
    /// The callback path the cookie is scoped to.
    pub(crate) path: String,
    /// `Lax` for query callbacks; `None` (with `Secure`) for cross-site `form_post` callbacks.
    pub(crate) same_site: SameSite,
    pub(crate) lifetime: Duration,
}

impl Correlation {
    fn cookie_name(&self, id: &str) -> String {
        format!("{CORRELATION_COOKIE_PREFIX}{}.{id}", self.scheme)
    }

    fn options(&self, context: &RequestContext, max_age: i64) -> CookieOptions {
        let mut options = CookieOptions::default();
        options.path = self.path.clone();
        options.http_only = true;
        options.secure = context.is_https() || self.same_site == SameSite::None;
        options.same_site = Some(self.same_site);
        options.max_age_secs = Some(max_age);
        options
    }

    /// Starts a round trip: stores a random id in `properties` and sets a cookie that only this
    /// browser will send back to the callback.
    pub(crate) fn generate(
        &self,
        context: &RequestContext,
        properties: &mut AuthenticationProperties,
    ) {
        let id = random_token(32);
        let name = self.cookie_name(&id);
        let max_age = i64::try_from(self.lifetime.as_secs()).unwrap_or(i64::MAX);
        let header = format_set_cookie(&name, "N", &self.options(context, max_age));
        properties.set_item(CORRELATION_ITEM, id);
        set_pending_cookies(context, &name, vec![header]);
    }

    /// Finishes a round trip: whether the browser sent the cookie named in `properties`. The
    /// id is removed from `properties` and the cookie deleted, so a `state` works only once.
    pub(crate) fn validate(
        &self,
        context: &RequestContext,
        properties: &mut AuthenticationProperties,
    ) -> bool {
        let Some(id) = properties.remove_item(CORRELATION_ITEM) else {
            return false;
        };
        let name = self.cookie_name(&id);
        let present = request_cookie(context, &name).as_deref() == Some("N");
        let header = format_set_cookie(&name, "", &self.options(context, 0));
        set_pending_cookies(context, &name, vec![header]);
        present
    }
}

/// `scheme://host{path}` for the current request (honouring forwarded headers).
pub(crate) fn absolute_url(context: &RequestContext, path: &str) -> String {
    let host = context.host().unwrap_or_else(|| "localhost".to_string());
    format!("{}://{host}{path}", context.scheme())
}

/// `base` with `parameters` appended as an encoded query string.
pub(crate) fn url_with_query(base: &str, parameters: &[(String, String)]) -> String {
    let mut url = String::from(base);
    let mut separator = if base.contains('?') { '&' } else { '?' };
    for (name, value) in parameters {
        url.push(separator);
        escape_data_string(&mut url, name);
        url.push('=');
        escape_data_string(&mut url, value);
        separator = '&';
    }
    url
}

/// An `application/x-www-form-urlencoded` body for `parameters`.
pub(crate) fn form_body(parameters: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (index, (name, value)) in parameters.iter().enumerate() {
        if index > 0 {
            body.push('&');
        }
        escape_data_string(&mut body, name);
        body.push('=');
        escape_data_string(&mut body, value);
    }
    body
}

/// The callback's protocol parameters: the urlencoded body of a `POST`, otherwise the query.
pub(crate) struct CallbackParameters<'a>(Option<&'a str>);

impl<'a> CallbackParameters<'a> {
    pub(crate) fn read(context: &'a RequestContext) -> Self {
        let is_form = context.method() == Method::POST
            && context
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value.split(';').next().is_some_and(|mime| {
                        mime.trim()
                            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                    })
                });
        if is_form {
            Self(std::str::from_utf8(context.body()).ok())
        } else {
            Self(context.query())
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<String> {
        query_value(self.0, name).filter(|value| !value.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_tokens_are_url_safe_and_distinct() {
        let a = random_token(32);
        assert_eq!(a.len(), 43);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(a, random_token(32));
    }

    #[test]
    fn builds_query_strings() {
        let params = vec![
            ("scope".to_string(), "openid profile".to_string()),
            ("redirect_uri".to_string(), "https://app/cb".to_string()),
        ];
        assert_eq!(
            url_with_query("https://id/authorize", &params),
            "https://id/authorize?scope=openid%20profile&redirect_uri=https%3A%2F%2Fapp%2Fcb"
        );
        assert_eq!(
            url_with_query("https://id/authorize?tenant=x", &params[..1]),
            "https://id/authorize?tenant=x&scope=openid%20profile"
        );
        assert_eq!(form_body(&[("a", "1 2"), ("b", "&")]), "a=1%202&b=%26");
    }
}
