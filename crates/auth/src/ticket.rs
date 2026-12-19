use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::claims::ClaimsPrincipal;

/// Additional state carried across authentication lifecycle operations.
///
/// Mirrors ASP.NET Core's `AuthenticationProperties`: a redirect URI, issue and expiration
/// timestamps, persistence and refresh flags, string items that handlers (cookies, OIDC, and so
/// on) round-trip, and in-process parameters that are never serialized.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuthenticationProperties {
    /// Optional redirect URI associated with the operation. For browser challenges and forbids
    /// it is the URL to return to after logging in (sent as the `ReturnUrl` query parameter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Optional UTC issue timestamp, serialized as seconds since the Unix epoch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unix_seconds"
    )]
    pub issued_utc: Option<SystemTime>,
    /// Optional UTC expiration timestamp, serialized as seconds since the Unix epoch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unix_seconds"
    )]
    pub expires_utc: Option<SystemTime>,
    /// Whether the authentication should outlive the current browser session.
    #[serde(default)]
    pub is_persistent: bool,
    /// Whether the session may be refreshed (for example by cookie sliding expiration).
    /// `None` leaves the decision to the handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_refresh: Option<bool>,
    /// Arbitrary handler-specific string items, serialized with the properties.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub items: BTreeMap<String, String>,
    /// In-process values passed to a handler for one operation. Never serialized.
    #[serde(skip)]
    pub parameters: AuthenticationParameters,
}

/// Typed, in-process values attached to [`AuthenticationProperties`] (ASP.NET Core's
/// `AuthenticationProperties.Parameters`).
///
/// Parameters are not serialized. Two sets compare equal when they hold the same keys bound to
/// the same shared values (`Arc` identity).
#[derive(Clone, Default)]
pub struct AuthenticationParameters(HashMap<String, Arc<dyn Any + Send + Sync>>);

impl AuthenticationParameters {
    /// Returns the value for `key` if it is present and of type `T`.
    pub fn get<T: Any + Send + Sync>(&self, key: &str) -> Option<&T> {
        self.0.get(key).and_then(|value| value.downcast_ref::<T>())
    }

    /// Stores `value` under `key`, replacing any previous value.
    pub fn insert<T: Any + Send + Sync>(&mut self, key: impl Into<String>, value: T) {
        self.0.insert(key.into(), Arc::new(value));
    }

    /// Removes the value stored under `key`. Returns whether one was present.
    pub fn remove(&mut self, key: &str) -> bool {
        self.0.remove(key).is_some()
    }

    /// Whether no parameters are set.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Iterates over the parameter keys.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

impl PartialEq for AuthenticationParameters {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self.0.iter().all(|(key, value)| {
                other
                    .0
                    .get(key)
                    .is_some_and(|other| Arc::ptr_eq(value, other))
            })
    }
}

impl Eq for AuthenticationParameters {}

impl fmt::Debug for AuthenticationParameters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl AuthenticationProperties {
    /// Creates empty properties.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the redirect URI.
    pub fn with_redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// Sets the issue timestamp.
    pub fn with_issued_utc(mut self, issued_utc: SystemTime) -> Self {
        self.issued_utc = Some(issued_utc);
        self
    }

    /// Sets the expiration timestamp.
    pub fn with_expires_utc(mut self, expires_utc: SystemTime) -> Self {
        self.expires_utc = Some(expires_utc);
        self
    }

    /// Sets whether the authentication outlives the browser session.
    pub fn with_persistent(mut self, is_persistent: bool) -> Self {
        self.is_persistent = is_persistent;
        self
    }

    /// Sets whether the session may be refreshed.
    pub fn with_allow_refresh(mut self, allow_refresh: bool) -> Self {
        self.allow_refresh = Some(allow_refresh);
        self
    }

    /// Adds a string item.
    pub fn with_item(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.items.insert(key.into(), value.into());
        self
    }

    /// Adds an in-process parameter.
    pub fn with_parameter<T: Any + Send + Sync>(
        mut self,
        key: impl Into<String>,
        value: T,
    ) -> Self {
        self.parameters.insert(key, value);
        self
    }

    /// Sets the redirect URI.
    pub fn set_redirect_uri(&mut self, redirect_uri: impl Into<String>) -> &mut Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// Sets the issue timestamp.
    pub fn set_issued_utc(&mut self, issued_utc: SystemTime) -> &mut Self {
        self.issued_utc = Some(issued_utc);
        self
    }

    /// Sets the expiration timestamp.
    pub fn set_expires_utc(&mut self, expires_utc: SystemTime) -> &mut Self {
        self.expires_utc = Some(expires_utc);
        self
    }

    /// Sets whether the authentication outlives the browser session.
    pub fn set_persistent(&mut self, is_persistent: bool) -> &mut Self {
        self.is_persistent = is_persistent;
        self
    }

    /// Sets whether the session may be refreshed.
    pub fn set_allow_refresh(&mut self, allow_refresh: bool) -> &mut Self {
        self.allow_refresh = Some(allow_refresh);
        self
    }

    /// Sets a string item.
    pub fn set_item(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.items.insert(key.into(), value.into());
        self
    }

    /// Sets an in-process parameter.
    pub fn set_parameter<T: Any + Send + Sync>(
        &mut self,
        key: impl Into<String>,
        value: T,
    ) -> &mut Self {
        self.parameters.insert(key, value);
        self
    }

