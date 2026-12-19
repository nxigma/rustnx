use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustnx_hosting::ServiceCollection;
use rustnx_web::{
    DATA_PROTECTION_PAYLOAD_OVERHEAD, DEFAULT_KEY_LIFETIME, DEFAULT_KEY_ROTATION_LEAD,
    DataProtectionAlgorithm, DataProtectionError, DataProtectionKey, DataProtectionOptions,
    DataProtectionProvider, DataProtectionServiceCollectionExt, FileSystemKeyStore,
    InMemoryKeyStore, KeyStore,
};

const DAY: u64 = 86_400;

/// Manually advanced clock shared between a test and its provider.
#[derive(Clone)]
struct TestClock(Arc<AtomicU64>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1_800_000_000)))
    }

    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }

    fn advance(&self, duration: Duration) {
        self.0.fetch_add(duration.as_secs(), Ordering::SeqCst);
    }
}

fn options(clock: &TestClock, store: Arc<dyn KeyStore>) -> DataProtectionOptions {
    let clock = clock.clone();
    let mut options = DataProtectionOptions::new();
    options
        .with_shared_key_store(store)
        .with_clock(move || clock.now());
    options
}

fn provider(clock: &TestClock, store: Arc<dyn KeyStore>) -> DataProtectionProvider {
    DataProtectionProvider::new(options(clock, store)).unwrap()
}

