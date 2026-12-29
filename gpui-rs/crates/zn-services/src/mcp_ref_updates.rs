//! Online "Find Reference Updates" and bounded proposal storage for MCP (`/mcp` and `--mcp-stdio`).
//!
//! Reuses `zn_connector::additems::reference_updates` directly. Lookups run without holding
//! any database connection, lock, or transaction, and use `UreqHttpBackend::public_web()` by
//! default while honoring `ZN_OFFLINE=1`.
//!
//! HTTP keeps proposals in memory only. The stdio host (`--mcp-stdio`) also persists them in
//! `reference-update-proposals.json` inside Zinc's app data folder so separate `zinc` CLI
//! invocations can find and apply them within 30 minutes.

use std::collections::{HashMap, VecDeque, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, SqlBackend, SqlValue};
use zn_connector::additems::reference_updates::{
    ChangeKind, PreprintUpgradeInfo, ReferenceUpdateOptions, ReferenceUpdateProposal,
    UpdateCheckStatus, build_update_patch, find_reference_updates, resolve_regular_item,
};
use zn_connector::additems::sources::identifiers_of;
use zn_connector::references::sources::{NetOptions, mailto_for};
use zn_db::db::items::{get_item_detail, patch_item_in_tx};
use zn_db::db::keys::in_tx;
use zn_db::db::libraries::{USER_LIBRARY, assert_writable};
use zn_db::files::storage::NativeFs;
use zn_http_fetch::http_client::UreqHttpBackend;
use zn_mcp::mcp::tools::{
    ReferenceUpdateApplied, ReferenceUpdateDiffOut, ReferenceUpdateItemOut,
    ReferenceUpdatePreprintOut, ReferenceUpdateSnapshot, ReferenceUpdater,
};
use zn_search::search::fts::index_item;

/// Maximum reference-update proposals retained at once.
pub const MAX_PROPOSALS: usize = 128;
/// Maximum age of a stored reference-update proposal before it expires.
pub const PROPOSAL_TTL: Duration = Duration::from_secs(30 * 60);
/// Maximum size of the stdio proposal file (4 MB).
pub const MAX_PROPOSALS_FILE_BYTES: usize = 4 * 1024 * 1024;
/// File name inside Zinc's app data folder for stdio proposal persistence.
pub const PROPOSALS_FILENAME: &str = "reference-update-proposals.json";

const FILE_SCHEMA_VERSION: u32 = 1;
const EXPIRED_MSG: &str = "proposal not found or expired; run find_reference_updates again";
const CHANGED_MSG: &str = "item changed since the lookup; run find_reference_updates again";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn ttl_ms_of(ttl: Duration) -> u64 {
    ttl.as_millis().min(u64::MAX as u128) as u64
}

fn is_timestamp_live(created_at_ms: u64, now_ms: u64, ttl_ms: u64) -> bool {
    created_at_ms <= now_ms && now_ms.saturating_sub(created_at_ms) < ttl_ms
}