    /// Returns a string item.
    pub fn item(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    /// Removes and returns a string item.
    pub fn remove_item(&mut self, key: &str) -> Option<String> {
        self.items.remove(key)
    }

    /// Returns an in-process parameter of type `T`.
    pub fn parameter<T: Any + Send + Sync>(&self, key: &str) -> Option<&T> {
        self.parameters.get(key)
    }

    /// Returns the redirect URI.
    pub fn redirect_uri(&self) -> Option<&str> {
        self.redirect_uri.as_deref()
    }

    /// Returns the issue timestamp.
    pub fn issued_utc(&self) -> Option<SystemTime> {
        self.issued_utc
    }

    /// Returns the expiration timestamp.
    pub fn expires_utc(&self) -> Option<SystemTime> {
        self.expires_utc
    }

    /// Returns whether the authentication outlives the browser session.
    pub fn is_persistent(&self) -> bool {
        self.is_persistent
    }

    /// Returns whether the session may be refreshed, if set.
    pub fn allow_refresh(&self) -> Option<bool> {
        self.allow_refresh
    }

    /// Returns all string items.
    pub fn items(&self) -> &BTreeMap<String, String> {
        &self.items
    }

    /// Replaces the stored tokens (ASP.NET Core's `StoreTokens`). Each token is kept as the
    /// item `.Token.{name}`, and the names in `.TokenNames`, so they survive serialization
    /// (for example inside an authentication cookie).
    pub fn store_tokens<I, N, V>(&mut self, tokens: I) -> &mut Self
    where
        I: IntoIterator<Item = (N, V)>,
        N: Into<String>,
        V: Into<String>,
    {
        if let Some(names) = self.items.remove(TOKEN_NAMES_KEY) {
            for name in names.split(';').filter(|name| !name.is_empty()) {
                self.items.remove(&format!("{TOKEN_KEY_PREFIX}{name}"));
            }
        }
        let mut names = Vec::new();
        for (name, value) in tokens {
            let name = name.into();
            self.items
                .insert(format!("{TOKEN_KEY_PREFIX}{name}"), value.into());
            names.push(name);
        }
        if !names.is_empty() {
            self.items
                .insert(TOKEN_NAMES_KEY.to_string(), names.join(";"));
        }
        self
    }

    /// Returns a stored token, such as `access_token` (ASP.NET Core's `GetTokenValue`).
    pub fn get_token(&self, name: &str) -> Option<&str> {
        self.item(&format!("{TOKEN_KEY_PREFIX}{name}"))
    }

    /// Returns every stored token as `(name, value)`, in the order they were stored.
    pub fn get_tokens(&self) -> Vec<(&str, &str)> {
        self.item(TOKEN_NAMES_KEY)
            .into_iter()
            .flat_map(|names| names.split(';'))
            .filter_map(|name| Some((name, self.get_token(name)?)))
            .collect()
    }

    /// Replaces the value of a stored token. Returns `false` when no token has that name.
    pub fn update_token_value(&mut self, name: &str, value: impl Into<String>) -> bool {
        match self.items.get_mut(&format!("{TOKEN_KEY_PREFIX}{name}")) {
            Some(slot) => {
                *slot = value.into();
                true
            }
            None => false,
        }
    }
}

const TOKEN_KEY_PREFIX: &str = ".Token.";
const TOKEN_NAMES_KEY: &str = ".TokenNames";

mod unix_seconds {
    use super::*;

    pub fn serialize<S>(value: &Option<SystemTime>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match value {
            Some(time) => {
                let secs = time
                    .duration_since(UNIX_EPOCH)
                    .map_err(serde::ser::Error::custom)?
                    .as_secs();
                serializer.serialize_some(&secs)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<SystemTime>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let secs = Option::<u64>::deserialize(deserializer)?;
        match secs {
            Some(secs) => UNIX_EPOCH
                .checked_add(Duration::from_secs(secs))
                .map(Some)
                .ok_or_else(|| serde::de::Error::custom("timestamp out of range")),
            None => Ok(None),
        }
    }
}

/// Successful authentication result carrying the principal and lifecycle properties.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuthenticationTicket {
    /// Authenticated identity.
    pub principal: ClaimsPrincipal,
    /// Properties attached to the authentication lifecycle.
    pub properties: AuthenticationProperties,
    /// Scheme that produced the ticket, if known.
    pub authentication_scheme: Option<String>,
}

impl AuthenticationTicket {
    /// Creates a ticket for `principal` produced by `authentication_scheme`.
    pub fn new(
        principal: ClaimsPrincipal,
        properties: AuthenticationProperties,
        authentication_scheme: impl Into<String>,
    ) -> Self {
        Self {
            principal,
            properties,
            authentication_scheme: Some(authentication_scheme.into()),
        }
    }

    /// Creates a ticket with empty properties and no scheme. The scheme is filled in by
    /// [`crate::AuthenticationService::sign_in`].
    pub fn with_principal(principal: ClaimsPrincipal) -> Self {
        Self {
            principal,
            properties: AuthenticationProperties::default(),
            authentication_scheme: None,
        }
    }

    /// Replaces the ticket's properties.
    pub fn with_properties(mut self, properties: AuthenticationProperties) -> Self {
        self.properties = properties;
        self
    }

    /// Returns the scheme that produced the ticket, if known.
    pub fn scheme(&self) -> Option<&str> {
        self.authentication_scheme.as_deref()
    }
}
