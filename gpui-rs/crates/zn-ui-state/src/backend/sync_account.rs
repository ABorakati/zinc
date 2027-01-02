//! The zotero.org account this library syncs with: the API key, the account the key belongs
//! to, and the sync settings saved beside it.
//!
//! Ported from `gpui-ui/src/settings/defs/sync-org.tsx` (`AccountControl`), its
//! `features/websync/client.ts` (`setKey`, `switchAccount`, `removeKey`, `setOptions`) and
//! `core/src/websync/{keystore,service}.ts` (validation with `/keys/current`, the OS keychain).
//!
//! The key never goes into the library database, a log, a toast, or `sync-account.json`: it goes
//! to the system keychain (Windows Credential Manager, macOS Keychain). A Linux build with no
//! keychain library available offline keeps it in one file only this user can read, in the app's
//! settings folder. The browser edition keeps it in memory for the session only. The password of a
//! WebDAV server is kept the same way.
//!
//! `sync-account.json` holds the account name, what the key may do, and the sync settings; it
//! lives beside `prefs.json`:
//! - Windows: `%APPDATA%\zotero-next-gpui\sync-account.json`
//! - macOS: `$HOME/Library/Application Support/zotero-next-gpui/sync-account.json`
//! - Linux: `$XDG_CONFIG_HOME/zotero-next-gpui/sync-account.json` (or `$HOME/.config/...`)
//! (overridable with `ZN_SYNC_ACCOUNT`; `"off"` disables disk persistence).

use std::sync::{Arc, Mutex};

use gpui::Context;
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use serde::{Deserialize, Serialize};
use zn_sync::websync::service::forget_account;
use zn_sync::websync::state::{FilesMode, SyncModeName, get_state, set_sync_mode, sync_mode};
use zn_sync::websync::webdav::{folder_address, plain_message};

use crate::types::{SyncState, ToastKind};

use super::AppState;

/// Where a zotero.org API key is created.
pub const ZOTERO_KEYS_URL: &str = "https://www.zotero.org/settings/keys";
/// Zotero Web API v3. `ZN_ZOTERO_API` points a test at a loopback server (as in the old app).
pub const ZOTERO_API_BASE: &str = "https://api.zotero.org";

/// The name the key is filed under in the system keychain.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
const KEYCHAIN_SERVICE: &str = "zotero-next";
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
const KEYCHAIN_USER: &str = "zotero-api-key";
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
const KEYCHAIN_WEBDAV_USER: &str = "webdav-password";

/// What happens to attachment files while the account is linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncFilesMode {
    /// Attachment files stay on this computer.
    #[default]
    Off,
    /// Files on zotero.org are downloaded as needed; files here are never uploaded.
    Download,
    /// Files move both ways.
    Sync,
}

impl SyncFilesMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Download => "download",
            Self::Sync => "sync",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "download" => Self::Download,
            "sync" => Self::Sync,
            _ => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Don't sync files",
            Self::Download => "Download only",
            Self::Sync => "Download and upload",
        }
    }
}

impl From<SyncFilesMode> for FilesMode {
    fn from(mode: SyncFilesMode) -> Self {
        match mode {
            SyncFilesMode::Off => Self::Off,
            SyncFilesMode::Download => Self::Download,
            SyncFilesMode::Sync => Self::Sync,
        }
    }
}

/// Where the attachment files of My Library are kept. Group libraries always use zotero.org.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncFileStorage {
    #[default]
    Zotero,
    WebDav,
}

/// What the last check of the WebDAV server found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebDavCheck {
    #[default]
    NotChecked,
    Checking,
    Works,
    /// Everything works, but the server has no folder for the files yet; this is its address.
    FolderMissing(String),
    /// What went wrong, in plain words.
    Failed(String),
}

/// How an item changed on this computer and on zotero.org since the last sync is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncConflictChoice {
    /// Ask before picking a side.
    #[default]
    Ask,
    /// Keep what is on this computer.
    Local,
    /// Take what is on zotero.org.
    Remote,
    /// Keep both copies.
    Both,
}

impl SyncConflictChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Both => "both",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Self::Local,
            "remote" => Self::Remote,
            "both" => Self::Both,
            _ => Self::Ask,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Both => "Both",
        }
    }
}

/// Settings the person saved for the linked account; they survive a restart and stay when the
/// key is removed (only the link goes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ZoteroSyncSettings {
    /// Send changes made here to zotero.org (off keeps this library read-only).
    pub push: bool,
    /// What happens to attachment files.
    pub files: SyncFilesMode,
    /// Where those files are kept.
    pub file_storage: SyncFileStorage,
    /// The WebDAV server and the user name for it; the password is in the system keychain. They
    /// stay when zotero.org is chosen again.
    pub webdav_url: String,
    pub webdav_user: String,
    /// Sync when Zinc starts, when the person comes back to it, and every few minutes.
    pub automatically: bool,
    /// Index and sync full text, so search finds words inside PDFs on every computer.
    pub full_text: bool,
    /// How an item changed on both sides is resolved.
    pub conflicts: SyncConflictChoice,
}

impl Default for ZoteroSyncSettings {
    fn default() -> Self {
        Self {
            push: true,
            files: SyncFilesMode::Download,
            file_storage: SyncFileStorage::Zotero,
            webdav_url: String::new(),
            webdav_user: String::new(),
            automatically: true,
            full_text: true,
            conflicts: SyncConflictChoice::Ask,
        }
    }
}