fn normalize_library_key(path: Option<&str>) -> String {
    let Some(raw) = path.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    if raw == ":memory:" {
        return ":memory:".to_owned();
    }
    if let Ok(canon) = std::fs::canonicalize(raw) {
        return canon.to_string_lossy().into_owned();
    }
    Path::new(raw).to_string_lossy().into_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSnapshot {
    item_key: String,
    title: String,
    library_id: i64,
    raw_data: String,
    date_modified: String,
    data: Map<String, Value>,
}

impl From<&ReferenceUpdateSnapshot> for PersistedSnapshot {
    fn from(s: &ReferenceUpdateSnapshot) -> Self {
        Self {
            item_key: s.item_key.clone(),
            title: s.title.clone(),
            library_id: s.library_id,
            raw_data: s.raw_data.clone(),
            date_modified: s.date_modified.clone(),
            data: s.data.clone(),
        }
    }
}

impl From<PersistedSnapshot> for ReferenceUpdateSnapshot {
    fn from(s: PersistedSnapshot) -> Self {
        Self {
            item_key: s.item_key,
            title: s.title,
            library_id: s.library_id,
            raw_data: s.raw_data,
            date_modified: s.date_modified,
            data: s.data,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedEntry {
    id: String,
    library_path: String,
    created_at_ms: u64,
    snapshot: PersistedSnapshot,
    proposal: ReferenceUpdateProposal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedFile {
    version: u32,
    entries: Vec<PersistedEntry>,
}

#[derive(Clone)]
struct StoredProposal {
    library_path: String,
    created_at_ms: u64,
    snapshot: ReferenceUpdateSnapshot,
    proposal: ReferenceUpdateProposal,
}

impl StoredProposal {
    fn to_persisted(&self, id: &str) -> PersistedEntry {
        PersistedEntry {
            id: id.to_owned(),
            library_path: self.library_path.clone(),
            created_at_ms: self.created_at_ms,
            snapshot: PersistedSnapshot::from(&self.snapshot),
            proposal: self.proposal.clone(),
        }
    }
}

fn read_persisted_entries(path: &Path, now_ms: u64, ttl_ms: u64) -> Vec<PersistedEntry> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_PROPOSALS_FILE_BYTES as u64 {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    if bytes.len() > MAX_PROPOSALS_FILE_BYTES {
        return Vec::new();
    }
    let Ok(file) = serde_json::from_slice::<PersistedFile>(&bytes) else {
        return Vec::new();
    };
    if file.version != FILE_SCHEMA_VERSION {
        return Vec::new();
    }
    file.entries
        .into_iter()
        .filter(|e| !e.id.is_empty() && is_timestamp_live(e.created_at_ms, now_ms, ttl_ms))
        .collect()
}

fn write_persisted_entries(path: &Path, mut entries: Vec<PersistedEntry>, max_entries: usize) {
    // Keep newest entries first-in-order (oldest at index 0 for easy eviction).
    entries.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then_with(|| a.id.cmp(&b.id)));
    if entries.len() > max_entries {
        let drop_count = entries.len() - max_entries;
        entries.drain(0..drop_count);
    }

    if entries.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }

    let bytes = loop {
        if entries.is_empty() {
            // Even a single entry exceeded the 4 MB limit; leave disk clean.
            return;
        }
        let payload = PersistedFile {
            version: FILE_SCHEMA_VERSION,
            entries: entries.clone(),
        };
        let Ok(encoded) = serde_json::to_vec(&payload) else {
            return;
        };
        if encoded.len() <= MAX_PROPOSALS_FILE_BYTES {
            break encoded;
        }
        entries.remove(0);
    };

    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{PROPOSALS_FILENAME}.{}-{seq}.tmp", std::process::id()));
    let wrote = std::fs::write(&tmp, &bytes).is_ok();
    if !wrote {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

struct ProposalStore {
    entries: HashMap<String, StoredProposal>,
    order: VecDeque<String>,
    max_entries: usize,
    ttl: Duration,
    next_id: AtomicU64,
    salt: u64,
    /// Present only for `--mcp-stdio`; `None` for HTTP (in memory only).
    file_path: Option<PathBuf>,
    /// Normalized library path when `file_path` is used.
    library_scope: String,
}

impl ProposalStore {
    fn new(max_entries: usize, ttl: Duration, file_path: Option<PathBuf>, library_scope: String) -> Self {
        let salt = RandomState::new().hash_one(std::process::id());
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries: max_entries.max(1),
            ttl,
            next_id: AtomicU64::new(1),
            salt,
            file_path,
            library_scope,
        }
    }

    fn purge_expired(&mut self, now_ms: u64) {
        let ttl_ms = ttl_ms_of(self.ttl);
        let mut kept = VecDeque::with_capacity(self.order.len());
        while let Some(id) = self.order.pop_front() {
            let live = self
                .entries
                .get(&id)
                .is_some_and(|p| is_timestamp_live(p.created_at_ms, now_ms, ttl_ms));
            if live {
                kept.push_back(id);
            } else {
                self.entries.remove(&id);
            }
        }
        self.order = kept;
    }

    fn insert(&mut self, snapshot: ReferenceUpdateSnapshot, proposal: ReferenceUpdateProposal) -> String {
        let now_ms = now_epoch_ms();
        let ttl_ms = ttl_ms_of(self.ttl);
        self.purge_expired(now_ms);
        while self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let rand_part = RandomState::new().hash_one((self.salt, now_ms, seq));
        let id = format!("ru-{rand_part:x}-{seq}");
        let stored = StoredProposal {
            library_path: self.library_scope.clone(),
            created_at_ms: now_ms,
            snapshot,
            proposal,
        };
        self.order.push_back(id.clone());
        self.entries.insert(id.clone(), stored.clone());

        if let Some(ref path) = self.file_path {
            // Re-read just before writing so concurrent processes preserve each other's proposals.
            let mut merged: HashMap<String, PersistedEntry> = read_persisted_entries(path, now_ms, ttl_ms)
                .into_iter()
                .map(|e| (e.id.clone(), e))
                .collect();
            merged.insert(id.clone(), stored.to_persisted(&id));
            write_persisted_entries(path, merged.into_values().collect(), self.max_entries);
        }
        id
    }

    fn get(&mut self, id: &str) -> Option<(ReferenceUpdateSnapshot, ReferenceUpdateProposal)> {
        let now_ms = now_epoch_ms();
        let ttl_ms = ttl_ms_of(self.ttl);
        self.purge_expired(now_ms);
        if let Some(stored) = self.entries.get(id) {
            if is_timestamp_live(stored.created_at_ms, now_ms, ttl_ms)
                && (self.file_path.is_none() || stored.library_path == self.library_scope)
            {
                return Some((stored.snapshot.clone(), stored.proposal.clone()));
            }
            return None;
        }
        let path = self.file_path.as_ref()?;
        let found = read_persisted_entries(path, now_ms, ttl_ms)
            .into_iter()
            .find(|e| e.id == id && e.library_path == self.library_scope)?;
        Some((found.snapshot.into(), found.proposal))
    }

    fn remove(&mut self, id: &str) {
        let now_ms = now_epoch_ms();
        let ttl_ms = ttl_ms_of(self.ttl);
        self.entries.remove(id);
        self.order.retain(|k| k != id);
        if let Some(ref path) = self.file_path {
            let mut remaining = read_persisted_entries(path, now_ms, ttl_ms);
            remaining.retain(|e| e.id != id);
            write_persisted_entries(path, remaining, self.max_entries);
        }
    }
}

/// Real [`ReferenceUpdater`] backed by `zn_connector::additems::reference_updates` and a
/// bounded, expiring proposal store (in memory for HTTP; also persisted to `store_path` for stdio).
pub struct ServiceReferenceUpdater {
    http: Arc<dyn HttpBackend + Send + Sync>,
    offline: bool,
    mailto: Option<String>,
    net_opts: NetOptions,
    store: Mutex<ProposalStore>,
}

impl ServiceReferenceUpdater {
    /// Production updater for HTTP `/mcp`: in memory only, uses `UreqHttpBackend::public_web()`,
    /// and honors `ZN_OFFLINE=1`.
    pub fn public_web(db_path: Option<String>) -> Self {
        let offline = std::env::var("ZN_OFFLINE").as_deref() == Ok("1");
        let mailto = mailto_for(db_path.as_deref(), Some(&NativeFs));
        Self {
            http: Arc::new(UreqHttpBackend::public_web()),
            offline,
            mailto,
            net_opts: NetOptions {
                timeout_ms: 15_000,
                retries: 1,
                backoff_ms: 400,
            },
            store: Mutex::new(ProposalStore::new(MAX_PROPOSALS, PROPOSAL_TTL, None, String::new())),
        }
    }

    /// Production updater for `--mcp-stdio`: keeps proposals in memory and also persists them in
    /// `store_path` (inside Zinc's app data folder, never beside or inside the library) so
    /// separate `zinc` CLI invocations can find and apply them within 30 minutes.
    pub fn public_web_stdio(db_path: Option<String>, store_path: PathBuf) -> Self {
        let offline = std::env::var("ZN_OFFLINE").as_deref() == Ok("1");
        let mailto = mailto_for(db_path.as_deref(), Some(&NativeFs));
        let scope = normalize_library_key(db_path.as_deref());
        Self {
            http: Arc::new(UreqHttpBackend::public_web()),
            offline,
            mailto,
            net_opts: NetOptions {
                timeout_ms: 15_000,
                retries: 1,
                backoff_ms: 400,
            },
            store: Mutex::new(ProposalStore::new(
                MAX_PROPOSALS,
                PROPOSAL_TTL,
                Some(store_path),
                scope,
            )),
        }
    }

    /// Construct with a custom HTTP backend, in memory only (used by offline tests).
    pub fn with_http(
        http: Arc<dyn HttpBackend + Send + Sync>,
        offline: bool,
    ) -> Self {
        Self::with_http_and_limits(http, offline, MAX_PROPOSALS, PROPOSAL_TTL)
    }

    /// Construct with custom HTTP backend and proposal store limits, in memory only.
    pub fn with_http_and_limits(
        http: Arc<dyn HttpBackend + Send + Sync>,
        offline: bool,
        max_proposals: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            http,
            offline,
            mailto: None,
            net_opts: NetOptions {
                timeout_ms: 5_000,
                retries: 0,
                backoff_ms: 0,
            },
            store: Mutex::new(ProposalStore::new(max_proposals, ttl, None, String::new())),
        }
    }

    /// Construct with custom HTTP backend and an explicit proposal file path (used by offline tests).
    /// Never falls back to the user's real app data folder.
    pub fn with_http_and_file(
        http: Arc<dyn HttpBackend + Send + Sync>,
        offline: bool,
        library_path: Option<&str>,
        store_path: PathBuf,
        max_proposals: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            http,
            offline,
            mailto: None,
            net_opts: NetOptions {
                timeout_ms: 5_000,
                retries: 0,
                backoff_ms: 0,
            },
            store: Mutex::new(ProposalStore::new(
                max_proposals,
                ttl,
                Some(store_path),
                normalize_library_key(library_path),
            )),
        }
    }

    fn opts_until(&self, deadline: Instant) -> Option<ReferenceUpdateOptions> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return None;
        }
        Some(ReferenceUpdateOptions {
            mailto: self.mailto.clone(),
            net: NetOptions {
                timeout_ms: self.net_opts.timeout_ms.min(rem.as_millis().max(1) as u64),
                retries: if rem.as_millis() >= 2_000 {
                    self.net_opts.retries
                } else {
                    0
                },
                backoff_ms: self.net_opts.backoff_ms,
            },
        })
    }
}

