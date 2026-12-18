use std::path::PathBuf;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, Context, Result};
use argon2::Argon2;
use base64::Engine;
use iroh::SecretKey;
use rand::RngExt;
use tauri::{Manager, Runtime};
use tauri_plugin_store::{Store, StoreExt};
use zeroize::Zeroizing;

use crate::storage::Storage;

const SETTINGS_FILE: &str = "settings.json";
const SECRET_KEY_KEY: &str = "secret_key";
const PERSISTENT_KEY: &str = "persistent_identity";
const META_EXPECTED_NODE_ID: &str = "expected_node_id";
const IDENTITY_FILE_NAME: &str = "identity.key";
const BACKUP_PREFIX: &str = "nafaq-id-v1:";
const BACKUP_AAD: &[u8] = b"nafaq-identity-backup-v1";

#[cfg(not(any(target_os = "android", target_os = "ios")))]
const KEYRING_SERVICE: &str = "com.nafaq.app";
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const KEYRING_ACCOUNT: &str = "node-identity-v1";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdentityStatus {
    LoadedPersistent,
    CreatedPersistent,
    ResetRequired,
}

#[derive(Debug, Clone)]
pub struct LoadedIdentity {
    pub secret_key: SecretKey,
    pub status: IdentityStatus,
    pub storage_backend: &'static str,
}

#[derive(Debug, Clone)]
pub enum IdentityLoadOutcome {
    Ready(LoadedIdentity),
    NeedsRecovery {
        reason: String,
        expected_node_id: Option<String>,
    },
}

/// Abstract secret storage so desktop OS keychain, mobile private file, and
/// unit-test temp directories all share the exact same migration & recovery logic.
pub trait SecretBackend {
    fn backend_name(&self) -> &'static str;
    fn read_secret(&self) -> Result<Option<String>>;
    fn write_secret(&self, hex_secret: &str) -> Result<()>;
    fn delete_secret(&self) -> Result<()>;
}

/// File-backed `0600` secret storage inside the app-private data directory.
pub struct PrivateFileBackend {
    path: PathBuf,
}

impl PrivateFileBackend {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl SecretBackend for PrivateFileBackend {
    fn backend_name(&self) -> &'static str {
        "private_file"
    }

    fn read_secret(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => {
                let trimmed = s.trim().to_string();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed))
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn write_secret(&self, hex_secret: &str) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("key.tmp");
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            // Enforce 0600 even if a stale tmp file already existed.
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(hex_secret.as_bytes())?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp, hex_secret.as_bytes())?;
        }
        std::fs::rename(&tmp, &self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn delete_secret(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Desktop backend (Windows & Linux): prefers OS keychain (`keyring`) and
/// falls back gracefully to a strict `0600` private file if no secret-service
/// daemon is running (e.g. headless Linux / minimal WM).
#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
pub struct OsKeychainBackend {
    fallback: PrivateFileBackend,
}

#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
impl OsKeychainBackend {
    pub fn new(fallback_path: PathBuf) -> Self {
        Self {
            fallback: PrivateFileBackend::new(fallback_path),
        }
    }

    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map_err(|e| anyhow!("keychain entry init failed: {e}"))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
impl SecretBackend for OsKeychainBackend {
    fn backend_name(&self) -> &'static str {
        "os_keychain"
    }

    fn read_secret(&self) -> Result<Option<String>> {
        if let Ok(entry) = Self::entry() {
            match entry.get_password() {
                Ok(secret) if !secret.trim().is_empty() => return Ok(Some(secret.trim().to_string())),
                Ok(_) | Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    tracing::warn!("OS keychain read unavailable, checking private keyfile: {e}");
                }
            }
        }
        self.fallback.read_secret()
    }

    fn write_secret(&self, hex_secret: &str) -> Result<()> {
        if let Ok(entry) = Self::entry() {
            match entry.set_password(hex_secret) {
                Ok(()) => {
                    // Verify read-back before relying exclusively on keychain.
                    if let Ok(read_back) = entry.get_password() {
                        if read_back.trim() == hex_secret {
                            let _ = self.fallback.delete_secret();
                            return Ok(());
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("OS keychain write unavailable, falling back to 0600 keyfile: {e}");
                }
            }
        }
        self.fallback.write_secret(hex_secret)
    }

    fn delete_secret(&self) -> Result<()> {
        if let Ok(entry) = Self::entry() {
            let _ = entry.delete_credential();
        }
        self.fallback.delete_secret()
    }
}

/// macOS backend: uses the strict `0600` app-private keyfile directly so
/// ad-hoc-signed builds (`APPLE_SIGNING_IDENTITY="-"`) never trigger macOS
/// login Keychain password prompts on launch or after auto-updates.
///
/// If the keyfile does not exist yet (upgrading from v0.12.0–v0.12.2 where
/// the key was stored in the login Keychain), performs a one-time migration
/// out of Keychain into the `0600` keyfile and removes the Keychain entry.
#[cfg(target_os = "macos")]
pub struct MacOsKeyfileBackend {
    file: PrivateFileBackend,
}

#[cfg(target_os = "macos")]
impl MacOsKeyfileBackend {
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: PrivateFileBackend::new(path),
        }
    }

    fn legacy_keychain_entry() -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map_err(|e| anyhow!("keychain entry init failed: {e}"))
    }
}

