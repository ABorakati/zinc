//! Per-plugin secrets (`lifecycle.wit` `secrets`): API keys and tokens, at most
//! [`MAX_SECRETS`] names of at most [`MAX_SECRET_BYTES`] each per plugin.
//!
//! Nothing is stored in plain text. `secrets/<id>.json` holds one record per secret:
//!
//! ```json
//! { "v": 2, "protection": "os-keychain", "items": { "api.key": { "nonce": "<hex>", "ct": "<hex>" } } }
//! ```
//!
//! - Every value is XChaCha20-Poly1305 sealed with a per-plugin key, derived with
//!   HKDF-SHA256 (`salt = "zinc-plugin-secrets"`, `info = <plugin id>`) from the per-user
//!   master key. The plugin id and the secret name are the associated data, so moving a value
//!   to another plugin or name makes it fail to open instead of opening the wrong secret.
//! - The 32-byte master key is kept in the operating system's credential store
//!   (`keyring`: Windows Credential Manager and macOS Keychain). When that store is not
//!   available (including Linux, where no native keyring backend is linked) it is a `master.key`
//!   file next to the secrets (created with mode 0600 on Unix), and the `protection` field says
//!   which of the two is in use.
//! - `ZN_PLUGIN_SECRETS_KEY` (64 hex characters) overrides the master key, for tests and for
//!   recovering a store whose key was lost.
//!
//! A file written by the previous Rust build (plain JSON `{ "<name>": "<value>" }`) is read as
//! it is and re-sealed on the next write, so no secret is lost when the app is upgraded.
//! Values are never logged.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use serde_json::{json, Map, Value};
use sha2::Sha256;

/// Most secret names per plugin.
pub const MAX_SECRETS: usize = 64;
/// Most UTF-8 bytes in one secret value.
pub const MAX_SECRET_BYTES: usize = 8 * 1024;
/// Length of a master key and of a per-plugin key.
const KEY_LEN: usize = 32;
/// Length of an XChaCha20-Poly1305 nonce.
const NONCE_LEN: usize = 24;
/// File format version of `secrets/<id>.json`.
const FILE_VERSION: u64 = 2;
/// Service name of the master key in the operating system's credential store.
#[cfg(all(not(test), any(target_os = "windows", target_os = "macos")))]
const KEYRING_SERVICE: &str = "zinc-plugin-secrets";
/// User name of the master key in the operating system's credential store.
#[cfg(all(not(test), any(target_os = "windows", target_os = "macos")))]
const KEYRING_USER: &str = "master-key";
/// HKDF salt that domain-separates these keys from any other use.
const HKDF_SALT: &[u8] = b"zinc-plugin-secrets";

/// What a store name or value failed on; the message is user-facing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    InvalidArgument(String),
    LimitExceeded(String),
    Internal(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgument(m) | Self::LimitExceeded(m) | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SecretError {}

impl SecretError {
    /// The `error` variant a plugin sees for this failure (`lifecycle.wit` `types.error`).
    pub fn tag(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid-argument",
            Self::LimitExceeded(_) => "limit-exceeded",
            Self::Internal(_) => "internal",
        }
    }
}

/// Where the master key of a secrets folder comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// `ZN_PLUGIN_SECRETS_KEY` (tests, recovery).
    Environment,
    /// The operating system's credential store.
    OsKeychain,
    /// A `master.key` file next to the secrets, readable only by this user.
    KeyFile,
}

impl Protection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::OsKeychain => "os-keychain",
            Self::KeyFile => "key-file",
        }
    }
}

/// Rejects a name outside `A-Z a-z 0-9 . _ : -`, 1 to 128 characters.
pub fn check_name(name: &str) -> Result<(), SecretError> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(SecretError::InvalidArgument(format!(
            "invalid secret name \"{name}\" (1 to 128 of A-Z a-z 0-9 . _ : -)"
        )));
    }
    Ok(())
}