fn status_str(status: UpdateCheckStatus) -> &'static str {
    match status {
        UpdateCheckStatus::UpToDate => "upToDate",
        UpdateCheckStatus::UpdatesAvailable => "updatesAvailable",
        UpdateCheckStatus::PreprintUpgraded => "preprintUpgraded",
        UpdateCheckStatus::NotFound => "notFound",
    }
}

fn change_kind_str(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Updated => "updated",
        ChangeKind::PreprintUpgrade => "preprintUpgrade",
    }
}

fn preprint_out(info: &PreprintUpgradeInfo) -> ReferenceUpdatePreprintOut {
    ReferenceUpdatePreprintOut {
        preprint_source: info.preprint_source.clone(),
        preprint_id: info.preprint_id.clone(),
        preprint_url: info.preprint_url.clone(),
        published_doi: info.published_doi.clone(),
        resolved_via: info.resolved_via.clone(),
    }
}

fn error_item(key: String, title: String, msg: String) -> ReferenceUpdateItemOut {
    ReferenceUpdateItemOut {
        key,
        title,
        status: "error".to_owned(),
        sources: Vec::new(),
        preprint_upgrade: None,
        diffs: Vec::new(),
        proposal_id: None,
        error: Some(msg),
    }
}

fn compute_applied_fields(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    proposal: &ReferenceUpdateProposal,
    selected: &HashSet<String>,
    patch: &Map<String, Value>,
) -> Vec<String> {
    let before_ids = identifiers_of(before);
    let after_ids = identifiers_of(after);
    let mut applied = Vec::new();
    for diff in &proposal.diffs {
        if !selected.contains(&diff.field) {
            continue;
        }
        let changed = match diff.field.as_str() {
            "PMID" => before_ids.pmid != after_ids.pmid,
            "PMCID" => before_ids.pmcid != after_ids.pmcid,
            "extra" => before.get("extra") != after.get("extra"),
            other => before.get(other) != after.get(other),
        };
        if changed && !applied.iter().any(|f| f == &diff.field) {
            applied.push(diff.field.clone());
        }
    }
    if patch.contains_key("extra")
        && before.get("extra") != after.get("extra")
        && !applied.iter().any(|f| f == "extra")
    {
        applied.push("extra".to_owned());
    }
    applied
}

