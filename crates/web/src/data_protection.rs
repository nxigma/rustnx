//! Data Protection: authenticated encryption for payloads that round-trip
//! through untrusted clients, such as authentication cookies, OIDC correlation
//! state, and antiforgery tokens.
//!
//! A [`DataProtectionProvider`] owns a key ring persisted through a
//! [`KeyStore`]. Each [`DataProtector`] is bound to a purpose chain; payloads
//! protected for one purpose cannot be unprotected with another. Keys rotate
//! automatically: a successor key is created [`DataProtectionOptions::with_rotation_lead`]
//! before the default key expires, and expired keys remain usable for
//! unprotecting existing payloads until they are revoked.
//!
//! Payload layout (all integers are fixed-size, no length prefixes):
//!
//! ```text
//! magic (4) | key id (16) | key modifier (16) | nonce (12) | ciphertext | tag (16)
//! ```
//!
//! The per-payload encryption key is
//! `HKDF-SHA256(master key, salt = key modifier, info = purpose chain)`, and
//! the whole header is authenticated as associated data.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chacha20poly1305::ChaCha20Poly1305;
use hkdf::Hkdf;
use rustnx_hosting::ServiceCollection;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use crate::error::{WebError, WebResult};

/// Default lifetime of a newly generated key (90 days).
pub const DEFAULT_KEY_LIFETIME: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Default lead time before expiry at which a successor key is created (2 days).
pub const DEFAULT_KEY_ROTATION_LEAD: Duration = Duration::from_secs(2 * 24 * 60 * 60);
/// Minimum allowed key lifetime (7 days).
pub const MIN_KEY_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Default application discriminator mixed into every purpose chain.
pub const DEFAULT_DATA_PROTECTION_APPLICATION_NAME: &str = "rustnx";
/// Bytes added to every protected payload.
pub const DATA_PROTECTION_PAYLOAD_OVERHEAD: usize = HEADER_LEN + TAG_LEN;

const MAGIC: [u8; 4] = *b"RXD1";
const KEY_ID_LEN: usize = 16;
const MODIFIER_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const SECRET_LEN: usize = 32;
const HEADER_LEN: usize = MAGIC.len() + KEY_ID_LEN + MODIFIER_LEN + NONCE_LEN;
const KDF_LABEL: &[u8] = b"rustnx-data-protection/v1";
const KEY_FILE_PREFIX: &str = "key-";
const KEY_FILE_SUFFIX: &str = ".json";
const KEY_RECORD_VERSION: u32 = 1;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Time source used for key activation and rotation decisions.
pub type DataProtectionClock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Errors raised by Data Protection operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DataProtectionError {
    #[error("protected payload is malformed")]
    MalformedPayload,
    #[error("protected payload references unknown key {0}")]
    UnknownKey(String),
    #[error("protected payload references revoked key {0}")]
    KeyRevoked(String),
    #[error("protected payload failed authentication")]
    Authentication,
    #[error("data protection key {0} was not found")]
    KeyNotFound(String),
    #[error("invalid data protection options: {0}")]
    InvalidOptions(String),
    #[error("data protection key store failed: {0}")]
    KeyStore(String),
    #[error("random number generation failed: {0}")]
    Random(String),
}

impl From<DataProtectionError> for WebError {
    fn from(error: DataProtectionError) -> Self {
        WebError::Internal(error.to_string())
    }
}

/// Authenticated encryption algorithm used by a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum DataProtectionAlgorithm {
    /// AES-256 in Galois/Counter Mode.
    #[default]
    Aes256Gcm,
    /// ChaCha20 with a Poly1305 authenticator.
    ChaCha20Poly1305,
}

/// A master key in the key ring.
#[derive(Clone)]
pub struct DataProtectionKey {
    id: [u8; KEY_ID_LEN],
    algorithm: DataProtectionAlgorithm,
    created_at: SystemTime,
    activates_at: SystemTime,
    expires_at: SystemTime,
    revoked: bool,
    secret: Zeroizing<[u8; SECRET_LEN]>,
}