/// What the linked account looks like right now: who the key belongs to, what it may do, and the
/// sync settings. Read it with [`AppState::zotero_sync_account`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZoteroSyncAccount {
    /// A key is saved on this computer.
    pub key_set: bool,
    /// The zotero.org account the key belongs to (0: none).
    pub user_id: i64,
    pub username: String,
    /// The key may send changes to zotero.org.
    pub can_write: bool,
    /// The key may move attachment files.
    pub files_access: bool,
    /// Group libraries the key may write to.
    pub writable_groups: usize,
    /// A key is being checked with zotero.org right now.
    pub busy: bool,
    /// A key of another account was entered; switching needs the person's confirmation.
    pub other_account: bool,
    /// What went wrong with the last attempt, in plain words.
    pub error: Option<String>,
    pub webdav_check: WebDavCheck,
    pub settings: ZoteroSyncSettings,
}

impl ZoteroSyncAccount {
    /// "Ada Lovelace (user 1234567)", or "unknown user" when zotero.org sent no name.
    pub fn account_label(&self) -> String {
        let unknown = zn_i18n::t(zn_i18n::MsgId::StateSyncUnknownUser);
        let name = if self.username.trim().is_empty() {
            unknown.as_str()
        } else {
            self.username.trim()
        };
        if self.user_id > 0 {
            let id_s = self.user_id.to_string();
            zn_i18n::tf(
                zn_i18n::MsgId::StateSyncAccountUser,
                &[
                    ("name", zn_i18n::Arg::Text(name)),
                    ("id", zn_i18n::Arg::Ltr(&id_s)),
                ],
            )
        } else {
            name.to_owned()
        }
    }

    /// What the person needs to know about the key's permissions, in plain words.
    pub fn permission_notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.key_set && !self.can_write {
            notes.push(zn_i18n::t(zn_i18n::MsgId::StateSyncKeyReadOnly).to_string());
        }
        // Files on a WebDAV server do not need the key's file access.
        if self.key_set
            && !self.files_access
            && self.settings.file_storage == SyncFileStorage::Zotero
        {
            notes.push(zn_i18n::t(zn_i18n::MsgId::StateSyncKeyNoFiles).to_string());
        }
        notes
    }
}

/// What zotero.org answered for an API key it accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZoteroAccountInfo {
    pub user_id: i64,
    pub username: String,
    pub can_write: bool,
    pub files_access: bool,
    pub writable_groups: usize,
}

/// Where the zotero.org API key is kept. Every call can fail (a locked keychain, a folder
/// without write access); the message is shown to the person as it is.
pub trait ZoteroKeyStore: Send + Sync {
    fn get(&self) -> Result<Option<String>, String>;
    fn set(&self, key: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

/// Keeps the key in memory: tests, the browser edition, and any platform without a keychain.
#[derive(Debug, Default)]
pub struct MemoryZoteroKeyStore {
    value: Mutex<Option<String>>,
}

impl MemoryZoteroKeyStore {
    pub fn new(value: Option<String>) -> Self {
        Self {
            value: Mutex::new(value),
        }
    }

    pub fn value(&self) -> Option<String> {
        self.value.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl ZoteroKeyStore for MemoryZoteroKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        Ok(self.value())
    }

    fn set(&self, key: &str) -> Result<(), String> {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.to_owned());
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

/// The system keychain on Windows and macOS: the key is stored by the operating system, never
/// by Zinc itself.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
#[derive(Debug)]
struct KeychainZoteroKeyStore {
    /// The name the secret is filed under.
    user: &'static str,
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
impl KeychainZoteroKeyStore {
    fn entry(&self) -> Result<keyring::Entry, String> {
        keyring::Entry::new(KEYCHAIN_SERVICE, self.user)
            .map_err(|e| format!("the system keychain is not available: {e}"))
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
impl ZoteroKeyStore for KeychainZoteroKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        match self.entry()?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("the system keychain could not be read: {e}")),
        }
    }

    fn set(&self, key: &str) -> Result<(), String> {
        self.entry()?
            .set_password(key)
            .map_err(|e| format!("the system keychain refused to save it: {e}"))
    }

    fn delete(&self) -> Result<(), String> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("the system keychain refused the change: {e}")),
        }
    }
}

/// A build without a keychain library keeps the key in one file only this user can read.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, not(any(target_os = "windows", target_os = "macos")))
))]
#[derive(Debug, Clone)]
struct FileZoteroKeyStore {
    path: std::path::PathBuf,
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, not(any(target_os = "windows", target_os = "macos")))
))]
impl ZoteroKeyStore for FileZoteroKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(raw) => {
                // Only a line break: a password can start or end with a space.
                let key = raw.trim_end_matches(['\r', '\n']);
                Ok((!key.is_empty()).then(|| key.to_owned()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("its file could not be read: {e}")),
        }
    }

    fn set(&self, key: &str) -> Result<(), String> {
        use std::io::Write as _;

        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("the settings folder could not be created: {e}"))?;
            }
        }
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("zotero-api-key");
        let tmp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
        let tmp_path = match self.path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => std::path::PathBuf::from(tmp_name),
        };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("its file could not be written: {e}"))?;
        let write_res = file.write_all(key.as_bytes()).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("its file could not be written: {e}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        }
        if let Err(e) = std::fs::rename(&tmp_path, &self.path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("its file could not be written: {e}"));
        }
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("its file could not be removed: {e}")),
        }
    }
}