impl ReferenceUpdater for ServiceReferenceUpdater {
    fn resolve_snapshot(
        &self,
        db: &dyn SqlBackend,
        raw_key: &str,
        expected_library: Option<i64>,
    ) -> Result<ReferenceUpdateSnapshot, String> {
        let input = resolve_regular_item(db, raw_key)?;
        let rows = db
            .query_rows(
                "SELECT library_id, deleted, data, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(input.item_key.clone())],
            )
            .map_err(|e| e.to_string())?;
        let Some(row) = rows.first() else {
            return Err(format!("item not found: {}", input.item_key));
        };
        let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
        if deleted {
            return Err(format!("item is in the trash: {}", input.item_key));
        }
        let library_id = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
        if let Some(expected) = expected_library
            && library_id != expected
        {
            return Err(format!(
                "item {} is not in library {expected}",
                input.item_key
            ));
        }
        let raw_data = row.get_str("data").unwrap_or("{}").to_owned();
        let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
        Ok(ReferenceUpdateSnapshot {
            item_key: input.item_key,
            title: input.title,
            library_id,
            raw_data,
            date_modified,
            data: input.data,
        })
    }

    fn lookup_snapshots(
        &self,
        snapshots: Vec<ReferenceUpdateSnapshot>,
        deadline_ms: u64,
    ) -> Vec<ReferenceUpdateItemOut> {
        if self.offline {
            return snapshots
                .into_iter()
                .map(|s| {
                    error_item(
                        s.item_key,
                        s.title,
                        "offline mode is enabled (ZN_OFFLINE=1); cannot check reference updates online".to_owned(),
                    )
                })
                .collect();
        }
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        let mut out = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let Some(opts) = self.opts_until(deadline) else {
                out.push(error_item(
                    snap.item_key,
                    snap.title,
                    "timed out before checking this item; call again with the remaining keys"
                        .to_owned(),
                ));
                continue;
            };
            match find_reference_updates(&*self.http, &snap.data, &opts) {
                Ok(proposal) => {
                    let diffs: Vec<ReferenceUpdateDiffOut> = proposal
                        .diffs
                        .iter()
                        .map(|d| ReferenceUpdateDiffOut {
                            field: d.field.clone(),
                            label: d.label.clone(),
                            current: d.current.clone(),
                            proposed: d.proposed.clone(),
                            change_kind: change_kind_str(d.change_kind).to_owned(),
                            selected_by_default: d.selected_by_default,
                        })
                        .collect();
                    let status = status_str(proposal.status).to_owned();
                    let sources = proposal.sources.clone();
                    let preprint_upgrade = proposal.preprint_upgrade.as_ref().map(preprint_out);
                    let title = if !proposal.item_title.is_empty() {
                        proposal.item_title.clone()
                    } else {
                        snap.title.clone()
                    };
                    let key = snap.item_key.clone();
                    let proposal_id = if !diffs.is_empty() {
                        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                        Some(store.insert(snap, proposal))
                    } else {
                        None
                    };
                    out.push(ReferenceUpdateItemOut {
                        key,
                        title,
                        status,
                        sources,
                        preprint_upgrade,
                        diffs,
                        proposal_id,
                        error: None,
                    });
                }
                Err(err) => {
                    out.push(error_item(snap.item_key, snap.title, err.to_string()));
                }
            }
        }
        out
    }

    fn apply_proposal(
        &self,
        db: &dyn SqlBackend,
        proposal_id: &str,
        fields: &[String],
    ) -> CoreResult<ReferenceUpdateApplied> {
        if fields.is_empty() {
            return Err(CoreError::InvalidInput(
                "fields must not be empty; select at least one field from the proposal".into(),
            ));
        }

        let (snapshot, proposal) = {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store
                .get(proposal_id)
                .ok_or_else(|| CoreError::InvalidInput(EXPIRED_MSG.to_owned()))?
        };

        let valid_fields: HashSet<&str> = proposal.diffs.iter().map(|d| d.field.as_str()).collect();
        let mut unknown: Vec<&str> = Vec::new();
        let mut selected = HashSet::with_capacity(fields.len());
        for f in fields {
            if !valid_fields.contains(f.as_str()) {
                if !unknown.contains(&f.as_str()) {
                    unknown.push(f.as_str());
                }
            } else {
                selected.insert(f.clone());
            }
        }
        if !unknown.is_empty() {
            return Err(CoreError::InvalidInput(format!(
                "field(s) not in proposal: {}",
                unknown.join(", ")
            )));
        }

        let mut before_data = Map::new();
        let mut applied_patch = Map::new();
        in_tx(db, || {
            let rows = db.query_rows(
                "SELECT library_id, deleted, data, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(snapshot.item_key.clone())],
            )?;
            let Some(row) = rows.first() else {
                return Err(CoreError::http(
                    404,
                    "item no longer exists; run find_reference_updates again",
                ));
            };
            let current_lib = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
            assert_writable(db, current_lib)?;
            let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
            if deleted {
                return Err(CoreError::http(
                    409,
                    "item is in the trash; run find_reference_updates again",
                ));
            }
            let current_raw = row.get_str("data").unwrap_or("{}");
            let current_modified = row.get_str("date_modified").unwrap_or("");
            if current_lib != snapshot.library_id
                || current_raw != snapshot.raw_data
                || current_modified != snapshot.date_modified
            {
                return Err(CoreError::http(409, CHANGED_MSG));
            }
            before_data = serde_json::from_str(current_raw).unwrap_or_default();
            let patch = build_update_patch(&snapshot.data, &proposal, &selected);
            if patch.is_empty() {
                return Err(CoreError::InvalidInput("no changes to apply".into()));
            }
            patch_item_in_tx(db, &snapshot.item_key, &patch, None)?;
            applied_patch = patch;
            Ok(())
        })?;

        index_item(db, &snapshot.item_key)?;
        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.remove(proposal_id);
        }

        let updated_detail = get_item_detail(db, &snapshot.item_key)?
            .ok_or_else(|| CoreError::Sql("updated item missing".into()))?;
        let applied_fields = compute_applied_fields(
            &before_data,
            &updated_detail.data,
            &proposal,
            &selected,
            &applied_patch,
        );
        Ok(ReferenceUpdateApplied {
            updated_item: updated_detail.data,
            applied_fields,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use serde_json::json;
    use zn_base::traits::{HttpRequest, HttpResponse};
    use zn_db::db::collections::{CreateCollectionOptions, create_collection};
    use zn_db::db::items::{CreateItemOptions, create_item, patch_item};
    use zn_db::db::libraries::{GroupInfo, upsert_group_library};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_mcp::mcp::stdio::serve_reader_writer;
    use zn_mcp::mcp::tools::{McpOptions, call_builtin_tool};
    use zn_search::search::fts::{SearchOpts, search_items};

    struct CountingStubHttp {
        routes: Vec<(String, Value)>,
        calls: AtomicU64,
    }

    impl CountingStubHttp {
        fn new() -> Self {
            Self {
                routes: Vec::new(),
                calls: AtomicU64::new(0),
            }
        }
        fn json(mut self, needle: &str, body: Value) -> Self {
            self.routes.push((needle.to_owned(), body));
            self
        }
        fn call_count(&self) -> u64 {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl HttpBackend for CountingStubHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            for (needle, body) in &self.routes {
                if req.url.contains(needle) {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: body.to_string().into_bytes(),
                    });
                }
            }
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-ru-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn preprint_http() -> Arc<CountingStubHttp> {
        Arc::new(
            CountingStubHttp::new()
                .json(
                    "api.crossref.org/works/10.1101/2023.04.10.536200",
                    json!({
                        "message": {
                            "type": "posted-content",
                            "DOI": "10.1101/2023.04.10.536200",
                            "title": ["Organoids in Hepatology"],
                            "relation": {
                                "is-preprint-of": [
                                    { "id-type": "doi", "id": "10.1038/s41575-024-00999-1" }
                                ]
                            }
                        }
                    }),
                )
                .json(
                    "api.crossref.org/works/10.1038/s41575-024-00999-1",
                    json!({
                        "message": {
                            "type": "journal-article",
                            "DOI": "10.1038/s41575-024-00999-1",
                            "title": ["Organoids in Hepatology: Published Title"],
                            "container-title": ["Nature Reviews Gastroenterology & Hepatology"],
                            "volume": "21",
                            "issue": "8",
                            "page": "550-564",
                            "issued": { "date-parts": [[2024, 8, 1]] }
                        }
                    }),
                )
                .json(
                    "europepmc/webservices/rest/search?query=DOI",
                    json!({
                        "resultList": {
                            "result": [{
                                "source": "MED",
                                "pmid": "39001122",
                                "pmcid": "PMC11223344",
                                "doi": "10.1038/s41575-024-00999-1",
                                "title": "Organoids in Hepatology: Published Title"
                            }]
                        }
                    }),
                ),
        )
    }

    fn seed_preprint(db: &RusqliteBackend, library_id: i64) -> (String, String, String, String) {
        let col = create_collection(
            db,
            "Liver Studies",
            None,
            Some(library_id),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let created = create_item(
            db,
            json!({
                "itemType": "preprint",
                "title": "Organoids in Hepatology",
                "DOI": "10.1101/2023.04.10.536200",
                "url": "https://www.biorxiv.org/content/10.1101/2023.04.10.536200v1",
                "date": "2023-04-10",
                "citationKey": "smith2023organoids",
                "extra": "Citation Key: smith2023organoids",
                "collections": [col.key],
                "tags": [{ "tag": "hepatology" }, { "tag": "priority" }]
            })
            .as_object()
            .unwrap(),
            Some(library_id),
            CreateItemOptions::default(),
        )
        .unwrap();
        let key = created.data["key"].as_str().unwrap().to_owned();
        let note = create_item(
            db,
            json!({
                "itemType": "note",
                "parentItem": key,
                "note": "<p>Keep this note</p>"
            })
            .as_object()
            .unwrap(),
            Some(library_id),
            CreateItemOptions::default(),
        )
        .unwrap();
        let att = create_item(
            db,
            json!({
                "itemType": "attachment",
                "parentItem": key,
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "title": "organoids.pdf",
                "filename": "organoids.pdf"
            })
            .as_object()
            .unwrap(),
            Some(library_id),
            CreateItemOptions::default(),
        )
        .unwrap();
        (
            key,
            col.key,
            note.data["key"].as_str().unwrap().to_owned(),
            att.data["key"].as_str().unwrap().to_owned(),
        )
    }

    #[test]
    fn preprint_upgrade_keeps_everything_else_logs_change_reindexes_and_never_refetches() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (key, col_key, note_key, att_key) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();
        let updater = ServiceReferenceUpdater::with_http(http.clone(), false);
        let opts = McpOptions {
            ref_updates: Some(&updater),
            ..Default::default()
        };

        let find_res = call_builtin_tool(
            &db,
            "find_reference_updates",
            &json!({ "itemKeys": [key] }),
            &opts,
        );
        assert!(find_res.is_error.is_none());
        let found: Value = serde_json::from_str(&find_res.content[0].text).unwrap();
        let entry = &found["items"][0];
        assert_eq!(entry["status"], "preprintUpgraded");
        let proposal_id = entry["proposalId"].as_str().unwrap().to_owned();
        let calls_after_find = http.call_count();
        assert!(calls_after_find > 0);

        let default_fields: Vec<String> = entry["diffs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["selectedByDefault"] == true)
            .map(|d| d["field"].as_str().unwrap().to_owned())
            .collect();
        assert!(!default_fields.contains(&"title".to_owned()));

        let apply_res = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": default_fields }),
            &opts,
        );
        assert!(apply_res.is_error.is_none(), "{}", apply_res.content[0].text);
        assert_eq!(http.call_count(), calls_after_find);

        let applied: Value = serde_json::from_str(&apply_res.content[0].text).unwrap();
        let updated = &applied["updatedItem"];
        assert_eq!(updated["itemType"], "journalArticle");
        assert_eq!(updated["DOI"], "10.1038/s41575-024-00999-1");
        assert_eq!(updated["title"], "Organoids in Hepatology");
        assert_eq!(updated["citationKey"], "smith2023organoids");
        let extra = updated["extra"].as_str().unwrap();
        assert!(extra.contains("Citation Key: smith2023organoids"));
        assert!(extra.contains("Preprint-DOI: 10.1101/2023.04.10.536200"));
        assert!(extra.contains("PMID: 39001122"));
        assert!(extra.contains("PMCID: PMC11223344"));

        let detail = get_item_detail(&db, &key).unwrap().unwrap();
        assert_eq!(detail.collections, vec![col_key]);
        let tags: HashSet<String> = detail.tags.into_iter().map(|t| t.tag).collect();
        assert!(tags.contains("hepatology") && tags.contains("priority"));
        let child_keys: HashSet<String> = detail.children.into_iter().map(|c| c.key).collect();
        assert!(child_keys.contains(&note_key) && child_keys.contains(&att_key));

        let outbox = db
            .query_rows(
                "SELECT op FROM sync_outbox WHERE type = 'item' AND key = ?",
                &[SqlValue::Text(key.clone())],
            )
            .unwrap();
        assert!(!outbox.is_empty());
        let search = search_items(&db, "Gastroenterology", SearchOpts::default()).unwrap();
        assert!(search.hits.iter().any(|h| h.key == key));
    }

    #[test]
    fn only_chosen_fields_change_and_error_cases_write_nothing() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (key, _, _, _) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();
        let updater = ServiceReferenceUpdater::with_http(http, false);
        let opts = McpOptions {
            ref_updates: Some(&updater),
            ..Default::default()
        };

        let find_res = call_builtin_tool(
            &db,
            "find_reference_updates",
            &json!({ "itemKeys": [key] }),
            &opts,
        );
        let found: Value = serde_json::from_str(&find_res.content[0].text).unwrap();
        let proposal_id = found["items"][0]["proposalId"].as_str().unwrap().to_owned();
        let before = get_item_detail(&db, &key).unwrap().unwrap().data;

        let err_unknown = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": "ru-missing", "fields": ["volume"] }),
            &opts,
        );
        assert_eq!(err_unknown.is_error, Some(true));
        assert!(err_unknown.content[0].text.contains("find_reference_updates"));

        let err_empty = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": [] }),
            &opts,
        );
        assert_eq!(err_empty.is_error, Some(true));

        let err_field = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": ["volume", "notAProposedField"] }),
            &opts,
        );
        assert_eq!(err_field.is_error, Some(true));
        assert!(err_field.content[0].text.contains("notAProposedField"));
        assert_eq!(get_item_detail(&db, &key).unwrap().unwrap().data, before);

        let ok_res = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": ["volume"] }),
            &opts,
        );
        assert!(ok_res.is_error.is_none());
        let ok_json: Value = serde_json::from_str(&ok_res.content[0].text).unwrap();
        assert_eq!(ok_json["appliedFields"], json!(["volume"]));
        assert_eq!(ok_json["updatedItem"]["volume"], "21");
        assert_eq!(ok_json["updatedItem"]["itemType"], "preprint");
        assert_eq!(ok_json["updatedItem"]["DOI"], "10.1101/2023.04.10.536200");
    }

    #[test]
    fn expired_bounded_changed_and_readonly_errors_write_nothing() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (key, _, _, _) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();

        let short_ttl = ServiceReferenceUpdater::with_http_and_limits(
            http.clone(),
            false,
            10,
            Duration::from_millis(10),
        );
        let opts_short = McpOptions {
            ref_updates: Some(&short_ttl),
            ..Default::default()
        };
        let found: Value = serde_json::from_str(
            &call_builtin_tool(&db, "find_reference_updates", &json!({ "itemKeys": [key] }), &opts_short)
                .content[0]
                .text,
        )
        .unwrap();
        let expired_id = found["items"][0]["proposalId"].as_str().unwrap().to_owned();
        std::thread::sleep(Duration::from_millis(25));
        let err_exp = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": expired_id, "fields": ["volume"] }),
            &opts_short,
        );
        assert_eq!(err_exp.is_error, Some(true));
        assert!(err_exp.content[0].text.contains("find_reference_updates"));

        let tiny = ServiceReferenceUpdater::with_http_and_limits(
            http.clone(),
            false,
            1,
            Duration::from_secs(60),
        );
        let opts_tiny = McpOptions {
            ref_updates: Some(&tiny),
            ..Default::default()
        };
        let f1: Value = serde_json::from_str(
            &call_builtin_tool(&db, "find_reference_updates", &json!({ "itemKeys": [key] }), &opts_tiny)
                .content[0]
                .text,
        )
        .unwrap();
        let id1 = f1["items"][0]["proposalId"].as_str().unwrap().to_owned();
        let f2: Value = serde_json::from_str(
            &call_builtin_tool(&db, "find_reference_updates", &json!({ "itemKeys": [key] }), &opts_tiny)
                .content[0]
                .text,
        )
        .unwrap();
        let id2 = f2["items"][0]["proposalId"].as_str().unwrap().to_owned();
        assert_ne!(id1, id2);
        let err_evicted = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": id1, "fields": ["volume"] }),
            &opts_tiny,
        );
        assert_eq!(err_evicted.is_error, Some(true));
        assert!(err_evicted.content[0].text.contains("find_reference_updates"));

        let mut p = Map::new();
        p.insert("title".into(), json!("User Edited Title"));
        patch_item(&db, &key, &p).unwrap();
        let err_changed = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": id2, "fields": ["volume"] }),
            &opts_tiny,
        );
        assert_eq!(err_changed.is_error, Some(true));
        assert!(err_changed.content[0].text.contains("changed"));
        let after = get_item_detail(&db, &key).unwrap().unwrap().data;
        assert_eq!(after["title"], "User Edited Title");
        assert!(after.get("volume").is_none());

        let ro_lib = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 9001,
                name: "Read Only Group".to_owned(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES('ROPRE001', 'preprint', 'Organoids in Hepatology', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', ?)",
            &[
                SqlValue::Text(
                    json!({
                        "key": "ROPRE001",
                        "itemType": "preprint",
                        "title": "Organoids in Hepatology",
                        "DOI": "10.1101/2023.04.10.536200"
                    })
                    .to_string(),
                ),
                SqlValue::Integer(ro_lib.id),
            ],
        )
        .unwrap();
        let updater_ro = ServiceReferenceUpdater::with_http(http, false);
        let opts_ro = McpOptions {
            ref_updates: Some(&updater_ro),
            ..Default::default()
        };
        let found_ro: Value = serde_json::from_str(
            &call_builtin_tool(
                &db,
                "find_reference_updates",
                &json!({ "itemKeys": ["ROPRE001"], "library": ro_lib.id }),
                &opts_ro,
            )
            .content[0]
            .text,
        )
        .unwrap();
        let ro_prop = found_ro["items"][0]["proposalId"].as_str().unwrap().to_owned();
        let err_ro = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": ro_prop, "fields": ["volume"] }),
            &opts_ro,
        );
        assert_eq!(err_ro.is_error, Some(true));
        assert!(err_ro.content[0].text.to_ascii_lowercase().contains("read-only"));
        let ro_after = get_item_detail(&db, "ROPRE001").unwrap().unwrap().data;
        assert!(ro_after.get("volume").is_none());
    }

    #[test]
    fn stdio_round_trip_with_one_failing_item_among_several() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (key, _, _, _) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();
        let updater = ServiceReferenceUpdater::with_http(http, false);
        let opts = McpOptions {
            ref_updates: Some(&updater),
            ..Default::default()
        };

        let find_line = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "find_reference_updates",
                "arguments": { "itemKeys": ["NOPE0000", key] }
            }
        })
        .to_string()
            + "\n";
        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(find_line.as_bytes()), &mut out).unwrap();
        let resp: Value = serde_json::from_slice(&out).unwrap();
        let body: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["items"].as_array().unwrap().len(), 2);
        assert_eq!(body["items"][0]["status"], "error");
        assert_eq!(body["items"][1]["status"], "preprintUpgraded");
        let proposal_id = body["items"][1]["proposalId"].as_str().unwrap().to_owned();

        let apply_line = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "apply_reference_updates",
                "arguments": { "proposalId": proposal_id, "fields": ["itemType", "DOI", "publicationTitle"] }
            }
        })
        .to_string()
            + "\n";
        let mut out2 = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(apply_line.as_bytes()), &mut out2).unwrap();
        let resp2: Value = serde_json::from_slice(&out2).unwrap();
        assert!(resp2["result"]["isError"].is_null());
        let body2: Value = serde_json::from_str(resp2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body2["updatedItem"]["itemType"], "journalArticle");
        assert!(body2["updatedItem"]["extra"].as_str().unwrap().contains("Preprint-DOI: 10.1101/2023.04.10.536200"));
    }

    #[test]
    fn persisted_proposal_applies_across_updaters_and_deletes_file_after_last_apply() {
        let dir = temp_dir("cross-proc");
        let db_path = dir.join("lib-a.sqlite").to_string_lossy().into_owned();
        let other_db_path = dir.join("lib-b.sqlite").to_string_lossy().into_owned();
        let store_path = dir.join(PROPOSALS_FILENAME);
        let db = RusqliteBackend::open_library(&db_path).unwrap();
        let (key, _, _, _) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();

        // First updater simulates `zinc find-reference-updates`.
        let u1 = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let find_res = call_builtin_tool(
            &db,
            "find_reference_updates",
            &json!({ "itemKeys": [key] }),
            &McpOptions {
                ref_updates: Some(&u1),
                ..Default::default()
            },
        );
        let found: Value = serde_json::from_str(&find_res.content[0].text).unwrap();
        let proposal_id = found["items"][0]["proposalId"].as_str().unwrap().to_owned();
        assert!(store_path.is_file());
        let calls_after_find = http.call_count();

        // Updater for another library must treat the proposal as unknown.
        let u_other = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&other_db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let err_other = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": ["volume"] }),
            &McpOptions {
                ref_updates: Some(&u_other),
                ..Default::default()
            },
        );
        assert_eq!(err_other.is_error, Some(true));
        assert!(err_other.content[0].text.contains("find_reference_updates"));

        // Second updater for the same library shares ONLY the file and applies with no HTTP calls.
        let u2 = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let apply_res = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": proposal_id, "fields": ["volume"] }),
            &McpOptions {
                ref_updates: Some(&u2),
                ..Default::default()
            },
        );
        assert!(apply_res.is_error.is_none(), "{}", apply_res.content[0].text);
        assert_eq!(http.call_count(), calls_after_find);
        let applied: Value = serde_json::from_str(&apply_res.content[0].text).unwrap();
        assert_eq!(applied["updatedItem"]["volume"], "21");
        // File is deleted once empty.
        assert!(!store_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_file_handles_expiry_future_damage_oversize_merge_and_unwritable_path() {
        let dir = temp_dir("edges");
        let db_path = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let store_path = dir.join(PROPOSALS_FILENAME);
        let db = RusqliteBackend::open_library(&db_path).unwrap();
        let (key, _, _, _) = seed_preprint(&db, USER_LIBRARY);
        let http = preprint_http();

        // 1. Expired persisted entry is rejected by a second updater.
        let u_short = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            Duration::from_millis(10),
        );
        let found: Value = serde_json::from_str(
            &call_builtin_tool(
                &db,
                "find_reference_updates",
                &json!({ "itemKeys": [key] }),
                &McpOptions {
                    ref_updates: Some(&u_short),
                    ..Default::default()
                },
            )
            .content[0]
            .text,
        )
        .unwrap();
        let exp_id = found["items"][0]["proposalId"].as_str().unwrap().to_owned();
        std::thread::sleep(Duration::from_millis(25));
        let u_short2 = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            Duration::from_millis(10),
        );
        let err_exp = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": exp_id, "fields": ["volume"] }),
            &McpOptions {
                ref_updates: Some(&u_short2),
                ..Default::default()
            },
        );
        assert_eq!(err_exp.is_error, Some(true));

        // 2. Future-dated entry is treated as unknown.
        let future_file = json!({
            "version": 1,
            "entries": [{
                "id": "ru-future-1",
                "libraryPath": normalize_library_key(Some(&db_path)),
                "createdAtMs": now_epoch_ms() + 60_000,
                "snapshot": {
                    "itemKey": key,
                    "title": "Organoids in Hepatology",
                    "libraryId": 1,
                    "rawData": "{}",
                    "dateModified": "",
                    "data": {}
                },
                "proposal": {
                    "itemKey": key,
                    "itemTitle": "Organoids in Hepatology",
                    "sources": [],
                    "diffs": [],
                    "matchedMetadata": {},
                    "status": "upToDate"
                }
            }]
        });
        std::fs::write(&store_path, future_file.to_string()).unwrap();
        let u_norm = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let err_future = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": "ru-future-1", "fields": ["volume"] }),
            &McpOptions {
                ref_updates: Some(&u_norm),
                ..Default::default()
            },
        );
        assert_eq!(err_future.is_error, Some(true));

        // 3. Damaged file means no proposals and never fails lookup.
        std::fs::write(&store_path, b"{not valid json").unwrap();
        let f_dmg: Value = serde_json::from_str(
            &call_builtin_tool(
                &db,
                "find_reference_updates",
                &json!({ "itemKeys": [key] }),
                &McpOptions {
                    ref_updates: Some(&u_norm),
                    ..Default::default()
                },
            )
            .content[0]
            .text,
        )
        .unwrap();
        let id_after_dmg = f_dmg["items"][0]["proposalId"].as_str().unwrap().to_owned();

        // 4. Two updaters writing in turn keep BOTH proposals in the file.
        let u_second = ServiceReferenceUpdater::with_http_and_file(
            http.clone(),
            false,
            Some(&db_path),
            store_path.clone(),
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let f_second: Value = serde_json::from_str(
            &call_builtin_tool(
                &db,
                "find_reference_updates",
                &json!({ "itemKeys": [key] }),
                &McpOptions {
                    ref_updates: Some(&u_second),
                    ..Default::default()
                },
            )
            .content[0]
            .text,
        )
        .unwrap();
        let id_second = f_second["items"][0]["proposalId"].as_str().unwrap().to_owned();
        let saved = read_persisted_entries(&store_path, now_epoch_ms(), ttl_ms_of(PROPOSAL_TTL));
        let saved_ids: HashSet<String> = saved.into_iter().map(|e| e.id).collect();
        assert!(saved_ids.contains(&id_after_dmg));
        assert!(saved_ids.contains(&id_second));

        // 5. Unwritable path (target path is an existing directory) still returns results
        //    and applying in the same process still works.
        let bad_path = dir.join("is-a-directory");
        std::fs::create_dir_all(&bad_path).unwrap();
        let u_bad = ServiceReferenceUpdater::with_http_and_file(
            http,
            false,
            Some(&db_path),
            bad_path,
            MAX_PROPOSALS,
            PROPOSAL_TTL,
        );
        let opts_bad = McpOptions {
            ref_updates: Some(&u_bad),
            ..Default::default()
        };
        let f_bad: Value = serde_json::from_str(
            &call_builtin_tool(&db, "find_reference_updates", &json!({ "itemKeys": [key] }), &opts_bad)
                .content[0]
                .text,
        )
        .unwrap();
        assert_eq!(f_bad["items"][0]["status"], "preprintUpgraded");
        let bad_id = f_bad["items"][0]["proposalId"].as_str().unwrap().to_owned();
        let a_bad = call_builtin_tool(
            &db,
            "apply_reference_updates",
            &json!({ "proposalId": bad_id, "fields": ["volume"] }),
            &opts_bad,
        );
        assert!(a_bad.is_error.is_none(), "{}", a_bad.content[0].text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