impl fmt::Debug for DataProtectionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataProtectionKey")
            .field("id", &self.id())
            .field("algorithm", &self.algorithm)
            .field("created_at", &self.created_at)
            .field("activates_at", &self.activates_at)
            .field("expires_at", &self.expires_at)
            .field("revoked", &self.revoked)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl DataProtectionKey {
    /// Generates a new random key valid from `activates_at` for `lifetime`.
    pub fn generate(
        algorithm: DataProtectionAlgorithm,
        created_at: SystemTime,
        activates_at: SystemTime,
        lifetime: Duration,
    ) -> Result<Self, DataProtectionError> {
        let mut id = [0u8; KEY_ID_LEN];
        fill_random(&mut id)?;
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        fill_random(secret.as_mut())?;

        Ok(Self {
            id,
            algorithm,
            created_at: truncate_to_secs(created_at),
            activates_at: truncate_to_secs(activates_at),
            expires_at: truncate_to_secs(activates_at + lifetime),
            revoked: false,
            secret,
        })
    }

    /// Lowercase hex key id, as embedded in protected payloads.
    pub fn id(&self) -> String {
        hex_encode(&self.id)
    }

    pub fn algorithm(&self) -> DataProtectionAlgorithm {
        self.algorithm
    }

    pub fn created_at(&self) -> SystemTime {
        self.created_at
    }

    pub fn activates_at(&self) -> SystemTime {
        self.activates_at
    }

    pub fn expires_at(&self) -> SystemTime {
        self.expires_at
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked
    }

    /// Marks the key as revoked; revoked keys can neither protect nor unprotect.
    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    /// Whether the key may protect new payloads at `now`.
    pub fn is_active_at(&self, now: SystemTime) -> bool {
        !self.revoked && self.activates_at <= now && now < self.expires_at
    }

    /// Serializes the key, including its secret, for a custom [`KeyStore`].
    ///
    /// The output contains key material in plain text; store it with the same
    /// care as any other secret.
    pub fn to_json(&self) -> String {
        let record = KeyRecord {
            version: KEY_RECORD_VERSION,
            id: self.id(),
            algorithm: self.algorithm,
            created_at: unix_secs(self.created_at),
            activates_at: unix_secs(self.activates_at),
            expires_at: unix_secs(self.expires_at),
            revoked: self.revoked,
            secret: STANDARD.encode(self.secret.as_ref()),
        };
        serde_json::to_string_pretty(&record).expect("key record serializes")
    }

    /// Parses a key produced by [`DataProtectionKey::to_json`].
    pub fn from_json(json: &str) -> Result<Self, DataProtectionError> {
        let record: KeyRecord = serde_json::from_str(json)
            .map_err(|error| DataProtectionError::KeyStore(format!("invalid key: {error}")))?;
        if record.version != KEY_RECORD_VERSION {
            return Err(DataProtectionError::KeyStore(format!(
                "unsupported key record version {}",
                record.version
            )));
        }
        let id = hex_decode::<KEY_ID_LEN>(&record.id)
            .ok_or_else(|| DataProtectionError::KeyStore("invalid key id".to_string()))?;
        let decoded = Zeroizing::new(
            STANDARD
                .decode(record.secret.as_bytes())
                .map_err(|_| DataProtectionError::KeyStore("invalid key secret".to_string()))?,
        );
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        if decoded.len() != SECRET_LEN {
            return Err(DataProtectionError::KeyStore(
                "invalid key secret length".to_string(),
            ));
        }
        secret.copy_from_slice(&decoded);

        Ok(Self {
            id,
            algorithm: record.algorithm,
            created_at: from_unix_secs(record.created_at),
            activates_at: from_unix_secs(record.activates_at),
            expires_at: from_unix_secs(record.expires_at),
            revoked: record.revoked,
            secret,
        })
    }

    fn derive(&self, modifier: &[u8], info: &[u8]) -> Zeroizing<[u8; SECRET_LEN]> {
        let mut subkey = Zeroizing::new([0u8; SECRET_LEN]);
        Hkdf::<Sha256>::new(Some(modifier), self.secret.as_ref())
            .expand(info, subkey.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        subkey
    }
}

#[derive(Serialize, Deserialize)]
struct KeyRecord {
    version: u32,
    id: String,
    algorithm: DataProtectionAlgorithm,
    created_at: u64,
    activates_at: u64,
    expires_at: u64,
    revoked: bool,
    secret: String,
}

impl Drop for KeyRecord {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// Persistent storage for the key ring.
///
/// Implementations must be safe to share between instances of the
/// application: keys are only ever added or replaced (on revocation), never
/// mutated in place, and unknown key ids trigger a reload.
pub trait KeyStore: Send + Sync + 'static {
    /// Loads every stored key.
    fn load_keys(&self) -> Result<Vec<DataProtectionKey>, DataProtectionError>;

    /// Inserts `key`, replacing any stored key with the same id.
    fn store_key(&self, key: &DataProtectionKey) -> Result<(), DataProtectionError>;
}

/// Process-local key store. Keys are lost on restart, so payloads protected
/// by a previous process cannot be unprotected; use it for tests and
/// single-process development only.
#[derive(Default)]
pub struct InMemoryKeyStore {
    keys: Mutex<Vec<DataProtectionKey>>,
}

impl InMemoryKeyStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyStore for InMemoryKeyStore {
    fn load_keys(&self) -> Result<Vec<DataProtectionKey>, DataProtectionError> {
        Ok(lock(&self.keys).clone())
    }

    fn store_key(&self, key: &DataProtectionKey) -> Result<(), DataProtectionError> {
        upsert(&mut lock(&self.keys), key.clone());
        Ok(())
    }
}

/// Stores each key as `key-<id>.json` in a directory.
///
/// Files are written atomically (temporary file + rename) and, on Unix, with
/// `0600` permissions. Key material is not encrypted at rest: restrict access
/// to the directory. Unreadable or malformed key files are skipped with a
/// warning so a single corrupt file cannot take the application down.
pub struct FileSystemKeyStore {
    directory: PathBuf,
}

impl FileSystemKeyStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }
}

