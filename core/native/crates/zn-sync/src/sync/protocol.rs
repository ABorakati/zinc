//! Bidirectional local Zotero sync protocol & traits (`core/src/sync/protocol.ts`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};

use crate::zotero_db::reader::KnownKeys;

pub type ZoteroJson = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntityType {
    Item,
    Collection,
    Annotation,
}

impl EntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Collection => "collection",
            Self::Annotation => "annotation",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "item" => Some(Self::Item),
            "collection" => Some(Self::Collection),
            "annotation" => Some(Self::Annotation),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WriteOp {
    Upsert,
    Trash,
    Restore,
    Erase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroWriteFile {
    pub path: String,
    pub filename: String,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroWrite {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub op: WriteOp,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ZoteroJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ZoteroWriteFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
}

/// Error text of a write refused because Zotero's object changed after the baseline.
pub const BASELINE_CHANGED: &str = "changed in Zotero since the last sync";

pub const ZOTERO_LOCKED_MESSAGE: &str = "Zotero is running; zotero.sqlite is locked";

pub fn zotero_locked_error() -> CoreError {
    CoreError::http_code(423, "ZOTERO_LOCKED", ZOTERO_LOCKED_MESSAGE)
}

pub fn is_zotero_locked_error(err: &CoreError) -> bool {
    match err {
        CoreError::Http { code, message, .. } => {
            code.as_deref() == Some("ZOTERO_LOCKED") || message == ZOTERO_LOCKED_MESSAGE
        }
        _ => err.to_string().contains(ZOTERO_LOCKED_MESSAGE),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroWriteResult {
    pub key: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroApplyOutput {
    pub backup_path: String,
    pub results: Vec<ZoteroWriteResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroUpsert {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
    pub data: ZoteroJson,
    pub date_modified: String,
    /// For an object with changes that Zotero has not sent: what it last got from or sent to zotero.org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<ZoteroJson>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroDelete {
    #[serde(rename = "type")]
    pub entity_type: EntityType,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroChanges {
    pub at: String,
    pub upserts: Vec<ZoteroUpsert>,
    pub deletes: Vec<ZoteroDelete>,
    /// Keys the caller knows that Zotero's library no longer has and its delete log does not list
    /// (Zotero clears the log once zotero.org has the deletions). `None` when this read, of a copy
    /// made while Zotero runs, cannot tell.
    #[serde(default)]
    pub missing: Option<Vec<ZoteroDelete>>,
    /// Zotero's `localUserKey`: tells one Zotero database from another.
    #[serde(default)]
    pub database: String,
    /// The zotero.org user that Zotero syncs with.
    #[serde(default)]
    pub account: Option<i64>,
}

/// Writes into a CLOSED Zotero library.
pub trait ZoteroWriter {
    fn can_write(&self) -> CoreResult<bool>;
    fn apply(&self, writes: &[ZoteroWrite]) -> CoreResult<ZoteroApplyOutput>;
}

/// Reads Zotero's library (directly when closed, from a snapshot copy when running).
pub trait ZoteroReader {
    /// `known` names objects the caller has seen in Zotero, so that erased ones can be found.
    fn changes_since_with_known(
        &self,
        since: Option<&str>,
        known: Option<&KnownKeys>,
    ) -> CoreResult<ZoteroChanges>;

    fn changes_since(&self, since: Option<&str>) -> CoreResult<ZoteroChanges> {
        self.changes_since_with_known(since, None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZoteroAppState {
    Closed,
    Running,
    Missing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub enabled: bool,
    pub zotero: ZoteroAppState,
    pub data_dir: String,
    pub pending: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_push_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub conflicts: i64,
}