/// The checks `set` makes before it writes: name, value size, and the 64-name cap.
pub fn check_write(
    current: &BTreeMap<String, String>,
    name: &str,
    value: &str,
) -> Result<(), SecretError> {
    check_name(name)?;
    if value.len() > MAX_SECRET_BYTES {
        return Err(SecretError::LimitExceeded(format!(
            "a secret is at most {MAX_SECRET_BYTES} bytes"
        )));
    }
    if !current.contains_key(name) && current.len() >= MAX_SECRETS {
        return Err(SecretError::LimitExceeded(format!(
            "at most {MAX_SECRETS} secrets per plugin"
        )));
    }
    Ok(())
}

/// `secrets/<id>.json` inside `dir`.
pub fn file_for(dir: &Path, plugin_id: &str) -> PathBuf {
    dir.join(format!("{}.json", safe_file_name(plugin_id)))
}

/// A file name for a plugin id: anything outside `A-Z a-z 0-9 - _ . @` becomes `_`.
pub fn safe_file_name(plugin_id: &str) -> String {
    plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Reads every secret of a plugin. An unreadable, corrupt or foreign file gives an empty map
/// (a plugin never fails to start because its secrets cannot be opened).
pub fn load(dir: &Path, plugin_id: &str) -> BTreeMap<String, String> {
    let path = file_for(dir, plugin_id);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        log::warn!(
            "plugin secrets file {} is not valid JSON; ignoring it",
            path.display()
        );
        return BTreeMap::new();
    };
    if parsed.get("v").and_then(Value::as_u64) != Some(FILE_VERSION) {
        // The previous Rust build wrote plain values: keep them readable and re-seal on write.
        return plaintext_items(&parsed);
    }
    let Some(items) = parsed.get("items").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let key = plugin_key(dir, plugin_id);
    let mut out = BTreeMap::new();
    for (name, sealed) in items {
        let Some(nonce_hex) = sealed.get("nonce").and_then(Value::as_str) else {
            continue;
        };
        let Some(ct_hex) = sealed.get("ct").and_then(Value::as_str) else {
            continue;
        };
        let (Some(nonce), Some(ct)) = (hex_decode(nonce_hex), hex_decode(ct_hex)) else {
            log::warn!("plugin secret '{name}' of {plugin_id} is not readable; skipping it");
            continue;
        };
        match open_value(&key, plugin_id, name, &nonce, &ct) {
            Ok(value) => {
                out.insert(name.clone(), value);
            }
            Err(_) => log::warn!(
                "plugin secret '{name}' of {plugin_id} cannot be opened (the store was copied from \
                 another user or changed); skipping it"
            ),
        }
    }
    out
}

/// Seals every secret of a plugin into `secrets/<id>.json`, readable only by this user.
pub fn save(
    dir: &Path,
    plugin_id: &str,
    map: &BTreeMap<String, String>,
) -> Result<(), SecretError> {
    let path = file_for(dir, plugin_id);
    let (key, protection) = master_key(dir);
    let key = plugin_key_from(&key, plugin_id);
    let mut items = Map::new();
    for (name, value) in map {
        check_name(name)?;
        let nonce = random_bytes::<NONCE_LEN>()?;
        let ct = seal_value(&key, plugin_id, name, &nonce, value)?;
        items.insert(
            name.clone(),
            json!({ "nonce": hex_encode(&nonce), "ct": hex_encode(&ct) }),
        );
    }
    let file = json!({
        "v": FILE_VERSION,
        "protection": protection.as_str(),
        "items": Value::Object(items),
    });
    let raw = serde_json::to_string_pretty(&file)
        .map_err(|e| SecretError::Internal(format!("cannot serialize secrets: {e}")))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                SecretError::Internal(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
    }
    let tmp = unique_tmp_path(&path, "json");
    write_owner_only_atomic(&path, &tmp, raw.as_bytes()).map_err(|e| {
        SecretError::Internal(format!("cannot write {}: {e}", path.display()))
    })?;
    Ok(())
}

/// Deletes every secret of a plugin (uninstall).
pub fn delete_file(dir: &Path, plugin_id: &str) -> Result<(), SecretError> {
    let path = file_for(dir, plugin_id);
    if !path.exists() {
        return Ok(());
    }
    std::fs::remove_file(&path)
        .map_err(|e| SecretError::Internal(format!("cannot delete {}: {e}", path.display())))
}