impl KeyStore for FileSystemKeyStore {
    fn load_keys(&self) -> Result<Vec<DataProtectionKey>, DataProtectionError> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(store_io_error(&self.directory, error)),
        };

        let mut keys = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| store_io_error(&self.directory, error))?;
            let path = entry.path();
            let is_key_file = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(KEY_FILE_PREFIX) && name.ends_with(KEY_FILE_SUFFIX)
                });
            if !is_key_file {
                continue;
            }

            let parsed = std::fs::read_to_string(&path)
                .map(Zeroizing::new)
                .map_err(|error| store_io_error(&path, error))
                .and_then(|json| DataProtectionKey::from_json(&json));
            match parsed {
                Ok(key) => upsert(&mut keys, key),
                Err(error) => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "skipping unreadable data protection key"
                ),
            }
        }

        Ok(keys)
    }

    fn store_key(&self, key: &DataProtectionKey) -> Result<(), DataProtectionError> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| store_io_error(&self.directory, error))?;
        let name = format!("{KEY_FILE_PREFIX}{}{KEY_FILE_SUFFIX}", key.id());
        let path = self.directory.join(&name);
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = self
            .directory
            .join(format!(".{name}.{}.{sequence}.tmp", std::process::id()));
        let json = Zeroizing::new(key.to_json());

        if let Err(error) = write_private(&temp, json.as_bytes()) {
            let _ = std::fs::remove_file(&temp);
            return Err(store_io_error(&temp, error));
        }
        std::fs::rename(&temp, &path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            store_io_error(&path, error)
        })?;
        sync_directory(&self.directory).map_err(|error| store_io_error(&self.directory, error))
    }
}

fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    std::fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_directory: &Path) -> std::io::Result<()> {
    Ok(())
}

fn store_io_error(path: &Path, error: std::io::Error) -> DataProtectionError {
    DataProtectionError::KeyStore(format!("{}: {error}", path.display()))
}

/// Configuration for [`DataProtectionProvider`].
#[derive(Clone)]
pub struct DataProtectionOptions {
    application_name: String,
    algorithm: DataProtectionAlgorithm,
    key_lifetime: Duration,
    rotation_lead: Duration,
    auto_generate_keys: bool,
    key_store: Arc<dyn KeyStore>,
    clock: DataProtectionClock,
}

impl fmt::Debug for DataProtectionOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataProtectionOptions")
            .field("application_name", &self.application_name)
            .field("algorithm", &self.algorithm)
            .field("key_lifetime", &self.key_lifetime)
            .field("rotation_lead", &self.rotation_lead)
            .field("auto_generate_keys", &self.auto_generate_keys)
            .finish_non_exhaustive()
    }
}

impl Default for DataProtectionOptions {
    fn default() -> Self {
        Self {
            application_name: DEFAULT_DATA_PROTECTION_APPLICATION_NAME.to_string(),
            algorithm: DataProtectionAlgorithm::default(),
            key_lifetime: DEFAULT_KEY_LIFETIME,
            rotation_lead: DEFAULT_KEY_ROTATION_LEAD,
            auto_generate_keys: true,
            key_store: Arc::new(InMemoryKeyStore::new()),
            clock: Arc::new(SystemTime::now),
        }
    }
}

impl DataProtectionOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Isolates payloads between applications sharing one key store.
    pub fn with_application_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.application_name = name.into();
        self
    }

    /// Algorithm used for newly generated keys.
    pub fn with_algorithm(&mut self, algorithm: DataProtectionAlgorithm) -> &mut Self {
        self.algorithm = algorithm;
        self
    }

    /// Lifetime of newly generated keys (at least [`MIN_KEY_LIFETIME`]).
    pub fn with_key_lifetime(&mut self, lifetime: Duration) -> &mut Self {
        self.key_lifetime = lifetime;
        self
    }

    /// How long before the default key expires its successor is created.
    pub fn with_rotation_lead(&mut self, lead: Duration) -> &mut Self {
        self.rotation_lead = lead;
        self
    }

    /// Disables automatic key generation; keys must then be provisioned in
    /// the key store or created with [`DataProtectionProvider::create_key`].
    pub fn with_auto_generate_keys(&mut self, enabled: bool) -> &mut Self {
        self.auto_generate_keys = enabled;
        self
    }

    pub fn with_key_store(&mut self, store: impl KeyStore) -> &mut Self {
        self.key_store = Arc::new(store);
        self
    }

    pub fn with_shared_key_store(&mut self, store: Arc<dyn KeyStore>) -> &mut Self {
        self.key_store = store;
        self
    }

    /// Persists keys under `directory` with [`FileSystemKeyStore`].
    pub fn persist_keys_to_file_system(&mut self, directory: impl Into<PathBuf>) -> &mut Self {
        self.with_key_store(FileSystemKeyStore::new(directory))
    }

    /// Overrides the time source (useful for tests).
    pub fn with_clock<F>(&mut self, clock: F) -> &mut Self
    where
        F: Fn() -> SystemTime + Send + Sync + 'static,
    {
        self.clock = Arc::new(clock);
        self
    }

    pub fn application_name(&self) -> &str {
        &self.application_name
    }

    pub fn algorithm(&self) -> DataProtectionAlgorithm {
        self.algorithm
    }

    pub fn key_lifetime(&self) -> Duration {
        self.key_lifetime
    }

    pub fn rotation_lead(&self) -> Duration {
        self.rotation_lead
    }

    pub fn validate(&self) -> Result<(), DataProtectionError> {
        if self.application_name.is_empty() {
            return Err(DataProtectionError::InvalidOptions(
                "application name must not be empty".to_string(),
            ));
        }
        if self.key_lifetime < MIN_KEY_LIFETIME {
            return Err(DataProtectionError::InvalidOptions(format!(
                "key lifetime must be at least {} days",
                MIN_KEY_LIFETIME.as_secs() / 86_400
            )));
        }
        if self.rotation_lead >= self.key_lifetime {
            return Err(DataProtectionError::InvalidOptions(
                "rotation lead must be shorter than the key lifetime".to_string(),
            ));
        }
        Ok(())
    }
}

