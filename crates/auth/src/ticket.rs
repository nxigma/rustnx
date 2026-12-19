use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::claims::ClaimsPrincipal;

/// Additional state carried across authentication lifecycle operations.
///
/// Mirrors ASP.NET Core's `AuthenticationProperties`: a redirect URI, expiration, persistence
/// flag, and arbitrary string items that handlers (cookies, OIDC, and so on) can round-trip.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuthenticationProperties {
    /// Optional redirect URI associated with the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Optional UTC expiration timestamp, serialized as seconds since the Unix epoch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "expires_utc_serde"
    )]
    pub expires_utc: Option<SystemTime>,
    /// Whether the authentication should outlive the current browser session.
    #[serde(default)]
    pub is_persistent: bool,
    /// Arbitrary handler-specific string items.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub items: BTreeMap<String, String>,
}

impl AuthenticationProperties {
    /// Creates empty properties.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`Self::redirect_uri`].
    pub fn with_redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// Sets [`Self::expires_utc`].
    pub fn with_expires_utc(mut self, expires_utc: SystemTime) -> Self {
        self.expires_utc = Some(expires_utc);
        self
    }

    /// Sets [`Self::is_persistent`].
    pub fn with_persistent(mut self, is_persistent: bool) -> Self {
        self.is_persistent = is_persistent;
        self
    }

    /// Inserts an item into [`Self::items`].
    pub fn with_item(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.items.insert(key.into(), value.into());
        self
    }

    /// Sets [`Self::redirect_uri`].
    pub fn set_redirect_uri(&mut self, redirect_uri: impl Into<String>) -> &mut Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// Sets [`Self::expires_utc`].
    pub fn set_expires_utc(&mut self, expires_utc: SystemTime) -> &mut Self {
        self.expires_utc = Some(expires_utc);
        self
    }

    /// Sets [`Self::is_persistent`].
    pub fn set_persistent(&mut self, is_persistent: bool) -> &mut Self {
        self.is_persistent = is_persistent;
        self
    }

    /// Inserts an item into [`Self::items`].
    pub fn set_item(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.items.insert(key.into(), value.into());
        self
    }

    /// Returns the value stored under `key`, if present.
    pub fn item(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    /// Removes and returns the value stored under `key`, if present.
    pub fn remove_item(&mut self, key: &str) -> Option<String> {
        self.items.remove(key)
    }

    /// Returns [`Self::redirect_uri`].
    pub fn redirect_uri(&self) -> Option<&str> {
        self.redirect_uri.as_deref()
    }

    /// Returns [`Self::expires_utc`].
    pub fn expires_utc(&self) -> Option<SystemTime> {
        self.expires_utc
    }

    /// Returns [`Self::is_persistent`].
    pub fn is_persistent(&self) -> bool {
        self.is_persistent
    }

    /// Returns [`Self::items`].
    pub fn items(&self) -> &BTreeMap<String, String> {
        &self.items
    }
}

mod expires_utc_serde {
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
                .ok_or_else(|| serde::de::Error::custom("expires_utc timestamp out of range")),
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

    /// Creates a ticket with empty properties and no scheme attached.
    pub fn with_principal(principal: ClaimsPrincipal) -> Self {
        Self {
            principal,
            properties: AuthenticationProperties::default(),
            authentication_scheme: None,
        }
    }

    /// Sets [`Self::properties`].
    pub fn with_properties(mut self, properties: AuthenticationProperties) -> Self {
        self.properties = properties;
        self
    }

    /// Returns [`Self::authentication_scheme`].
    pub fn scheme(&self) -> Option<&str> {
        self.authentication_scheme.as_deref()
    }
}