#[cfg(target_os = "macos")]
impl SecretBackend for MacOsKeyfileBackend {
    fn backend_name(&self) -> &'static str {
        "private_file"
    }

    fn read_secret(&self) -> Result<Option<String>> {
        // Fast path: keyfile already present — never touch macOS Keychain.
        if let Some(secret) = self.file.read_secret()? {
            return Ok(Some(secret));
        }

        // One-time migration from v0.12.0–v0.12.2 login Keychain entry.
        if let Ok(entry) = Self::legacy_keychain_entry() {
            match entry.get_password() {
                Ok(secret) if !secret.trim().is_empty() => {
                    let trimmed = secret.trim().to_string();
                    if self.file.write_secret(&trimmed).is_ok()
                        && self.file.read_secret().ok().flatten().as_deref() == Some(trimmed.as_str())
                    {
                        let _ = entry.delete_credential();
                        tracing::info!("Migrated macOS node identity from login Keychain to 0600 keyfile");
                    }
                    return Ok(Some(trimmed));
                }
                Ok(_) | Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    tracing::warn!("Legacy macOS keychain migration check skipped: {e}");
                }
            }
        }

        Ok(None)
    }

    fn write_secret(&self, hex_secret: &str) -> Result<()> {
        self.file.write_secret(hex_secret)
    }

    fn delete_secret(&self) -> Result<()> {
        if let Ok(entry) = Self::legacy_keychain_entry() {
            let _ = entry.delete_credential();
        }
        self.file.delete_secret()
    }
}

pub fn default_secret_backend<R: Runtime>(app: &tauri::AppHandle<R>) -> Box<dyn SecretBackend + Send + Sync> {
    let keyfile = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(IDENTITY_FILE_NAME);

    #[cfg(target_os = "macos")]
    {
        Box::new(MacOsKeyfileBackend::new(keyfile))
    }

    #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
    {
        Box::new(OsKeychainBackend::new(keyfile))
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Box::new(PrivateFileBackend::new(keyfile))
    }
}