/// Which store holds the master key of `dir` (`os-keychain`, `key-file`, `environment`).
pub fn protection(dir: &Path) -> Protection {
    master_key(dir).1
}

/// The per-plugin key: HKDF-SHA256 with the plugin id as `info`.
fn plugin_key(dir: &Path, plugin_id: &str) -> [u8; KEY_LEN] {
    plugin_key_from(&master_key(dir).0, plugin_id)
}

fn plugin_key_from(master: &[u8; KEY_LEN], plugin_id: &str) -> [u8; KEY_LEN] {
    let hkdf = Hkdf::<Sha256>::new(Some(HKDF_SALT), master);
    let mut out = [0u8; KEY_LEN];
    if hkdf.expand(plugin_id.as_bytes(), &mut out).is_err() {
        // HKDF only fails for an output longer than 255 * 32 bytes; keep the master key usable
        // rather than fail a whole store.
        out.copy_from_slice(master);
    }
    out
}

/// Seals `value` with `key`; `plugin\0name` is the associated data.
fn seal_value(
    key: &[u8; KEY_LEN],
    plugin_id: &str,
    name: &str,
    nonce: &[u8; NONCE_LEN],
    value: &str,
) -> Result<Vec<u8>, SecretError> {
    let aad = format!("{plugin_id}\0{name}");
    let Ok(cipher) = XChaCha20Poly1305::new_from_slice(key) else {
        return Err(SecretError::Internal(
            "invalid plugin secrets key".to_owned(),
        ));
    };
    cipher
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: value.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| SecretError::Internal("a secret could not be sealed".to_owned()))
}

/// Opens `ct` with `key`; `plugin\0name` must be the associated data it was sealed with.
fn open_value(
    key: &[u8; KEY_LEN],
    plugin_id: &str,
    name: &str,
    nonce: &[u8],
    ct: &[u8],
) -> Result<String, SecretError> {
    let aad = format!("{plugin_id}\0{name}");
    if nonce.len() != NONCE_LEN {
        return Err(SecretError::Internal(
            "a secret was sealed with a malformed nonce".to_owned(),
        ));
    }
    let Ok(cipher) = XChaCha20Poly1305::new_from_slice(key) else {
        return Err(SecretError::Internal(
            "invalid plugin secrets key".to_owned(),
        ));
    };
    let plain = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| SecretError::Internal("a secret cannot be decrypted".to_owned()))?;
    String::from_utf8(plain)
        .map_err(|_| SecretError::Internal("a secret is not valid UTF-8".to_owned()))
}

fn plaintext_items(parsed: &Value) -> BTreeMap<String, String> {
    let Some(items) = parsed.get("items").and_then(Value::as_object) else {
        // The previous Rust build wrote the map at the top level.
        return match serde_json::from_value::<BTreeMap<String, String>>(parsed.clone()) {
            Ok(map) => map,
            Err(_) => BTreeMap::new(),
        };
    };
    items
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
        .collect()
}

fn master_key(dir: &Path) -> ([u8; KEY_LEN], Protection) {
    if let Some(key) = env_key() {
        return (key, Protection::Environment);
    }
    let cache = &*KEY_CACHE;
    let dir_key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Ok(map) = cache.lock() {
        if let Some((key, protection)) = map.get(&dir_key) {
            return (*key, *protection);
        }
    }
    let created = os_key()
        .map(|k| (k, Protection::OsKeychain))
        .unwrap_or_else(|| (file_key(dir), Protection::KeyFile));
    if let Ok(mut map) = cache.lock() {
        map.insert(dir_key, created);
    }
    created
}

static KEY_CACHE: LazyLock<Mutex<BTreeMap<PathBuf, ([u8; KEY_LEN], Protection)>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn env_key() -> Option<[u8; KEY_LEN]> {
    let raw = std::env::var("ZN_PLUGIN_SECRETS_KEY").ok()?;
    let bytes = hex_decode(raw.trim())?;
    bytes.try_into().ok()
}