/// The store this build keeps the key in: the system keychain where there is one.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
fn default_key_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(KeychainZoteroKeyStore { user: KEYCHAIN_USER })
}

/// The store this build keeps the WebDAV password in: the same as for the key.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
fn default_webdav_password_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(KeychainZoteroKeyStore { user: KEYCHAIN_WEBDAV_USER })
}

/// The store this build keeps the key in: a file only this user can read, because no keychain
/// library is available on this platform offline.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos"))
))]
fn default_key_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(FileZoteroKeyStore {
        path: zn_ui_theme::platform::app_config_dir().join("zotero-api-key"),
    })
}

/// The store this build keeps the WebDAV password in: the same as for the key.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos"))
))]
fn default_webdav_password_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(FileZoteroKeyStore {
        path: zn_ui_theme::platform::app_config_dir().join("webdav-password"),
    })
}

/// The store the browser edition keeps the key in: memory, for the session only.
#[cfg(target_arch = "wasm32")]
fn default_key_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(MemoryZoteroKeyStore::default())
}

#[cfg(target_arch = "wasm32")]
fn default_webdav_password_store() -> Arc<dyn ZoteroKeyStore> {
    Arc::new(MemoryZoteroKeyStore::default())
}

/// Why the key is not kept across restarts, when the store in use cannot keep it.
#[cfg(target_arch = "wasm32")]
pub fn key_storage_note() -> Option<String> {
    Some(zn_i18n::t(zn_i18n::MsgId::StateSyncKeyBrowserNote).to_string())
}

/// Why the key is not kept across restarts, when the store in use cannot keep it.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos")
))]
pub fn key_storage_note() -> Option<String> {
    None
}

/// Why the key is not kept across restarts, when the store in use cannot keep it.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos"))
))]
pub fn key_storage_note() -> Option<String> {
    Some(zn_i18n::t(zn_i18n::MsgId::StateSyncKeyFileNote).to_string())
}

/// What `sync-account.json` holds; it never holds the key.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedZoteroSyncAccount {
    user_id: i64,
    username: String,
    can_write: bool,
    files_access: bool,
    writable_groups: usize,
    settings: ZoteroSyncSettings,
}

/// Where `sync-account.json` lives. `ZN_SYNC_ACCOUNT="off"` turns saving off; another non-empty
/// value redirects it. The browser edition and the demo library save nothing.
#[cfg(target_arch = "wasm32")]
pub fn sync_account_path(_is_demo: bool) -> Option<std::path::PathBuf> {
    None
}

/// Where `sync-account.json` lives. `ZN_SYNC_ACCOUNT="off"` turns saving off; another non-empty
/// value redirects it. The demo library saves nothing.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_account_path(is_demo: bool) -> Option<std::path::PathBuf> {
    if let Ok(env) = std::env::var("ZN_SYNC_ACCOUNT") {
        let trimmed = env.trim();
        if trimmed == "off" {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(std::path::PathBuf::from(trimmed));
        }
    }
    if is_demo {
        return None;
    }
    Some(zn_ui_theme::platform::app_config_dir().join("sync-account.json"))
}

#[cfg(target_arch = "wasm32")]
fn load_saved_account(_path: Option<&std::path::Path>) -> Option<SavedZoteroSyncAccount> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn load_saved_account(path: Option<&std::path::Path>) -> Option<SavedZoteroSyncAccount> {
    let raw = std::fs::read_to_string(path?).ok()?;
    serde_json::from_str(&raw).ok()
}

/// The account link and its settings, plus the store the key lives in.
pub struct ZoteroSyncAccountState {
    account: ZoteroSyncAccount,
    key_store: Arc<dyn ZoteroKeyStore>,
    /// Read only when a sync or a check needs the password, never while Zinc starts.
    webdav_password_store: Arc<dyn ZoteroKeyStore>,
    /// Where the account and its settings are saved; `None` in the demo library, the browser
    /// edition, and when `ZN_SYNC_ACCOUNT=off`.
    path: Option<std::path::PathBuf>,
    /// Replaces the zotero.org API server (tests point it at a loopback server).
    pub(crate) api_base: Option<String>,
    /// A valid key that belongs to another account, waiting for the person to confirm the
    /// switch (it is never written anywhere).
    pending_key: Option<String>,
    /// Bumped on every key check, so a slow answer never overwrites a newer one.
    pending: u64,
    /// The same for the checks of the WebDAV server.
    webdav_pending: u64,
}

