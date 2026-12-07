//! Fulltext engine host: protocol types (`proto.ts`), body handle store (`bodies.ts`),
//! institutional presets & validation (`institutions.ts`), settings/config (`config.ts`),
//! item snapshots (`items.ts`), and the sans-IO `Runner` (`host.ts`).
//!
//! All subcomponents are `wasm32-unknown-unknown` clean over `SqlBackend`, `FsBackend`,
//! `HttpBackend`, and `Clock`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use zn_db::db::attachments::{pick_primary, resolve_stored_path_with_base};
use zn_db::db::libraries::{USER_LIBRARY, get_library};
use zn_base::error::CoreResult;
use crate::fulltext::http::{
    ForeignCookie, HttpClient, INSPECT_TEXT_MAX, OpError, RequestCtx, Sink,
};
use crate::fulltext::login::{
    BrowserBridge, BrowserLoadRequest, LoginController, LoginEnv,
};
use crate::fulltext::wasm::WasmHost;
use zn_base::traits::{Clock, FsBackend, HttpBackend, SqlBackend, SqlValue};

// ============================================================================
// proto.ts
// ============================================================================

pub type RunId = u64;
pub type ItemId = u64;
pub type OpId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyRef {
    pub handle: u64,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemLibrary {
    pub id: i64,
    pub kind: String,
    pub files_editable: bool,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFields {
    pub doi: String,
    pub pmid: String,
    pub pmcid: String,
    pub url: String,
    pub archive_id: String,
    pub extra: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BestAttachment {
    pub kind: String,
    pub exists: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSnapshot {
    pub item: ItemId,
    pub key: String,
    pub library: ItemLibrary,
    pub regular: bool,
    pub feed: bool,
    pub item_type: String,
    pub title: String,
    pub fields: ItemFields,
    pub pdf_attachments: usize,
    pub best_attachment: BestAttachment,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Configure {
        protocol: u32,
        config: EngineConfig,
        persisted: Persisted,
        seed: u64,
    },
    StartRun {
        run: RunId,
        mode: String,
        interactive: bool,
        items: Vec<ItemSnapshot>,
        resume: Vec<Value>,
    },
    CancelRun {
        run: RunId,
    },
    CancelItem {
        run: RunId,
        item: ItemId,
    },
    UserAction {
        run: RunId,
        kind: String,
    },
    DumpState,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpErrKind {
    Timeout,
    Network,
    Cancelled,
    TooLarge,
    Tls,
    Unsupported,
    Offline,
    AlreadyHasPdf,
    NotEditable,
    ParentGone,
    Io,
    Internal,
}

impl OpErrKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Cancelled => "cancelled",
            Self::TooLarge => "too_large",
            Self::Tls => "tls",
            Self::Unsupported => "unsupported",
            Self::Offline => "offline",
            Self::AlreadyHasPdf => "already_has_pdf",
            Self::NotEditable => "not_editable",
            Self::ParentGone => "parent_gone",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpErr {
    pub kind: OpErrKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionMsg {
    pub op: OpId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<OpErr>,
}

impl CompletionMsg {
    pub fn ok(op: OpId, val: Value) -> Self {
        Self {
            op,
            ok: Some(val),
            err: None,
        }
    }

    pub fn err(op: OpId, err: OpErr) -> Self {
        Self {
            op,
            ok: None,
            err: Some(err),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepIn {
    pub now: u64,
    pub wall: u64,
    pub commands: Vec<Command>,
    pub completions: Vec<CompletionMsg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpReq {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub ua: String,
    pub timeout_ms: u64,
    pub follow_redirects: bool,
    pub max_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressAction {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l10n: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressRow {
    pub state: String,
    pub l10n: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<ProgressAction>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirector_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ezproxy_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libkey_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Saved {
        route: String,
        source: String,
        version: String,
        url: String,
        attachment_key: String,
    },
    Skipped {
        reason: String,
    },
    NoIdentifier,
    NotFound {
        reason: String,
    },
    NotEntitled {
        #[serde(default)]
        handoff: Handoff,
    },
    NeedsUser {
        why: String,
        #[serde(default)]
        handoff: Handoff,
    },
    Blocked {
        host: String,
        #[serde(default)]
        handoff: Handoff,
    },
    Deferred {
        cap: String,
    },
    Halted {
        #[serde(default)]
        handoff: Handoff,
    },
    Cancelled {
        by: String,
    },
    Failed {
        code: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemReport {
    pub item: ItemId,
    pub key: String,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub run: RunId,
    #[serde(default)]
    pub counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub items: Vec<ItemReport>,
    #[serde(default)]
    pub ledger: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_restarts: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePdfReq {
    pub item: ItemId,
    pub body: BodyRef,
    #[serde(default)]
    pub trim_prefix: usize,
    pub version: String,
    pub url_to_store: String,
    pub route: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpEffect {
    pub op: OpId,
    pub run: RunId,
    pub item: ItemId,
    pub route: String,
    #[serde(default)]
    pub barrier: Option<bool>,
    pub req: HttpReq,
    pub retain: String,
    pub inspect: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserLoadEffect {
    pub op: OpId,
    pub run: RunId,
    pub item: ItemId,
    pub route: String,
    #[serde(default)]
    pub barrier: Option<bool>,
    pub req: Value,
    pub inspect: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginWindowEffect {
    pub op: OpId,
    pub run: RunId,
    #[serde(default)]
    pub item: Option<ItemId>,
    pub req: LoginReq,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginUpdateEffect {
    pub op: OpId,
    pub waiting: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunTranslatorsEffect {
    pub op: OpId,
    pub run: RunId,
    pub item: ItemId,
    pub page: BodyRef,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoteroOaEffect {
    pub op: OpId,
    pub run: RunId,
    pub item: ItemId,
    pub doi: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavePdfEffect {
    pub op: OpId,
    pub run: RunId,
    pub item: ItemId,
    pub req: SavePdfReq,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfirmEffect {
    pub op: OpId,
    pub run: RunId,
    pub req: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEffect {
    pub run: RunId,
    pub item: ItemId,
    pub row: ProgressRow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistEffect {
    pub key: String,
    pub value: Value,
    #[serde(default)]
    pub flush: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFinishedEffect {
    pub run: RunId,
    pub report: RunReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEffect {
    pub level: String,
    pub msg: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceEffect {
    pub run: RunId,
    pub item: ItemId,
    pub ev: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Http(HttpEffect),
    BrowserLoad(BrowserLoadEffect),
    LoginWindow(LoginWindowEffect),
    LoginUpdate(LoginUpdateEffect),
    RunTranslators(RunTranslatorsEffect),
    ZoteroOa(ZoteroOaEffect),
    SavePdf(SavePdfEffect),
    Confirm(ConfirmEffect),
    Cancel { op: OpId },
    Release { handle: u64 },
    Progress(ProgressEffect),
    Persist(PersistEffect),
    RunFinished(RunFinishedEffect),
    Log(LogEffect),
    Trace(TraceEffect),
    Unknown { kind: String, op: Option<OpId> },
}

impl Effect {
    pub fn from_value(v: Value) -> Result<Self, serde_json::Error> {
        let kind = v
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match kind.as_str() {
            "http" => Ok(Self::Http(serde_json::from_value(v)?)),
            "browser_load" => Ok(Self::BrowserLoad(serde_json::from_value(v)?)),
            "login_window" => Ok(Self::LoginWindow(serde_json::from_value(v)?)),
            "login_update" => Ok(Self::LoginUpdate(serde_json::from_value(v)?)),
            "run_translators" => Ok(Self::RunTranslators(serde_json::from_value(v)?)),
            "zotero_oa" => Ok(Self::ZoteroOa(serde_json::from_value(v)?)),
            "save_pdf" => Ok(Self::SavePdf(serde_json::from_value(v)?)),
            "confirm" => Ok(Self::Confirm(serde_json::from_value(v)?)),
            "cancel" => {
                let op = v.get("op").and_then(Value::as_u64).unwrap_or(0);
                Ok(Self::Cancel { op })
            }
            "release" => {
                let handle = v.get("handle").and_then(Value::as_u64).unwrap_or(0);
                Ok(Self::Release { handle })
            }
            "progress" => Ok(Self::Progress(serde_json::from_value(v)?)),
            "persist" => Ok(Self::Persist(serde_json::from_value(v)?)),
            "run_finished" => Ok(Self::RunFinished(serde_json::from_value(v)?)),
            "log" => Ok(Self::Log(serde_json::from_value(v)?)),
            "trace" => Ok(Self::Trace(serde_json::from_value(v)?)),
            _ => {
                let op = v.get("op").and_then(Value::as_u64);
                Ok(Self::Unknown { kind, op })
            }
        }
    }
}

impl<'de> Deserialize<'de> for Effect {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Effect::from_value(v).map_err(serde::de::Error::custom)
    }
}

impl Serialize for Effect {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut val = match self {
            Self::Http(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::BrowserLoad(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::LoginWindow(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::LoginUpdate(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::RunTranslators(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::ZoteroOa(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::SavePdf(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Confirm(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Cancel { op } => serde_json::json!({ "op": op }),
            Self::Release { handle } => serde_json::json!({ "handle": handle }),
            Self::Progress(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Persist(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::RunFinished(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Log(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Trace(e) => serde_json::to_value(e).map_err(serde::ser::Error::custom)?,
            Self::Unknown { kind, op } => {
                let mut m = Map::new();
                m.insert("type".to_owned(), Value::String(kind.clone()));
                if let Some(o) = op {
                    m.insert("op".to_owned(), Value::Number((*o).into()));
                }
                Value::Object(m)
            }
        };
        let type_name = match self {
            Self::Http(_) => "http",
            Self::BrowserLoad(_) => "browser_load",
            Self::LoginWindow(_) => "login_window",
            Self::LoginUpdate(_) => "login_update",
            Self::RunTranslators(_) => "run_translators",
            Self::ZoteroOa(_) => "zotero_oa",
            Self::SavePdf(_) => "save_pdf",
            Self::Confirm(_) => "confirm",
            Self::Cancel { .. } => "cancel",
            Self::Release { .. } => "release",
            Self::Progress(_) => "progress",
            Self::Persist(_) => "persist",
            Self::RunFinished(_) => "run_finished",
            Self::Log(_) => "log",
            Self::Trace(_) => "trace",
            Self::Unknown { kind, .. } => kind.as_str(),
        };
        if let Some(obj) = val.as_object_mut() {
            obj.insert("type".to_owned(), Value::String(type_name.to_owned()));
        }
        val.serialize(serializer)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepOut {
    #[serde(default)]
    pub effects: Vec<Effect>,
    #[serde(default)]
    pub next_timer: Option<u64>,
    #[serde(default)]
    pub more: bool,
    #[serde(default)]
    pub ignored: Vec<OpId>,
    #[serde(default)]
    pub stats: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Persisted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halts: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ezproxy: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alma: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectResp {
    pub status: u16,
    pub final_url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body_len: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_len: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectMeta {
    pub spec: Value,
    pub resp: InspectResp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginState {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginResult {
    Landed,
    Pdf,
    ClosedByUser,
    Handoff,
    Timeout,
    CaBlocked,
}

impl LoginResult {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Landed => "landed",
            Self::Pdf => "pdf",
            Self::ClosedByUser => "closed_by_user",
            Self::Handoff => "handoff",
            Self::Timeout => "timeout",
            Self::CaBlocked => "ca_blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginReq {
    pub kind: String,
    pub realm: String,
    pub entry_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_pdf: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inspection {
    pub expect: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginOk {
    pub result: LoginResult,
    pub final_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<BodyRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BodyRef>,
    pub inspect: Inspection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineConfig {
    pub oa: Map<String, Value>,
    pub inst: Map<String, Value>,
    pub run: Map<String, Value>,
    pub institution: Map<String, Value>,
    #[serde(default)]
    pub endpoint_map: Vec<(String, String)>,
    #[serde(default)]
    pub trace: bool,
}

// ============================================================================
// bodies.ts
// ============================================================================

pub const PDF_HEAD: usize = 4096;
pub const PDF_TAIL: usize = 2048;
pub const PAGE_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MEM_CAP_TOTAL: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    pub bytes: Vec<u8>,
    pub head_len: Option<usize>,
    pub truncated: bool,
    pub body_len: usize,
}

pub fn stage_bytes(bytes: &[u8], kind: &str) -> Staged {
    let len = bytes.len();
    if kind == "pdf" {
        if len <= PDF_HEAD + PDF_TAIL {
            return Staged {
                bytes: bytes.to_vec(),
                head_len: None,
                truncated: false,
                body_len: len,
            };
        }
        let mut out = Vec::with_capacity(PDF_HEAD + PDF_TAIL);
        out.extend_from_slice(&bytes[..PDF_HEAD]);
        out.extend_from_slice(&bytes[len - PDF_TAIL..]);
        return Staged {
            bytes: out,
            head_len: Some(PDF_HEAD),
            truncated: false,
            body_len: len,
        };
    }
    let truncated = len > INSPECT_TEXT_MAX;
    let slice = if truncated {
        &bytes[..INSPECT_TEXT_MAX]
    } else {
        bytes
    };
    Staged {
        bytes: slice.to_vec(),
        head_len: None,
        truncated,
        body_len: len,
    }
}

pub fn stage_file_with(
    fs: &dyn FsBackend,
    path: &str,
    len: Option<usize>,
) -> CoreResult<Staged> {
    let bytes = fs.read_bytes(path)?;
    let size = len.unwrap_or(bytes.len());
    if size == 0 || bytes.is_empty() {
        return Ok(Staged {
            bytes: Vec::new(),
            head_len: None,
            truncated: false,
            body_len: 0,
        });
    }
    if bytes.len() <= PDF_HEAD + PDF_TAIL {
        return Ok(Staged {
            body_len: size,
            bytes,
            head_len: None,
            truncated: false,
        });
    }
    let mut out = Vec::with_capacity(PDF_HEAD + PDF_TAIL);
    out.extend_from_slice(&bytes[..PDF_HEAD]);
    out.extend_from_slice(&bytes[bytes.len() - PDF_TAIL..]);
    Ok(Staged {
        bytes: out,
        head_len: Some(PDF_HEAD),
        truncated: false,
        body_len: size,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    Page,
    Pdf,
}

#[derive(Debug, Clone)]
pub struct BodyInfo {
    pub handle: u64,
    pub kind: BodyKind,
    pub len: usize,
    pub run: Option<RunId>,
    pub mem: Option<Vec<u8>>,
    pub path: Option<String>,
    pub dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub dir: String,
    pub path: String,
}

pub struct BodyStore {
    tmp_root: String,
    bodies: HashMap<u64, BodyInfo>,
    next: u64,
    mem_bytes: usize,
    slot_counter: u64,
}

impl BodyStore {
    pub fn new(tmp_root: impl Into<String>) -> Self {
        Self {
            tmp_root: tmp_root.into(),
            bodies: HashMap::new(),
            next: 1,
            mem_bytes: 0,
            slot_counter: 0,
        }
    }

    pub fn put_memory(&mut self, bytes: Vec<u8>, run: Option<RunId>) -> Result<BodyRef, OpError> {
        let len = bytes.len();
        if len > PAGE_MAX_BYTES {
            return Err(OpError::new(
                OpErrKind::TooLarge,
                format!("page body of {len} bytes exceeds {PAGE_MAX_BYTES}"),
            ));
        }
        if self.mem_bytes + len > MEM_CAP_TOTAL {
            return Err(OpError::new(
                OpErrKind::TooLarge,
                "in-memory bodies would exceed the cap",
            ));
        }
        self.mem_bytes += len;
        let handle = self.next;
        self.next += 1;
        self.bodies.insert(
            handle,
            BodyInfo {
                handle,
                kind: BodyKind::Page,
                len,
                run,
                mem: Some(bytes),
                path: None,
                dir: None,
            },
        );
        Ok(BodyRef { handle, len })
    }

    pub fn put_file(
        &mut self,
        path: String,
        dir: String,
        len: usize,
        run: Option<RunId>,
    ) -> BodyRef {
        let handle = self.next;
        self.next += 1;
        self.bodies.insert(
            handle,
            BodyInfo {
                handle,
                kind: BodyKind::Pdf,
                len,
                run,
                mem: None,
                path: Some(path),
                dir: Some(dir),
            },
        );
        BodyRef { handle, len }
    }

    pub fn alloc_slot(&mut self, fs: &dyn FsBackend, now_ms: i64) -> CoreResult<Slot> {
        let cnt = self.slot_counter;
        self.slot_counter += 1;
        let ts = format_base36(now_ms.max(0) as u64);
        let dir = join_path(&self.tmp_root, &format!("slot-0-{ts}-{cnt}"));
        fs.create_dir_all(&dir)?;
        let path = join_path(&dir, "file.tmp");
        Ok(Slot { dir, path })
    }

    pub fn discard_slot(&self, fs: &dyn FsBackend, dir: &str) {
        if dir.is_empty() {
            return;
        }
        remove_dir_best_effort(fs, dir);
    }

    pub fn get(&self, handle: u64) -> Option<&BodyInfo> {
        self.bodies.get(&handle)
    }

    pub fn release(&mut self, fs: &dyn FsBackend, handle: u64) {
        let Some(info) = self.bodies.remove(&handle) else {
            return;
        };
        if info.mem.is_some() {
            self.mem_bytes = self.mem_bytes.saturating_sub(info.len);
        }
        if let Some(dir) = info.dir {
            self.discard_slot(fs, &dir);
        }
    }

    pub fn release_all(&mut self, fs: &dyn FsBackend, run: Option<RunId>) {
        let handles: Vec<u64> = self
            .bodies
            .values()
            .filter(|info| run.is_none() || info.run == run)
            .map(|info| info.handle)
            .collect();
        for h in handles {
            self.release(fs, h);
        }
    }

    pub fn sweep(&self, fs: &dyn FsBackend) {
        remove_dir_best_effort(fs, &self.tmp_root);
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.bodies.len(), self.mem_bytes)
    }
}

fn format_base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    out.into_iter().rev().collect()
}

pub(crate) fn join_path(base: &str, child: &str) -> String {
    if base.is_empty() {
        return child.to_owned();
    }
    let sep = if base.contains('\\') && !base.contains('/') {
        '\\'
    } else {
        '/'
    };
    let trimmed = base.trim_end_matches(['/', '\\']);
    format!("{trimmed}{sep}{child}")
}

fn remove_dir_best_effort(fs: &dyn FsBackend, dir: &str) {
    if let Ok(entries) = fs.read_dir(dir) {
        for entry in entries {
            let p = join_path(dir, &entry);
            let _ = fs.remove_file(&p);
        }
    }
    let _ = fs.remove_file(dir);
    #[cfg(not(target_arch = "wasm32"))]
    {
        if std::path::Path::new(dir).exists() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

// ============================================================================
// institutions.ts
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignInMethod {
    Openathens,
    Saml,
    Ezproxy,
}

impl SignInMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Openathens => "openathens",
            Self::Saml => "saml",
            Self::Ezproxy => "ezproxy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginMode {
    Window,
    Handoff,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstitutionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openathens_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shibboleth_entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_mode: Option<LoginMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstitutionPreset {
    pub id: String,
    pub name: String,
    pub methods: Vec<SignInMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openathens_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shibboleth_entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EzproxyConfig {
    pub login_host: String,
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlmaConfig {
    pub base: String,
    pub inst: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInstitution {
    pub name: String,
    pub openathens_domain: String,
    pub ezproxy: Option<EzproxyConfig>,
    pub ezproxy_hosts: Vec<String>,
    pub alma: Option<AlmaConfig>,
    pub libkey_library_id: Option<u64>,
    pub idp_hosts: Vec<String>,
    pub entra_tenant: Option<String>,
    pub passthrough_hosts: Vec<String>,
    pub warmup_url: String,
    pub saml_entity_id: Option<String>,
    pub ezproxy_all_hosts: bool,
}

pub const WARM_TARGET: &str = "https://www.nature.com/";
pub const DEFAULT_INSTITUTION_ID: &str = "none";

const GENERIC_IDP_HOSTS: &[&str] = &[
    "login.openathens.net",
    "login.microsoftonline.com",
    "login.live.com",
];
const PASSTHROUGH_HOSTS: &[&str] = &["journals.lww.com"];

const KCL_EZPROXY_HOSTS: &[&str] = &[
    "doi.org",
    "dx.doi.org",
    "www.bmj.com",
    "www.webofscience.com",
    "www.liebertpub.com",
    "www.jneurosci.org",
    "www.psychiatryonline.org",
    "psychiatryonline.org",
    "www.atsjournals.org",
    "www.ajronline.org",
    "www.jospt.org",
    "www.jove.com",
    "www.elgaronline.com",
    "infoweb.newsbank.com",
    "global.factiva.com",
    "www.portal.euromonitor.com",
    "institutions.newscientist.com",
    "www.lrb.co.uk",
    "libguides.kcl.ac.uk",
];

fn kcl_engine() -> EngineInstitution {
    EngineInstitution {
        name: "King's College London".to_owned(),
        openathens_domain: "kcl.ac.uk".to_owned(),
        ezproxy: Some(EzproxyConfig {
            login_host: "login.kcl.idm.oclc.org".to_owned(),
            suffix: "kcl.idm.oclc.org".to_owned(),
        }),
        ezproxy_hosts: KCL_EZPROXY_HOSTS.iter().map(|s| (*s).to_owned()).collect(),
        alma: Some(AlmaConfig {
            base: "https://librarysearch.kcl.ac.uk".to_owned(),
            inst: "44KCL_INST".to_owned(),
        }),
        libkey_library_id: Some(286),
        idp_hosts: vec![
            "login.microsoftonline.com".to_owned(),
            "login.live.com".to_owned(),
            "login.openathens.net".to_owned(),
            "kclidp.kcl.ac.uk".to_owned(),
        ],
        entra_tenant: Some("8370cf14-16f3-4c16-b83c-724071654356".to_owned()),
        passthrough_hosts: PASSTHROUGH_HOSTS.iter().map(|s| (*s).to_owned()).collect(),
        warmup_url: String::new(),
        saml_entity_id: Some("https://kclidp.kcl.ac.uk/idp/shibboleth".to_owned()),
        ezproxy_all_hosts: false,
    }
}

fn proxy_url(login_host: &str) -> String {
    format!("https://{login_host}/login?url=")
}

fn make_preset(
    id: &str,
    name: &str,
    oa: Option<&str>,
    saml: Option<&str>,
    proxy_host: Option<&str>,
) -> InstitutionPreset {
    let mut methods = Vec::new();
    if oa.is_some() {
        methods.push(SignInMethod::Openathens);
    }
    if saml.is_some() {
        methods.push(SignInMethod::Saml);
    }
    if proxy_host.is_some() {
        methods.push(SignInMethod::Ezproxy);
    }
    InstitutionPreset {
        id: id.to_owned(),
        name: name.to_owned(),
        methods,
        openathens_domain: oa.map(str::to_owned),
        shibboleth_entity_id: saml.map(str::to_owned),
        proxy_prefix: proxy_host.map(proxy_url),
    }
}

pub fn presets() -> Vec<InstitutionPreset> {
    vec![
        make_preset("bath", "University of Bath", None, Some("https://idp.bath.ac.uk/shibboleth"), None),
        make_preset("birmingham", "University of Birmingham", None, Some("https://idp.bham.ac.uk/shibboleth"), None),
        make_preset("bristol", "University of Bristol", None, Some("https://idp.bris.ac.uk/shibboleth"), None),
        make_preset("cambridge", "University of Cambridge", None, Some("https://shib.raven.cam.ac.uk/shibboleth"), None),
        make_preset("cardiff", "Cardiff University", None, Some("https://idp.cardiff.ac.uk/shibboleth"), None),
        make_preset("city", "City St George's, University of London", Some("city.ac.uk"), None, None),
        make_preset("edinburgh", "University of Edinburgh", None, Some("https://idp.ed.ac.uk/shibboleth"), Some("login.eux.idm.oclc.org")),
        make_preset("exeter", "University of Exeter", None, Some("https://elibrary.exeter.ac.uk/idp/shibboleth"), None),
        make_preset("glasgow", "University of Glasgow", None, Some("https://idp.gla.ac.uk/shibboleth"), Some("login.uofglasgow.idm.oclc.org")),
        make_preset("imperial", "Imperial College London", None, Some("https://shibboleth.imperial.ac.uk/shibboleth"), None),
        make_preset("kcl", "King's College London", Some("kcl.ac.uk"), Some("https://kclidp.kcl.ac.uk/idp/shibboleth"), Some("login.kcl.idm.oclc.org")),
        make_preset("lancaster", "Lancaster University", None, Some("https://idp.lancs.ac.uk/idp/shibboleth"), None),
        make_preset("leeds", "University of Leeds", Some("leeds.ac.uk"), Some("https://passport01.leeds.ac.uk/idp/shibboleth"), None),
        make_preset("leicester", "University of Leicester", None, Some("https://idp.le.ac.uk/shibboleth"), None),
        make_preset("lse", "London School of Economics and Political Science", None, Some("https://lse.ac.uk/idp"), None),
        make_preset("manchester", "University of Manchester", None, Some("https://shib.manchester.ac.uk/shibboleth"), None),
        make_preset("newcastle", "Newcastle University", None, Some("https://gateway.ncl.ac.uk/idp/shibboleth"), None),
        make_preset("nottingham", "University of Nottingham", None, Some("https://idp.nottingham.ac.uk/shibboleth"), None),
        make_preset("oxford", "University of Oxford", None, Some("https://registry.shibboleth.ox.ac.uk/idp"), None),
        make_preset("qmul", "Queen Mary University of London", None, Some("https://idp.shibboleth.qmul.ac.uk/idp/shibboleth"), None),
        make_preset("qub", "Queen's University Belfast", None, Some("https://qub.ac.uk/shibboleth"), Some("qub.idm.oclc.org")),
        make_preset("reading", "University of Reading", Some("reading.ac.uk"), None, None),
        make_preset("sgul", "St George's, University of London", Some("sgul.ac.uk"), None, None),
        make_preset("sheffield", "University of Sheffield", None, Some("https://idp.shef.ac.uk/shibboleth"), None),
        make_preset("southampton", "University of Southampton", None, Some("https://webauth.soton.ac.uk/shibboleth"), Some("soton.idm.oclc.org")),
        make_preset("standrews", "University of St Andrews", None, Some("https://idp.st-andrews.ac.uk/shibboleth"), None),
        make_preset("sussex", "University of Sussex", None, Some("https://idp.sussex.ac.uk/shibboleth"), None),
        make_preset("ucl", "University College London", Some("ucl.ac.uk"), Some("https://shib-idp.ucl.ac.uk/shibboleth"), None),
        make_preset("uea", "University of East Anglia", Some("uea.ac.uk"), Some("https://login.uea.ac.uk/entity"), None),
        make_preset("warwick", "University of Warwick", Some("warwick.ac.uk"), Some("https://idp.warwick.ac.uk/idp/shibboleth"), None),
        make_preset("york", "University of York", None, Some("https://shib.york.ac.uk/shibboleth"), None),
    ]
}

pub fn find_preset(id: Option<&str>) -> Option<InstitutionPreset> {
    let id = id?;
    presets().into_iter().find(|p| p.id == id)
}

pub fn search_presets(q: &str) -> Vec<InstitutionPreset> {
    let words: Vec<String> = q
        .to_ascii_lowercase()
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let all = presets();
    if words.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|p| {
            let hay = format!(
                "{} {} {}",
                p.name,
                p.id,
                p.openathens_domain.as_deref().unwrap_or("")
            )
            .to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect()
}

pub fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

pub fn norm_host(s: &str) -> String {
    let mut t = s.trim().to_ascii_lowercase();
    if let Some(pos) = t.find("://") {
        let scheme = &t[..pos];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .enumerate()
                .all(|(i, b)| {
                    if i == 0 {
                        b.is_ascii_alphabetic()
                    } else {
                        b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
                    }
                })
        {
            t = t[pos + 3..].to_owned();
        }
    }
    if let Some(pos) = t.find(['/', '?', '#']) {
        t.truncate(pos);
    }
    while t.ends_with('.') {
        t.pop();
    }
    t
}

pub fn is_entity_id(s: &str) -> bool {
    if s.is_empty() || s.len() > 1024 {
        return false;
    }
    if s.chars()
        .any(|c| c.is_whitespace() || (c as u32) <= 0x1f || (c as u32) == 0x7f)
    {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    if let Some(rest) = lower.strip_prefix("urn:") {
        return !rest.is_empty();
    }
    false
}

fn entity_id_host(entity_id: &str) -> String {
    let lower = entity_id.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return String::new();
    };
    let end = rest
        .find(['/', '?', '#', ':', '@'])
        .unwrap_or(rest.len());
    rest[..end].to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProxy {
    pub login_host: String,
    pub suffix: String,
    pub prefix: String,
}

pub fn parse_proxy_prefix(raw: &str) -> Result<ParsedProxy, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("the library proxy address is empty".to_owned());
    }
    let has_scheme = text.find("://").is_some_and(|p| {
        let s = &text[..p];
        !s.is_empty()
            && s.bytes().enumerate().all(|(i, b)| {
                if i == 0 {
                    b.is_ascii_alphabetic()
                } else {
                    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
                }
            })
    });
    let with_scheme = if has_scheme {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let Some(scheme_end) = with_scheme.find("://") else {
        return Err("the library proxy address must be an http(s) address".to_owned());
    };
    let scheme = &with_scheme[..scheme_end];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err("the library proxy address must be an http(s) address".to_owned());
    }
    let rest = &with_scheme[scheme_end + 3..];
    let after_frag = rest.split('#').next().unwrap_or("");
    let before_query = after_frag.split('?').next().unwrap_or("");
    let (auth, path_raw) = match before_query.find('/') {
        Some(i) => (&before_query[..i], &before_query[i..]),
        None => (before_query, ""),
    };
    if auth.contains('@') {
        return Err("the library proxy address must not contain credentials".to_owned());
    }
    if let Some(colon) = auth.rfind(':')
        && auth[colon + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        return Err("the library proxy address must not contain a port".to_owned());
    }
    let host = norm_host(auth);
    if !is_valid_hostname(&host) || !host.contains('.') {
        return Err("the library proxy address is not a valid host name".to_owned());
    }
    let path = path_raw.trim_end_matches('/').to_ascii_lowercase();
    if !path.is_empty() && path != "/login" {
        return Err("the library proxy address must be the login address (host or host/login)".to_owned());
    }
    let suffix = if host.starts_with("login.") && host["login.".len()..].contains('.') {
        host["login.".len()..].to_owned()
    } else {
        host.clone()
    };
    Ok(ParsedProxy {
        prefix: proxy_url(&host),
        login_host: host,
        suffix,
    })
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.to_lowercase().nfkd() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 40 {
        out.truncate(40);
    }
    out
}

pub fn normalize_institution(input: &Value) -> Result<InstitutionSettings, String> {
    let Some(o) = input.as_object() else {
        return Err("institution must be an object".to_owned());
    };
    let get_str = |k: &str| -> String {
        o.get(k)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let id = get_str("id");
    if !id.is_empty()
        && (id.len() > 40
            || !id
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')))
    {
        return Err("institution id is not valid".to_owned());
    }
    let base = find_preset(if id.is_empty() { None } else { Some(&id) });
    let name = {
        let n = get_str("name");
        if !n.is_empty() {
            n
        } else {
            base.as_ref().map(|b| b.name.clone()).unwrap_or_default()
        }
    };
    if id != "none" && name.is_empty() {
        return Err("institution name is required".to_owned());
    }
    if name.chars().count() > 200 {
        return Err("institution name is too long".to_owned());
    }

    let mut out = InstitutionSettings {
        name: name.clone(),
        ..Default::default()
    };
    if !id.is_empty() {
        out.id = Some(id.clone());
    }

    if let Some(v) = o.get("openathensDomain")
        && !v.is_null()
    {
        let domain = norm_host(&get_str("openathensDomain"));
        if !domain.is_empty() {
            if !is_valid_hostname(&domain) {
                return Err(
                    "the OpenAthens domain is not a valid domain name (for example university.edu)"
                        .to_owned(),
                );
            }
            out.openathens_domain = Some(domain);
        } else {
            out.openathens_domain = Some(String::new());
        }
    }

    if let Some(v) = o.get("shibbolethEntityId")
        && !v.is_null()
    {
        let e = get_str("shibbolethEntityId");
        if !e.is_empty() && !is_entity_id(&e) {
            return Err("the Shibboleth entityID must be an https:// address or a urn:".to_owned());
        }
        out.shibboleth_entity_id = Some(e);
    }

    if let Some(v) = o.get("proxyPrefix")
        && !v.is_null()
    {
        let raw = get_str("proxyPrefix");
        if !raw.is_empty() {
            let p = parse_proxy_prefix(&raw)?;
            out.proxy_prefix = Some(p.prefix);
        } else {
            out.proxy_prefix = Some(String::new());
        }
    }

    if let Some(v) = o.get("loginMode")
        && !v.is_null()
    {
        let lm = v.as_str().unwrap_or("");
        if !lm.is_empty() {
            match lm {
                "window" => out.login_mode = Some(LoginMode::Window),
                "handoff" => out.login_mode = Some(LoginMode::Handoff),
                _ => return Err("loginMode must be \"window\" or \"handoff\"".to_owned()),
            }
        }
    }

    let realm = get_str("realm");
    let computed_realm = if !realm.is_empty() {
        slug(&realm)
    } else {
        let src = if !id.is_empty() && id != "other" {
            id.as_str()
        } else {
            name.as_str()
        };
        let s = slug(src);
        if s.is_empty() {
            "institution".to_owned()
        } else {
            s
        }
    };
    out.realm = Some(computed_realm);
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInstitution {
    pub id: String,
    pub name: String,
    pub realm: String,
    pub enabled: bool,
    pub methods: Vec<SignInMethod>,
    pub openathens_domain: String,
    pub shibboleth_entity_id: String,
    pub proxy_prefix: String,
    pub login_mode: Option<LoginMode>,
    pub engine: EngineInstitution,
}

fn proxy_of(prefix: Option<&str>) -> Option<EzproxyConfig> {
    let prefix = prefix.filter(|s| !s.is_empty())?;
    parse_proxy_prefix(prefix)
        .ok()
        .map(|p| EzproxyConfig {
            login_host: p.login_host,
            suffix: p.suffix,
        })
}

fn blank_engine(
    name: String,
    domain: String,
    saml: String,
    ez: Option<EzproxyConfig>,
) -> EngineInstitution {
    let mut idp: Vec<String> = GENERIC_IDP_HOSTS.iter().map(|s| (*s).to_owned()).collect();
    let sh = if saml.is_empty() {
        String::new()
    } else {
        entity_id_host(&saml)
    };
    if !sh.is_empty() && !idp.contains(&sh) {
        idp.push(sh);
    }
    EngineInstitution {
        name,
        openathens_domain: domain,
        ezproxy: ez,
        ezproxy_hosts: Vec::new(),
        alma: None,
        libkey_library_id: None,
        idp_hosts: idp,
        entra_tenant: None,
        passthrough_hosts: PASSTHROUGH_HOSTS.iter().map(|s| (*s).to_owned()).collect(),
        warmup_url: String::new(),
        saml_entity_id: if saml.is_empty() { None } else { Some(saml) },
        ezproxy_all_hosts: false,
    }
}

fn describe(
    id: String,
    realm: String,
    enabled: bool,
    login_mode: Option<LoginMode>,
    engine: EngineInstitution,
) -> ResolvedInstitution {
    let mut methods = Vec::new();
    if !engine.openathens_domain.is_empty() {
        methods.push(SignInMethod::Openathens);
    }
    if engine.saml_entity_id.is_some() {
        methods.push(SignInMethod::Saml);
    }
    if engine.ezproxy.is_some() {
        methods.push(SignInMethod::Ezproxy);
    }
    ResolvedInstitution {
        id,
        name: engine.name.clone(),
        realm,
        enabled,
        methods,
        openathens_domain: engine.openathens_domain.clone(),
        shibboleth_entity_id: engine.saml_entity_id.clone().unwrap_or_default(),
        proxy_prefix: engine
            .ezproxy
            .as_ref()
            .map(|e| proxy_url(&e.login_host))
            .unwrap_or_default(),
        login_mode,
        engine,
    }
}

pub fn resolve_institution(s: Option<&InstitutionSettings>) -> ResolvedInstitution {
    let Some(s) = s else {
        let e = blank_engine("No institution".to_owned(), String::new(), String::new(), None);
        return describe(
            DEFAULT_INSTITUTION_ID.to_owned(),
            "none".to_owned(),
            false,
            None,
            e,
        );
    };
    let id = s
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| find_preset(Some(&slug(&s.name))).map(|p| p.id))
        .unwrap_or_else(|| "other".to_owned());

    if id == "none" {
        let name = if s.name.is_empty() {
            "No institution".to_owned()
        } else {
            s.name.clone()
        };
        let e = blank_engine(name, String::new(), String::new(), None);
        return describe("none".to_owned(), "none".to_owned(), false, s.login_mode, e);
    }

    let base = find_preset(Some(&id));
    let pick = |v: Option<&String>, d: Option<&String>| -> String {
        match v {
            Some(x) => x.clone(),
            None => d.cloned().unwrap_or_default(),
        }
    };
    let domain = pick(
        s.openathens_domain.as_ref(),
        base.as_ref().and_then(|b| b.openathens_domain.as_ref()),
    );
    let saml = pick(
        s.shibboleth_entity_id.as_ref(),
        base.as_ref().and_then(|b| b.shibboleth_entity_id.as_ref()),
    );
    let prefix = pick(
        s.proxy_prefix.as_ref(),
        base.as_ref().and_then(|b| b.proxy_prefix.as_ref()),
    );

    let engine = if id == "kcl" {
        let mut e = kcl_engine();
        if !s.name.is_empty() {
            e.name = s.name.clone();
        }
        e.openathens_domain = domain;
        e.saml_entity_id = if saml.is_empty() { None } else { Some(saml.clone()) };
        e.ezproxy = proxy_of(Some(&prefix));
        let sh = if saml.is_empty() {
            String::new()
        } else {
            entity_id_host(&saml)
        };
        if !sh.is_empty() && !e.idp_hosts.contains(&sh) {
            e.idp_hosts.push(sh);
        }
        e
    } else {
        let name = if !s.name.is_empty() {
            s.name.clone()
        } else {
            base.as_ref().map(|b| b.name.clone()).unwrap_or_default()
        };
        let mut e = blank_engine(name, domain, saml, proxy_of(Some(&prefix)));
        e.ezproxy_all_hosts = e.ezproxy.is_some();
        e
    };

    let realm = s
        .realm
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let src = if id == "other" { &s.name } else { &id };
            let r = slug(src);
            if r.is_empty() {
                "institution".to_owned()
            } else {
                r
            }
        });
    describe(id, realm, true, s.login_mode, engine)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmupTarget {
    pub url: String,
    pub realm: String,
}

pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = matches!(
            b,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'~'
                | b'*'
                | b'\''
                | b'('
                | b')'
        );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xf) as usize] as char);
        }
    }
    out
}

pub fn warmup_target(inst: &EngineInstitution) -> Option<WarmupTarget> {
    let custom = inst.warmup_url.trim();
    if !custom.is_empty() {
        let lower = custom.to_ascii_lowercase();
        return if lower.starts_with("http://") || lower.starts_with("https://") {
            Some(WarmupTarget {
                url: custom.to_owned(),
                realm: "openathens".to_owned(),
            })
        } else {
            None
        };
    }
    let domain = inst.openathens_domain.trim();
    if !domain.is_empty() {
        return Some(WarmupTarget {
            url: format!(
                "https://go.openathens.net/redirector/{}?url={}",
                encode_uri_component(domain),
                encode_uri_component(WARM_TARGET)
            ),
            realm: "openathens".to_owned(),
        });
    }
    if let Some(ref ez) = inst.ezproxy
        && !ez.login_host.is_empty()
    {
        return Some(WarmupTarget {
            url: format!(
                "https://{}/login?url={}",
                ez.login_host,
                encode_uri_component(WARM_TARGET)
            ),
            realm: "ezproxy".to_owned(),
        });
    }
    if let Some(ref saml) = inst.saml_entity_id
        && !saml.is_empty()
    {
        return Some(WarmupTarget {
            url: format!(
                "https://sp.nature.com/saml/login?idp={}&targetUrl={}",
                encode_uri_component(saml),
                encode_uri_component(WARM_TARGET)
            ),
            realm: "saml".to_owned(),
        });
    }
    None
}

pub fn session_hosts(inst: &EngineInstitution) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |h: String| {
        if !h.is_empty() && seen.insert(h.clone()) {
            out.push(h);
        }
    };
    push("login.openathens.net".to_owned());
    push("go.openathens.net".to_owned());
    if let Some(ref ez) = inst.ezproxy
        && !ez.login_host.is_empty()
    {
        push(ez.login_host.clone());
    }
    if let Some(ref saml) = inst.saml_entity_id {
        push(entity_id_host(saml));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FederationHit {
    pub name: String,
    pub shibboleth_entity_id: String,
    pub domain: String,
    pub uk_federation: bool,
}

const UK_FEDERATION: &str = "http://ukfederation.org.uk";

pub fn parse_federation_search(json: &Value) -> Vec<FederationHit> {
    let Some(arr) = json.as_array() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for e in arr {
        let Some(obj) = e.as_object() else {
            continue;
        };
        if let Some(t) = obj.get("type")
            && t.as_str() != Some("idp")
        {
            continue;
        }
        if let Some(h) = obj.get("hidden")
            && (h.as_bool() == Some(true) || h.as_str() == Some("true"))
        {
            continue;
        }
        if let Some(Value::Array(cats)) = obj.get("entity_category")
            && cats
                .iter()
                .any(|x| x.as_str().is_some_and(|s| s.contains("hide-from-discovery")))
        {
            continue;
        }
        let entity_id = obj
            .get("entityID")
            .or_else(|| obj.get("entity_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !is_entity_id(entity_id) || !seen.insert(entity_id.to_owned()) {
            continue;
        }
        let en = obj
            .get("title_langs")
            .and_then(Value::as_object)
            .and_then(|tl| tl.get("en"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let title_raw = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(en)
            .trim();
        let name = if title_raw.is_empty() {
            entity_id.to_owned()
        } else {
            title_raw.to_owned()
        };
        let domain = obj
            .get("domain")
            .or_else(|| obj.get("scope"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        let uk_federation = obj
            .get("registrationAuthority")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(UK_FEDERATION)));
        out.push(FederationHit {
            name,
            shibboleth_entity_id: entity_id.to_owned(),
            domain,
            uk_federation,
        });
    }
    let mut uk: Vec<FederationHit> = out.iter().filter(|x| x.uk_federation).cloned().collect();
    uk.extend(out.into_iter().filter(|x| !x.uk_federation));
    uk.truncate(30);
    uk
}

// ============================================================================
// config.ts
// ============================================================================

pub const PROTOCOL: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oa: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inst: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institution: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FulltextSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpaywall_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openalex_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_scholar_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institutional: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institution: Option<InstitutionSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineOverrides>,
}

pub fn settings_path(data_dir: &str) -> String {
    join_path(data_dir, "fulltext-settings.json")
}

pub fn load_settings_with(fs: &dyn FsBackend, data_dir: &str) -> FulltextSettings {
    let p = settings_path(data_dir);
    if !fs.exists(&p) {
        return FulltextSettings::default();
    }
    let Ok(text) = fs.read_to_string(&p) else {
        return FulltextSettings::default();
    };
    serde_json::from_str::<FulltextSettings>(&text).unwrap_or_default()
}

pub fn save_settings_with(
    fs: &dyn FsBackend,
    data_dir: &str,
    settings: &FulltextSettings,
) -> CoreResult<()> {
    let p = settings_path(data_dir);
    fs.create_dir_all(data_dir)?;
    let body = format!("{}\n", serde_json::to_string_pretty(settings)?);
    let tmp = format!("{p}.tmp");
    fs.write_bytes(&tmp, body.as_bytes())?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if std::path::Path::new(&tmp).exists() {
            if std::fs::rename(&tmp, &p).is_err() {
                fs.write_bytes(&p, body.as_bytes())?;
                let _ = fs.remove_file(&tmp);
            }
            return Ok(());
        }
    }
    fs.write_bytes(&p, body.as_bytes())?;
    let _ = fs.remove_file(&tmp);
    Ok(())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BuildOptions {
    pub embedded_browser: bool,
}

fn merge_maps(mut base: Map<String, Value>, over: Option<&Map<String, Value>>) -> Map<String, Value> {
    if let Some(ov) = over {
        for (k, v) in ov {
            base.insert(k.clone(), v.clone());
        }
    }
    base
}

pub fn build_engine_config(settings: &FulltextSettings, opts: BuildOptions) -> EngineConfig {
    let resolved = resolve_institution(settings.institution.as_ref());
    let institutional = settings.institutional != Some(false) && resolved.enabled;

    let mut oa = Map::new();
    oa.insert("openalex".into(), Value::Bool(true));
    oa.insert(
        "openalex_key".into(),
        Value::String(settings.openalex_key.clone().unwrap_or_default()),
    );
    oa.insert("europepmc".into(), Value::Bool(true));
    oa.insert("biorxiv".into(), Value::Bool(true));
    oa.insert("pmc_s3".into(), Value::Bool(true));
    oa.insert("europepmc_get_pdf".into(), Value::Bool(true));
    oa.insert("medrxiv_early".into(), Value::Bool(true));
    oa.insert("arxiv".into(), Value::Bool(true));
    oa.insert("zotero_oa".into(), Value::Bool(false));
    oa.insert(
        "unpaywall_email".into(),
        Value::String(settings.unpaywall_email.clone().unwrap_or_default()),
    );
    oa.insert(
        "semantic_scholar_key".into(),
        Value::String(settings.semantic_scholar_key.clone().unwrap_or_default()),
    );
    oa.insert(
        "core_key".into(),
        Value::String(settings.core_key.clone().unwrap_or_default()),
    );
    oa.insert(
        "version_order".into(),
        serde_json::json!(["published", "accepted", "submitted"]),
    );

    let login_mode = if opts.embedded_browser && resolved.login_mode != Some(LoginMode::Handoff) {
        "window"
    } else {
        "handoff"
    };
    let mut inst = Map::new();
    inst.insert("enabled".into(), Value::Bool(institutional));
    inst.insert("try_direct".into(), Value::Bool(true));
    inst.insert(
        "use_openathens".into(),
        Value::Bool(resolved.methods.contains(&SignInMethod::Openathens)),
    );
    inst.insert(
        "use_saml".into(),
        Value::Bool(resolved.methods.contains(&SignInMethod::Saml)),
    );
    inst.insert(
        "use_ezproxy".into(),
        Value::Bool(resolved.methods.contains(&SignInMethod::Ezproxy)),
    );
    inst.insert(
        "check_alma".into(),
        Value::Bool(resolved.engine.alma.is_some()),
    );
    inst.insert("login_mode".into(), Value::String(login_mode.to_owned()));
    inst.insert("auto_open_login".into(), Value::Bool(false));
    inst.insert("login_timeout_sec".into(), Value::Number(300.into()));
    inst.insert("group_libraries".into(), Value::String("never".into()));
    inst.insert("confirm_above".into(), Value::Number(100000.into()));
    inst.insert("batch_max".into(), Value::Number(20.into()));
    inst.insert("hourly_cap".into(), Value::Number(30.into()));
    inst.insert("daily_cap".into(), Value::Number(80.into()));
    inst.insert("mb_per_hour".into(), Value::Number(300.into()));
    inst.insert("min_gap_sec".into(), Value::Number(5.into()));
    inst.insert("challenge_windows".into(), Value::Bool(false));

    let conc = settings.concurrency.unwrap_or(4).clamp(1, 8);
    let mut run = Map::new();
    run.insert("item_concurrency".into(), Value::Number(conc.into()));
    run.insert("hedge".into(), Value::Bool(true));
    run.insert("pdf_max_mb".into(), Value::Number(100.into()));

    let inst_map = match serde_json::to_value(&resolved.engine) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };

    let ov = settings.engine.as_ref();
    EngineConfig {
        oa: merge_maps(oa, ov.and_then(|e| e.oa.as_ref())),
        inst: merge_maps(inst, ov.and_then(|e| e.inst.as_ref())),
        run: merge_maps(run, ov.and_then(|e| e.run.as_ref())),
        institution: merge_maps(inst_map, ov.and_then(|e| e.institution.as_ref())),
        endpoint_map: Vec::new(),
        trace: false,
    }
}

// ============================================================================
// items.ts
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemInfo {
    pub key: String,
    pub title: String,
    pub snapshot: ItemSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotResult {
    pub items: Vec<ItemInfo>,
    pub missing: Vec<String>,
}

fn is_not_regular(item_type: &str) -> bool {
    matches!(item_type, "attachment" | "note" | "annotation")
}

fn str_field(data: &Value, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub fn snapshot_items_with(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    base_dir: Option<&str>,
    keys: &[String],
    first_id: ItemId,
) -> CoreResult<SnapshotResult> {
    let mut items = Vec::new();
    let mut missing = Vec::new();
    let mut next_id = first_id;

    for key in keys {
        let rows = db.query_rows(
            "SELECT data, deleted, item_type, library_id FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?;
        let Some(row) = rows.first() else {
            missing.push(key.clone());
            continue;
        };
        let data_str = row.get_str("data").unwrap_or("{}");
        let data: Value = serde_json::from_str(data_str)?;
        let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
        let item_type = row.get_str("item_type").unwrap_or("");
        let library_id = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
        let regular = !is_not_regular(item_type) && !deleted;

        let mut pdfs = 0usize;
        let mut best = BestAttachment {
            kind: "none".to_owned(),
            exists: None,
        };

        if regular {
            let children = db.query_rows(
                "SELECT i.key, a.content_type, a.path FROM items i JOIN attachments a ON a.item_key = i.key
                 WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0 AND a.link_mode <> 'linked_url'
                 ORDER BY i.date_added, i.key",
                &[SqlValue::Text(key.clone())],
            )?;
            let mut pairs: Vec<(&str, Option<&str>)> = Vec::with_capacity(children.len());
            for c in &children {
                let ck = c.get_str("key").unwrap_or("");
                let ct = c.get_str("content_type");
                if ct == Some("application/pdf") {
                    pdfs += 1;
                }
                pairs.push((ck, ct));
            }
            if let Some(primary) = pick_primary(&pairs) {
                let raw_path = children
                    .iter()
                    .find(|c| c.get_str("key") == Some(primary.key.as_str()))
                    .and_then(|c| c.get_str("path"));
                let resolved = resolve_stored_path_with_base(raw_path, base_dir);
                let exists = resolved.as_deref().is_some_and(|p| fs.exists(p));
                best = BestAttachment {
                    kind: if primary.content_type == "application/pdf" {
                        "pdf".to_owned()
                    } else {
                        "other".to_owned()
                    },
                    exists: Some(exists),
                };
            } else if !children.is_empty() {
                best = BestAttachment {
                    kind: "other".to_owned(),
                    exists: Some(false),
                };
            }
        }

        let lib_opt = if library_id == USER_LIBRARY {
            None
        } else {
            get_library(db, library_id)?
        };
        let library = match lib_opt {
            Some(lib) if library_id != USER_LIBRARY => ItemLibrary {
                id: lib.id,
                kind: "group".to_owned(),
                files_editable: lib.editable && lib.files_editable,
                name: lib.name,
            },
            _ => ItemLibrary {
                id: USER_LIBRARY,
                kind: "user".to_owned(),
                files_editable: true,
                name: "My Library".to_owned(),
            },
        };

        let id = next_id;
        next_id += 1;
        let raw_title = str_field(&data, "title");
        let title = if raw_title.is_empty() {
            "(untitled)".to_owned()
        } else {
            raw_title
        };
        let snapshot = ItemSnapshot {
            item: id,
            key: format!("{}/{}", library.id, key),
            library,
            regular,
            feed: false,
            item_type: item_type.to_owned(),
            title: title.clone(),
            fields: ItemFields {
                doi: str_field(&data, "DOI"),
                pmid: String::new(),
                pmcid: String::new(),
                url: str_field(&data, "url"),
                archive_id: str_field(&data, "archiveID"),
                extra: str_field(&data, "extra"),
            },
            pdf_attachments: pdfs,
            best_attachment: best,
        };
        items.push(ItemInfo {
            key: key.clone(),
            title,
            snapshot,
        });
    }

    Ok(SnapshotResult { items, missing })
}

// ============================================================================
// host.ts — PersistStore & Runner
// ============================================================================

pub const MAX_STEPS_PER_PUMP: usize = 64;
pub const STALL_MS: u64 = 15_000;

#[derive(Debug, Clone, Default)]
pub struct PersistStore {
    path: Option<String>,
    data: Map<String, Value>,
}

impl PersistStore {
    pub fn load(fs: &dyn FsBackend, path: Option<String>) -> Self {
        let mut store = Self {
            path,
            data: Map::new(),
        };
        if let Some(ref p) = store.path
            && fs.exists(p)
            && let Ok(text) = fs.read_to_string(p)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
            && let Some(persisted) = v.get("persisted").and_then(Value::as_object)
        {
            store.data = persisted.clone();
        }
        store
    }

    pub fn get(&self) -> Persisted {
        Persisted {
            ledger: self.data.get("ledger").cloned(),
            halts: self.data.get("halts").cloned(),
            ezproxy: self.data.get("ezproxy").cloned(),
            alma: self.data.get("alma").cloned(),
        }
    }

    pub fn set(&mut self, fs: &dyn FsBackend, key: &str, value: Value) {
        self.data.insert(key.to_owned(), value);
        let Some(ref p) = self.path else {
            return;
        };
        if let Some(parent) = p.rfind(['/', '\\']).map(|i| &p[..i])
            && !parent.is_empty()
        {
            let _ = fs.create_dir_all(parent);
        }
        let payload = serde_json::json!({ "v": 1, "persisted": self.data }).to_string();
        let tmp = format!("{p}.tmp");
        if fs.write_bytes(&tmp, payload.as_bytes()).is_ok() {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if std::path::Path::new(&tmp).exists()
                    && std::fs::rename(&tmp, p).is_ok()
                {
                    return;
                }
            }
            let _ = fs.write_bytes(p, payload.as_bytes());
            let _ = fs.remove_file(&tmp);
        }
    }
}

#[derive(Debug, Clone)]
struct OpRec {
    op: OpId,
    eff_type: String,
    run: RunId,
    item: Option<ItemId>,
    engine_cancelled: bool,
    posted: bool,
}

#[derive(Debug, Clone)]
pub struct RunRec {
    pub run: RunId,
    pub items: Vec<(ItemId, String)>,
    pub saved: BTreeMap<ItemId, Outcome>,
    pub started: bool,
    pub finished: bool,
}

#[derive(Debug, Clone)]
pub enum PendingOp {
    Http(HttpEffect),
    BrowserLoad(BrowserLoadEffect),
    LoginWindow(LoginWindowEffect),
    RunTranslators(RunTranslatorsEffect),
    ZoteroOa(ZoteroOaEffect),
    SavePdf(SavePdfEffect),
    Confirm(ConfirmEffect),
}

impl PendingOp {
    pub fn op(&self) -> OpId {
        match self {
            Self::Http(e) => e.op,
            Self::BrowserLoad(e) => e.op,
            Self::LoginWindow(e) => e.op,
            Self::RunTranslators(e) => e.op,
            Self::ZoteroOa(e) => e.op,
            Self::SavePdf(e) => e.op,
            Self::Confirm(e) => e.op,
        }
    }
}

pub trait RunnerCallbacks {
    fn on_progress(&mut self, _run: RunId, _item: ItemId, _row: ProgressRow) {}
    fn on_run_finished(&mut self, _report: RunReport) {}
    fn on_engine_failure(&mut self, _err: &str) {}
    fn on_log(&mut self, _level: &str, _msg: &str) {}
    fn on_save_pdf(&mut self, _req: &SavePdfReq, _bodies: &mut BodyStore) -> Result<Value, OpError> {
        Err(OpError::new(OpErrKind::Unsupported, "save_pdf not wired"))
    }
}

pub struct Runner {
    pub failed: bool,
    pub needs_configure: bool,
    pub steps: usize,
    pub login: LoginController,
    runs: HashMap<RunId, RunRec>,
    ops: HashMap<OpId, OpRec>,
    pending_commands: Vec<Command>,
    pending_completions: Vec<CompletionMsg>,
    completion_bodies: HashMap<OpId, Vec<u64>>,
    dispatched_ops: Vec<PendingOp>,
    last_out: Option<StepOut>,
    stall_strikes: u32,
    dump_sent: bool,
    disposed: bool,
}

impl Default for Runner {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner {
    pub fn new() -> Self {
        Self {
            failed: false,
            needs_configure: true,
            steps: 0,
            login: LoginController::new(),
            runs: HashMap::new(),
            ops: HashMap::new(),
            pending_commands: Vec::new(),
            pending_completions: Vec::new(),
            completion_bodies: HashMap::new(),
            dispatched_ops: Vec::new(),
            last_out: None,
            stall_strikes: 0,
            dump_sent: false,
            disposed: false,
        }
    }

    pub fn send(&mut self, commands: Vec<Command>) {
        if self.disposed {
            return;
        }
        for cmd in commands {
            if self.failed {
                if !matches!(cmd, Command::Configure { .. }) {
                    continue;
                }
                self.failed = false;
            }
            match &cmd {
                Command::Configure { .. } => self.needs_configure = false,
                Command::StartRun { run, items, .. } => {
                    let r = self.ensure_run(*run);
                    r.started = true;
                    r.finished = false;
                    r.items = items.iter().map(|i| (i.item, i.key.clone())).collect();
                }
                Command::CancelRun { run } => {
                    let run_id = *run;
                    self.cancel_ops(|o| o.run == run_id, "user", true);
                }
                Command::CancelItem { run, item } => {
                    let (run_id, item_id) = (*run, *item);
                    self.cancel_ops(|o| o.run == run_id && o.item == Some(item_id), "user", true);
                }
                _ => {}
            }
            self.pending_commands.push(cmd);
        }
    }

    pub fn active_runs(&self) -> usize {
        self.runs
            .values()
            .filter(|r| r.started && !r.finished)
            .count()
    }

    pub fn is_quiet(&self) -> bool {
        self.ops.is_empty()
            && self.pending_completions.is_empty()
            && self.pending_commands.is_empty()
            && self.dispatched_ops.is_empty()
    }

    pub fn next_timer(&self) -> Option<u64> {
        self.last_out.as_ref().and_then(|o| o.next_timer)
    }

    pub fn take_pending_ops(&mut self) -> Vec<PendingOp> {
        std::mem::take(&mut self.dispatched_ops)
    }

    pub fn is_op_cancelled(&self, op: OpId) -> bool {
        self.ops.get(&op).is_none_or(|r| r.engine_cancelled || r.posted)
    }

    pub fn complete_op(&mut self, op: OpId, ok: Option<Value>, err: Option<OpErr>, bodies: &mut BodyStore, fs: &dyn FsBackend) {
        let handles = if err.is_some() {
            Vec::new()
        } else {
            ok.as_ref().map(body_handles).unwrap_or_default()
        };
        let Some(mut rec) = self.ops.remove(&op) else {
            for h in handles {
                bodies.release(fs, h);
            }
            return;
        };
        if rec.posted || rec.engine_cancelled || self.failed || self.disposed {
            for h in handles {
                bodies.release(fs, h);
            }
            return;
        }
        rec.posted = true;
        let msg = if let Some(e) = err {
            CompletionMsg::err(op, e)
        } else {
            CompletionMsg::ok(op, ok.unwrap_or(Value::Null))
        };
        self.pending_completions.push(msg);
        if !handles.is_empty() {
            self.completion_bodies.insert(op, handles);
        }
    }

    pub fn step_once(
        &mut self,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        state: &mut PersistStore,
        fs: &dyn FsBackend,
        bridge: Option<&dyn BrowserBridge>,
        cb: &mut dyn RunnerCallbacks,
        now_mono: u64,
        wall_ms: u64,
    ) -> bool {
        if self.failed || self.disposed {
            return false;
        }
        let commands = std::mem::take(&mut self.pending_commands);
        let completions = std::mem::take(&mut self.pending_completions);
        let input = StepIn {
            now: now_mono,
            wall: wall_ms,
            commands,
            completions: completions.clone(),
        };
        let out = match wasm.step(&input) {
            Ok(o) => o,
            Err(e) => {
                self.fail(wasm, bodies, fs, cb, &e.to_string());
                return false;
            }
        };
        self.steps += 1;
        let ignored: HashSet<OpId> = out.ignored.iter().copied().collect();
        for c in &completions {
            if let Some(handles) = self.completion_bodies.remove(&c.op)
                && ignored.contains(&c.op)
            {
                for h in handles {
                    bodies.release(fs, h);
                }
            }
        }
        let effects = out.effects.clone();
        self.last_out = Some(out.clone());
        for eff in effects {
            self.dispatch(eff, bodies, state, fs, bridge, cb);
        }
        out.more
    }

    pub fn pump(
        &mut self,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        state: &mut PersistStore,
        fs: &dyn FsBackend,
        bridge: Option<&dyn BrowserBridge>,
        cb: &mut dyn RunnerCallbacks,
        now_mono: u64,
        wall_ms: u64,
    ) -> bool {
        let mut steps = 0usize;
        let mut more = true;
        while more && !self.failed && !self.disposed && steps < MAX_STEPS_PER_PUMP {
            steps += 1;
            more = self.step_once(wasm, bodies, state, fs, bridge, cb, now_mono, wall_ms);
            if self.pending_commands.is_empty() && self.pending_completions.is_empty() && !more {
                break;
            }
            if !self.pending_commands.is_empty() || !self.pending_completions.is_empty() {
                more = true;
            }
        }
        more
    }

    /// Execute one pending op synchronously using portable backends (`HttpBackend`, `FsBackend`, `Clock`).
    pub fn execute_pending_op(
        &mut self,
        pop: PendingOp,
        wasm: &mut WasmHost,
        http: &mut HttpClient,
        http_backend: &dyn HttpBackend,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        institution_name: Option<&str>,
        open_external: Option<&dyn Fn(&str)>,
        cb: &mut dyn RunnerCallbacks,
    ) {
        let op = pop.op();
        if self.is_op_cancelled(op) {
            return;
        }
        let wall_ms = clock.now_ms();
        match pop {
            PendingOp::Http(eff) => {
                match self.do_http(
                    &eff,
                    wasm,
                    http,
                    http_backend,
                    bodies,
                    fs,
                    clock,
                    bridge,
                    wall_ms,
                ) {
                    Ok(ok) => self.complete_op(op, Some(ok), None, bodies, fs),
                    Err(e) => self.complete_op(op, None, Some(e.to_op_err()), bodies, fs),
                }
            }
            PendingOp::BrowserLoad(eff) => {
                match self.do_browser(&eff, wasm, bodies, fs, clock, bridge) {
                    Ok(ok) => self.complete_op(op, Some(ok), None, bodies, fs),
                    Err(e) => self.complete_op(op, None, Some(e.to_op_err()), bodies, fs),
                }
            }
            PendingOp::LoginWindow(eff) => {
                let mut env = LoginEnv {
                    bridge,
                    wasm,
                    bodies,
                    fs,
                    clock,
                    institution_name,
                    open_external,
                    poll_ms: None,
                    linger_ms: None,
                    standby_ms: None,
                    cancelled: None,
                };
                match self.login.open(eff.run, &eff.req, &mut env) {
                    Ok(ok) => {
                        let v = serde_json::to_value(ok).unwrap_or(Value::Null);
                        self.complete_op(op, Some(v), None, bodies, fs);
                    }
                    Err(e) => self.complete_op(op, None, Some(e.to_op_err()), bodies, fs),
                }
            }
            PendingOp::RunTranslators(_) => {
                self.complete_op(
                    op,
                    Some(serde_json::json!({ "found": null, "ms": 0 })),
                    None,
                    bodies,
                    fs,
                );
            }
            PendingOp::ZoteroOa(_) => {
                self.complete_op(op, Some(serde_json::json!([])), None, bodies, fs);
            }
            PendingOp::Confirm(_) => {
                self.complete_op(
                    op,
                    Some(serde_json::json!({ "choice": "yes" })),
                    None,
                    bodies,
                    fs,
                );
            }
            PendingOp::SavePdf(eff) => {
                match cb.on_save_pdf(&eff.req, bodies) {
                    Ok(ok) => {
                        let att_key = ok
                            .get("attachment_key")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        self.ensure_run(eff.run).saved.insert(
                            eff.item,
                            Outcome::Saved {
                                route: eff.req.route.clone(),
                                source: eff.req.source.clone(),
                                version: eff.req.version.clone(),
                                url: eff.req.url_to_store.clone(),
                                attachment_key: att_key,
                            },
                        );
                        self.complete_op(op, Some(ok), None, bodies, fs);
                    }
                    Err(e) => self.complete_op(op, None, Some(e.to_op_err()), bodies, fs),
                }
            }
        }
    }

    /// Drive engine + effects until quiet or `max_iterations` reached.
    #[allow(clippy::too_many_arguments)]
    pub fn run_until_quiet(
        &mut self,
        wasm: &mut WasmHost,
        http: &mut HttpClient,
        http_backend: &dyn HttpBackend,
        bodies: &mut BodyStore,
        state: &mut PersistStore,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        institution_name: Option<&str>,
        open_external: Option<&dyn Fn(&str)>,
        cb: &mut dyn RunnerCallbacks,
        max_iterations: usize,
    ) {
        for _ in 0..max_iterations {
            let now = clock.now_ms().max(0) as u64;
            self.pump(wasm, bodies, state, fs, bridge, cb, now, now);
            let pending = self.take_pending_ops();
            if pending.is_empty() {
                if self.is_quiet() {
                    break;
                }
                continue;
            }
            for pop in pending {
                self.execute_pending_op(
                    pop,
                    wasm,
                    http,
                    http_backend,
                    bodies,
                    fs,
                    clock,
                    bridge,
                    institution_name,
                    open_external,
                    cb,
                );
            }
        }
    }

    fn ensure_run(&mut self, id: RunId) -> &mut RunRec {
        self.runs.entry(id).or_insert_with(|| RunRec {
            run: id,
            items: Vec::new(),
            saved: BTreeMap::new(),
            started: false,
            finished: false,
        })
    }

    fn register_op(&mut self, op: OpId, eff_type: &str, run: RunId, item: Option<ItemId>) -> bool {
        if self.ops.contains_key(&op) {
            return false;
        }
        self.ops.insert(
            op,
            OpRec {
                op,
                eff_type: eff_type.to_owned(),
                run,
                item,
                engine_cancelled: false,
                posted: false,
            },
        );
        true
    }

    fn cancel_ops<F>(&mut self, match_fn: F, reason: &str, answer: bool)
    where
        F: Fn(&OpRec) -> bool,
    {
        let ops: Vec<OpId> = self
            .ops
            .values()
            .filter(|r| match_fn(r))
            .map(|r| r.op)
            .collect();
        for op in ops {
            if answer {
                if let Some(mut rec) = self.ops.remove(&op)
                    && !rec.posted
                {
                    rec.posted = true;
                    self.pending_completions.push(CompletionMsg::err(
                        op,
                        OpErr {
                            kind: OpErrKind::Cancelled,
                            message: Some(reason.to_owned()),
                            after_ms: None,
                            status: None,
                        },
                    ));
                }
            } else if let Some(rec) = self.ops.get_mut(&op) {
                rec.engine_cancelled = true;
            }
        }
    }

    fn dispatch(
        &mut self,
        eff: Effect,
        bodies: &mut BodyStore,
        state: &mut PersistStore,
        fs: &dyn FsBackend,
        bridge: Option<&dyn BrowserBridge>,
        cb: &mut dyn RunnerCallbacks,
    ) {
        match eff {
            Effect::Http(e) => {
                if self.register_op(e.op, "http", e.run, Some(e.item)) {
                    self.dispatched_ops.push(PendingOp::Http(e));
                }
            }
            Effect::BrowserLoad(e) => {
                if self.register_op(e.op, "browser_load", e.run, Some(e.item)) {
                    self.dispatched_ops.push(PendingOp::BrowserLoad(e));
                }
            }
            Effect::LoginWindow(e) => {
                // one window serves every waiting item: item is None so item cancel doesn't abort it
                if self.register_op(e.op, "login_window", e.run, None) {
                    self.dispatched_ops.push(PendingOp::LoginWindow(e));
                }
            }
            Effect::LoginUpdate(e) => {
                let is_live_window = self
                    .ops
                    .get(&e.op)
                    .is_some_and(|o| o.eff_type == "login_window");
                if !is_live_window {
                    self.login.update(e.waiting, bridge);
                    self.pending_completions
                        .push(CompletionMsg::ok(e.op, serde_json::json!({})));
                }
            }
            Effect::RunTranslators(e) => {
                if self.register_op(e.op, "run_translators", e.run, Some(e.item)) {
                    self.dispatched_ops.push(PendingOp::RunTranslators(e));
                }
            }
            Effect::ZoteroOa(e) => {
                if self.register_op(e.op, "zotero_oa", e.run, Some(e.item)) {
                    self.dispatched_ops.push(PendingOp::ZoteroOa(e));
                }
            }
            Effect::SavePdf(e) => {
                if self.register_op(e.op, "save_pdf", e.run, Some(e.item)) {
                    self.dispatched_ops.push(PendingOp::SavePdf(e));
                }
            }
            Effect::Confirm(e) => {
                if self.register_op(e.op, "confirm", e.run, None) {
                    self.dispatched_ops.push(PendingOp::Confirm(e));
                }
            }
            Effect::Cancel { op } => {
                if let Some(rec) = self.ops.get_mut(&op) {
                    rec.engine_cancelled = true;
                }
            }
            Effect::Release { handle } => {
                bodies.release(fs, handle);
            }
            Effect::Progress(e) => {
                cb.on_progress(e.run, e.item, e.row);
            }
            Effect::Persist(e) => {
                state.set(fs, &e.key, e.value);
            }
            Effect::RunFinished(e) => {
                bodies.release_all(fs, Some(e.run));
                if self.runs.contains_key(&e.run) {
                    self.cancel_ops(|o| o.run == e.run, "run_finished", false);
                    self.runs.remove(&e.run);
                }
                cb.on_run_finished(e.report);
            }
            Effect::Log(e) => {
                if e.level != "debug" {
                    let lvl = if e.level == "error" || e.level == "warn" {
                        e.level.as_str()
                    } else {
                        "info"
                    };
                    cb.on_log(lvl, &format!("engine: {}", e.msg));
                }
            }
            Effect::Trace(_) => {}
            Effect::Unknown { kind, op } => {
                cb.on_log("warn", &format!("unknown effect type {kind}"));
                if let Some(op_id) = op {
                    self.pending_completions.push(CompletionMsg::err(
                        op_id,
                        OpErr {
                            kind: OpErrKind::Unsupported,
                            message: Some("unknown effect".to_owned()),
                            after_ms: None,
                            status: None,
                        },
                    ));
                }
            }
        }
    }

    fn via_browser<'a>(
        &self,
        eff: &HttpEffect,
        bridge: Option<&'a dyn BrowserBridge>,
        wall_ms: i64,
    ) -> Option<&'a dyn BrowserBridge> {
        if eff.route != "inst" || eff.req.method != "get" {
            return None;
        }
        let expect = eff.inspect.get("expect").and_then(Value::as_str);
        if !matches!(expect, Some("page" | "pdf")) {
            return None;
        }
        let b = bridge?;
        if self.login.signed_in(wall_ms) {
            Some(b)
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn do_http(
        &self,
        eff: &HttpEffect,
        wasm: &mut WasmHost,
        http: &mut HttpClient,
        http_backend: &dyn HttpBackend,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        wall_ms: i64,
    ) -> Result<Value, OpError> {
        if let Some(b) = self.via_browser(eff, bridge, wall_ms) {
            match self.http_via_browser(b, eff, wasm, bodies, fs, clock) {
                Ok(v) => return Ok(v),
                Err(e) if matches!(e.kind, OpErrKind::Cancelled | OpErrKind::TooLarge) => {
                    return Err(e);
                }
                Err(_) => {}
            }
        }

        let retain = eff.retain.as_str();
        let expect = eff.inspect.get("expect").and_then(Value::as_str);
        let want_file = retain == "pdf" || expect == Some("pdf");

        let cookie_closure = |url: &str| -> Vec<ForeignCookie> {
            if eff.route == "inst"
                && let Some(b) = bridge
                && let Ok(list) = b.cookies_for(url)
            {
                return list.iter().map(ForeignCookie::from).collect();
            }
            Vec::new()
        };

        let slot = if want_file {
            Some(
                bodies
                    .alloc_slot(fs, clock.now_ms())
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?,
            )
        } else {
            None
        };

        let ctx = RequestCtx {
            sink: match slot {
                Some(ref s) => Sink::File(&s.path),
                None => Sink::Memory,
            },
            cancelled: false,
            cookie_source: if eff.route == "inst" && bridge.is_some() {
                Some(&cookie_closure)
            } else {
                None
            },
        };

        let raw = match http.request(&eff.req, ctx, http_backend, fs, clock) {
            Ok(r) => r,
            Err(e) => {
                if let Some(ref s) = slot {
                    bodies.discard_slot(fs, &s.dir);
                }
                return Err(e);
            }
        };

        let file_written = slot.is_some() && raw.path.is_some();
        let staged = if file_written {
            stage_file_with(fs, raw.path.as_deref().unwrap(), Some(raw.bytes))
                .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?
        } else {
            let err_or_body = if slot.is_some() {
                raw.error_body.as_deref()
            } else {
                raw.body.as_deref()
            }
            .unwrap_or(&[]);
            stage_bytes(err_or_body, "page")
        };

        let resp = InspectResp {
            status: raw.status,
            final_url: raw.final_url.clone(),
            headers: raw.headers.clone(),
            body_len: staged.body_len,
            head_len: staged.head_len,
            truncated: Some(staged.truncated),
        };
        let meta = InspectMeta {
            spec: eff.inspect.clone(),
            resp,
        };
        let inspection = wasm.inspect(&meta, &staged.bytes);

        let mut kept = false;
        let body = if retain != "none" {
            if file_written {
                let s = slot.as_ref().unwrap();
                let b = bodies.put_file(
                    raw.path.clone().unwrap(),
                    s.dir.clone(),
                    staged.body_len,
                    Some(eff.run),
                );
                kept = true;
                Some(b)
            } else if slot.is_none() && retain == "page" {
                let mem = raw.body.unwrap_or_default();
                Some(bodies.put_memory(mem, Some(eff.run))?)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(ref s) = slot
            && !kept
        {
            bodies.discard_slot(fs, &s.dir);
        }

        Ok(serde_json::json!({
            "status": raw.status,
            "final_url": raw.final_url,
            "headers": raw.headers,
            "bytes": raw.bytes,
            "ms": raw.ms,
            "body": body,
            "inspect": inspection,
        }))
    }

    fn http_via_browser(
        &self,
        bridge: &dyn BrowserBridge,
        eff: &HttpEffect,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
    ) -> Result<Value, OpError> {
        let retain = eff.retain.as_str();
        let raw = bridge
            .load(&BrowserLoadRequest {
                url: eff.req.url.clone(),
                timeout_ms: eff.req.timeout_ms,
                capture_pdf: true,
                user_agent: if eff.req.ua == "plain" {
                    Some("plain".to_owned())
                } else {
                    None
                },
            })
            .map_err(|e| OpError::new(OpErrKind::Network, e.to_string()))?;

        let max = eff.req.max_bytes;
        let mut slot: Option<Slot> = None;
        let mut kept = false;
        let mut body: Option<BodyRef> = None;

        let res: Result<Value, OpError> = (|| {
            let staged;
            let len;
            let mut headers = BTreeMap::new();
            if let Some(ref pdf) = raw.pdf {
                len = pdf.bytes.len();
                if max > 0 && len > max {
                    return Err(OpError::new(
                        OpErrKind::TooLarge,
                        format!("response exceeded {max} bytes"),
                    ));
                }
                let s = bodies
                    .alloc_slot(fs, clock.now_ms())
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                fs.write_bytes(&s.path, &pdf.bytes)
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                staged = stage_file_with(fs, &s.path, Some(len))
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                headers.insert("content-type".to_owned(), "application/pdf".to_owned());
                if retain != "none" {
                    body = Some(bodies.put_file(
                        s.path.clone(),
                        s.dir.clone(),
                        len,
                        Some(eff.run),
                    ));
                    kept = true;
                }
                slot = Some(s);
            } else {
                let bytes = raw
                    .page_html
                    .as_deref()
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec();
                len = bytes.len();
                staged = stage_bytes(&bytes, "page");
                headers.insert(
                    "content-type".to_owned(),
                    "text/html; charset=utf-8".to_owned(),
                );
                if retain == "page" {
                    body = Some(bodies.put_memory(bytes, Some(eff.run))?);
                }
            }

            let status = if raw.status > 0 { raw.status } else { 200 };
            let resp = InspectResp {
                status,
                final_url: raw.final_url.clone(),
                headers: headers.clone(),
                body_len: staged.body_len,
                head_len: staged.head_len,
                truncated: Some(staged.truncated),
            };
            let inspection = wasm.inspect(
                &InspectMeta {
                    spec: eff.inspect.clone(),
                    resp,
                },
                &staged.bytes,
            );
            Ok(serde_json::json!({
                "status": status,
                "final_url": raw.final_url,
                "headers": headers,
                "bytes": len,
                "ms": raw.ms,
                "body": body,
                "inspect": inspection,
            }))
        })();

        if res.is_err()
            && let Some(b) = body
        {
            bodies.release(fs, b.handle);
        }
        if let Some(ref s) = slot
            && !kept
        {
            bodies.discard_slot(fs, &s.dir);
        }
        res
    }

    fn do_browser(
        &self,
        eff: &BrowserLoadEffect,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
    ) -> Result<Value, OpError> {
        let Some(bridge) = bridge else {
            return Err(OpError::new(
                OpErrKind::Unsupported,
                "no embedded browser in this host",
            ));
        };
        let url = eff
            .req
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let timeout_ms = eff
            .req
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .filter(|&t| t > 0)
            .unwrap_or(30_000);
        let capture_pdf = eff
            .req
            .get("capture_pdf")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let user_agent = if eff.req.get("ua").and_then(Value::as_str) == Some("plain") {
            Some("plain".to_owned())
        } else {
            None
        };

        let raw = bridge
            .load(&BrowserLoadRequest {
                url,
                timeout_ms,
                capture_pdf,
                user_agent,
            })
            .map_err(|e| OpError::new(OpErrKind::Network, e.to_string()))?;

        let mut pdf_ref: Option<BodyRef> = None;
        let mut page_ref: Option<BodyRef> = None;
        let mut slot: Option<Slot> = None;
        let mut committed = false;

        let res: Result<Value, OpError> = (|| {
            let mut spec = eff.inspect.clone();
            let staged;
            let mut headers = BTreeMap::new();
            if let Some(ref pdf) = raw.pdf {
                let s = bodies
                    .alloc_slot(fs, clock.now_ms())
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                fs.write_bytes(&s.path, &pdf.bytes)
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                staged = stage_file_with(fs, &s.path, Some(pdf.bytes.len()))
                    .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
                pdf_ref = Some(bodies.put_file(
                    s.path.clone(),
                    s.dir.clone(),
                    staged.body_len,
                    Some(eff.run),
                ));
                slot = Some(s);
                let requested = eff
                    .inspect
                    .get("requested")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let route = eff
                    .inspect
                    .get("route")
                    .cloned()
                    .unwrap_or_else(|| Value::String(eff.route.clone()));
                spec = serde_json::json!({
                    "expect": "pdf",
                    "requested": requested,
                    "route": route,
                });
                headers.insert("content-type".to_owned(), "application/pdf".to_owned());
            } else if let Some(ref html) = raw.page_html {
                let bytes = html.as_bytes().to_vec();
                staged = stage_bytes(&bytes, "page");
                match bodies.put_memory(bytes, Some(eff.run)) {
                    Ok(p) => page_ref = Some(p),
                    Err(e) if e.kind == OpErrKind::TooLarge => {}
                    Err(e) => return Err(e),
                }
                headers.insert(
                    "content-type".to_owned(),
                    "text/html; charset=utf-8".to_owned(),
                );
            } else {
                staged = stage_bytes(&[], "page");
            }

            let status = if raw.status > 0 { raw.status } else { 200 };
            let resp = InspectResp {
                status,
                final_url: raw.final_url.clone(),
                headers,
                body_len: staged.body_len,
                head_len: staged.head_len,
                truncated: Some(staged.truncated),
            };
            let inspection = wasm.inspect(&InspectMeta { spec, resp }, &staged.bytes);
            committed = true;
            Ok(serde_json::json!({
                "final_url": raw.final_url,
                "status": if raw.status > 0 { Some(raw.status) } else { None },
                "ms": raw.ms,
                "pdf": pdf_ref,
                "page": page_ref,
                "url_trail": raw.url_trail,
                "inspect": inspection,
            }))
        })();

        if !committed {
            if let Some(p) = pdf_ref {
                bodies.release(fs, p.handle);
            }
            if let Some(p) = page_ref {
                bodies.release(fs, p.handle);
            }
            if let Some(ref s) = slot
                && pdf_ref.is_none()
            {
                bodies.discard_slot(fs, &s.dir);
            }
        }
        res
    }

    pub fn fail(
        &mut self,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        cb: &mut dyn RunnerCallbacks,
        err_msg: &str,
    ) {
        if self.failed {
            return;
        }
        self.failed = true;
        cb.on_log("error", &format!("engine failure: {err_msg}"));
        self.pending_commands.clear();
        self.pending_completions.clear();
        self.completion_bodies.clear();
        self.dispatched_ops.clear();
        self.stall_strikes = 0;
        self.dump_sent = false;
        let unfinished: Vec<RunRec> = self
            .runs
            .values()
            .filter(|r| r.started && !r.finished)
            .cloned()
            .collect();
        self.ops.clear();
        self.runs.clear();
        bodies.release_all(fs, None);
        for r in unfinished {
            cb.on_run_finished(synthetic_report(&r));
        }
        if let Err(e) = wasm.reset_engine() {
            cb.on_log("error", &format!("resetEngine failed: {e}"));
        }
        self.last_out = None;
        self.needs_configure = true;
        cb.on_engine_failure(err_msg);
    }

    pub fn is_stalled(&self) -> bool {
        let Some(ref out) = self.last_out else {
            return false;
        };
        let waiting_user = out
            .stats
            .get("waiting_user")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.ops.is_empty()
            && self.pending_commands.is_empty()
            && self.pending_completions.is_empty()
            && self.dispatched_ops.is_empty()
            && !out.more
            && out.next_timer.is_none()
            && waiting_user == 0
    }

    pub fn stall_check(
        &mut self,
        wasm: &mut WasmHost,
        bodies: &mut BodyStore,
        fs: &dyn FsBackend,
        cb: &mut dyn RunnerCallbacks,
    ) {
        if self.failed || self.disposed || self.active_runs() == 0 {
            self.stall_strikes = 0;
            return;
        }
        if self.is_stalled() {
            self.stall_strikes += 1;
            if self.stall_strikes >= 3 && self.dump_sent {
                self.fail(wasm, bodies, fs, cb, "engine stalled");
                return;
            }
            if self.stall_strikes >= 2 && !self.dump_sent {
                self.dump_sent = true;
                self.send(vec![Command::DumpState]);
            }
        } else {
            self.stall_strikes = 0;
        }
    }

    pub fn dispose(&mut self, bodies: &mut BodyStore, fs: &dyn FsBackend) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        self.pending_commands.clear();
        self.pending_completions.clear();
        self.dispatched_ops.clear();
        self.ops.clear();
        bodies.release_all(fs, None);
    }
}

fn body_handles(ok: &Value) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(obj) = ok.as_object() else {
        return out;
    };
    for key in ["body", "pdf", "page"] {
        if let Some(h) = obj
            .get(key)
            .and_then(Value::as_object)
            .and_then(|r| r.get("handle"))
            .and_then(Value::as_u64)
        {
            out.push(h);
        }
    }
    out
}

pub fn synthetic_report(r: &RunRec) -> RunReport {
    let mut saved = 0u64;
    let items: Vec<ItemReport> = r
        .items
        .iter()
        .map(|(item_id, key)| {
            let outcome = match r.saved.get(item_id) {
                Some(done) => {
                    saved += 1;
                    done.clone()
                }
                None => Outcome::NeedsUser {
                    why: "engine_restarted".to_owned(),
                    handoff: Handoff::default(),
                },
            };
            ItemReport {
                item: *item_id,
                key: key.clone(),
                outcome,
                trace: Some(Vec::new()),
            }
        })
        .collect();
    let needs_user = (items.len() as u64).saturating_sub(saved);
    let mut counts = BTreeMap::new();
    counts.insert("saved".into(), saved);
    counts.insert("skipped".into(), 0);
    counts.insert("not_found".into(), 0);
    counts.insert("needs_user".into(), needs_user);
    counts.insert("blocked".into(), 0);
    counts.insert("deferred".into(), 0);
    counts.insert("cancelled".into(), 0);
    counts.insert("failed".into(), 0);

    let mut ledger = BTreeMap::new();
    for k in [
        "hour",
        "hour_cap",
        "day",
        "day_cap",
        "mb_hour",
        "mb_hour_cap",
    ] {
        ledger.insert(k.to_owned(), 0);
    }

    RunReport {
        run: r.run,
        counts,
        items,
        ledger,
        halted: None,
        engine_restarts: Some(1),
    }
}

/// Helper used by `institutions` / `service` to deserialize JSON leniently.
pub fn from_json_lenient<T: DeserializeOwned>(v: Value) -> Result<T, serde_json::Error> {
    serde_json::from_value(v)
}

pub fn unique_strings(list: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(list.len());
    for s in list {
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::db::libraries::upsert_group_library;
    use zn_base::error::CoreError;
    use crate::fulltext::wasm::{EngineBridgeError, FulltextEngineBackend};

    mod parity;

    #[derive(Default)]
    struct MemFs(RefCell<HashMap<String, Vec<u8>>>);
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.0
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("missing: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, dir: &str) -> CoreResult<Vec<String>> {
            let prefix = format!("{}/", dir.trim_end_matches('/'));
            Ok(self
                .0
                .borrow()
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
                .collect())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            Ok(self.0.borrow().get(path).map_or(0, |v| v.len() as u64))
        }
    }

    #[test]
    fn institutions_config_presets_and_validation() {
        // Default = no institution (open access only until user selects one)
        let cfg = build_engine_config(&FulltextSettings::default(), BuildOptions::default());
        assert_eq!(cfg.institution.get("name").and_then(Value::as_str), Some("No institution"));
        assert_eq!(cfg.inst.get("enabled").and_then(Value::as_bool), Some(false));
        assert_eq!(cfg.inst.get("login_mode").and_then(Value::as_str), Some("handoff"));

        // Embedded browser switches login_mode to window unless forced to handoff
        let cfg_win = build_engine_config(&FulltextSettings::default(), BuildOptions { embedded_browser: true });
        assert_eq!(cfg_win.inst.get("login_mode").and_then(Value::as_str), Some("window"));

        let mut s = FulltextSettings::default();
        s.institution = Some(
            normalize_institution(&serde_json::json!({
                "id": "ucl",
                "loginMode": "handoff"
            }))
            .unwrap(),
        );
        let cfg_ucl = build_engine_config(&s, BuildOptions { embedded_browser: true });
        assert_eq!(cfg_ucl.inst.get("login_mode").and_then(Value::as_str), Some("handoff"));
        assert_eq!(cfg_ucl.institution.get("openathens_domain").and_then(Value::as_str), Some("ucl.ac.uk"));
        assert_eq!(cfg_ucl.institution.get("ezproxy").unwrap(), &Value::Null);

        // None = open access only; invalid proxy rejected
        let none = normalize_institution(&serde_json::json!({ "id": "none" })).unwrap();
        let res_none = resolve_institution(Some(&none));
        assert!(!res_none.enabled);
        assert!(parse_proxy_prefix("https://user:pass@proxy.edu").is_err());
        assert!(parse_proxy_prefix("https://proxy.edu:8080").is_err());
        let ok_p = parse_proxy_prefix("login.example.idm.oclc.org/login?url=").unwrap();
        assert_eq!(ok_p.login_host, "login.example.idm.oclc.org");
        assert_eq!(ok_p.suffix, "example.idm.oclc.org");

        // Warm-up target precedence
        let r_ucl = resolve_institution(s.institution.as_ref());
        let w = warmup_target(&r_ucl.engine).unwrap();
        assert!(w.url.starts_with("https://go.openathens.net/redirector/ucl.ac.uk?url="));
        assert_eq!(w.realm, "openathens");

        // Preset search
        assert!(search_presets("oxford").iter().any(|p| p.id == "oxford"));
        assert_eq!(presets().len(), 31);
    }

    #[test]
    fn parse_federation_search_puts_uk_first_and_filters_hidden() {
        let input = serde_json::json!([
            { "type": "sp", "entityID": "https://sp.test/1", "title": "Not IdP" },
            { "type": "idp", "entityID": "https://hidden.test/idp", "title": "Hidden", "hidden": true },
            { "type": "idp", "entityID": "https://us.test/idp", "title": "US Univ", "domain": "us.edu,other.edu" },
            { "type": "idp", "entityID": "https://uk.test/idp", "title_langs": { "en": "UK Univ" }, "registrationAuthority": ["http://ukfederation.org.uk"] }
        ]);
        let hits = parse_federation_search(&input);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].name, "UK Univ");
        assert!(hits[0].uk_federation);
        assert_eq!(hits[1].name, "US Univ");
        assert_eq!(hits[1].domain, "us.edu");
    }

    #[test]
    fn persist_store_survives_reload() {
        let fs = MemFs::default();
        let path = "/mem/fulltext-state.json".to_owned();
        let mut a = PersistStore::load(&fs, Some(path.clone()));
        a.set(&fs, "ledger", serde_json::json!({ "committed": [[1, 2]], "reserved": [] }));
        a.set(&fs, "halts", serde_json::json!({ "inst_until": 0, "hosts": {} }));

        let b = PersistStore::load(&fs, Some(path));
        let p = b.get();
        assert_eq!(p.ledger.unwrap()["committed"], serde_json::json!([[1, 2]]));
        assert_eq!(p.halts.unwrap()["inst_until"], serde_json::json!(0));
    }

    #[test]
    fn snapshot_items_carries_group_permissions_and_attachment_status() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::default();
        let g = upsert_group_library(
            &db,
            &zn_db::db::libraries::GroupInfo {
                group_id: 55,
                name: "Group 55".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap()
        .id;

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
             VALUES('ITEM0001', 'journalArticle', NULL, ?, 'Shared', '{\"title\":\"Shared\",\"DOI\":\"10.1/abc\"}', '2024-01-01', '2024-01-01')",
            &[SqlValue::Integer(g)],
        )
        .unwrap();

        let snap = snapshot_items_with(&db, &fs, None, &["ITEM0001".into(), "MISSING1".into()], 1).unwrap();
        assert_eq!(snap.missing, vec!["MISSING1"]);
        assert_eq!(snap.items.len(), 1);
        assert_eq!(snap.items[0].snapshot.key, format!("{g}/ITEM0001"));
        assert_eq!(snap.items[0].snapshot.library.kind, "group");
        assert!(snap.items[0].snapshot.library.files_editable);
        assert_eq!(snap.items[0].snapshot.fields.doi, "10.1/abc");

        db.execute(
            "UPDATE libraries SET files_editable = 0 WHERE id = ?",
            &[SqlValue::Integer(g)],
        )
        .unwrap();
        let snap2 = snapshot_items_with(&db, &fs, None, &["ITEM0001".into()], 1).unwrap();
        assert!(!snap2.items[0].snapshot.library.files_editable);
    }

    #[test]
    fn stage_bytes_cuts_page_and_heads_tails_pdf() {
        let pdf = vec![b'x'; PDF_HEAD + PDF_TAIL + 100];
        let s = stage_bytes(&pdf, "pdf");
        assert_eq!(s.bytes.len(), PDF_HEAD + PDF_TAIL);
        assert_eq!(s.head_len, Some(PDF_HEAD));
        assert!(!s.truncated);
        assert_eq!(s.body_len, pdf.len());

        let page = vec![b'a'; INSPECT_TEXT_MAX + 50];
        let sp = stage_bytes(&page, "page");
        assert_eq!(sp.bytes.len(), INSPECT_TEXT_MAX);
        assert!(sp.truncated);
        assert_eq!(sp.body_len, page.len());
    }

    #[test]
    fn runner_handles_engine_failure_and_synthetic_report() {
        struct TrapEngine;
        impl FulltextEngineBackend for TrapEngine {
            fn step_json(&mut self, _: &str) -> Result<String, EngineBridgeError> {
                Err(EngineBridgeError::Trap(crate::fulltext::wasm::EngineTrap::new("trap", "boom")))
            }
            fn inspect_json(&mut self, _: &str, _: &[u8]) -> Result<String, EngineBridgeError> {
                Ok("{}".into())
            }
            fn login_state_json(&mut self, _: &str, _: &str) -> Result<String, EngineBridgeError> {
                Ok("{}".into())
            }
            fn reset_engine(&mut self) -> Result<(), EngineBridgeError> {
                Ok(())
            }
            fn reinit_engine(&mut self) -> Result<(), EngineBridgeError> {
                Ok(())
            }
            fn reinit_pure(&mut self) -> Result<(), EngineBridgeError> {
                Ok(())
            }
        }
        struct Cb {
            reports: Vec<RunReport>,
            failures: Vec<String>,
        }
        impl RunnerCallbacks for Cb {
            fn on_run_finished(&mut self, report: RunReport) {
                self.reports.push(report);
            }
            fn on_engine_failure(&mut self, err: &str) {
                self.failures.push(err.to_owned());
            }
        }

        let mut wasm = WasmHost::new(Box::new(TrapEngine));
        let mut bodies = BodyStore::new("/tmp/test-bodies");
        let fs = MemFs::default();
        let mut state = PersistStore::load(&fs, None);
        let mut runner = Runner::new();
        let mut cb = Cb {
            reports: Vec::new(),
            failures: Vec::new(),
        };

        runner.send(vec![Command::StartRun {
            run: 1,
            mode: "oa_only".into(),
            interactive: false,
            items: vec![ItemSnapshot {
                item: 1,
                key: "1/ABCD1234".into(),
                library: ItemLibrary {
                    id: 1,
                    kind: "user".into(),
                    files_editable: true,
                    name: "My Library".into(),
                },
                regular: true,
                feed: false,
                item_type: "journalArticle".into(),
                title: "Paper".into(),
                fields: ItemFields {
                    doi: "10.1/1".into(),
                    pmid: "".into(),
                    pmcid: "".into(),
                    url: "".into(),
                    archive_id: "".into(),
                    extra: "".into(),
                },
                pdf_attachments: 0,
                best_attachment: BestAttachment {
                    kind: "none".into(),
                    exists: None,
                },
            }],
            resume: Vec::new(),
        }]);
        runner.step_once(&mut wasm, &mut bodies, &mut state, &fs, None, &mut cb, 0, 0);
        assert!(runner.failed);
        assert!(runner.needs_configure);
        assert_eq!(cb.failures.len(), 1);
        assert_eq!(cb.reports.len(), 1);
        assert_eq!(cb.reports[0].engine_restarts, Some(1));
        assert!(matches!(
            cb.reports[0].items[0].outcome,
            Outcome::NeedsUser { ref why, .. } if why == "engine_restarted"
        ));
    }
}
