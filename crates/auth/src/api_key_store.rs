//! Database-backed API keys: generation, hashing, lookup through an [`ApiKeyStore`], and a
//! cache with expiry and invalidation.
//!
//! A key reads `<tag>_<id>_<secret>` (or `<id>_<secret>` without a tag), for example
//! `rnx_live_3f9a1c0b7e22_Zk3...`. The id is public and used for the lookup; only the
//! SHA-256 hash of the whole key is stored, and it is compared in constant time.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::claims::ClaimsPrincipal;

/// Future returned by [`ApiKeyStore::find`].
pub type ApiKeyStoreFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<StoredApiKey>, String>> + Send + 'a>>;

/// Looks up API keys by id, typically in a database table. Register it in DI (scoped, to
/// use the request's `DbContext`, or singleton) and pass it to
/// [`ApiKeyOptions::with_store`](crate::ApiKeyOptions::with_store):
///
/// ```ignore
/// struct DbKeys(Arc<AppDb>);
///
/// impl ApiKeyStore for DbKeys {
///     fn find<'a>(&'a self, id: &'a str) -> ApiKeyStoreFuture<'a> {
///         Box::pin(async move {
///             let Some(row) = self.0.api_keys.query()
///                 .filter(ApiKeyRow::ID.eq(id).and(ApiKeyRow::REVOKED_AT.is_null()))
///                 .first_or_default().await.map_err(|e| e.to_string())?
///             else {
///                 return Ok(None);
///             };
///             let principal = ClaimsPrincipal::authenticated(API_KEY_SCHEME, vec![
///                 Claim::new("sub", row.owner_id.to_string()),
///                 Claim::new("plan", row.plan),
///             ]);
///             Ok(Some(StoredApiKey::new(row.hash, principal)))
///         })
///     }
/// }
/// ```
pub trait ApiKeyStore: Send + Sync + 'static {
    /// The key with this id, or `None` when it does not exist or is revoked. An `Err` fails
    /// the request's authentication and is logged; it is not cached.
    fn find<'a>(&'a self, id: &'a str) -> ApiKeyStoreFuture<'a>;
}

/// A key as stored: its hash and the principal it authenticates as.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct StoredApiKey {
    /// Lowercase hex SHA-256 of the full key, as [`ApiKey::hash`] returns it.
    pub hash: String,
    /// The principal for requests made with this key.
    pub principal: ClaimsPrincipal,
    /// When the key stops working, if it expires.
    pub expires_at: Option<SystemTime>,
}

impl StoredApiKey {
    /// A key that does not expire.
    pub fn new(hash: impl Into<String>, principal: ClaimsPrincipal) -> Self {
        Self {
            hash: hash.into(),
            principal,
            expires_at: None,
        }
    }

    /// Sets the expiry.
    pub fn expires_at(mut self, at: SystemTime) -> Self {
        self.expires_at = Some(at);
        self
    }
}

/// A newly generated key. Show [`Self::key`] to its owner once and store only
/// [`Self::id`] and [`Self::hash`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GeneratedApiKey {
    /// The full key, `<tag>_<id>_<secret>`.
    pub key: String,
    /// The public lookup id (12 lowercase hex characters).
    pub id: String,
    /// Lowercase hex SHA-256 of `key`.
    pub hash: String,
}

/// API key helpers.
pub struct ApiKey;

impl ApiKey {
    /// Generates a key with 256 bits of randomness: `<tag>_<id>_<secret>`, or
    /// `<id>_<secret>` when `tag` is empty.
    pub fn generate(tag: &str) -> GeneratedApiKey {
        let mut id = [0u8; 6];
        let mut secret = [0u8; 32];
        getrandom::getrandom(&mut id).expect("the operating system random source failed");
        getrandom::getrandom(&mut secret).expect("the operating system random source failed");
        let id = hex(&id);
        let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
        let key = if tag.is_empty() {
            format!("{id}_{secret}")
        } else {
            format!("{tag}_{id}_{secret}")
        };
        GeneratedApiKey {
            hash: Self::hash(&key),
            id,
            key,
        }
    }

    /// Lowercase hex SHA-256 of `key`.
    pub fn hash(key: &str) -> String {
        hex(&Sha256::digest(key.as_bytes()))
    }