impl ZoteroSyncAccountState {
    pub(super) fn load(is_demo: bool) -> Self {
        let key_store = default_key_store();
        let path = sync_account_path(is_demo);
        let saved = load_saved_account(path.as_deref());
        // Skip the OS keychain lookup when no saved account exists (avoids synchronous
        // Credential Manager / Keychain latency on cold start).
        let key_set = saved.is_some()
            && matches!(key_store.get(), Ok(Some(key)) if !key.trim().is_empty());
        let mut account = ZoteroSyncAccount::default();
        if let Some(saved) = saved {
            account.settings = saved.settings;
            if key_set {
                account.user_id = saved.user_id;
                account.username = saved.username;
                account.can_write = saved.can_write;
                account.files_access = saved.files_access;
                account.writable_groups = saved.writable_groups;
            }
        }
        account.key_set = key_set;
        // Without a file for the address, the password must not replace the one of another library.
        let webdav_password_store = if path.is_some() {
            default_webdav_password_store()
        } else {
            Arc::new(MemoryZoteroKeyStore::default())
        };
        Self {
            account,
            key_store,
            webdav_password_store,
            path,
            api_base: None,
            pending_key: None,
            pending: 0,
            webdav_pending: 0,
        }
    }

    pub(crate) fn account(&self) -> &ZoteroSyncAccount {
        &self.account
    }

    pub(crate) fn set_key_store(&mut self, store: Arc<dyn ZoteroKeyStore>) {
        let key_set = matches!(store.get(), Ok(Some(key)) if !key.trim().is_empty());
        self.key_store = store;
        self.account.key_set = key_set;
        self.pending_key = None;
        if !key_set {
            self.forget_account();
        } else if self.account.user_id == 0 {
            // `load` ran against the default store, which had no key, so it left the account
            // unlinked; the new store has one, so the saved account name and permissions apply.
            if let Some(saved) = load_saved_account(self.path.as_deref()) {
                self.account.user_id = saved.user_id;
                self.account.username = saved.username;
                self.account.can_write = saved.can_write;
                self.account.files_access = saved.files_access;
                self.account.writable_groups = saved.writable_groups;
            }
        }
    }

    /// The saved key, or `None` when no key is stored.
    pub(crate) fn key(&self) -> Option<String> {
        self.key_store
            .get()
            .ok()
            .flatten()
            .filter(|key| !key.trim().is_empty())
    }

    /// The saved password of the WebDAV server, or `None` when none is stored.
    pub(crate) fn webdav_password(&self) -> Result<Option<String>, String> {
        self.webdav_password_store.get()
    }

    /// Drop the account name and what the key may do; the settings stay.
    fn forget_account(&mut self) {
        self.account.user_id = 0;
        self.account.username.clear();
        self.account.can_write = false;
        self.account.files_access = false;
        self.account.writable_groups = 0;
        self.account.other_account = false;
        self.pending_key = None;
    }

    /// Save the account and its settings (no-op where there is no file to save).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn save(&self) {}

    /// Save the account and its settings; a failed write is not worth a toast on every switch
    /// (the settings still apply for this session).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save(&self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        let saved = SavedZoteroSyncAccount {
            user_id: self.account.user_id,
            username: self.account.username.clone(),
            can_write: self.account.can_write,
            files_access: self.account.files_access,
            writable_groups: self.account.writable_groups,
            settings: self.account.settings.clone(),
        };
        let Ok(body) = serde_json::to_string_pretty(&saved) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, body).is_ok() && std::fs::rename(&temp, path).is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }
}

impl AppState {
    /// The zotero.org account this library is linked to: who the key belongs to, what it may do,
    /// and the sync settings. The sync engine reads the same values through this method.
    pub fn zotero_sync_account(&self) -> ZoteroSyncAccount {
        self.zotero_sync.account().clone()
    }

    /// The saved zotero.org API key, or `None` when no key is stored. The sync engine uses it;
    /// Settings shows the account name instead, never the key.
    pub fn zotero_api_key(&self) -> Option<String> {
        self.zotero_sync.key()
    }