/// Root of the Data Protection system: owns the key ring and creates
/// purpose-bound [`DataProtector`]s. Cheap to clone.
#[derive(Clone)]
pub struct DataProtectionProvider {
    inner: Arc<ProviderInner>,
}

struct ProviderInner {
    options: DataProtectionOptions,
    keys: RwLock<Vec<DataProtectionKey>>,
    rotation: Mutex<()>,
}

impl fmt::Debug for DataProtectionProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataProtectionProvider")
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

impl DataProtectionProvider {
    /// Validates `options` and loads the key ring from the key store.
    pub fn new(options: DataProtectionOptions) -> Result<Self, DataProtectionError> {
        options.validate()?;
        let keys = options.key_store.load_keys()?;

        Ok(Self {
            inner: Arc::new(ProviderInner {
                options,
                keys: RwLock::new(keys),
                rotation: Mutex::new(()),
            }),
        })
    }

    pub fn options(&self) -> &DataProtectionOptions {
        &self.inner.options
    }

    /// Creates a protector for `purpose`.
    pub fn create_protector(&self, purpose: impl Into<String>) -> DataProtector {
        DataProtector {
            inner: Arc::clone(&self.inner),
            purposes: Arc::from(vec![purpose.into()]),
        }
    }

    /// Snapshot of the key ring, ordered by activation time.
    pub fn keys(&self) -> Vec<DataProtectionKey> {
        let mut keys = read(&self.inner.keys).clone();
        keys.sort_by_key(|key| (key.activates_at, key.created_at));
        keys
    }

    /// Reloads the key ring from the key store.
    pub fn reload(&self) -> Result<(), DataProtectionError> {
        self.inner.reload()
    }

    /// Generates and persists a key that becomes the default at `activates_at`.
    pub fn create_key(
        &self,
        activates_at: SystemTime,
    ) -> Result<DataProtectionKey, DataProtectionError> {
        let _guard = lock(&self.inner.rotation);
        self.inner.create_key(activates_at)
    }

    /// Revokes the key with `id`. Payloads protected by it can no longer be
    /// unprotected, and a new default key is created on the next `protect`.
    pub fn revoke_key(&self, id: &str) -> Result<(), DataProtectionError> {
        let _guard = lock(&self.inner.rotation);
        self.inner.reload()?;
        let mut key = read(&self.inner.keys)
            .iter()
            .find(|key| key.id() == id)
            .cloned()
            .ok_or_else(|| DataProtectionError::KeyNotFound(id.to_string()))?;
        key.revoke();
        self.inner.options.key_store.store_key(&key)?;
        upsert(&mut write(&self.inner.keys), key);
        Ok(())
    }

    /// Revokes every key in the ring.
    pub fn revoke_all_keys(&self) -> Result<(), DataProtectionError> {
        let _guard = lock(&self.inner.rotation);
        self.inner.reload()?;
        let keys = read(&self.inner.keys).clone();
        for mut key in keys.into_iter().filter(|key| !key.revoked) {
            key.revoke();
            self.inner.options.key_store.store_key(&key)?;
            upsert(&mut write(&self.inner.keys), key);
        }
        Ok(())
    }