    /// The id of `key` for `tag`, or `None` when the key does not have the expected shape.
    pub fn id<'k>(key: &'k str, tag: &str) -> Option<&'k str> {
        let rest = if tag.is_empty() {
            key
        } else {
            key.strip_prefix(tag)?.strip_prefix('_')?
        };
        let (id, secret) = rest.split_once('_')?;
        let valid_id =
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric());
        (valid_id && !secret.is_empty()).then_some(id)
    }

    /// Whether `key` matches `stored_hash` (hex SHA-256), compared in constant time.
    pub fn verify(key: &str, stored_hash: &str) -> bool {
        let actual = Sha256::digest(key.as_bytes());
        match unhex(stored_hash) {
            Some(expected) => crate::api_key::constant_time_eq(&actual, &expected),
            None => false,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Cache of [`ApiKeyStore`] lookups, shared by every API key scheme with a store. Resolve it
/// from DI to revoke a key at once instead of waiting for the TTL:
///
/// ```ignore
/// app.map_delete("/keys/{id}", |FromRoute(id): FromRoute<String>, FromServices(cache): FromServices<ApiKeyCache>| async move {
///     // ... mark the key revoked in the database ...
///     cache.invalidate(&id);
///     Results::no_content()
/// });
/// ```
#[derive(Default)]
pub struct ApiKeyCache {
    entries: Mutex<CacheEntries>,
}

/// `(scheme, id)` to the time of the lookup and its result.
type CacheEntries = HashMap<(String, String), (Instant, Option<StoredApiKey>)>;

/// Entries kept before expired ones are dropped (and, if still full, all of them).
const CACHE_CAPACITY: usize = 10_000;

impl ApiKeyCache {
    /// Forgets the key with this id in every scheme, so the next request asks the store.
    pub fn invalidate(&self, id: &str) {
        self.lock().retain(|(_, cached_id), _| cached_id != id);
    }

    /// Forgets every cached key.
    pub fn clear(&self) {
        self.lock().clear();
    }

    pub(crate) fn get(
        &self,
        scheme: &str,
        id: &str,
        ttl: Duration,
    ) -> Option<Option<StoredApiKey>> {
        let entries = self.lock();
        let (stored_at, entry) = entries.get(&(scheme.to_string(), id.to_string()))?;
        (stored_at.elapsed() < ttl).then(|| entry.clone())
    }

    pub(crate) fn put(&self, scheme: &str, id: &str, ttl: Duration, entry: Option<StoredApiKey>) {
        if ttl.is_zero() {
            return;
        }
        let mut entries = self.lock();
        if entries.len() >= CACHE_CAPACITY {
            // Expired entries first, then unknown ids (a flood of guessed keys must not
            // evict real ones), and everything only as a last resort.
            entries.retain(|_, (stored_at, _)| stored_at.elapsed() < ttl);
            if entries.len() >= CACHE_CAPACITY {
                entries.retain(|_, (_, entry)| entry.is_some());
            }
            if entries.len() >= CACHE_CAPACITY {
                entries.clear();
            }
        }
        entries.insert(
            (scheme.to_string(), id.to_string()),
            (Instant::now(), entry),
        );
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheEntries> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_unknown_ids_does_not_evict_known_keys() {
        let cache = ApiKeyCache::default();
        let ttl = Duration::from_secs(60);
        let principal = ClaimsPrincipal::authenticated("ApiKey", Vec::new());
        cache.put(
            "ApiKey",
            "real",
            ttl,
            Some(StoredApiKey::new("hash", principal)),
        );
        for i in 0..CACHE_CAPACITY + 10 {
            cache.put("ApiKey", &format!("guess{i}"), ttl, None);
        }
        assert!(matches!(cache.get("ApiKey", "real", ttl), Some(Some(_))));
        assert!(cache.lock().len() <= CACHE_CAPACITY);
    }

    #[test]
    fn generated_keys_parse_hash_and_verify() {
        let generated = ApiKey::generate("rnx_live");
        assert!(generated.key.starts_with("rnx_live_"));
        assert_eq!(generated.id.len(), 12);
        assert_eq!(
            ApiKey::id(&generated.key, "rnx_live"),
            Some(generated.id.as_str())
        );
        assert_eq!(ApiKey::id(&generated.key, "rnx_test"), None);
        assert!(ApiKey::verify(&generated.key, &generated.hash));
        assert!(!ApiKey::verify(
            &format!("{}x", generated.key),
            &generated.hash
        ));
        assert!(!ApiKey::verify(&generated.key, "not-hex"));
        assert_ne!(ApiKey::generate("rnx_live").key, generated.key);

        let bare = ApiKey::generate("");
        assert_eq!(ApiKey::id(&bare.key, ""), Some(bare.id.as_str()));
        assert_eq!(ApiKey::id("noseparator", ""), None);
        assert_eq!(ApiKey::id("id_", ""), None);
        assert_eq!(
            ApiKey::hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