    /// Where an API key is created (shown under the account control).
    pub fn zotero_keys_url(&self) -> &'static str {
        ZOTERO_KEYS_URL
    }

    /// Replaces the key store (tests keep the key in memory, so no real keychain is touched).
    #[doc(hidden)]
    pub fn set_zotero_key_store(&mut self, store: Arc<dyn ZoteroKeyStore>) {
        self.zotero_sync.set_key_store(store);
    }

    /// Replaces the zotero.org API server (tests point it at a loopback server).
    #[doc(hidden)]
    pub fn set_zotero_api_base(&mut self, base: impl Into<String>) {
        let base = base.into();
        let trimmed = base.trim();
        self.zotero_sync.api_base =
            (!trimmed.is_empty()).then(|| trimmed.trim_end_matches('/').to_owned());
    }

    /// Check `api_key` with `/keys/current`, keep it in the key store, and link this library to
    /// the account it belongs to. `switch` is the person's confirmation that a key of another
    /// account may replace the linked one (nothing in the library is deleted).
    pub fn connect_zotero_sync_account(
        &mut self,
        api_key: String,
        switch: bool,
        cx: &mut Context<Self>,
    ) {
        let key = api_key.trim().to_owned();
        if key.is_empty() {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::SettingsPasteZoteroKeyPh).to_string(),
                Some(zn_i18n::tf(zn_i18n::MsgId::ToastCreateKeyAtUrl, &[("url", zn_i18n::Arg::Ltr(ZOTERO_KEYS_URL))])),
                ToastKind::Error,
                cx,
            );
            return;
        }
        if self.zotero_sync.account.busy {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (key, switch);
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastZoteroSignInDesktopOnly).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use zn_http_fetch::UreqHttpBackend;

            self.zotero_sync.pending += 1;
            let token = self.zotero_sync.pending;
            self.zotero_sync.account.busy = true;
            self.zotero_sync.account.error = None;
            self.zotero_sync.account.other_account = false;
            self.zotero_sync.pending_key = None;
            cx.notify();

            let store = Arc::clone(&self.zotero_sync.key_store);
            let base = self.zotero_sync.api_base.clone();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let key_for_check = key.clone();
                let checked = cx
                    .background_executor()
                    .spawn(async move {
                        let http = UreqHttpBackend::zotero_api();
                        check_zotero_api_key(&http, base.as_deref(), &key_for_check)
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.finish_zotero_sync_connect(token, &key, checked, switch, store, cx);
                });
            })
            .detach();
        }
    }

    /// Switch this library to the account of the key that was refused (it belongs to another
    /// zotero.org user). Nothing in the library is deleted; changes not yet sent go to the new
    /// account as new items.
    pub fn switch_zotero_sync_account(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.zotero_sync.pending_key.take() else {
            return;
        };
        self.zotero_sync.account.other_account = false;
        self.zotero_sync.account.error = None;
        self.connect_zotero_sync_account(key, true, cx);
    }

    /// Remove the saved key: this library stops syncing with zotero.org. Nothing in the library
    /// is deleted, and the sync settings stay for the next account.
    pub fn remove_zotero_sync_account_key(&mut self, cx: &mut Context<Self>) {
        self.zotero_sync.pending += 1;
        match self.zotero_sync.key_store.delete() {
            Ok(()) => {
                self.zotero_sync.forget_account();
                self.zotero_sync.account.key_set = false;
                self.zotero_sync.account.busy = false;
                self.zotero_sync.account.error = None;
                self.zotero_sync.save();
                self.service_status.zotero_username = None;
                self.web_sync.problem = None;
                #[cfg(not(target_arch = "wasm32"))]
                let local_on = self.zotero_local_is_on();
                #[cfg(target_arch = "wasm32")]
                let local_on = false;
                if matches!(sync_mode(&*self.db), Ok(SyncModeName::ZoteroOrg)) {
                    let rest = if local_on { SyncModeName::ZoteroLocal } else { SyncModeName::Off };
                    let _ = set_sync_mode(&*self.db, rest);
                }
                if !local_on && matches!(self.sync_status, SyncState::Synced(_) | SyncState::Error(_))
                {
                    self.sync_status = SyncState::Idle;
                }
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastDisconnectedZoteroOrg).to_string(),
                    Some(zn_i18n::t(zn_i18n::MsgId::ToastApiKeyRemoved).to_string().to_owned()),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(message) => {
                self.zotero_sync.account.busy = false;
                self.zotero_sync.account.error = Some(message.clone());
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastApiKeyRemoveErr).to_string(),
                    Some(message),
                    ToastKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Turn "Send changes to zotero.org" on or off.
    pub fn set_zotero_sync_push(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.zotero_sync.account.settings.push == on {
            return;
        }
        self.zotero_sync.account.settings.push = on;
        self.zotero_sync.save();
        cx.notify();
    }

    /// Choose what happens to attachment files ("Don't sync files", "Download only",
    /// "Download and upload").
    pub fn set_zotero_sync_files(&mut self, mode: SyncFilesMode, cx: &mut Context<Self>) {
        if self.zotero_sync.account.settings.files == mode {
            return;
        }
        self.zotero_sync.account.settings.files = mode;
        self.zotero_sync.save();
        cx.notify();
    }

    /// Choose where the attachment files of My Library are kept.
    pub fn set_zotero_sync_file_storage(
        &mut self,
        storage: SyncFileStorage,
        cx: &mut Context<Self>,
    ) {
        if self.zotero_sync.account.settings.file_storage == storage {
            return;
        }
        self.zotero_sync.account.settings.file_storage = storage;
        self.zotero_sync.save();
        cx.notify();
    }

    /// Replaces the store of the WebDAV password (tests keep it in memory).
    #[doc(hidden)]
    pub fn set_webdav_password_store(&mut self, store: Arc<dyn ZoteroKeyStore>) {
        self.zotero_sync.webdav_password_store = store;
    }

    /// Save the WebDAV server and check that files can be kept there. An empty `password` keeps the
    /// saved one, but only for the same server and user: it is never sent anywhere else.
    pub fn save_webdav_server(
        &mut self,
        address: &str,
        user: &str,
        password: &str,
        cx: &mut Context<Self>,
    ) {
        match self.store_webdav_server(address, user, password) {
            Ok(()) => self.check_webdav_server(false, cx),
            Err(message) => {
                self.zotero_sync.webdav_pending += 1;
                self.zotero_sync.account.webdav_check = WebDavCheck::Failed(message);
                cx.notify();
            }
        }
    }

    /// True for the server and user that the saved password belongs to. A server is only ever saved
    /// together with a password, so this does not open the system's secret store.
    pub fn is_saved_webdav_server(&self, address: &str, user: &str) -> bool {
        let settings = &self.zotero_sync.account.settings;
        settings.webdav_user == user.trim()
            && folder_address(&settings.webdav_url)
                .is_ok_and(|saved| folder_address(address).is_ok_and(|folder| folder == saved))
    }

    fn store_webdav_server(
        &mut self,
        address: &str,
        user: &str,
        password: &str,
    ) -> Result<(), String> {
        let (address, user) = (address.trim(), user.trim());
        folder_address(address).map_err(|e| plain_message(&e))?;
        if user.is_empty() {
            return Err("enter the user name for the WebDAV server".to_owned());
        }
        if password.is_empty() {
            if !self.is_saved_webdav_server(address, user) || self.zotero_sync.webdav_password()?.is_none() {
                return Err("enter the password for the WebDAV server".to_owned());
            }
        } else {
            self.zotero_sync
                .webdav_password_store
                .set(password)
                .map_err(|e| format!("the password was not saved: {e}"))?;
        }
        let settings = &mut self.zotero_sync.account.settings;
        settings.webdav_url = address.to_owned();
        settings.webdav_user = user.to_owned();
        self.zotero_sync.save();
        Ok(())
    }

    /// Forget the WebDAV server and its password. Nothing changes on the server, and WebDAV stays
    /// chosen: otherwise the next sync would send the files to zotero.org.
    pub fn remove_webdav_server(&mut self, cx: &mut Context<Self>) {
        self.zotero_sync.webdav_pending += 1;
        self.zotero_sync.account.webdav_check = match self.zotero_sync.webdav_password_store.delete() {
            Ok(()) => {
                let settings = &mut self.zotero_sync.account.settings;
                settings.webdav_url.clear();
                settings.webdav_user.clear();
                self.zotero_sync.save();
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastWebDavRemoved).to_string(),
                    Some(zn_i18n::t(zn_i18n::MsgId::ToastWebDavPasswordDeleted).to_string().to_owned()),
                    ToastKind::Success,
                    cx,
                );
                WebDavCheck::NotChecked
            }
            Err(e) => WebDavCheck::Failed(format!("the password was not removed: {e}")),
        };
        cx.notify();
    }

    /// Create the folder that the last check did not find, then check again.
    pub fn create_webdav_folder(&mut self, cx: &mut Context<Self>) {
        self.check_webdav_server(true, cx);
    }

    #[cfg(target_arch = "wasm32")]
    fn check_webdav_server(&mut self, _create_folder: bool, cx: &mut Context<Self>) {
        self.zotero_sync.account.webdav_check =
            WebDavCheck::Failed("WebDAV is available in the desktop app".to_owned());
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_webdav_server(&mut self, create_folder: bool, cx: &mut Context<Self>) {
        use zn_http_fetch::UreqHttpBackend;
        use zn_sync::websync::webdav::{WebDavCheckError, WebDavStorage};

        self.zotero_sync.webdav_pending += 1;
        let token = self.zotero_sync.webdav_pending;
        let settings = &self.zotero_sync.account.settings;
        let storage = self.zotero_sync.webdav_password().and_then(|password| {
            WebDavStorage::new(
                &settings.webdav_url,
                &settings.webdav_user,
                &password.unwrap_or_default(),
            )
            .map_err(|e| plain_message(&e))
        });
        let storage = match storage {
            Ok(storage) => storage,
            Err(message) => {
                self.zotero_sync.account.webdav_check = WebDavCheck::Failed(message);
                cx.notify();
                return;
            }
        };
        self.zotero_sync.account.webdav_check = WebDavCheck::Checking;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let checked = cx
                .background_executor()
                .spawn(async move {
                    let http = UreqHttpBackend::zotero_api();
                    if create_folder {
                        storage.create_folder(&http)?;
                    }
                    storage.check(&http)
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                if token != st.zotero_sync.webdav_pending {
                    return;
                }
                st.zotero_sync.account.webdav_check = match checked {
                    Ok(()) => WebDavCheck::Works,
                    Err(WebDavCheckError::FolderMissing(folder)) => {
                        WebDavCheck::FolderMissing(folder)
                    }
                    Err(WebDavCheckError::Failed(message)) => WebDavCheck::Failed(message),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Turn "Sync automatically" on or off.
    pub fn set_zotero_sync_automatically(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.zotero_sync.account.settings.automatically == on {
            return;
        }
        self.zotero_sync.account.settings.automatically = on;
        self.web_sync.restart_schedule();
        self.zotero_sync.save();
        cx.notify();
    }

    /// Turn "Sync full text" on or off.
    pub fn set_zotero_sync_full_text(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.zotero_sync.account.settings.full_text == on {
            return;
        }
        self.zotero_sync.account.settings.full_text = on;
        self.zotero_sync.save();
        cx.notify();
    }

    /// Save how an item changed on both sides is resolved (Settings > Sync chooses it).
    pub fn set_zotero_sync_conflicts(
        &mut self,
        choice: SyncConflictChoice,
        cx: &mut Context<Self>,
    ) {
        if self.zotero_sync.account.settings.conflicts == choice {
            return;
        }
        self.zotero_sync.account.settings.conflicts = choice;
        self.zotero_sync.save();
        cx.notify();
    }

    /// Accept the answer of a key check, unless a newer check started meanwhile.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_zotero_sync_connect(
        &mut self,
        token: u64,
        key: &str,
        checked: Result<ZoteroAccountInfo, String>,
        switch: bool,
        store: Arc<dyn ZoteroKeyStore>,
        cx: &mut Context<Self>,
    ) {
        if token != self.zotero_sync.pending {
            return;
        }
        self.zotero_sync.account.busy = false;
        let info = match checked {
            Ok(info) => info,
            Err(message) => {
                self.zotero_sync.account.error = Some(message.clone());
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastConnectZoteroOrgErr).to_string(),
                    Some(message),
                    ToastKind::Error,
                    cx,
                );
                cx.notify();
                return;
            }
        };
        // The library remembers its account too: the key may have been removed since, or this library
        // was last used with another account than the one before it.
        let library = get_state(&*self.db, "web_bound_user_id").ok().flatten().and_then(|id| id.trim().parse().ok());
        let other = [Some(self.zotero_sync.account.user_id), library]
            .into_iter()
            .flatten()
            .find(|&id: &i64| id != 0 && id != info.user_id);
        if let Some(bound) = other.filter(|_| !switch) {
            self.zotero_sync.account.error = Some(format!(
                "This library is linked to zotero.org user {bound}, and that API key belongs to user {}. Switching accounts takes one more step: nothing in the library is deleted.",
                info.user_id
            ));
            self.zotero_sync.account.other_account = true;
            self.zotero_sync.pending_key = Some(key.to_owned());
            cx.notify();
            return;
        }
        let switched = other.is_some();
        let saved = if switched && self.web_sync.is_running() {
            Err("Zinc is syncing. Try again when it has finished.".to_owned())
        } else {
            store.set(key).and_then(|()| match library.filter(|&id| id != info.user_id) {
                Some(_) => forget_account(&*self.db).map_err(|e| e.to_string()),
                None => Ok(()),
            })
        };
        if let Err(message) = saved {
            let message = format!("The key was not saved: {message}");
            self.zotero_sync.account.error = Some(message.clone());
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSaveApiKeyErr).to_string(),
                Some(message),
                ToastKind::Error,
                cx,
            );
            cx.notify();
            return;
        }
        self.zotero_sync.account.key_set = true;
        self.zotero_sync.account.user_id = info.user_id;
        self.zotero_sync.account.username = info.username;
        self.zotero_sync.account.can_write = info.can_write;
        self.zotero_sync.account.files_access = info.files_access;
        self.zotero_sync.account.writable_groups = info.writable_groups;
        self.zotero_sync.account.error = None;
        self.zotero_sync.account.other_account = false;
        self.zotero_sync.pending_key = None;
        self.zotero_sync.save();
        self.web_sync.restart_schedule();
        self.web_sync.problem = None;
        let _ = set_sync_mode(&*self.db, SyncModeName::ZoteroOrg);
        self.service_status.zotero_username = (!self.zotero_sync.account.username.trim().is_empty())
            .then(|| self.zotero_sync.account.username.clone());
        let label = self.zotero_sync.account.account_label();
        let connected_msg = zn_i18n::tf(
            zn_i18n::MsgId::StateSyncConnectedAs,
            &[("label", zn_i18n::Arg::Text(&label))],
        );
        self.sync_status = SyncState::Synced(connected_msg.clone());
        if switched {
            let note = zn_i18n::t(zn_i18n::MsgId::ToastSwitchedAccountNote).to_string();
            self.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastSwitchedAccount, &[("label", zn_i18n::Arg::Text(&label))]),
                Some(note),
                ToastKind::Success,
                cx,
            );
        } else {
            let note = zn_i18n::t(zn_i18n::MsgId::ToastConnectedAccountNote).to_string();
            self.toast(
                connected_msg,
                Some(note),
                ToastKind::Success,
                cx,
            );
        }
        cx.notify();
    }
}