/// The master key from the operating system's credential store; created on first use. `None`
/// when the store is unavailable (no keyring on this system, or it refused the write).
#[cfg(all(not(test), any(target_os = "windows", target_os = "macos")))]
fn os_key() -> Option<[u8; KEY_LEN]> {
    use keyring::Entry;
    let entry = Entry::new(KEYRING_SERVICE, KEYRING_USER).ok()?;
    match entry.get_password() {
        Ok(raw) => {
            let bytes = hex_decode(raw.trim())?;
            bytes.try_into().ok()
        }
        Err(keyring::Error::NoEntry) => {
            let key = random_bytes::<KEY_LEN>().ok()?;
            entry.set_password(&hex_encode(&key)).ok()?;
            Some(key)
        }
        Err(err) => {
            log::warn!(
                "the operating system credential store is unavailable ({err}); plugin secrets use a \
                 key file only this user can read"
            );
            None
        }
    }
}

/// Tests and platforms without a native OS keyring backend (e.g. Linux, where `keyring` would
/// otherwise fall back to an ephemeral in-memory mock store) deterministically use the `0600`
/// `master.key` file (or `ZN_PLUGIN_SECRETS_KEY`).
#[cfg(any(test, not(any(target_os = "windows", target_os = "macos"))))]
fn os_key() -> Option<[u8; KEY_LEN]> {
    None
}

fn file_key(dir: &Path) -> [u8; KEY_LEN] {
    let path = dir.join("master.key");
    if let Ok(raw) = std::fs::read(&path) {
        if let Ok(key) = <[u8; KEY_LEN]>::try_from(raw.as_slice()) {
            return key;
        }
    }
    let key = random_bytes::<KEY_LEN>().unwrap_or_else(|_| {
        // No OS randomness: derive a per-process key, so this run still works and the next run
        // simply cannot open what this one sealed.
        let seed = format!("{:?}{:?}", std::time::SystemTime::now(), std::process::id());
        let mut key = [0u8; KEY_LEN];
        for (b, slot) in seed.bytes().zip(key.iter_mut()) {
            *slot = b;
        }
        key
    });
    if let Err(err) = std::fs::create_dir_all(dir) {
        log::warn!("cannot create {}: {err}", dir.display());
        return key;
    }
    let tmp = unique_tmp_path(&path, "key");
    if let Err(err) = write_owner_only_atomic(&path, &tmp, &key) {
        log::warn!("cannot persist {}: {err}", path.display());
    }
    key
}

fn unique_tmp_path(path: &Path, ext: &str) -> PathBuf {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_extension(format!("{ext}.{}.{seq}.tmp", std::process::id()))
}

/// Atomically writes `data` to `path` via `tmp`, creating `tmp` with mode `0o600` on Unix so
/// there is never a TOCTOU window where the file is group- or world-readable.
fn write_owner_only_atomic(path: &Path, tmp: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let _ = std::fs::remove_file(tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(tmp)?;
    let write_res = file.write_all(data).and_then(|_| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(tmp);
        return Err(err);
    }
    restrict_to_owner(tmp);
    if let Err(err) = std::fs::rename(tmp, path) {
        let _ = std::fs::remove_file(tmp);
        return Err(err);
    }
    Ok(())
}

/// Keeps a key file readable only by this user (mode 0600 on Unix; Windows uses the profile
/// folder's own access control).
fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    let _ = path;
}

fn random_bytes<const N: usize>() -> Result<[u8; N], SecretError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out)
        .map_err(|e| SecretError::Internal(format!("no OS randomness: {e}")))?;
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 0x0f), 16).unwrap_or('0'));
    }
    out
}

fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zinc-secrets-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn map_of(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn secrets_are_sealed_on_disk_and_round_trip() {
        let dir = temp_dir("sealed");
        let plugin = "net.demo@zinc.test";
        let written = map_of(&[("api.key", "s3cret-token"), ("other.key", "another")]);
        save(&dir, plugin, &written).unwrap();

        let raw = std::fs::read_to_string(file_for(&dir, plugin)).unwrap();
        assert!(
            !raw.contains("s3cret-token"),
            "a secret value must never be written in plain text: {raw}"
        );
        assert!(
            raw.contains("\"protection\""),
            "the file records its key source"
        );
        assert!(
            raw.contains("\"v\": 2"),
            "the file records its format version"
        );

        let loaded = load(&dir, plugin);
        assert_eq!(loaded, written, "every secret comes back unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_value_moved_to_another_plugin_or_name_does_not_open() {
        let dir = temp_dir("aad");
        let key = master_key(&dir).0;
        let key_a = plugin_key_from(&key, "a@zinc.test");
        let nonce = random_bytes::<NONCE_LEN>().unwrap();
        let ct = seal_value(&key_a, "a@zinc.test", "api.key", &nonce, "value").unwrap();

        assert_eq!(
            open_value(&key_a, "a@zinc.test", "api.key", &nonce, &ct).unwrap(),
            "value"
        );
        let key_b = plugin_key_from(&key, "b@zinc.test");
        assert!(
            open_value(&key_b, "a@zinc.test", "api.key", &nonce, &ct).is_err(),
            "another plugin's key must not open it"
        );
        assert!(
            open_value(&key_a, "a@zinc.test", "other.key", &nonce, &ct).is_err(),
            "another name must not open it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_file_is_read_and_resealed() {
        let dir = temp_dir("legacy");
        let plugin = "legacy@zinc.test";
        let path = file_for(&dir, plugin);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{\n  \"api.key\": \"plain-value\"\n}\n").unwrap();

        let loaded = load(&dir, plugin);
        assert_eq!(
            loaded.get("api.key").map(String::as_str),
            Some("plain-value")
        );

        save(&dir, plugin, &loaded).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains("plain-value"),
            "the next write seals the value"
        );
        assert_eq!(
            load(&dir, plugin).get("api.key").map(String::as_str),
            Some("plain-value")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_file_yields_no_secrets_instead_of_failing() {
        let dir = temp_dir("corrupt");
        let plugin = "corrupt@zinc.test";
        save(&dir, plugin, &map_of(&[("api.key", "value")])).unwrap();

        let mut parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(file_for(&dir, plugin)).unwrap())
                .unwrap();
        parsed["items"]["api.key"]["ct"] = json!("00ff");
        std::fs::write(file_for(&dir, plugin), parsed.to_string()).unwrap();
        assert!(
            load(&dir, plugin).is_empty(),
            "a tampered value is dropped, not trusted"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_limits_and_deletion_match_the_old_store() {
        assert!(check_name("api.key").is_ok());
        assert!(check_name("a_b:c-d").is_ok());
        assert!(check_name("api key").is_err(), "a space is not allowed");
        assert!(check_name("").is_err());
        assert!(check_name(&"a".repeat(129)).is_err());

        let current = map_of(&[("api.key", "v")]);
        assert!(check_write(&current, "api.key", "v").is_ok());
        assert_eq!(
            check_write(&current, "api.key", &"x".repeat(MAX_SECRET_BYTES + 1))
                .err()
                .map(|e| e.tag()),
            Some("limit-exceeded")
        );

        let full: BTreeMap<String, String> = (0..MAX_SECRETS)
            .map(|i| (format!("key.{i}"), String::new()))
            .collect();
        assert_eq!(
            check_write(&full, "one.more", "").err().map(|e| e.tag()),
            Some("limit-exceeded"),
            "at most 64 names per plugin"
        );

        let dir = temp_dir("delete");
        let plugin = "gone@zinc.test";
        save(&dir, plugin, &map_of(&[("api.key", "value")])).unwrap();
        assert!(file_for(&dir, plugin).is_file());
        delete_file(&dir, plugin).unwrap();
        assert!(
            !file_for(&dir, plugin).exists(),
            "uninstall deletes the secrets file"
        );
        assert!(
            delete_file(&dir, plugin).is_ok(),
            "deleting twice is not an error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hex_helpers_round_trip() {
        let bytes = [0x00u8, 0x0f, 0xa5, 0xff];
        assert_eq!(hex_encode(&bytes), "000fa5ff");
        assert_eq!(hex_decode("000fa5ff"), Some(bytes.to_vec()));
        assert_eq!(hex_decode("000fa5f"), None, "an odd length is not hex");
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn sealed_secrets_survive_fresh_reload_without_in_memory_cache() {
        let dir = temp_dir("reload");
        let plugin = "persist@zinc.test";
        let written = map_of(&[
            ("oauth.token", "tok_live_987654321"),
            ("api.key", "k-secret-value"),
        ]);
        save(&dir, plugin, &written).unwrap();

        let (key_before, prot_before) = master_key(&dir);
        if env_key().is_none() {
            assert_eq!(prot_before, Protection::KeyFile);
            assert!(
                dir.join("master.key").is_file(),
                "file-key backend must persist master.key on disk"
            );
        }

        // Simulate a fresh process restart by evicting this directory from the in-memory key cache.
        if let Ok(mut cache) = KEY_CACHE.lock() {
            cache.remove(&dir);
            if let Ok(canon) = std::fs::canonicalize(&dir) {
                cache.remove(&canon);
            }
        }

        let (key_after, prot_after) = master_key(&dir);
        assert_eq!(key_after, key_before, "reloaded master key must match");
        assert_eq!(prot_after, prot_before);

        let reloaded = load(&dir, plugin);
        assert_eq!(
            reloaded, written,
            "secrets must survive a fresh reload without being wiped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_file_and_sealed_store_are_created_with_0600_on_unix() {
        let dir = temp_dir("perms");
        let key_first = file_key(&dir);
        let key_second = file_key(&dir);
        assert_eq!(
            key_first, key_second,
            "file_key must reload the persisted master.key instead of regenerating"
        );

        let key_path = dir.join("master.key");
        assert!(key_path.is_file());

        let plugin = "perms@zinc.test";
        save(&dir, plugin, &map_of(&[("api.key", "secret")])).unwrap();
        let secrets_path = file_for(&dir, plugin);
        assert!(secrets_path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let key_mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                key_mode, 0o600,
                "master.key must be created with mode 0600, got {key_mode:o}"
            );
            let secrets_mode = std::fs::metadata(&secrets_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                secrets_mode, 0o600,
                "sealed secrets file must be created with mode 0600, got {secrets_mode:o}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fixture sealed by `chacha20poly1305 0.10.1` (`plugin_secrets::save`) with a deterministic
    /// 32-byte master key (`01..=20`). Must keep opening after AEAD crate upgrades so existing
    /// users' saved plugin secrets are never lost.
    #[test]
    fn opens_secrets_fixture_sealed_by_chacha20poly1305_0_10() {
        let dir = temp_dir("chacha-0-10-fixture");
        let master: [u8; KEY_LEN] = std::array::from_fn(|i| (i as u8) + 1);
        std::fs::write(dir.join("master.key"), master).unwrap();
        let plugin = "compat.fixture@zinc.test";
        let fixture_json = r#"{
  "v": 2,
  "protection": "key-file",
  "items": {
    "api.key": {
      "nonce": "cb69e663d3958de7e249a472f0c95ad9784a042f93730424",
      "ct": "c892f93749c8b86290dd0750131a551542e628c41b7a4d0e9be0a1429017550fcbb48182883a5b57"
    },
    "empty.val": {
      "nonce": "90b5d42e643c4a77afc39898cfc9c66793d1c1d21b7f4e80",
      "ct": "df7b41db09069a52e215e1769d14710a"
    },
    "unicode.token": {
      "nonce": "488254cd8944bebe720031be59fed35dda2c021531bac874",
      "ct": "dd63c76b97329f65bf77226faff48014603db9ddf302db501eda5f60c469e466b21e"
    }
  }
}"#;
        std::fs::write(file_for(&dir, plugin), fixture_json).unwrap();
        let loaded = load(&dir, plugin);
        assert_eq!(
            loaded,
            map_of(&[
                ("api.key", "sk-live-0123456789abcdef"),
                ("unicode.token", "héllo-世界-🔑"),
                ("empty.val", ""),
            ])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