/// Loads the persisted node identity, migrating any legacy plaintext key out of
/// `settings.json` into secure storage. Never silently regenerates a key if a
/// persisted identity is expected — returns `IdentityLoadOutcome::NeedsRecovery`
/// instead so the UI can offer Backup Restore or Explicit Reset.
pub fn load_or_create_identity<R: Runtime>(
    app: &tauri::AppHandle<R>,
    storage: &Storage,
) -> IdentityLoadOutcome {
    let backend = default_secret_backend(app);
    let store = match app.store(SETTINGS_FILE) {
        Ok(s) => s,
        Err(e) => {
            return IdentityLoadOutcome::NeedsRecovery {
                reason: format!("Unable to open settings store: {e}"),
                expected_node_id: storage.get_meta(META_EXPECTED_NODE_ID).ok().flatten(),
            };
        }
    };
    load_or_create_with_backend(backend.as_ref(), &store, storage)
}

pub fn load_or_create_with_backend<R: Runtime>(
    backend: &dyn SecretBackend,
    store: &Store<R>,
    storage: &Storage,
) -> IdentityLoadOutcome {
    let expected_node_id = storage.get_meta(META_EXPECTED_NODE_ID).ok().flatten();
    let legacy_persistent_flag = store
        .get(PERSISTENT_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 1. Check secure backend first.
    match backend.read_secret() {
        Ok(Some(raw)) => match parse_secret_key(&raw) {
            Ok(key) => {
                let actual_id = key.public().to_string();
                if let Some(ref expected) = expected_node_id {
                    if expected != &actual_id {
                        return IdentityLoadOutcome::NeedsRecovery {
                            reason: format!(
                                "Stored secret key does not match expected node ID ({}...). Restore your backup or explicitly reset identity.",
                                &expected[..expected.len().min(12)]
                            ),
                            expected_node_id: Some(expected.clone()),
                        };
                    }
                } else {
                    let _ = storage.set_meta(META_EXPECTED_NODE_ID, &actual_id);
                }
                // Scrub any leftover plaintext legacy secret_key in settings.json.
                scrub_legacy_secret(store);
                return IdentityLoadOutcome::Ready(LoadedIdentity {
                    secret_key: key,
                    status: IdentityStatus::LoadedPersistent,
                    storage_backend: backend.backend_name(),
                });
            }
            Err(e) => {
                return IdentityLoadOutcome::NeedsRecovery {
                    reason: format!("Stored node identity is corrupted ({e}). Restore a backup or reset identity."),
                    expected_node_id,
                };
            }
        },
        Ok(None) => {}
        Err(e) => {
            return IdentityLoadOutcome::NeedsRecovery {
                reason: format!("Failed to read secure identity storage ({e})."),
                expected_node_id,
            };
        }
    }

    // 2. Migrate legacy plaintext `secret_key` from `settings.json` if present.
    if let Some(legacy_val) = store.get(SECRET_KEY_KEY) {
        let Some(raw) = legacy_val.as_str() else {
            return IdentityLoadOutcome::NeedsRecovery {
                reason: "Legacy secret_key in settings.json is invalid (not a string).".into(),
                expected_node_id,
            };
        };
        match parse_secret_key(raw) {
            Ok(key) => {
                let hex = secret_key_to_hex(&key);
                if let Err(e) = backend.write_secret(&hex) {
                    return IdentityLoadOutcome::NeedsRecovery {
                        reason: format!("Failed to migrate identity to secure storage: {e}"),
                        expected_node_id,
                    };
                }
                // Verify read-back before removing the plaintext copy!
                match backend.read_secret() {
                    Ok(Some(verify_raw))
                        if parse_secret_key(&verify_raw)
                            .map(|k| k.public() == key.public())
                            .unwrap_or(false) =>
                    {
                        let node_id = key.public().to_string();
                        let _ = storage.set_meta(META_EXPECTED_NODE_ID, &node_id);
                        scrub_legacy_secret(store);
                        tracing::info!(
                            "Migrated node identity {node_id} from plaintext settings.json to {}",
                            backend.backend_name()
                        );
                        return IdentityLoadOutcome::Ready(LoadedIdentity {
                            secret_key: key,
                            status: IdentityStatus::LoadedPersistent,
                            storage_backend: backend.backend_name(),
                        });
                    }
                    _ => {
                        return IdentityLoadOutcome::NeedsRecovery {
                            reason: "Identity migration verification failed; plaintext key preserved until resolved.".into(),
                            expected_node_id,
                        };
                    }
                }
            }
            Err(e) => {
                return IdentityLoadOutcome::NeedsRecovery {
                    reason: format!("Legacy secret_key in settings.json is corrupted ({e})."),
                    expected_node_id,
                };
            }
        }
    }

    // 3. No key found anywhere. If an identity was previously expected, NEVER
    //    silently generate a new one — enter recovery mode.
    if expected_node_id.is_some() || legacy_persistent_flag {
        return IdentityLoadOutcome::NeedsRecovery {
            reason: "Persistent node identity is missing from secure storage. Restore from a backup or explicitly reset your identity.".into(),
            expected_node_id,
        };
    }

    // 4. Fresh install: create and persist a new stable identity.
    let key = SecretKey::generate();
    if let Err(e) = persist_identity_to_backend(backend, store, storage, &key) {
        return IdentityLoadOutcome::NeedsRecovery {
            reason: format!("Failed to persist newly generated identity: {e}"),
            expected_node_id: None,
        };
    }

    IdentityLoadOutcome::Ready(LoadedIdentity {
        secret_key: key,
        status: IdentityStatus::CreatedPersistent,
        storage_backend: backend.backend_name(),
    })
}

pub fn persist_identity_to_backend<R: Runtime>(
    backend: &dyn SecretBackend,
    store: &Store<R>,
    storage: &Storage,
    key: &SecretKey,
) -> Result<()> {
    let hex = secret_key_to_hex(key);
    backend.write_secret(&hex)?;
    let node_id = key.public().to_string();
    storage.set_meta(META_EXPECTED_NODE_ID, &node_id)?;
    scrub_legacy_secret(store);
    Ok(())
}

pub fn reset_identity_with_backend<R: Runtime>(
    backend: &dyn SecretBackend,
    store: &Store<R>,
    storage: &Storage,
) -> Result<LoadedIdentity> {
    let _ = backend.delete_secret();
    let key = SecretKey::generate();
    persist_identity_to_backend(backend, store, storage, &key)?;
    Ok(LoadedIdentity {
        secret_key: key,
        status: IdentityStatus::CreatedPersistent,
        storage_backend: backend.backend_name(),
    })
}

fn scrub_legacy_secret<R: Runtime>(store: &Store<R>) {
    let mut dirty = false;
    if store.get(SECRET_KEY_KEY).is_some() {
        store.delete(SECRET_KEY_KEY);
        dirty = true;
    }
    if store.get(PERSISTENT_KEY).and_then(|v| v.as_bool()) != Some(true) {
        store.set(PERSISTENT_KEY, serde_json::Value::Bool(true));
        dirty = true;
    }
    if dirty {
        if let Err(e) = store.save() {
            tracing::warn!("failed to save settings after identity update: {e}");
        }
    }
}

pub fn secret_key_to_hex(key: &SecretKey) -> Zeroizing<String> {
    let bytes = Zeroizing::new(key.to_bytes());
    Zeroizing::new(hex::encode(bytes.as_slice()))
}

pub fn parse_secret_key(raw: &str) -> Result<SecretKey> {
    let raw = raw.trim();

    if let Ok(key) = raw.parse::<SecretKey>() {
        return Ok(key);
    }

    if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        let decoded = Zeroizing::new(hex::decode(raw)?);
        let bytes: [u8; 32] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("invalid hex secret key length"))?;
        return Ok(SecretKey::from_bytes(&bytes));
    }

    let decoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(raw)?);
    let bytes: [u8; 32] = decoded
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("invalid base64 secret key length"))?;
    Ok(SecretKey::from_bytes(&bytes))
}

