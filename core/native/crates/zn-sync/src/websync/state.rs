//! Sync mode and web-sync settings stored in `sync_state`.
//!
//! Exact Rust port of `core/src/websync/state.ts`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

/// `sync_state` key storing a human-readable storage quota exceeded warning (with manage URL).
pub const STORAGE_QUOTA_STATE_KEY: &str = "web_storage_quota_exceeded";

/// `sync_state` key naming the Zotero database that the local sync baselines were checked against.
/// Syncing with zotero.org clears it: its baselines name objects that database may never have had.
pub const ZOTERO_LOCAL_SOURCE_KEY: &str = "zotero_local_source";

/// Prefix of the `sync_state` keys that hold a linked file's stored path as of the last time this
/// library and zotero.org agreed on its item.
pub const LINK_PATH_PREFIX: &str = "web_link_path:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SyncModeName {
    #[default]
    #[serde(rename = "zotero-local")]
    ZoteroLocal,
    #[serde(rename = "zotero-org")]
    ZoteroOrg,
    #[serde(rename = "off")]
    Off,
}

impl SyncModeName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZoteroLocal => "zotero-local",
            Self::ZoteroOrg => "zotero-org",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for SyncModeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SyncModeName {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "zotero-local" => Ok(Self::ZoteroLocal),
            "zotero-org" => Ok(Self::ZoteroOrg),
            "off" => Ok(Self::Off),
            _ => Err(CoreError::InvalidInput(format!("unknown sync mode: {s}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FilesMode {
    #[default]
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "download")]
    Download,
    #[serde(rename = "sync")]
    Sync,
}

impl FilesMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Download => "download",
            Self::Sync => "sync",
        }
    }
}

impl fmt::Display for FilesMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FilesMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "download" => Ok(Self::Download),
            "sync" => Ok(Self::Sync),
            _ => Err(CoreError::InvalidInput(format!(
                "files must be off, download or sync"
            ))),
        }
    }
}

pub fn get_state(db: &dyn SqlBackend, name: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT value FROM sync_state WHERE name = ?",
        &[SqlValue::Text(name.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_str("value")).map(str::to_owned))
}

pub fn set_state(db: &dyn SqlBackend, name: &str, value: Option<&str>) -> CoreResult<()> {
    match value {
        None => {
            db.execute(
                "DELETE FROM sync_state WHERE name = ?",
                &[SqlValue::Text(name.to_owned())],
            )?;
        }
        Some(v) => {
            db.execute(
                "INSERT INTO sync_state(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                &[SqlValue::Text(name.to_owned()), SqlValue::Text(v.to_owned())],
            )?;
        }
    }
    Ok(())
}

/// Which route syncs this library: `"zotero-local"` (default), `"zotero-org"`, or `"off"`.
pub fn sync_mode(db: &dyn SqlBackend) -> CoreResult<SyncModeName> {
    match get_state(db, "mode")?.as_deref() {
        Some("zotero-org") => Ok(SyncModeName::ZoteroOrg),
        Some("off") => Ok(SyncModeName::Off),
        _ => Ok(SyncModeName::ZoteroLocal),
    }
}

pub fn set_sync_mode(db: &dyn SqlBackend, mode: SyncModeName) -> CoreResult<()> {
    set_state(db, "mode", Some(mode.as_str()))
}

pub fn set_sync_mode_str(db: &dyn SqlBackend, mode: &str) -> CoreResult<()> {
    let parsed: SyncModeName = mode.parse()?;
    set_sync_mode(db, parsed)
}

pub fn files_mode(db: &dyn SqlBackend) -> CoreResult<FilesMode> {
    match get_state(db, "files")?.as_deref() {
        Some("download") => Ok(FilesMode::Download),
        Some("sync") => Ok(FilesMode::Sync),
        _ => Ok(FilesMode::Off),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn sync_mode_defaults_and_switches() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert_eq!(sync_mode(&db).unwrap(), SyncModeName::ZoteroLocal);
        set_sync_mode(&db, SyncModeName::ZoteroOrg).unwrap();
        assert_eq!(sync_mode(&db).unwrap(), SyncModeName::ZoteroOrg);
        set_sync_mode(&db, SyncModeName::Off).unwrap();
        assert_eq!(sync_mode(&db).unwrap(), SyncModeName::Off);
        assert!(set_sync_mode_str(&db, "bogus").is_err());
    }

    #[test]
    fn state_set_get_delete_and_files_mode() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert_eq!(get_state(&db, "k").unwrap(), None);
        set_state(&db, "k", Some("v1")).unwrap();
        assert_eq!(get_state(&db, "k").unwrap().as_deref(), Some("v1"));
        set_state(&db, "k", Some("v2")).unwrap();
        assert_eq!(get_state(&db, "k").unwrap().as_deref(), Some("v2"));
        set_state(&db, "k", None).unwrap();
        assert_eq!(get_state(&db, "k").unwrap(), None);

        assert_eq!(files_mode(&db).unwrap(), FilesMode::Off);
        set_state(&db, "files", Some("download")).unwrap();
        assert_eq!(files_mode(&db).unwrap(), FilesMode::Download);
        set_state(&db, "files", Some("sync")).unwrap();
        assert_eq!(files_mode(&db).unwrap(), FilesMode::Sync);
    }
}