    /// The key currently used to protect new payloads, rotating if needed.
    pub fn default_key(&self) -> Result<DataProtectionKey, DataProtectionError> {
        self.inner.default_key()
    }
}

impl ProviderInner {
    fn now(&self) -> SystemTime {
        (self.options.clock)()
    }

    fn reload(&self) -> Result<(), DataProtectionError> {
        let keys = self.options.key_store.load_keys()?;
        *write(&self.keys) = keys;
        Ok(())
    }

    fn create_key(
        &self,
        activates_at: SystemTime,
    ) -> Result<DataProtectionKey, DataProtectionError> {
        let key = DataProtectionKey::generate(
            self.options.algorithm,
            self.now(),
            activates_at,
            self.options.key_lifetime,
        )?;
        self.options.key_store.store_key(&key)?;
        upsert(&mut write(&self.keys), key.clone());
        tracing::info!(
            key_id = %key.id(),
            activates_at = unix_secs(key.activates_at),
            expires_at = unix_secs(key.expires_at),
            "created data protection key"
        );
        Ok(key)
    }

    fn default_key(&self) -> Result<DataProtectionKey, DataProtectionError> {
        let now = self.now();
        match plan_rotation(&read(&self.keys), now, self.options.rotation_lead) {
            Rotation::None(key) => return Ok(key),
            _ if !self.options.auto_generate_keys => {
                return select_default(&read(&self.keys), now).ok_or_else(|| {
                    DataProtectionError::InvalidOptions(
                        "no active data protection key and automatic key generation is disabled"
                            .to_string(),
                    )
                });
            }
            _ => {}
        }

        let _guard = lock(&self.rotation);
        // Another instance (or thread) may have rotated already.
        self.reload()?;
        let plan = plan_rotation(&read(&self.keys), now, self.options.rotation_lead);
        match plan {
            Rotation::None(key) => Ok(key),
            Rotation::Successor {
                current,
                activates_at,
            } => {
                self.create_key(activates_at)?;
                Ok(current)
            }
            Rotation::Immediate => self.create_key(now),
        }
    }

    fn find_key(&self, id: &[u8; KEY_ID_LEN]) -> Result<DataProtectionKey, DataProtectionError> {
        let cached = read(&self.keys).iter().find(|key| &key.id == id).cloned();
        let key = match cached {
            Some(key) => key,
            None => {
                // The key may have been created by another instance.
                self.reload()?;
                read(&self.keys)
                    .iter()
                    .find(|key| &key.id == id)
                    .cloned()
                    .ok_or_else(|| DataProtectionError::UnknownKey(hex_encode(id)))?
            }
        };
        if key.revoked {
            return Err(DataProtectionError::KeyRevoked(key.id()));
        }
        Ok(key)
    }

    fn purpose_info(&self, purposes: &[String]) -> Vec<u8> {
        let mut info = Vec::with_capacity(
            KDF_LABEL.len()
                + 4
                + self.options.application_name.len()
                + purposes
                    .iter()
                    .map(|purpose| purpose.len() + 4)
                    .sum::<usize>(),
        );
        info.extend_from_slice(KDF_LABEL);
        for part in std::iter::once(self.options.application_name.as_str())
            .chain(purposes.iter().map(String::as_str))
        {
            info.extend_from_slice(&(part.len() as u32).to_be_bytes());
            info.extend_from_slice(part.as_bytes());
        }
        info
    }
}

enum Rotation {
    None(DataProtectionKey),
    Successor {
        current: DataProtectionKey,
        activates_at: SystemTime,
    },
    Immediate,
}

fn select_default(keys: &[DataProtectionKey], now: SystemTime) -> Option<DataProtectionKey> {
    keys.iter()
        .filter(|key| key.is_active_at(now))
        .max_by_key(|key| (key.activates_at, key.created_at, key.id))
        .cloned()
}