/// Exports the node's Ed25519 seed as a passphrase-encrypted portable string
/// (`nafaq-id-v1:<base64url(salt[16] || nonce[12] || ciphertext+tag[48])>`).
pub fn export_encrypted_backup(key: &SecretKey, passphrase: &str) -> Result<String> {
    if passphrase.len() < 8 {
        anyhow::bail!("Backup passphrase must be at least 8 characters");
    }

    let salt: [u8; 16] = rand::rng().random();
    let nonce_bytes: [u8; 12] = rand::rng().random();

    let mut derived = Zeroizing::new([0u8; 32]);
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), &salt, derived.as_mut())
        .map_err(|e| anyhow!("key derivation failed: {e}"))?;

    let cipher = Aes256Gcm::new_from_slice(derived.as_slice())
        .map_err(|e| anyhow!("cipher init failed: {e}"))?;
    let seed = Zeroizing::new(key.to_bytes());
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: seed.as_slice(),
                aad: BACKUP_AAD,
            },
        )
        .map_err(|e| anyhow!("encryption failed: {e}"))?;

    let mut blob = Vec::with_capacity(16 + 12 + ciphertext.len());
    blob.extend_from_slice(&salt);
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);

    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&blob);
    Ok(format!("{BACKUP_PREFIX}{encoded}"))
}