#[test]
fn round_trips_with_both_algorithms() {
    for algorithm in [
        DataProtectionAlgorithm::Aes256Gcm,
        DataProtectionAlgorithm::ChaCha20Poly1305,
    ] {
        let mut options = DataProtectionOptions::new();
        options.with_algorithm(algorithm);
        let provider = DataProtectionProvider::new(options).unwrap();
        let protector = provider.create_protector("tests");

        for plaintext in [&b""[..], b"hello", &[0xAB; 4096]] {
            let protected = protector.protect(plaintext).unwrap();
            assert_eq!(
                protected.len(),
                plaintext.len() + DATA_PROTECTION_PAYLOAD_OVERHEAD
            );
            assert_eq!(protector.unprotect(&protected).unwrap(), plaintext);
        }
        assert_eq!(provider.default_key().unwrap().algorithm(), algorithm);

        // Random modifier + nonce: identical inputs give distinct payloads.
        assert_ne!(
            protector.protect(b"same").unwrap(),
            protector.protect(b"same").unwrap()
        );

        let encoded = protector.protect_to_string(b"cookie value").unwrap();
        assert!(
            encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(protector.unprotect_str(&encoded).unwrap(), b"cookie value");
    }
}

#[test]
fn purposes_and_applications_are_isolated() {
    let store: Arc<dyn KeyStore> = Arc::new(InMemoryKeyStore::new());
    let clock = TestClock::new();
    let provider_a = provider(&clock, Arc::clone(&store));

    let cookies = provider_a.create_protector("cookies");
    let protected = cookies.protect(b"ticket").unwrap();

    let other = provider_a.create_protector("antiforgery");
    assert!(matches!(
        other.unprotect(&protected),
        Err(DataProtectionError::Authentication)
    ));

    let child = cookies.create_protector("v2");
    assert_eq!(child.purposes(), ["cookies", "v2"]);
    assert!(child.unprotect(&protected).is_err());
    assert!(cookies.unprotect(&child.protect(b"x").unwrap()).is_err());

    // Same purpose chain built differently is the same protector.
    let rebuilt = provider_a.create_protector("cookies");
    assert_eq!(rebuilt.unprotect(&protected).unwrap(), b"ticket");

    // Another application sharing the key store cannot read the payload.
    let mut other_app = options(&clock, Arc::clone(&store));
    other_app.with_application_name("other-app");
    let provider_b = DataProtectionProvider::new(other_app).unwrap();
    assert!(
        provider_b
            .create_protector("cookies")
            .unprotect(&protected)
            .is_err()
    );
}

#[test]
fn tampering_is_detected() {
    let provider = DataProtectionProvider::new(DataProtectionOptions::new()).unwrap();
    let protector = provider.create_protector("tamper");
    let protected = protector.protect(b"payload to protect").unwrap();

    for index in 0..protected.len() {
        let mut tampered = protected.clone();
        tampered[index] ^= 0x01;
        assert!(
            protector.unprotect(&tampered).is_err(),
            "flipping byte {index} must be rejected"
        );
    }

    assert!(matches!(
        protector.unprotect(&protected[..protected.len() - 1]),
        Ok(_) | Err(_)
    ));
    assert!(
        protector
            .unprotect(&protected[..protected.len() - 1])
            .is_err()
    );
    assert!(matches!(
        protector.unprotect(&protected[..DATA_PROTECTION_PAYLOAD_OVERHEAD - 1]),
        Err(DataProtectionError::MalformedPayload)
    ));
    assert!(matches!(
        protector.unprotect(b""),
        Err(DataProtectionError::MalformedPayload)
    ));
    assert!(matches!(
        protector.unprotect_str("not base64!"),
        Err(DataProtectionError::MalformedPayload)
    ));
}

#[test]
fn keys_rotate_and_old_payloads_remain_readable() {
    let clock = TestClock::new();
    let store: Arc<dyn KeyStore> = Arc::new(InMemoryKeyStore::new());
    let provider = provider(&clock, Arc::clone(&store));
    let protector = provider.create_protector("rotation");

    let old = protector.protect(b"old").unwrap();
    let first = provider.default_key().unwrap();
    assert_eq!(provider.keys().len(), 1);
    assert_eq!(
        first.expires_at(),
        first.activates_at() + DEFAULT_KEY_LIFETIME
    );

    // Inside the rotation lead window a successor is created ahead of time
    // but the current key stays the default until it expires.
    clock.advance(DEFAULT_KEY_LIFETIME - DEFAULT_KEY_ROTATION_LEAD + Duration::from_secs(1));
    protector.protect(b"still first").unwrap();
    let keys = provider.keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(provider.default_key().unwrap().id(), first.id());
    assert_eq!(keys[1].activates_at(), first.expires_at());

    // After expiry the successor takes over; no extra key is created.
    clock.advance(DEFAULT_KEY_ROTATION_LEAD);
    let new = protector.protect(b"new").unwrap();
    assert_eq!(provider.default_key().unwrap().id(), keys[1].id());
    assert_eq!(provider.keys().len(), 2);

    assert_eq!(protector.unprotect(&old).unwrap(), b"old");
    assert_eq!(protector.unprotect(&new).unwrap(), b"new");

    // A long outage with no successor generates an immediately active key.
    clock.advance(DEFAULT_KEY_LIFETIME * 2);
    protector.protect(b"later").unwrap();
    assert_eq!(provider.keys().len(), 3);
    assert!(provider.default_key().unwrap().is_active_at(clock.now()));
    assert_eq!(protector.unprotect(&old).unwrap(), b"old");
}

#[test]
fn revoked_keys_cannot_unprotect() {
    let clock = TestClock::new();
    let provider = provider(&clock, Arc::new(InMemoryKeyStore::new()));
    let protector = provider.create_protector("revocation");
    let protected = protector.protect(b"secret").unwrap();
    let key = provider.default_key().unwrap();

    provider.revoke_key(&key.id()).unwrap();
    assert!(matches!(
        protector.unprotect(&protected),
        Err(DataProtectionError::KeyRevoked(id)) if id == key.id()
    ));

    // Protecting again generates a fresh key.
    let fresh = protector.protect(b"fresh").unwrap();
    assert_ne!(provider.default_key().unwrap().id(), key.id());
    assert_eq!(protector.unprotect(&fresh).unwrap(), b"fresh");

    assert!(matches!(
        provider.revoke_key("0000"),
        Err(DataProtectionError::KeyNotFound(_))
    ));

    provider.revoke_all_keys().unwrap();
    assert!(provider.keys().iter().all(DataProtectionKey::is_revoked));
    assert!(protector.unprotect(&fresh).is_err());
}

#[test]
fn instances_sharing_a_store_interoperate() {
    let clock = TestClock::new();
    let store: Arc<dyn KeyStore> = Arc::new(InMemoryKeyStore::new());
    let first = provider(&clock, Arc::clone(&store));
    let second = provider(&clock, Arc::clone(&store));

    // `second` loaded an empty ring; it must reload to find the new key.
    let protected = first.create_protector("shared").protect(b"hi").unwrap();
    assert_eq!(
        second
            .create_protector("shared")
            .unprotect(&protected)
            .unwrap(),
        b"hi"
    );

    // `second` adopts the stored key instead of generating its own.
    second.create_protector("shared").protect(b"x").unwrap();
    assert_eq!(store.load_keys().unwrap().len(), 1);

    let unknown = DataProtectionProvider::new(DataProtectionOptions::new())
        .unwrap()
        .create_protector("shared")
        .protect(b"x")
        .unwrap();
    assert!(matches!(
        first.create_protector("shared").unprotect(&unknown),
        Err(DataProtectionError::UnknownKey(_))
    ));
}

#[test]
fn file_system_store_persists_keys_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let keys_dir = dir.path().join("keys");
    let clock = TestClock::new();

    let protected = {
        let provider = provider(&clock, Arc::new(FileSystemKeyStore::new(&keys_dir)));
        provider
            .create_protector("persist")
            .protect(b"durable")
            .unwrap()
    };

    let files: Vec<_> = std::fs::read_dir(&keys_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "files: {files:?}");
    let name = files[0].file_name().unwrap().to_str().unwrap().to_string();
    assert!(name.starts_with("key-") && name.ends_with(".json"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Unrelated and corrupt files are ignored.
    std::fs::write(keys_dir.join("README.txt"), "not a key").unwrap();
    std::fs::write(keys_dir.join("key-broken.json"), "{").unwrap();

    let restarted = provider(&clock, Arc::new(FileSystemKeyStore::new(&keys_dir)));
    assert_eq!(restarted.keys().len(), 1);
    assert_eq!(
        restarted
            .create_protector("persist")
            .unprotect(&protected)
            .unwrap(),
        b"durable"
    );

    let mut options = options(&clock, Arc::new(FileSystemKeyStore::new(&keys_dir)));
    options.persist_keys_to_file_system(&keys_dir);
    let id = restarted.keys()[0].id();
    restarted.revoke_key(&id).unwrap();
    let reloaded = DataProtectionProvider::new(options).unwrap();
    assert!(reloaded.keys()[0].is_revoked());
}

#[test]
fn key_json_round_trips() {
    let now = TestClock::new().now();
    let key = DataProtectionKey::generate(
        DataProtectionAlgorithm::ChaCha20Poly1305,
        now,
        now + Duration::from_secs(DAY),
        DEFAULT_KEY_LIFETIME,
    )
    .unwrap();
    let parsed = DataProtectionKey::from_json(&key.to_json()).unwrap();
    assert_eq!(parsed.id(), key.id());
    assert_eq!(parsed.algorithm(), key.algorithm());
    assert_eq!(parsed.activates_at(), key.activates_at());
    assert_eq!(parsed.expires_at(), key.expires_at());
    assert!(!parsed.is_revoked());
    assert!(DataProtectionKey::from_json("{}").is_err());
}

#[test]
fn disabled_auto_generation_requires_provisioned_keys() {
    let clock = TestClock::new();
    let store: Arc<dyn KeyStore> = Arc::new(InMemoryKeyStore::new());
    let mut opts = options(&clock, Arc::clone(&store));
    opts.with_auto_generate_keys(false);
    let provider = DataProtectionProvider::new(opts).unwrap();
    let protector = provider.create_protector("manual");
    assert!(matches!(
        protector.protect(b"x"),
        Err(DataProtectionError::InvalidOptions(_))
    ));

    provider.create_key(clock.now()).unwrap();
    let protected = protector.protect(b"x").unwrap();
    assert_eq!(protector.unprotect(&protected).unwrap(), b"x");

    // Rotation is not automatic: no successor appears near expiry.
    clock.advance(DEFAULT_KEY_LIFETIME - Duration::from_secs(DAY));
    protector.protect(b"x").unwrap();
    assert_eq!(provider.keys().len(), 1);
}

#[test]
fn options_are_validated() {
    let mut short = DataProtectionOptions::new();
    short.with_key_lifetime(Duration::from_secs(DAY));
    assert!(DataProtectionProvider::new(short).is_err());

    let mut lead = DataProtectionOptions::new();
    lead.with_rotation_lead(DEFAULT_KEY_LIFETIME);
    assert!(DataProtectionProvider::new(lead).is_err());

    let mut empty = DataProtectionOptions::new();
    empty.with_application_name("");
    assert!(DataProtectionProvider::new(empty).is_err());
}

#[test]
fn registers_provider_singleton() {
    let mut services = ServiceCollection::new();
    services
        .add_data_protection(|options| {
            options.with_application_name("registered");
        })
        .unwrap();
    let provider = services.build().get::<DataProtectionProvider>().unwrap();
    assert_eq!(provider.options().application_name(), "registered");

    let mut invalid = ServiceCollection::new();
    assert!(
        invalid
            .add_data_protection(|options| {
                options.with_key_lifetime(Duration::ZERO);
            })
            .is_err()
    );
}