fn plan_rotation(keys: &[DataProtectionKey], now: SystemTime, lead: Duration) -> Rotation {
    let Some(current) = select_default(keys, now) else {
        return Rotation::Immediate;
    };
    let rotation_due = current
        .expires_at
        .checked_sub(lead)
        .is_none_or(|due| now >= due);
    let has_successor = keys
        .iter()
        .any(|key| key.id != current.id && key.is_active_at(current.expires_at));
    if rotation_due && !has_successor {
        let activates_at = current.expires_at;
        Rotation::Successor {
            current,
            activates_at,
        }
    } else {
        Rotation::None(current)
    }
}

/// Protects and unprotects payloads for a purpose chain. Cheap to clone.
#[derive(Clone)]
pub struct DataProtector {
    inner: Arc<ProviderInner>,
    purposes: Arc<[String]>,
}

impl fmt::Debug for DataProtector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataProtector")
            .field("purposes", &self.purposes)
            .finish_non_exhaustive()
    }
}

impl DataProtector {
    /// Creates a child protector whose purpose chain extends this one.
    pub fn create_protector(&self, purpose: impl Into<String>) -> DataProtector {
        let mut purposes = self.purposes.to_vec();
        purposes.push(purpose.into());
        DataProtector {
            inner: Arc::clone(&self.inner),
            purposes: Arc::from(purposes),
        }
    }

    pub fn purposes(&self) -> &[String] {
        &self.purposes
    }

    /// Encrypts and authenticates `plaintext` with the default key.
    pub fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, DataProtectionError> {
        let key = self.inner.default_key()?;
        let mut header = [0u8; HEADER_LEN];
        header[..MAGIC.len()].copy_from_slice(&MAGIC);
        header[MAGIC.len()..MAGIC.len() + KEY_ID_LEN].copy_from_slice(&key.id);
        fill_random(&mut header[MAGIC.len() + KEY_ID_LEN..])?;
        let (modifier, nonce) = split_header(&header);

        let subkey = key.derive(modifier, &self.inner.purpose_info(&self.purposes));
        let payload = Payload {
            msg: plaintext,
            aad: &header,
        };
        let ciphertext = match key.algorithm {
            DataProtectionAlgorithm::Aes256Gcm => {
                Aes256Gcm::new(subkey.as_ref().into()).encrypt(nonce.into(), payload)
            }
            DataProtectionAlgorithm::ChaCha20Poly1305 => {
                ChaCha20Poly1305::new(subkey.as_ref().into()).encrypt(nonce.into(), payload)
            }
        }
        .map_err(|_| DataProtectionError::Authentication)?;

        let mut protected = Vec::with_capacity(HEADER_LEN + ciphertext.len());
        protected.extend_from_slice(&header);
        protected.extend_from_slice(&ciphertext);
        Ok(protected)
    }

    /// Verifies and decrypts a payload produced by [`DataProtector::protect`]
    /// with the same purpose chain.
    pub fn unprotect(&self, protected: &[u8]) -> Result<Vec<u8>, DataProtectionError> {
        if protected.len() < DATA_PROTECTION_PAYLOAD_OVERHEAD || protected[..4] != MAGIC {
            return Err(DataProtectionError::MalformedPayload);
        }
        let (header, ciphertext) = protected.split_at(HEADER_LEN);
        let mut id = [0u8; KEY_ID_LEN];
        id.copy_from_slice(&header[MAGIC.len()..MAGIC.len() + KEY_ID_LEN]);
        let key = self.inner.find_key(&id)?;
        let (modifier, nonce) = split_header(header);

        let subkey = key.derive(modifier, &self.inner.purpose_info(&self.purposes));
        let payload = Payload {
            msg: ciphertext,
            aad: header,
        };
        match key.algorithm {
            DataProtectionAlgorithm::Aes256Gcm => {
                Aes256Gcm::new(subkey.as_ref().into()).decrypt(nonce.into(), payload)
            }
            DataProtectionAlgorithm::ChaCha20Poly1305 => {
                ChaCha20Poly1305::new(subkey.as_ref().into()).decrypt(nonce.into(), payload)
            }
        }
        .map_err(|_| DataProtectionError::Authentication)
    }