/// The answer of `/keys/current` (Zotero Web API v3).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Deserialize)]
struct KeysCurrentResponse {
    #[serde(rename = "userID", alias = "userId", alias = "user_id", default)]
    user_id: Option<i64>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    access: Option<KeysCurrentAccess>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Deserialize)]
struct KeysCurrentAccess {
    #[serde(default)]
    user: Option<KeyPermission>,
    #[serde(default)]
    groups: Option<std::collections::BTreeMap<String, KeyPermission>>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Deserialize)]
struct KeyPermission {
    #[serde(default)]
    write: Option<bool>,
    #[serde(default)]
    files: Option<bool>,
}

/// The zotero.org API server a key check talks to: the test override, then `ZN_ZOTERO_API`,
/// then zotero.org itself.
#[cfg(not(target_arch = "wasm32"))]
fn zotero_api_base(override_base: Option<&str>) -> String {
    let base = override_base
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("ZN_ZOTERO_API")
                .ok()
                .map(|base| base.trim().to_owned())
                .filter(|base| !base.is_empty())
        })
        .unwrap_or_else(|| ZOTERO_API_BASE.to_owned());
    base.trim_end_matches('/').to_owned()
}

/// Check an API key with `/keys/current`: who it belongs to and what it may do. The message is
/// the one the person sees, in plain words; it never repeats the key.
#[cfg(not(target_arch = "wasm32"))]
fn check_zotero_api_key(
    http: &impl zn_base::traits::HttpBackend,
    base: Option<&str>,
    key: &str,
) -> Result<ZoteroAccountInfo, String> {
    use zn_base::traits::HttpRequest;

    let request = HttpRequest {
        method: "GET".to_owned(),
        url: format!("{}/keys/current", zotero_api_base(base)),
        headers: std::collections::BTreeMap::from([
            ("Zotero-API-Key".to_owned(), key.to_owned()),
            ("Zotero-API-Version".to_owned(), "3".to_owned()),
        ]),
        body: None,
        timeout_ms: Some(20_000),
    };
    let response = http
        .send(request)
        .map_err(|e| format!("could not reach zotero.org: {e}"))?;
    match response.status {
        200..=299 => {}
        401 | 403 | 404 => return Err("zotero.org rejected that API key".to_owned()),
        status => return Err(format!("zotero.org answered {status}")),
    }
    let info: KeysCurrentResponse = serde_json::from_slice(&response.body)
        .map_err(|e| format!("zotero.org sent an answer Zinc cannot read: {e}"))?;
    let user_id = info.user_id.unwrap_or(0);
    if user_id <= 0 {
        return Err("that API key has no user library".to_owned());
    }
    let user = info.access.as_ref().and_then(|access| access.user.as_ref());
    let can_write = user.and_then(|user| user.write).unwrap_or(false);
    let files_access = user.and_then(|user| user.files).unwrap_or(false);
    let writable_groups = info
        .access
        .as_ref()
        .and_then(|access| access.groups.as_ref())
        .map(|groups| {
            groups
                .values()
                .filter(|group| group.write == Some(true))
                .count()
        })
        .unwrap_or(0);
    Ok(ZoteroAccountInfo {
        user_id,
        username: info.username.unwrap_or_default(),
        can_write,
        files_access,
        writable_groups,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_mode_and_conflict_choice_round_trip() {
        for mode in [
            SyncFilesMode::Off,
            SyncFilesMode::Download,
            SyncFilesMode::Sync,
        ] {
            assert_eq!(SyncFilesMode::from_str(mode.as_str()), mode);
        }
        for choice in [
            SyncConflictChoice::Ask,
            SyncConflictChoice::Local,
            SyncConflictChoice::Remote,
            SyncConflictChoice::Both,
        ] {
            assert_eq!(SyncConflictChoice::from_str(choice.as_str()), choice);
        }
        assert_eq!(SyncFilesMode::from_str("nonsense"), SyncFilesMode::Off);
        assert_eq!(SyncConflictChoice::from_str(""), SyncConflictChoice::Ask);
    }

    #[test]
    fn sync_settings_default_matches_zotero() {
        let settings = ZoteroSyncSettings::default();
        assert!(settings.push, "changes are sent unless turned off");
        assert_eq!(
            settings.files,
            SyncFilesMode::Download,
            "files are downloaded as needed, as Zotero does"
        );
        assert_eq!(settings.file_storage, SyncFileStorage::Zotero);
        assert!(settings.automatically);
        assert!(settings.full_text);
        assert_eq!(settings.conflicts, SyncConflictChoice::Ask);
    }

    #[test]
    fn account_label_and_permission_notes_are_plain_words() {
        let mut account = ZoteroSyncAccount {
            key_set: true,
            user_id: 42,
            username: "Ada Lovelace".to_owned(),
            can_write: false,
            files_access: false,
            ..Default::default()
        };
        assert_eq!(account.account_label(), "Ada Lovelace (user 42)");
        assert_eq!(
            account.permission_notes(),
            [
                "This key can only read the library; sending changes needs write access.",
                "This key has no file access; attachment files cannot be synced.",
            ]
        );
        account.can_write = true;
        account.settings.file_storage = SyncFileStorage::WebDav;
        assert!(account.permission_notes().is_empty(), "WebDAV needs no file access");
        account.settings.file_storage = SyncFileStorage::Zotero;
        account.files_access = true;
        assert!(account.permission_notes().is_empty());
        account.username.clear();
        assert_eq!(account.account_label(), "unknown user (user 42)");
        assert!(ZoteroSyncAccount::default().permission_notes().is_empty());
    }

    #[test]
    fn memory_store_keeps_and_forgets_the_key() {
        let store = MemoryZoteroKeyStore::new(None);
        assert_eq!(store.get().unwrap(), None);
        store.set("secret-key").unwrap();
        assert_eq!(store.get().unwrap().as_deref(), Some("secret-key"));
        store.delete().unwrap();
        assert_eq!(store.get().unwrap(), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_store_saves_with_owner_only_permissions_and_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "zinc-sync-key-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("nested").join("zotero-api-key");
        let store = FileZoteroKeyStore { path: path.clone() };

        assert_eq!(store.get().unwrap(), None);
        store.set(" password ").unwrap();
        assert_eq!(store.get().unwrap().as_deref(), Some(" password "));
        store.set("zotero-secret-key-1").unwrap();
        assert_eq!(store.get().unwrap().as_deref(), Some("zotero-secret-key-1"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "saved API key file must be mode 0600, got {mode:o}"
            );
        }

        // Overwriting replaces atomically and preserves 0600 permissions.
        store.set("zotero-secret-key-2").unwrap();
        assert_eq!(store.get().unwrap().as_deref(), Some("zotero-secret-key-2"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "overwritten API key file must stay mode 0600, got {mode:o}"
            );
        }

        // No stray temp files left behind.
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["zotero-api-key".to_owned()]);

        store.delete().unwrap();
        assert_eq!(store.get().unwrap(), None);
        store.delete().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
