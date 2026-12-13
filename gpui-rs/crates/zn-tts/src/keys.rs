//! API keys for online voices: kept in the system keychain on macOS and Windows, never in
//! Zinc's settings file. Linux builds have no keychain library yet and keep them in one file
//! only the current user can read, as Zinc does for the zotero.org key.

use std::path::Path;

use crate::ProviderKind;

#[cfg(any(target_os = "macos", target_os = "windows"))]
const SERVICE: &str = "zinc-read-aloud";

/// The saved key for `kind`, if any. `dir` is Zinc's data folder (used only where there is
/// no keychain).
pub fn load(kind: ProviderKind, dir: Option<&Path>) -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = dir;
        let entry = keyring::Entry::new(SERVICE, kind.id()).ok()?;
        match entry.get_password() {
            Ok(v) if !v.trim().is_empty() => Some(v),
            Ok(_) | Err(keyring::Error::NoEntry) => None,
            Err(e) => {
                log::warn!("read aloud: the keychain could not be read: {e}");
                None
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let map = file::read(dir?);
        map.get(kind.id()).cloned().filter(|v| !v.trim().is_empty())
    }
}

/// Save (or, when `key` is empty, forget) the key for `kind`.
pub fn save(kind: ProviderKind, key: &str, dir: Option<&Path>) -> Result<(), String> {
    let key = key.trim();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = dir;
        let entry = keyring::Entry::new(SERVICE, kind.id())
            .map_err(|e| format!("The system keychain is not available: {e}"))?;
        if key.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(format!("The system keychain refused the change: {e}")),
            }
        } else {
            entry
                .set_password(key)
                .map_err(|e| format!("The system keychain refused the key: {e}"))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let dir = dir.ok_or_else(|| "There is no folder to keep the key in.".to_owned())?;
        let mut map = file::read(dir);
        if key.is_empty() {
            map.remove(kind.id());
        } else {
            map.insert(kind.id().to_owned(), key.to_owned());
        }
        file::write(dir, &map)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod file {
    use std::collections::BTreeMap;
    use std::path::Path;

    const NAME: &str = "read-aloud-keys.json";

    pub(super) fn read(dir: &Path) -> BTreeMap<String, String> {
        std::fs::read(dir.join(NAME))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub(super) fn write(dir: &Path, map: &BTreeMap<String, String>) -> Result<(), String> {
        let path = dir.join(NAME);
        let raw = serde_json::to_vec_pretty(map).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| format!("The key could not be saved: {e}"))?;
        std::fs::write(&path, raw).map_err(|e| format!("The key could not be saved: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("The key file could not be protected: {e}"))?;
        }
        Ok(())
    }
}