    /// [`DataProtector::protect`] encoded as unpadded base64url, suitable for
    /// cookies, query strings, and form fields.
    pub fn protect_to_string(&self, plaintext: &[u8]) -> Result<String, DataProtectionError> {
        self.protect(plaintext)
            .map(|protected| URL_SAFE_NO_PAD.encode(protected))
    }

    /// Decodes and unprotects a value produced by
    /// [`DataProtector::protect_to_string`].
    pub fn unprotect_str(&self, protected: &str) -> Result<Vec<u8>, DataProtectionError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(protected.as_bytes())
            .map_err(|_| DataProtectionError::MalformedPayload)?;
        self.unprotect(&bytes)
    }
}

fn split_header(header: &[u8]) -> (&[u8], &[u8; NONCE_LEN]) {
    let start = MAGIC.len() + KEY_ID_LEN;
    let modifier = &header[start..start + MODIFIER_LEN];
    let nonce = header[start + MODIFIER_LEN..HEADER_LEN]
        .try_into()
        .expect("nonce slice has a fixed length");
    (modifier, nonce)
}

/// Registers a [`DataProtectionProvider`] singleton in a [`ServiceCollection`].
pub trait DataProtectionServiceCollectionExt {
    /// Registers [`DataProtectionProvider`] with [`DataProtectionOptions`]
    /// configured on top of the defaults. Fails if the options are invalid or
    /// the key store cannot be read.
    fn add_data_protection(
        &mut self,
        configure: impl FnOnce(&mut DataProtectionOptions),
    ) -> WebResult<&mut Self>;
}

impl DataProtectionServiceCollectionExt for ServiceCollection {
    fn add_data_protection(
        &mut self,
        configure: impl FnOnce(&mut DataProtectionOptions),
    ) -> WebResult<&mut Self> {
        let mut options = DataProtectionOptions::default();
        configure(&mut options);
        self.add_singleton_instance(DataProtectionProvider::new(options)?);
        Ok(self)
    }
}

fn upsert(keys: &mut Vec<DataProtectionKey>, key: DataProtectionKey) {
    match keys.iter_mut().find(|existing| existing.id == key.id) {
        Some(existing) => *existing = key,
        None => keys.push(key),
    }
}

fn fill_random(bytes: &mut [u8]) -> Result<(), DataProtectionError> {
    getrandom::getrandom(bytes).map_err(|error| DataProtectionError::Random(error.to_string()))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn from_unix_secs(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn truncate_to_secs(time: SystemTime) -> SystemTime {
    from_unix_secs(unix_secs(time))
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn hex_decode<const N: usize>(value: &str) -> Option<[u8; N]> {
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let bytes = [0x00, 0x7f, 0xa5, 0xff];
        assert_eq!(hex_encode(&bytes), "007fa5ff");
        assert_eq!(hex_decode::<4>("007fa5ff"), Some(bytes));
        assert_eq!(hex_decode::<4>("007FA5FF"), None);
        assert_eq!(hex_decode::<4>("007fa5f"), None);
    }

    #[test]
    fn purpose_chains_are_unambiguous() {
        let provider = DataProtectionProvider::new(DataProtectionOptions::default()).unwrap();
        let a = provider.inner.purpose_info(&["ab".into(), "c".into()]);
        let b = provider.inner.purpose_info(&["a".into(), "bc".into()]);
        assert_ne!(a, b);
    }

    #[test]
    fn key_debug_redacts_secret() {
        let key = DataProtectionKey::generate(
            DataProtectionAlgorithm::Aes256Gcm,
            SystemTime::now(),
            SystemTime::now(),
            DEFAULT_KEY_LIFETIME,
        )
        .unwrap();
        let debug = format!("{key:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(&STANDARD.encode(key.secret.as_ref())));
    }
}