/// Decrypts an identity backup string created by `export_encrypted_backup`.
pub fn import_encrypted_backup(backup: &str, passphrase: &str) -> Result<SecretKey> {
    let trimmed = backup.trim();
    let encoded = trimmed
        .strip_prefix(BACKUP_PREFIX)
        .ok_or_else(|| anyhow!("Invalid backup format (expected prefix '{BACKUP_PREFIX}')"))?;

    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .context("Backup string is not valid base64")?;
    if blob.len() < 16 + 12 + 32 + 16 {
        anyhow::bail!("Backup payload is truncated");
    }

    let salt = &blob[0..16];
    let nonce_bytes = &blob[16..28];
    let ciphertext = &blob[28..];

    let mut derived = Zeroizing::new([0u8; 32]);
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, derived.as_mut())
        .map_err(|e| anyhow!("key derivation failed: {e}"))?;

    let cipher = Aes256Gcm::new_from_slice(derived.as_slice())
        .map_err(|e| anyhow!("cipher init failed: {e}"))?;
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad: BACKUP_AAD,
                },
            )
            .map_err(|_| anyhow!("Incorrect passphrase or corrupted identity backup"))?,
    );

    let seed: [u8; 32] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("Decrypted backup has invalid key length"))?;
    Ok(SecretKey::from_bytes(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_store::StoreExt;

    fn test_env() -> (
        tauri::App<tauri::test::MockRuntime>,
        PathBuf,
        PrivateFileBackend,
        Storage,
    ) {
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app should build");
        let dir =
            std::env::temp_dir().join(format!("nafaq-identity-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("test temp dir should be created");
        let backend = PrivateFileBackend::new(dir.join(IDENTITY_FILE_NAME));
        let storage = Storage::open_in_memory().expect("in-memory db");
        (app, dir.join("settings.json"), backend, storage)
    }

    #[test]
    fn fresh_install_creates_persistent_identity_without_storing_plaintext_in_settings() {
        let (app, settings_path, backend, storage) = test_env();
        let store = app
            .store_builder(&settings_path)
            .disable_auto_save()
            .build()
            .unwrap();

        let outcome = load_or_create_with_backend(&backend, &store, &storage);
        let IdentityLoadOutcome::Ready(loaded) = outcome else {
            panic!("expected Ready, got {outcome:?}");
        };
        assert_eq!(loaded.status, IdentityStatus::CreatedPersistent);
        // Secret key MUST NOT live in settings.json.
        assert!(store.get(SECRET_KEY_KEY).is_none());
        assert_eq!(
            storage.get_meta(META_EXPECTED_NODE_ID).unwrap().as_deref(),
            Some(loaded.secret_key.public().to_string().as_str())
        );

        // Second load returns the exact same identity.
        let outcome2 = load_or_create_with_backend(&backend, &store, &storage);
        let IdentityLoadOutcome::Ready(loaded2) = outcome2 else {
            panic!("expected Ready on reload");
        };
        assert_eq!(loaded2.status, IdentityStatus::LoadedPersistent);
        assert_eq!(loaded.secret_key.public(), loaded2.secret_key.public());
    }

    #[test]
    fn migrates_legacy_plaintext_key_out_of_settings_json() {
        let (app, settings_path, backend, storage) = test_env();
        let store = app
            .store_builder(&settings_path)
            .disable_auto_save()
            .build()
            .unwrap();

        let legacy_key = SecretKey::from_bytes(&[7_u8; 32]);
        let hex = hex::encode(legacy_key.to_bytes());
        store.set(SECRET_KEY_KEY, serde_json::Value::String(hex));
        store.save().unwrap();

        let outcome = load_or_create_with_backend(&backend, &store, &storage);
        let IdentityLoadOutcome::Ready(loaded) = outcome else {
            panic!("expected Ready after migration");
        };
        assert_eq!(loaded.secret_key.public(), legacy_key.public());
        assert_eq!(loaded.status, IdentityStatus::LoadedPersistent);
        // Plaintext secret was scrubbed from settings.json.
        assert!(store.get(SECRET_KEY_KEY).is_none());
        // And now lives in the secure backend.
        assert!(backend.read_secret().unwrap().is_some());
    }

    #[test]
    fn missing_key_when_expected_enters_recovery_instead_of_regenerating() {
        let (app, settings_path, backend, storage) = test_env();
        let store = app
            .store_builder(&settings_path)
            .disable_auto_save()
            .build()
            .unwrap();
        let expected = SecretKey::generate().public().to_string();
        storage.set_meta(META_EXPECTED_NODE_ID, &expected).unwrap();

        let outcome = load_or_create_with_backend(&backend, &store, &storage);
        match outcome {
            IdentityLoadOutcome::NeedsRecovery {
                expected_node_id, ..
            } => {
                assert_eq!(expected_node_id.as_deref(), Some(expected.as_str()));
            }
            IdentityLoadOutcome::Ready(_) => panic!("must not silently regenerate identity"),
        }
        assert!(backend.read_secret().unwrap().is_none());
    }

    #[test]
    fn encrypted_backup_roundtrip_and_wrong_passphrase_rejected() {
        let key = SecretKey::generate();
        let backup = export_encrypted_backup(&key, "correct horse battery staple").unwrap();
        assert!(backup.starts_with(BACKUP_PREFIX));

        let restored = import_encrypted_backup(&backup, "correct horse battery staple").unwrap();
        assert_eq!(restored.public(), key.public());

        let err = import_encrypted_backup(&backup, "wrong passphrase").unwrap_err();
        assert!(err.to_string().contains("Incorrect passphrase"));

        let short = export_encrypted_backup(&key, "short").unwrap_err();
        assert!(short.to_string().contains("at least 8"));
    }

    #[test]
    fn explicit_reset_replaces_identity_and_updates_expected_id() {
        let (app, settings_path, backend, storage) = test_env();
        let store = app
            .store_builder(&settings_path)
            .disable_auto_save()
            .build()
            .unwrap();

        let old_id = SecretKey::generate().public().to_string();
        storage.set_meta(META_EXPECTED_NODE_ID, &old_id).unwrap();

        let reset = reset_identity_with_backend(&backend, &store, &storage).unwrap();
        let new_id = reset.secret_key.public().to_string();
        assert_ne!(old_id, new_id);
        assert_eq!(
            storage.get_meta(META_EXPECTED_NODE_ID).unwrap().as_deref(),
            Some(new_id.as_str())
        );
    }
}
