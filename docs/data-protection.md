# Data Protection

`rustnx::web` provides authenticated encryption for payloads that leave and
return through untrusted clients, such as authentication cookies, OIDC
correlation state, and antiforgery tokens. Payloads are encrypted with
AES-256-GCM or ChaCha20-Poly1305, bound to a purpose chain and application
name, and keyed by a rotating key ring.

## Registration

Register a `DataProtectionProvider` singleton with `add_data_protection`:

```rust
use rustnx::web::{
    DataProtectionOptions, DataProtectionProvider, DataProtectionServiceCollectionExt,
    WebApplication,
};

let mut builder = WebApplication::builder();
builder
    .services()
    .add_data_protection(|options| {
        options
            .with_application_name("my-app")
            .persist_keys_to_file_system("./keys");
    })?;

let app = builder.build();
let provider = app.services().get::<DataProtectionProvider>()?;
```

The registration validates the options and loads the key ring immediately, so
invalid configuration or an unreadable key store fails at startup. Defaults:

- Application name `rustnx`, AES-256-GCM, 90-day key lifetime, and a 2-day
  rotation lead.
- In-memory key store. Keys are lost on restart, so use it only for tests and
  single-process development.
- Automatic key generation enabled.

`with_key_lifetime` requires at least 7 days (`MIN_KEY_LIFETIME`), and
`with_rotation_lead` must be shorter than the key lifetime.

## Protecting payloads

Create a purpose-bound protector from the provider:

```rust
use rustnx::web::{DataProtectionProvider, DataProtector};

# fn example(provider: &DataProtectionProvider) -> Result<(), rustnx::web::WebError> {
let cookies = provider.create_protector("auth-cookie");
let encoded = cookies.protect_to_string(b"user=42")?;
let decoded = cookies.unprotect_str(&encoded)?;
assert_eq!(decoded, b"user=42");
# Ok(())
# }
```

- `protect` / `unprotect` work on raw bytes.
- `protect_to_string` / `unprotect_str` use unpadded base64url for cookies,
  query strings, and form fields.
- `DataProtector::create_protector` extends the purpose chain, for example
  `"auth-cookie"` → `"auth-cookie"` / `"v2"`.
- Payloads protected for one purpose chain or application name fail
  authentication with another.
- Every protected payload carries a fresh random key modifier and nonce, so
  identical plaintexts produce different ciphertexts.
- Output length is plaintext length plus `DATA_PROTECTION_PAYLOAD_OVERHEAD`
  (64 bytes).

## Key rotation and revocation

`DataProtectionProvider` owns the key ring. A new key becomes the default
automatically, and expired keys remain usable for unprotecting existing
payloads until they are revoked.

- `default_key()` returns the active key, creating a key on first use or an
  immediate replacement if no active key exists.
- Before the current key expires (within the rotation lead), a successor key is
  created for `current.expires_at()`. The current key remains the default until
  it expires.
- `create_key(activates_at)` provisions a key explicitly.
- `revoke_key(id)` marks a key revoked; payloads protected by it can no longer
  be unprotected. The next protection creates a fresh key.
- `revoke_all_keys()` revokes every key in the ring.
- `with_auto_generate_keys(false)` disables automatic creation; keys must then
  be provisioned in the store or with `create_key`, otherwise `protect` fails.
- `keys()` snapshots the in-memory ring ordered by activation time, and
  `reload()` re-reads it from the key store.
- The clock can be replaced with `with_clock` for tests.

## Persistence

`FileSystemKeyStore` stores each key as `key-<id>.json` in a directory.
`DataProtectionOptions::persist_keys_to_file_system` selects it. Writes use a
unique temporary file and atomic rename, `0600` permissions on Unix, and a
directory fsync after rename. Unrelated, malformed, or unreadable key files are
skipped with a warning so one corrupt file does not prevent startup.

Key material is **not encrypted at rest**: restrict access to the directory and
back it up with the same care as other secrets. `InMemoryKeyStore` and any
custom `KeyStore` implement `load_keys()` and `store_key()`; key records are
serialized with `DataProtectionKey::to_json` / `from_json`. Custom stores must
be safe to share between application instances. On an unknown key id the
provider reloads from the store, so keys created by another instance are found.
Two instances starting at the same time may each create a key; both keys are
stored and remain usable unless revoked.

## Error handling

`DataProtectionError` reports malformed payloads, unknown or revoked keys,
failed authentication, invalid options, key-store failures, and random-number
generation failures. It converts to `WebError::Internal`, so unprotecting a
tampered or foreign payload fails closed.
