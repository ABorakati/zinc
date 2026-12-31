//! Bidirectional `.bib` synchronization service powering Standalone `.bib` Library mode
//! and Two-Way Linked Collections.
//!
//! Idle polls stat `(mtime_nanos, byte_len)` and check a single-row SQLite change counter
//! (`bbt_state.changes`) so unchanged ticks take ~1 microsecond with zero file reads and
//! zero full-table scans.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{BTreeMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use serde::Deserialize;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::schema::item_type_schemas;
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlValue;
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions, bib_entry};
use zn_bbt::live_bib::{LiveBibDocument, SyncedEntry};
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::live_bib::{
    LiveBibEntry, RenderedEntry, content_fingerprint, merge_live_bib, parse_live_bib,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::text::{TexFlavor, parse_extra, strip_citation_key_line};
use zn_bbt::types::BbtExportFormat;
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::types::BbtSettings;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::collections::remove_items_from_collection;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::{CreateItemOptions, create_item, patch_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_io::bibtex::parse_bibtex_json;
#[cfg(not(target_arch = "wasm32"))]
use zn_zport::bbt_rpc::{
    flush_dirty, fnv1a_b36, gather_bbt_items, get_bbt_settings, get_key_infos,
};

/// Shown in the export's status and used to recognise a paused export.
pub const PAUSED_MESSAGE: &str = "Two-way sync is paused: the file is empty or has an \
     unfinished entry. It resumes when the file is complete.";

/// What a session for one automatic export needs.
#[derive(Debug, Clone)]
pub struct LinkedBib {
    /// Where the sync state is kept across restarts; `None` keeps it in the session only.
    pub export_id: Option<i64>,
    pub bib_path: PathBuf,
    pub format: BbtExportFormat,
    pub collection_key: Option<String>,
    pub ascii: Option<bool>,
    pub include_notes: bool,
    pub base_dir: Option<String>,
    /// Hash of what Zinc last wrote to the file, to tell its own output from a user's file.
    pub written_hash: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum LinkedExport {
    Written { count: usize, hash: String },
    /// The file is still being saved: try again shortly.
    Waiting,
    Paused,
}

/// One linked file is read, merged and written by one thread at a time.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lock_linked() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Drop the stored sync state of an export that is removed or no longer two-way.
pub(crate) fn forget_linked_state(db: &dyn SqlBackend, export_id: i64) -> CoreResult<()> {
    db.execute(
        "DELETE FROM bbt_settings WHERE name IN (?1, ?1 || '.rev')",
        &[zn_base::traits::SqlValue::Text(state_name(export_id))],
    )?;
    Ok(())
}

fn state_name(export_id: i64) -> String {
    format!("liveBib.{export_id}")
}

/// Result of polling a [`LiveBibSession`] for external disk edits or local Zinc edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveBibSyncOutcome {
    /// Neither the `.bib` file on disk nor the scoped library items changed.
    Unchanged,
    /// The `.bib` file changed externally and its changes were applied into SQLite.
    ReloadedFromDisk {
        added: usize,
        updated: usize,
        removed: usize,
        /// Entries gone from the file whose items were left alone because too many went at once.
        kept: usize,
    },
    /// The file is empty or has an unfinished entry: nothing is read or written until it is
    /// complete again.
    Paused { path: PathBuf },
    /// Scoped library items changed in Zinc and were surgically merged back to disk.
    SavedToDisk { written: usize },
}

/// Lightweight on-disk snapshot metadata used for the ~1 us `stat` fast-path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBibSnapshotMeta {
    pub mtime_nanos: u128,
    pub byte_len: u64,
    pub content_hash: u64,
}

/// Active bidirectional synchronization session between a `.bib` file on disk and a Zinc
/// library (either an ephemeral in-memory standalone `.bib` DB or a linked collection/library).
#[derive(Debug, Clone)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct LiveBibSession {
    pub bib_path: PathBuf,
    pub format: BbtExportFormat,
    /// `None` = whole library / standalone `.bib` mode.
    pub collection_key: Option<String>,
    pub last_file_meta: Option<LiveBibSnapshotMeta>,
    pub last_db_seq: i64,
    pub baseline_doc: LiveBibDocument,
    /// `citekey -> zinc item_key`.
    pub entry_item_map: HashMap<String, String>,
    /// `item_key -> canonical hash at last sync` for O(1) untouched-entry detection.
    pub item_hashes: HashMap<String, u64>,
    /// Fingerprint of a file text that drops entries, seen once; applied when read again.
    unconfirmed_removal: Option<u64>,
    /// `item_key -> what the file and Zinc last shared for it`.
    synced: HashMap<String, SyncedEntry>,
    /// The automatic export whose state this is; `None` for a standalone file.
    export_id: Option<i64>,
    /// Revision of the stored state this session holds; 0 when nothing is stored.
    pub(crate) rev: i64,
    ascii: Option<bool>,
    include_notes: bool,
    base_dir: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Native implementation
// ---------------------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use zn_search::search::fts::index_item;

    use super::*;

    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    /// More entries than this vanishing in one save is taken for an accident: items are kept.
    const MAX_SYNC_REMOVALS: usize = 5;

    #[derive(Deserialize)]
    struct ParsedBibItem {
        data: Map<String, Value>,
    }

    #[derive(Deserialize)]
    struct ParsedBibOut {
        #[serde(default)]
        items: Vec<ParsedBibItem>,
    }

    #[inline]
    fn fnv_write(hash: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *hash ^= u64::from(b);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    fn hash_json_value(hash: &mut u64, val: &Value) {
        match val {
            Value::Null => fnv_write(hash, &[0]),
            Value::Bool(b) => fnv_write(hash, &[1, u8::from(*b)]),
            Value::Number(n) => {
                fnv_write(hash, &[2]);
                fnv_write(hash, n.to_string().as_bytes());
            }
            Value::String(s) => {
                fnv_write(hash, &[3]);
                fnv_write(hash, &(s.len() as u64).to_le_bytes());
                fnv_write(hash, s.as_bytes());
            }
            Value::Array(arr) => {
                fnv_write(hash, &[4]);
                fnv_write(hash, &(arr.len() as u64).to_le_bytes());
                for item in arr {
                    hash_json_value(hash, item);
                }
            }
            Value::Object(map) => {
                fnv_write(hash, &[5]);
                let mut pairs: Vec<(&str, &Value)> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                pairs.sort_by(|a, b| a.0.cmp(b.0));
                fnv_write(hash, &(pairs.len() as u64).to_le_bytes());
                for (k, v) in pairs {
                    fnv_write(hash, &(k.len() as u64).to_le_bytes());
                    fnv_write(hash, k.as_bytes());
                    hash_json_value(hash, v);
                }
            }
        }
    }

    fn canonical_item_hash(item: &BbtExportItem, citekey: &str) -> u64 {
        let mut h = FNV_OFFSET;
        fnv_write(&mut h, citekey.as_bytes());
        fnv_write(&mut h, &[0x1e]);
        if let Some(obj) = item.data.as_object() {
            let mut pairs: Vec<(&str, &Value)> = obj
                .iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "key"
                            | "dateAdded"
                            | "dateModified"
                            | "version"
                            | "collections"
                            | "relations"
                            | "deleted"
                            | "inPublications"
                            | "tags"
                    )
                })
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            for (k, v) in pairs {
                fnv_write(&mut h, k.as_bytes());
                fnv_write(&mut h, &[0x1f]);
                hash_json_value(&mut h, v);
            }
        }
        fnv_write(&mut h, &[0x1d]);
        let mut tags: Vec<&str> = item.tags.iter().map(String::as_str).collect();
        tags.sort_unstable();
        for t in tags {
            fnv_write(&mut h, t.as_bytes());
            fnv_write(&mut h, &[0x1f]);
        }
        if let Some(notes) = &item.note_html {
            fnv_write(&mut h, &[0x1c]);
            for n in notes {
                fnv_write(&mut h, n.as_bytes());
                fnv_write(&mut h, &[0x1f]);
            }
        }
        if let Some(files) = &item.files {
            fnv_write(&mut h, &[0x1b]);
            for f in files {
                fnv_write(&mut h, f.as_bytes());
                fnv_write(&mut h, &[0x1f]);
            }
        }
        h
    }

    pub(super) fn current_db_seq(db: &dyn SqlBackend) -> i64 {
        db.query_rows("SELECT value FROM bbt_state WHERE name = 'changes'", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("value")))
            .unwrap_or(0)
    }

    pub(super) fn metadata_stamp(meta: &std::fs::Metadata) -> (u128, u64) {
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        (mtime_nanos, meta.len())
    }

    fn read_file_with_meta(path: &Path) -> CoreResult<Option<(String, LiveBibSnapshotMeta)>> {
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CoreError::Io(e.to_string())),
        };
        let bytes = std::fs::read(path).map_err(|e| CoreError::Io(e.to_string()))?;
        let content_hash = content_fingerprint(&bytes);
        let (mtime_nanos, byte_len) = metadata_stamp(&meta);
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        Ok(Some((
            text,
            LiveBibSnapshotMeta {
                mtime_nanos,
                byte_len,
                content_hash,
            },
        )))
    }

    /// Atomically replaces `path`, but only while it still has the content `expected`
    /// describes (`None`: no file). The check comes after the new text is on disk, right
    /// before the rename, so an editor's save is not written over. Returns whether it wrote.
    pub(super) fn replace_if_unchanged(
        path: &Path,
        text: &str,
        expected: Option<u64>,
    ) -> CoreResult<bool> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).map_err(|e| CoreError::Io(e.to_string()))?;
        let tmp = dir.join(format!(
            ".zn-live-bib-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let write_res = std::fs::write(&tmp, text.as_bytes()).and_then(|()| {
            let current = match std::fs::read(path) {
                Ok(bytes) => Some(content_fingerprint(&bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            if current != expected {
                return Ok(false);
            }
            std::fs::rename(&tmp, path).map(|()| true)
        });
        if !matches!(write_res, Ok(true))
            && let Err(rm_err) = std::fs::remove_file(&tmp)
        {
            log::debug!(
                "live_bib_service: failed to remove temp file {}: {rm_err}",
                tmp.display()
            );
        }
        write_res.map_err(|e| CoreError::Io(e.to_string()))
    }

    #[derive(Deserialize)]
    struct StoredState {
        baseline: String,
        entries: HashMap<String, String>,
        synced: HashMap<String, SyncedEntry>,
        unconfirmed_removal: Option<u64>,
    }

    fn stored_value(db: &dyn SqlBackend, name: String) -> CoreResult<Option<String>> {
        let rows = db.query_rows(
            "SELECT value FROM bbt_settings WHERE name = ?",
            &[SqlValue::Text(name)],
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get_str("value"))
            .map(str::to_owned))
    }

    pub(super) fn linked_state_rev(db: &dyn SqlBackend, export_id: i64) -> CoreResult<i64> {
        let raw = stored_value(db, format!("{}.rev", state_name(export_id)))?;
        Ok(raw.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// Keep what the next session needs to merge as if Zinc had never stopped.
    fn save_state(db: &dyn SqlBackend, session: &mut LiveBibSession) -> CoreResult<()> {
        let Some(id) = session.export_id else {
            return Ok(());
        };
        let rev = linked_state_rev(db, id)? + 1;
        let state = serde_json::to_string(&serde_json::json!({
            "baseline": session.baseline_doc.serialize(),
            "entries": session.entry_item_map,
            "synced": session.synced,
            "unconfirmed_removal": session.unconfirmed_removal,
        }))?;
        for (name, value) in [
            (state_name(id), state),
            (format!("{}.rev", state_name(id)), rev.to_string()),
        ] {
            db.execute(
                "INSERT INTO bbt_settings(name, value) VALUES(?, ?)
                 ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                &[SqlValue::Text(name), SqlValue::Text(value)],
            )?;
        }
        session.rev = rev;
        Ok(())
    }

    fn render_entry(
        session: &LiveBibSession,
        st: &BbtSettings,
        item: &BbtExportItem,
        citekey: &str,
    ) -> Option<LiveBibEntry> {
        let opts = BibOptions {
            ascii: session.ascii,
            include_notes: Some(session.include_notes),
        };
        let text = bib_entry(item, citekey, tex_flavor(session.format), st, &opts);
        parse_live_bib(&text).entries().next().cloned()
    }

    fn render_item(
        db: &dyn SqlBackend,
        session: &LiveBibSession,
        st: &BbtSettings,
        item_key: &str,
        citekey: &str,
    ) -> CoreResult<Option<LiveBibEntry>> {
        let keys = [item_key.to_owned()];
        let items = gather_bbt_items(
            db,
            Some(&keys),
            None,
            st.export_notes || session.include_notes,
            session.base_dir.as_deref(),
        )?;
        Ok(items
            .first()
            .and_then(|item| render_entry(session, st, item, citekey)))
    }

    fn scope_items(
        db: &dyn SqlBackend,
        session: &LiveBibSession,
        st: &BbtSettings,
    ) -> CoreResult<Vec<BbtExportItem>> {
        gather_bbt_items(
            db,
            None,
            session.collection_key.as_deref(),
            st.export_notes || session.include_notes,
            session.base_dir.as_deref(),
        )
    }

    fn detect_bib_format(doc: &LiveBibDocument) -> BbtExportFormat {
        let has_biblatex = doc.entries().any(|e| {
            e.fields.iter().any(|(k, _)| {
                matches!(
                    k.as_str(),
                    "journaltitle"
                        | "date"
                        | "eprinttype"
                        | "location"
                        | "entrysubtype"
                        | "origdate"
                )
            })
        });
        if has_biblatex {
            BbtExportFormat::BetterBiblatex
        } else {
            BbtExportFormat::BetterBibtex
        }
    }

    fn extract_citekey_from_map(data: &Map<String, Value>) -> String {
        if let Some(ck) = data.get("citationKey").and_then(Value::as_str) {
            let trimmed = ck.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        parse_extra(data.get("extra").and_then(Value::as_str))
            .citation_key
            .trim()
            .to_owned()
    }

    fn ensure_pinned_citekey(data: &mut Map<String, Value>, citekey: &str) {
        if citekey.is_empty() {
            return;
        }
        data.insert("citationKey".to_owned(), Value::String(citekey.to_owned()));
        let existing_extra = data.get("extra").and_then(Value::as_str).unwrap_or("");
        let parsed = parse_extra(Some(existing_extra));
        if parsed.citation_key != citekey {
            let cleaned = strip_citation_key_line(existing_extra);
            let new_extra = if cleaned.trim().is_empty() {
                format!("Citation Key: {citekey}")
            } else {
                format!("Citation Key: {citekey}\n{cleaned}")
            };
            data.insert("extra".to_owned(), Value::String(new_extra));
        }
    }

    fn parse_bibtex_items_by_key(text: &str) -> HashMap<String, Map<String, Value>> {
        let raw_json = parse_bibtex_json(text);
        let parsed: ParsedBibOut =
            serde_json::from_str(&raw_json).unwrap_or(ParsedBibOut { items: Vec::new() });
        let mut by_key = HashMap::with_capacity(parsed.items.len());
        for item in parsed.items {
            let ck = extract_citekey_from_map(&item.data);
            if !ck.is_empty() {
                by_key.entry(ck).or_insert(item.data);
            }
        }
        by_key
    }

    fn normalize_doi_key(raw: &str) -> Option<String> {
        let lower = raw.trim().to_ascii_lowercase();
        let stripped = lower
            .strip_prefix("https://doi.org/")
            .or_else(|| lower.strip_prefix("http://doi.org/"))
            .or_else(|| lower.strip_prefix("https://dx.doi.org/"))
            .or_else(|| lower.strip_prefix("http://dx.doi.org/"))
            .or_else(|| lower.strip_prefix("doi:"))
            .unwrap_or(&lower)
            .trim();
        (!stripped.is_empty()).then(|| stripped.to_owned())
    }

    fn normalize_title_key(raw: &str) -> Option<String> {
        let norm: String = raw
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        let compact = norm.split_whitespace().collect::<Vec<_>>().join(" ");
        (!compact.is_empty()).then_some(compact)
    }

    fn fallback_entry_data(citekey: &str) -> Map<String, Value> {
        let mut data = Map::new();
        data.insert("itemType".to_owned(), Value::String("document".to_owned()));
        data.insert("title".to_owned(), Value::String(citekey.to_owned()));
        ensure_pinned_citekey(&mut data, citekey);
        data
    }

    fn is_item_active(db: &dyn SqlBackend, item_key: &str) -> CoreResult<bool> {
        let rows = db.query_rows(
            "SELECT deleted FROM items WHERE key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        Ok(rows
            .first()
            .is_some_and(|r| r.get_i64("deleted").unwrap_or(1) == 0))
    }

    fn str_of<'a>(data: &'a Map<String, Value>, name: &str) -> &'a str {
        data.get(name).and_then(Value::as_str).unwrap_or("")
    }

    fn list_of<'a>(data: &'a Map<String, Value>, name: &str) -> &'a [Value] {
        data.get(name)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    /// The plain fields of a parsed entry under their type-independent names.
    fn entry_fields(data: &Map<String, Value>) -> BTreeMap<&str, &Value> {
        let schema = item_type_schemas().get(str_of(data, "itemType"));
        data.iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "key"
                        | "itemType"
                        | "citationKey"
                        | "extra"
                        | "creators"
                        | "tags"
                        | "dateAdded"
                        | "dateModified"
                        | "version"
                        | "collections"
                        | "relations"
                        | "parentItem"
                        | "deleted"
                        | "inPublications"
                )
            })
            .map(|(k, v)| {
                let base = schema.and_then(|s| s.field_to_base.get(k));
                (base.map_or(k.as_str(), |b| b.as_str()), v)
            })
            .collect()
    }

    /// The field of `item_type` that holds the type-independent `name`, if it has one.
    fn field_of<'a>(item_type: &str, name: &'a str) -> Option<&'a str> {
        let schema = item_type_schemas().get(item_type)?;
        match schema.base_to_field.get(name) {
            Some(field) => Some(field.as_str()),
            None => schema.direct_fields.contains(name).then_some(name),
        }
    }

    fn extra_lines(data: &Map<String, Value>) -> Vec<String> {
        strip_citation_key_line(str_of(data, "extra"))
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn creator_name(creator: &Value) -> (String, String) {
        let part = |field: &str| {
            creator
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        let last = part("lastName");
        let family = if last.is_empty() { part("name") } else { last };
        (family, part("firstName"))
    }

    /// The file's creator list, keeping the library's record of names whose role did not
    /// change, plus the library creators the entry never carried.
    fn merge_creators(current: &[Value], base: &[Value], new: &[Value]) -> Vec<Value> {
        let current_names: Vec<_> = current.iter().map(creator_name).collect();
        let base_names: Vec<_> = base.iter().map(creator_name).collect();
        let new_names: Vec<_> = new.iter().map(creator_name).collect();
        let mut merged: Vec<Value> = new
            .iter()
            .zip(&new_names)
            .map(|(creator, name)| {
                let same_role = base.iter().zip(&base_names).any(|(b, b_name)| {
                    b_name == name && b.get("creatorType") == creator.get("creatorType")
                });
                current_names
                    .iter()
                    .position(|n| same_role && n == name)
                    .map_or(creator, |i| &current[i])
                    .clone()
            })
            .collect();
        merged.extend(
            current
                .iter()
                .zip(&current_names)
                .filter(|(_, n)| !base_names.contains(n) && !new_names.contains(n))
                .map(|(c, _)| c.clone()),
        );
        merged
    }

    /// The tag list after applying what changed between `base` and `new`, or `None` when the
    /// library already agrees. Tag types of kept tags survive.
    fn merge_tags(
        db: &dyn SqlBackend,
        item_key: &str,
        base: &Map<String, Value>,
        new: &Map<String, Value>,
    ) -> CoreResult<Option<Value>> {
        let names = |data: &Map<String, Value>| -> HashSet<String> {
            list_of(data, "tags")
                .iter()
                .filter_map(|t| t.get("tag").and_then(Value::as_str).map(str::to_owned))
                .collect()
        };
        let (before, after) = (names(base), names(new));
        if before == after {
            return Ok(None);
        }
        let rows = db.query_rows(
            "SELECT tag, type FROM item_tags WHERE item_key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        let mut have: HashSet<&str> = HashSet::new();
        let mut merged = Vec::new();
        let mut changed = false;
        for row in &rows {
            let Some(tag) = row.get_str("tag") else {
                continue;
            };
            have.insert(tag);
            if before.contains(tag) && !after.contains(tag) {
                changed = true;
                continue;
            }
            let ty = row.get_i64("type").unwrap_or(0);
            merged.push(serde_json::json!({ "tag": tag, "type": ty }));
        }
        for tag in after.difference(&before) {
            if !have.contains(tag.as_str()) {
                changed = true;
                merged.push(serde_json::json!({ "tag": tag }));
            }
        }
        Ok(changed.then_some(Value::Array(merged)))
    }

    /// Three-way merge of one entry into its item: only what differs between `base` (the entry
    /// as Zinc last saw it) and `new` (the entry on disk) is written. `retyped` says the
    /// `@type` itself changed. Returns whether the item was written.
    fn patch_item_from_bib(
        db: &dyn SqlBackend,
        item_key: &str,
        citekey: &str,
        base: &Map<String, Value>,
        new: &Map<String, Value>,
        retyped: bool,
        renamed: bool,
    ) -> CoreResult<bool> {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        let current: Map<String, Value> = match rows.first().and_then(|r| r.get_str("data")) {
            Some(raw) => serde_json::from_str(raw)?,
            None => return Ok(false),
        };

        let mut patch = Map::new();
        let current_type = str_of(&current, "itemType");
        let new_type = str_of(new, "itemType");
        let item_type = if retyped
            && !new_type.is_empty()
            && new_type != str_of(base, "itemType")
            && new_type != current_type
        {
            patch.insert("itemType".to_owned(), Value::String(new_type.to_owned()));
            new_type
        } else {
            current_type
        };

        let before = entry_fields(base);
        let after = entry_fields(new);
        for (&name, &value) in &after {
            if before.get(name) == Some(&value) {
                continue;
            }
            // A field this item type cannot hold stays in the file only.
            let Some(field) = field_of(item_type, name)
                .or_else(|| (current.contains_key(name) || name == "accessDate").then_some(name))
            else {
                continue;
            };
            if current.get(field) != Some(value) {
                patch.insert(field.to_owned(), value.clone());
            }
        }
        for &name in before.keys().filter(|name| !after.contains_key(*name)) {
            let held = field_of(current_type, name).unwrap_or(name);
            if !str_of(&current, held).is_empty() {
                let field = field_of(item_type, name).unwrap_or(name);
                patch.insert(field.to_owned(), Value::String(String::new()));
            }
        }

        let (base_creators, new_creators) = (list_of(base, "creators"), list_of(new, "creators"));
        if base_creators != new_creators {
            let current_creators = list_of(&current, "creators");
            let merged = merge_creators(current_creators, base_creators, new_creators);
            if merged != current_creators {
                patch.insert("creators".to_owned(), Value::Array(merged));
            }
        }

        if let Some(tags) = merge_tags(db, item_key, base, new)? {
            patch.insert("tags".to_owned(), tags);
        }

        let (base_extra, new_extra) = (extra_lines(base), extra_lines(new));
        if base_extra != new_extra {
            let current_extra = str_of(&current, "extra");
            let mut lines: Vec<&str> = current_extra
                .lines()
                .filter(|l| {
                    !base_extra.iter().any(|b| b == l) || new_extra.iter().any(|n| n == l)
                })
                .collect();
            for line in &new_extra {
                if !base_extra.contains(line) && !lines.contains(&line.as_str()) {
                    lines.push(line);
                }
            }
            let merged = lines.join("\n");
            if merged != current_extra {
                patch.insert("extra".to_owned(), Value::String(merged));
            }
        }

        if patch.is_empty() && !renamed {
            return Ok(false);
        }
        // Keep the item matched to this entry: the file's key becomes its pinned key.
        if str_of(&current, "citationKey") != citekey {
            patch.insert("citationKey".to_owned(), Value::String(citekey.to_owned()));
        }
        let extra = patch
            .get("extra")
            .and_then(Value::as_str)
            .unwrap_or_else(|| str_of(&current, "extra"));
        let extra_key = parse_extra(Some(extra)).citation_key;
        if !extra_key.is_empty() && extra_key != citekey {
            let rest = strip_citation_key_line(extra);
            let replaced = format!("Citation Key: {citekey}\n{rest}");
            patch.insert(
                "extra".to_owned(),
                Value::String(replaced.trim_end().to_owned()),
            );
        }
        if patch.is_empty() {
            return Ok(false);
        }
        let _ = patch_item(db, item_key, &patch)?;
        index_item(db, item_key)?;
        Ok(true)
    }

    /// Stand-in baseline for an entry Zinc never saw in this file: what it would write for the
    /// item, cut down to what the file also says, so it can add and change but never clear.
    fn rendered_baseline(
        db: &dyn SqlBackend,
        item_key: &str,
        citekey: &str,
        flavor: TexFlavor,
        st: &BbtSettings,
        new: &Map<String, Value>,
    ) -> CoreResult<Map<String, Value>> {
        let keys = [item_key.to_owned()];
        let items = gather_bbt_items(db, Some(&keys), None, st.export_notes, None)?;
        let Some(item) = items.first() else {
            return Ok(Map::new());
        };
        let text = bib_entry(item, citekey, flavor, st, &BibOptions::default());
        let mut data = parse_bibtex_items_by_key(&text)
            .remove(citekey)
            .unwrap_or_default();
        data.retain(|k, _| k != "tags" && k != "extra" && new.contains_key(k));
        Ok(data)
    }

    /// The vanished entry that a new one continues under another citation key: the only one
    /// with the same DOI, else the only one with the same title.
    fn renamed_from(
        gone: &HashMap<String, String>,
        old_by_key: &HashMap<String, Map<String, Value>>,
        new: &Map<String, Value>,
    ) -> Option<String> {
        let only = |field: &str, normalize: fn(&str) -> Option<String>| {
            let wanted = normalize(str_of(new, field))?;
            let mut hits = gone.keys().filter(|ck| {
                old_by_key
                    .get(*ck)
                    .and_then(|old| normalize(str_of(old, field)))
                    .is_some_and(|value| value == wanted)
            });
            match (hits.next(), hits.next()) {
                (Some(ck), None) => Some(ck.clone()),
                _ => None,
            }
        };
        only("DOI", normalize_doi_key).or_else(|| only("title", normalize_title_key))
    }

    fn compute_scope_hashes(
        db: &dyn SqlBackend,
        collection_key: Option<&str>,
        entry_item_map: &HashMap<String, String>,
    ) -> CoreResult<HashMap<String, u64>> {
        let st = get_bbt_settings(db)?;
        let items = gather_bbt_items(db, None, collection_key, st.export_notes, None)?;
        let item_keys: Vec<String> = items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let infos = get_key_infos(db, &item_keys)?;
        let mut item_to_mapped_ck: HashMap<&str, &str> =
            HashMap::with_capacity(entry_item_map.len());
        for (ck, ik) in entry_item_map {
            item_to_mapped_ck.insert(ik.as_str(), ck.as_str());
        }
        let mut hashes = HashMap::with_capacity(items.len());
        for item in &items {
            let Some(ik) = item.data.get("key").and_then(Value::as_str) else {
                continue;
            };
            let citekey = resolve_item_citekey(
                ik,
                infos.get(ik).and_then(|o| o.as_ref()),
                &item_to_mapped_ck,
            );
            hashes.insert(ik.to_owned(), canonical_item_hash(item, &citekey));
        }
        Ok(hashes)
    }

    fn resolve_item_citekey(
        item_key: &str,
        key_info: Option<&zn_bbt::types::KeyInfo>,
        item_to_mapped_ck: &HashMap<&str, &str>,
    ) -> String {
        if let Some(ki) = key_info {
            if ki.pinned {
                return ki.key.clone();
            }
            if let Some(&mapped) = item_to_mapped_ck.get(item_key) {
                return mapped.to_owned();
            }
            return ki.key.clone();
        }
        if let Some(&mapped) = item_to_mapped_ck.get(item_key) {
            return mapped.to_owned();
        }
        item_key.to_owned()
    }

    pub(super) fn open_standalone_bib(
        bib_path: &Path,
    ) -> CoreResult<(RusqliteBackend, LiveBibSession)> {
        let db = RusqliteBackend::open_library(":memory:")?;
        let mut entry_item_map = HashMap::new();
        let (baseline_doc, last_file_meta, format) = match read_file_with_meta(bib_path)? {
            Some((text, meta)) => {
                let doc = parse_live_bib(&text);
                let format = detect_bib_format(&doc);
                let mut parsed_by_key = parse_bibtex_items_by_key(&text);
                for entry in doc.entries() {
                    if entry.citekey.is_empty() || entry_item_map.contains_key(&entry.citekey) {
                        continue;
                    }
                    let mut data = parsed_by_key
                        .remove(&entry.citekey)
                        .unwrap_or_else(|| fallback_entry_data(&entry.citekey));
                    ensure_pinned_citekey(&mut data, &entry.citekey);
                    let created = create_item(&db, &data, None, CreateItemOptions::default())?;
                    if let Some(ik) = created.data.get("key").and_then(Value::as_str) {
                        entry_item_map.insert(entry.citekey.clone(), ik.to_owned());
                    }
                }
                let _ = flush_dirty(&db)?;
                (doc, Some(meta), format)
            }
            None => (
                LiveBibDocument::default(),
                None,
                BbtExportFormat::BetterBibtex,
            ),
        };

        let item_hashes = compute_scope_hashes(&db, None, &entry_item_map)?;
        let last_db_seq = current_db_seq(&db);
        let mut session = LiveBibSession {
            bib_path: bib_path.to_path_buf(),
            format,
            collection_key: None,
            last_file_meta,
            last_db_seq,
            baseline_doc,
            entry_item_map,
            item_hashes,
            unconfirmed_removal: None,
            synced: HashMap::new(),
            export_id: None,
            rev: 0,
            ascii: None,
            include_notes: false,
            base_dir: None,
        };

        // The library was made from the file, so nothing is added to an entry until the
        // item changes.
        let st = get_bbt_settings(&db)?;
        let items = scope_items(&db, &session, &st)?;
        let by_key: HashMap<&str, &BbtExportItem> = items
            .iter()
            .filter_map(|i| Some((i.data.get("key")?.as_str()?, i)))
            .collect();
        let synced: HashMap<String, SyncedEntry> = session
            .baseline_doc
            .entries()
            .filter_map(|entry| {
                let item_key = session.entry_item_map.get(&entry.citekey)?;
                let item = by_key.get(item_key.as_str())?;
                let rendered = render_entry(&session, &st, item, &entry.citekey)?;
                Some((item_key.clone(), SyncedEntry::imported(&rendered, entry)))
            })
            .collect();
        session.synced = synced;

        Ok((db, session))
    }

    pub(super) fn attach_linked_bib(
        db: &dyn SqlBackend,
        linked: &LinkedBib,
    ) -> CoreResult<LiveBibSession> {
        let mut session = LiveBibSession {
            bib_path: linked.bib_path.clone(),
            format: linked.format,
            collection_key: linked.collection_key.clone(),
            last_file_meta: None,
            last_db_seq: current_db_seq(db),
            baseline_doc: LiveBibDocument::default(),
            entry_item_map: HashMap::new(),
            item_hashes: HashMap::new(),
            unconfirmed_removal: None,
            synced: HashMap::new(),
            export_id: linked.export_id,
            rev: 0,
            ascii: linked.ascii,
            include_notes: linked.include_notes,
            base_dir: linked.base_dir.clone(),
        };

        // A stored state carries on where Zinc left off: the next read merges whatever
        // happened to the file since.
        if let Some(id) = linked.export_id
            && let Some(raw) = stored_value(db, state_name(id))?
        {
            let state: StoredState = serde_json::from_str(&raw)?;
            session.last_file_meta = Some(LiveBibSnapshotMeta {
                mtime_nanos: 0,
                byte_len: state.baseline.len() as u64,
                content_hash: content_fingerprint(state.baseline.as_bytes()),
            });
            session.baseline_doc = parse_live_bib(&state.baseline);
            session.entry_item_map = state.entries;
            session.synced = state.synced;
            session.unconfirmed_removal = state.unconfirmed_removal;
            session.rev = linked_state_rev(db, id)?;
            return Ok(session);
        }

        let st = get_bbt_settings(db)?;
        let items = scope_items(db, &session, &st)?;
        let item_keys: Vec<String> = items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let infos = get_key_infos(db, &item_keys)?;

        let mut by_citekey: HashMap<String, String> = HashMap::with_capacity(items.len());
        let mut by_citekey_lower: HashMap<String, String> = HashMap::with_capacity(items.len());
        let mut by_doi: HashMap<String, String> = HashMap::new();
        let mut by_title: HashMap<String, String> = HashMap::new();
        let mut item_by_key: HashMap<String, &BbtExportItem> = HashMap::with_capacity(items.len());

        for item in &items {
            let Some(ik) = item.data.get("key").and_then(Value::as_str) else {
                continue;
            };
            item_by_key.insert(ik.to_owned(), item);
            if let Some(ki) = infos.get(ik).and_then(|o| o.as_ref()) {
                by_citekey
                    .entry(ki.key.clone())
                    .or_insert_with(|| ik.to_owned());
                by_citekey_lower
                    .entry(ki.key.to_ascii_lowercase())
                    .or_insert_with(|| ik.to_owned());
                // A pinned key is never exchanged for the file's: matching such an item by
                // DOI or title would rename the user's entry.
                if ki.pinned {
                    continue;
                }
            }
            if let Some(doi) = item
                .data
                .get("DOI")
                .and_then(Value::as_str)
                .and_then(normalize_doi_key)
            {
                by_doi.entry(doi).or_insert_with(|| ik.to_owned());
            }
            if let Some(title) = item
                .data
                .get("title")
                .and_then(Value::as_str)
                .and_then(normalize_title_key)
            {
                by_title.entry(title).or_insert_with(|| ik.to_owned());
            }
        }

        match read_file_with_meta(&linked.bib_path)? {
            Some((text, meta)) => {
                let doc = parse_live_bib(&text);
                let parsed_by_key = parse_bibtex_items_by_key(&text);
                let own_output = linked.written_hash.as_deref() == Some(fnv1a_b36(&text).as_str());
                let mut taken: HashSet<&str> = HashSet::new();
                for entry in doc.entries() {
                    if entry.citekey.is_empty()
                        || session.entry_item_map.contains_key(&entry.citekey)
                    {
                        continue;
                    }
                    let parsed = parsed_by_key.get(&entry.citekey);
                    let matched = by_citekey
                        .get(&entry.citekey)
                        .or_else(|| by_citekey_lower.get(&entry.citekey.to_ascii_lowercase()))
                        .or_else(|| {
                            parsed
                                .and_then(|d| d.get("DOI").and_then(Value::as_str))
                                .and_then(normalize_doi_key)
                                .and_then(|doi| by_doi.get(&doi))
                        })
                        .or_else(|| {
                            parsed
                                .and_then(|d| d.get("title").and_then(Value::as_str))
                                .and_then(normalize_title_key)
                                .and_then(|title| by_title.get(&title))
                        });
                    let Some((ik, item)) = matched.and_then(|ik| item_by_key.get_key_value(ik))
                    else {
                        continue;
                    };
                    if !taken.insert(ik.as_str()) {
                        continue;
                    }
                    let state = if own_output {
                        Some(SyncedEntry::written(entry))
                    } else {
                        render_entry(&session, &st, item, &entry.citekey)
                            .map(|rendered| SyncedEntry::first_seen(&rendered, entry))
                    };
                    if let Some(state) = state {
                        session.synced.insert(ik.clone(), state);
                    }
                    session
                        .entry_item_map
                        .insert(entry.citekey.clone(), ik.clone());
                }
                session.baseline_doc = doc;
                session.last_file_meta = Some(meta);
            }
            None => session.entry_item_map = by_citekey,
        }

        // A half-written file is no starting point to remember.
        if !session.baseline_doc.has_unreadable_entry {
            save_state(db, &mut session)?;
        }
        Ok(session)
    }

    /// What reading the file's current content came to.
    enum Pulled {
        Same,
        Merged {
            added: usize,
            updated: usize,
            removed: usize,
            kept: usize,
        },
        Paused,
        /// Entries are gone: wait to read the same text again.
        Waiting,
    }

    /// Merge the file into the library if it is not what Zinc last saw.
    fn pull(db: &dyn SqlBackend, session: &mut LiveBibSession) -> CoreResult<Pulled> {
        let Some((text, meta)) = read_file_with_meta(&session.bib_path)? else {
            return Ok(Pulled::Same);
        };
        if session
            .last_file_meta
            .as_ref()
            .is_some_and(|m| m.content_hash == meta.content_hash)
        {
            session.last_file_meta = Some(meta);
            session.unconfirmed_removal = None;
            return Ok(Pulled::Same);
        }
        reload_from_disk(db, session, &text, meta)
    }

    fn reload_from_disk(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        text: &str,
        new_meta: LiveBibSnapshotMeta,
    ) -> CoreResult<Pulled> {
        let new_doc = parse_live_bib(text);
        if new_doc.has_unreadable_entry
            || (new_doc.entries().next().is_none()
                && session.baseline_doc.entries().next().is_some())
        {
            return Ok(Pulled::Paused);
        }

        // Build fallback index of currently active items in scope by citekey so an entry added
        // externally that already exists in DB (e.g. before initial link) isn't duplicated.
        let st = get_bbt_settings(db)?;
        let scope_items = gather_bbt_items(
            db,
            None,
            session.collection_key.as_deref(),
            st.export_notes,
            None,
        )?;
        let scope_keys: Vec<String> = scope_items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let scope_infos = get_key_infos(db, &scope_keys)?;
        let mut scope_by_ck: HashMap<String, String> = HashMap::new();
        for ik in &scope_keys {
            if let Some(ki) = scope_infos.get(ik).and_then(|o| o.as_ref()) {
                scope_by_ck
                    .entry(ki.key.clone())
                    .or_insert_with(|| ik.clone());
            }
        }

        let disk_keys: HashSet<&str> = new_doc
            .entries()
            .map(|e| e.citekey.as_str())
            .filter(|ck| !ck.is_empty())
            .collect();
        let in_scope: HashSet<&str> = scope_keys.iter().map(String::as_str).collect();
        // Entries that were in the file, of items still in scope, that are not there now.
        let mut gone: HashMap<String, String> = {
            let had: HashSet<&str> = session
                .baseline_doc
                .entries()
                .map(|e| e.citekey.as_str())
                .collect();
            session
                .entry_item_map
                .iter()
                .filter(|(ck, ik)| {
                    !disk_keys.contains(ck.as_str())
                        && had.contains(ck.as_str())
                        && in_scope.contains(ik.as_str())
                })
                .map(|(ck, ik)| (ck.clone(), ik.clone()))
                .collect()
        };

        // A save read half way looks like removals: wait for the same text a second time.
        if !gone.is_empty() && session.unconfirmed_removal != Some(new_meta.content_hash) {
            session.unconfirmed_removal = Some(new_meta.content_hash);
            save_state(db, session)?;
            return Ok(Pulled::Waiting);
        }
        session.unconfirmed_removal = None;
        let old_entries: HashMap<&str, &LiveBibEntry> = session
            .baseline_doc
            .entries()
            .map(|e| (e.citekey.as_str(), e))
            .collect();

        // Whole documents, so that `@string` macros resolve.
        let old_by_key = parse_bibtex_items_by_key(&session.baseline_doc.serialize());
        let mut parsed_by_key = parse_bibtex_items_by_key(text);
        let flavor = tex_flavor(session.format);

        // Mappings of entries that left both the file and the scope have nothing left to do.
        session.entry_item_map.retain(|ck, ik| {
            disk_keys.contains(ck.as_str())
                || !old_entries.contains_key(ck.as_str())
                || in_scope.contains(ik.as_str())
        });

        let mut added = 0usize;
        let mut updated = 0usize;
        let mut removed = 0usize;
        let mut kept = 0usize;
        let mut seen_disk_keys: HashSet<&str> = HashSet::new();

        for entry in new_doc.entries() {
            if entry.citekey.is_empty() || !seen_disk_keys.insert(entry.citekey.as_str()) {
                continue;
            }
            let mut mapped_key = session
                .entry_item_map
                .get(&entry.citekey)
                .cloned()
                .or_else(|| scope_by_ck.get(&entry.citekey).cloned());
            let mut old_citekey = entry.citekey.clone();
            let mut renamed = false;
            if mapped_key.is_none()
                && let Some(new) = parsed_by_key.get(&entry.citekey)
                && let Some(previous) = renamed_from(&gone, &old_by_key, new)
            {
                mapped_key = gone.remove(&previous);
                session.entry_item_map.remove(&previous);
                old_citekey = previous;
                renamed = true;
            }

            let old_entry = old_entries.get(old_citekey.as_str()).copied();
            let live_key = match mapped_key {
                Some(item_key) if is_item_active(db, &item_key)? => item_key,
                // Trashed in Zinc: the next write takes it out, unless the file text changed
                // too, and then it stays in the file on its own.
                Some(_) if old_entry.is_some() => {
                    if old_entry.is_some_and(|old| old.raw_source != entry.raw_source) {
                        session.entry_item_map.remove(&entry.citekey);
                    }
                    continue;
                }
                // Was in the file before and never linked: it stays a file-only entry.
                None if old_entry.is_some() => continue,
                _ => {
                    let mut data = parsed_by_key
                        .remove(&entry.citekey)
                        .unwrap_or_else(|| fallback_entry_data(&entry.citekey));
                    ensure_pinned_citekey(&mut data, &entry.citekey);
                    if let Some(ck) = &session.collection_key {
                        data.insert(
                            "collections".to_owned(),
                            Value::Array(vec![Value::String(ck.clone())]),
                        );
                    }
                    let created = create_item(db, &data, None, CreateItemOptions::default())?;
                    if let Some(ik) = created.data.get("key").and_then(Value::as_str) {
                        index_item(db, ik)?;
                        session
                            .entry_item_map
                            .insert(entry.citekey.clone(), ik.to_owned());
                        if let Some(rendered) =
                            render_item(db, session, &st, ik, &entry.citekey)?
                        {
                            let state = SyncedEntry::imported(&rendered, entry);
                            session.synced.insert(ik.to_owned(), state);
                        }
                        added += 1;
                    }
                    continue;
                }
            };

            session
                .entry_item_map
                .insert(entry.citekey.clone(), live_key.clone());
            // An entry the reader cannot make sense of changes nothing.
            let Some(new) = parsed_by_key.get(&entry.citekey) else {
                continue;
            };
            let rendered_base;
            let base = if old_entry.is_some() {
                old_by_key.get(&old_citekey)
            } else {
                rendered_base =
                    rendered_baseline(db, &live_key, &entry.citekey, flavor, &st, new)?;
                Some(&rendered_base)
            };
            let unparsed = Map::new();
            let wrote = patch_item_from_bib(
                db,
                &live_key,
                &entry.citekey,
                base.unwrap_or(&unparsed),
                new,
                old_entry.is_some_and(|old| old.entry_type != entry.entry_type),
                renamed,
            )?;
            if wrote || renamed {
                updated += 1;
            }
            // An entry whose text did not change keeps what the file and Zinc shared.
            if renamed || old_entry.is_none_or(|old| old.raw_source != entry.raw_source) {
                session.item_hashes.remove(&live_key);
                if let Some(rendered) =
                    render_item(db, session, &st, &live_key, &entry.citekey)?
                {
                    match (session.synced.get_mut(&live_key), old_entry) {
                        (Some(state), Some(old)) => state.reloaded(&rendered, old, entry),
                        _ => {
                            let state = SyncedEntry::first_seen(&rendered, entry);
                            session.synced.insert(live_key, state);
                        }
                    }
                }
            }
        }

        let too_many = gone.len() > MAX_SYNC_REMOVALS;
        for (ck, item_key) in gone {
            session.entry_item_map.remove(&ck);
            session.item_hashes.remove(&item_key);
            session.synced.remove(&item_key);
            if too_many {
                kept += 1;
            } else if let Some(coll_key) = &session.collection_key {
                remove_items_from_collection(db, coll_key, std::slice::from_ref(&item_key))?;
                removed += 1;
            } else if is_item_active(db, &item_key)? {
                let mut trash_patch = Map::new();
                trash_patch.insert("deleted".to_owned(), Value::from(1));
                let _ = patch_item(db, &item_key, &trash_patch)?;
                removed += 1;
            }
        }

        let _ = flush_dirty(db)?;
        session.baseline_doc = new_doc;
        session.last_file_meta = Some(new_meta);
        save_state(db, session)?;

        Ok(Pulled::Merged {
            added,
            updated,
            removed,
            kept,
        })
    }

    fn tex_flavor(format: BbtExportFormat) -> TexFlavor {
        match format {
            BbtExportFormat::BetterBiblatex => TexFlavor::Biblatex,
            _ => TexFlavor::Bibtex,
        }
    }

    struct Pushed {
        written: usize,
        wrote: bool,
    }

    /// Write the library's side into the file as Zinc last read it. `None` when the file
    /// changed meanwhile: it has to be merged first.
    fn push(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete: bool,
    ) -> CoreResult<Option<Pushed>> {
        // Read before rendering, so an edit made during the write is written next time.
        let seq = current_db_seq(db);
        let st = get_bbt_settings(db)?;
        let items = scope_items(db, session, &st)?;
        let item_keys: Vec<String> = items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let infos = get_key_infos(db, &item_keys)?;

        let flavor = tex_flavor(session.format);
        let bib_opts = BibOptions {
            ascii: session.ascii,
            include_notes: Some(session.include_notes),
        };

        let mut item_to_mapped_ck: HashMap<&str, &str> =
            HashMap::with_capacity(session.entry_item_map.len());
        for (ck, ik) in &session.entry_item_map {
            item_to_mapped_ck.insert(ik.as_str(), ck.as_str());
        }
        let existing_doc_keys: HashSet<&str> = session
            .baseline_doc
            .entries()
            .map(|e| e.citekey.as_str())
            .collect();

        let mut rendered: Vec<RenderedEntry<'_>> = Vec::with_capacity(items.len());
        let mut ids: Vec<(String, u64)> = Vec::with_capacity(items.len());

        for item in &items {
            let Some(ik) = item.data.get("key").and_then(Value::as_str) else {
                continue;
            };
            let citekey = resolve_item_citekey(
                ik,
                infos.get(ik).and_then(|o| o.as_ref()),
                &item_to_mapped_ck,
            );
            let hash = canonical_item_hash(item, &citekey);
            let is_unchanged = session
                .entry_item_map
                .get(&citekey)
                .is_some_and(|prev_ik| prev_ik == ik)
                && session.item_hashes.get(ik) == Some(&hash)
                && existing_doc_keys.contains(citekey.as_str());

            rendered.push(RenderedEntry {
                previous_citekey: item_to_mapped_ck
                    .get(ik)
                    .filter(|previous| **previous != citekey)
                    .map(|previous| (*previous).to_owned()),
                formatted: (!is_unchanged)
                    .then(|| bib_entry(item, &citekey, flavor, &st, &bib_opts)),
                synced: session.synced.get(ik),
                citekey,
            });
            ids.push((ik.to_owned(), hash));
        }

        let linked: HashSet<&str> = session.entry_item_map.keys().map(String::as_str).collect();
        let merged = merge_live_bib(&session.baseline_doc, &rendered, &linked, allow_delete);
        let citekeys: Vec<String> = rendered.into_iter().map(|r| r.citekey).collect();
        let written = citekeys.len();

        let new_hash = content_fingerprint(merged.text.as_bytes());
        let on_disk = session
            .last_file_meta
            .as_ref()
            .filter(|_| session.bib_path.exists())
            .map(|m| m.content_hash);
        let wrote = on_disk != Some(new_hash);
        if wrote {
            if !replace_if_unchanged(&session.bib_path, &merged.text, on_disk)? {
                return Ok(None);
            }
            let fs_meta = std::fs::metadata(&session.bib_path)
                .map_err(|e| CoreError::Io(e.to_string()))?;
            let (mtime_nanos, byte_len) = metadata_stamp(&fs_meta);
            session.baseline_doc = parse_live_bib(&merged.text);
            session.last_file_meta = Some(LiveBibSnapshotMeta {
                mtime_nanos,
                byte_len,
                content_hash: new_hash,
            });
        }

        let mut entry_item_map = HashMap::with_capacity(written);
        let mut item_hashes = HashMap::with_capacity(written);
        let mut synced = HashMap::with_capacity(written);
        for ((citekey, (ik, hash)), state) in citekeys.into_iter().zip(ids).zip(merged.synced) {
            if let Some(state) = state.or_else(|| session.synced.remove(&ik)) {
                synced.insert(ik.clone(), state);
            }
            entry_item_map.insert(citekey, ik.clone());
            item_hashes.insert(ik, hash);
        }
        session.entry_item_map = entry_item_map;
        session.item_hashes = item_hashes;
        session.synced = synced;
        session.last_db_seq = seq;
        save_state(db, session)?;

        Ok(Some(Pushed { written, wrote }))
    }

    pub(super) fn poll_live_bib_sync(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete_on_save: bool,
    ) -> CoreResult<LiveBibSyncOutcome> {
        let db_seq = current_db_seq(db);

        // ~1 us fast-path when neither side moved: zero file reads, zero SQLite table scans.
        let stat_same = bib_file_stat_matches(session)?;
        let pulled = if stat_same {
            Pulled::Same
        } else {
            pull(db, session)?
        };
        match pulled {
            Pulled::Waiting => return Ok(LiveBibSyncOutcome::Unchanged),
            Pulled::Paused => {}
            _ if session.baseline_doc.has_unreadable_entry => {}
            _ => {
                let pending = db_seq != session.last_db_seq;
                let pushed = if pending {
                    push(db, session, allow_delete_on_save)?
                } else {
                    None
                };
                if let Pulled::Merged {
                    added,
                    updated,
                    removed,
                    kept,
                } = pulled
                {
                    if !pending {
                        // The merge's own writes are not edits to write back.
                        session.last_db_seq = current_db_seq(db);
                    }
                    return Ok(LiveBibSyncOutcome::ReloadedFromDisk {
                        added,
                        updated,
                        removed,
                        kept,
                    });
                }
                return Ok(match pushed {
                    Some(Pushed {
                        written,
                        wrote: true,
                    }) => LiveBibSyncOutcome::SavedToDisk { written },
                    _ => LiveBibSyncOutcome::Unchanged,
                });
            }
        }
        Ok(LiveBibSyncOutcome::Paused {
            path: session.bib_path.clone(),
        })
    }

    pub(super) fn save_live_bib_now(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete_on_save: bool,
    ) -> CoreResult<usize> {
        // Only a moved counter means Zinc has something of its own to write.
        let pending = current_db_seq(db) != session.last_db_seq;
        for _ in 0..3 {
            let pulled = pull(db, session)?;
            if matches!(pulled, Pulled::Waiting) {
                // No later poll is coming: take the second read now.
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            }
            let paused =
                matches!(pulled, Pulled::Paused) || session.baseline_doc.has_unreadable_entry;
            if paused && pending {
                return Err(CoreError::InvalidInput(PAUSED_MESSAGE.into()));
            }
            if paused || (!pending && session.bib_path.exists()) {
                if !pending {
                    session.last_db_seq = current_db_seq(db);
                }
                return Ok(session.entry_item_map.len());
            }
            if let Some(pushed) = push(db, session, allow_delete_on_save)? {
                return Ok(pushed.written);
            }
        }
        Err(CoreError::Io(
            "the .bib file keeps changing; nothing was written over it".into(),
        ))
    }

    pub(super) fn save_recovery_copy(
        db: &dyn SqlBackend,
        session: &LiveBibSession,
    ) -> CoreResult<PathBuf> {
        let st = get_bbt_settings(db)?;
        let items = scope_items(db, session, &st)?;
        let item_keys: Vec<String> = items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let infos = get_key_infos(db, &item_keys)?;
        let item_to_mapped_ck: HashMap<&str, &str> = session
            .entry_item_map
            .iter()
            .map(|(ck, ik)| (ik.as_str(), ck.as_str()))
            .collect();
        let entries: Vec<String> = items
            .iter()
            .filter_map(|item| {
                let ik = item.data.get("key").and_then(Value::as_str)?;
                let citekey = resolve_item_citekey(
                    ik,
                    infos.get(ik).and_then(|o| o.as_ref()),
                    &item_to_mapped_ck,
                );
                let flavor = tex_flavor(session.format);
                Some(bib_entry(item, &citekey, flavor, &st, &BibOptions::default()))
            })
            .collect();
        let text = format!("{}\n", entries.join("\n\n"));
        let stem = session
            .bib_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        for n in 1..100 {
            let name = if n == 1 {
                format!("{stem} (Zinc copy).bib")
            } else {
                format!("{stem} (Zinc copy {n}).bib")
            };
            let path = session.bib_path.with_file_name(name);
            if replace_if_unchanged(&path, &text, None)? {
                return Ok(path);
            }
        }
        Err(CoreError::Io("too many Zinc copies of this file".into()))
    }

    pub(super) fn export_linked_bib(
        db: &dyn SqlBackend,
        linked: &LinkedBib,
    ) -> CoreResult<LinkedExport> {
        let _guard = lock_linked();
        let mut session = attach_linked_bib(db, linked)?;
        match pull(db, &mut session)? {
            Pulled::Waiting => return Ok(LinkedExport::Waiting),
            Pulled::Paused => return Ok(LinkedExport::Paused),
            _ if session.baseline_doc.has_unreadable_entry => return Ok(LinkedExport::Paused),
            _ => {}
        }
        Ok(match push(db, &mut session, true)? {
            Some(pushed) => LinkedExport::Written {
                count: pushed.written,
                hash: fnv1a_b36(&session.baseline_doc.serialize()),
            },
            None => LinkedExport::Waiting,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Public API (native + clean wasm32 stubs)
// ---------------------------------------------------------------------------------------------

/// Opens an ephemeral in-memory Zinc library populated from `bib_path` (creating it on first save
/// if missing), returning the in-memory `RusqliteBackend` and its [`LiveBibSession`].
#[cfg(not(target_arch = "wasm32"))]
pub fn open_standalone_bib(bib_path: &Path) -> CoreResult<(RusqliteBackend, LiveBibSession)> {
    native::open_standalone_bib(bib_path)
}

/// Initializes a [`LiveBibSession`] for an auto-export linked `.bib` file on `db`: from the
/// stored state of its last session, or by matching the file's entries to items by citation
/// key, DOI, or title.
pub fn attach_linked_bib(db: &dyn SqlBackend, linked: &LinkedBib) -> CoreResult<LiveBibSession> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::attach_linked_bib(db, linked)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, linked);
        Err(CoreError::Unsupported(
            "live .bib synchronization requires the desktop app".into(),
        ))
    }
}

/// Bring a two-way export up to date: merge the file first, then write.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn export_linked_bib(
    db: &dyn SqlBackend,
    linked: &LinkedBib,
) -> CoreResult<LinkedExport> {
    native::export_linked_bib(db, linked)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn linked_state_rev(db: &dyn SqlBackend, export_id: i64) -> CoreResult<i64> {
    native::linked_state_rev(db, export_id)
}

/// Write the library's entries beside a `.bib` file that cannot take them, so that quitting
/// loses nothing. Returns the new file.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_recovery_copy(db: &dyn SqlBackend, session: &LiveBibSession) -> CoreResult<PathBuf> {
    native::save_recovery_copy(db, session)
}

/// Polls both disk and SQLite for changes and synchronizes bidirectionally.
///
/// Fast-path (~1 us): stats `(mtime_nanos, byte_len)` and checks `bbt_state.changes` before any
/// file read or SQLite scan.
pub fn poll_live_bib_sync(
    db: &dyn SqlBackend,
    session: &mut LiveBibSession,
    allow_delete_on_save: bool,
) -> CoreResult<LiveBibSyncOutcome> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::poll_live_bib_sync(db, session, allow_delete_on_save)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, session, allow_delete_on_save);
        Ok(LiveBibSyncOutcome::Unchanged)
    }
}

/// Forces an immediate atomic surgical write of `session` to `session.bib_path`.
pub fn save_live_bib_now(
    db: &dyn SqlBackend,
    session: &mut LiveBibSession,
    allow_delete_on_save: bool,
) -> CoreResult<usize> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::save_live_bib_now(db, session, allow_delete_on_save)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, session, allow_delete_on_save);
        Err(CoreError::Unsupported(
            "live .bib synchronization requires the desktop app".into(),
        ))
    }
}

/// Returns `Ok(true)` when `session.bib_path` still matches `session.last_file_meta` (or is
/// missing, matching `poll_live_bib_sync`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bib_file_stat_matches(session: &LiveBibSession) -> CoreResult<bool> {
    match std::fs::metadata(&session.bib_path) {
        Ok(fs_meta) => {
            let (mtime_nanos, byte_len) = native::metadata_stamp(&fs_meta);
            Ok(session
                .last_file_meta
                .as_ref()
                .is_some_and(|m| m.mtime_nanos == mtime_nanos && m.byte_len == byte_len))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(CoreError::Io(e.to_string())),
    }
}

/// Internal helper for `AutoExportScheduler::poll_bidirectional_imports`: checks only for
/// external disk changes using the ~1 us `stat` fast-path without prematurely exporting debounced
/// Zinc edits.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn poll_live_bib_disk_only(
    db: &dyn SqlBackend,
    session: &mut LiveBibSession,
) -> CoreResult<LiveBibSyncOutcome> {
    session.last_db_seq = native::current_db_seq(db);
    native::poll_live_bib_sync(db, session, true)
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use zn_db::db::collections::{
        CreateCollectionOptions, add_items_to_collection, create_collection,
    };
    use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail, patch_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "zn-live-bib-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn standalone_bib_round_trip_preserves_comments_and_reloads_external_edits_without_loop() {
        let dir = TempDir::new();
        let bib_path = dir.file("library.bib");
        let initial = concat!(
            "% Project Bibliography\n",
            "@string{JMLR = {Journal of Machine Learning Research}}\n\n",
            "@article{untouched2020,\n",
            "\tTITLE = {Keep Me Byte Exact},\n",
            "\tauthor = {Alpha, Alice},\n",
            "\tyear = 2020,\n",
            "}\n\n",
            "@article{edited2021,\n",
            "  title = {Initial Title},\n",
            "  author = {Beta, Bob},\n",
            "  year = {2021},\n",
            "  bdsk-url-1 = {https://example.com/bob.pdf}\n",
            "}\n"
        );
        fs::write(&bib_path, initial).expect("write initial bib");

        let (db, mut session) = open_standalone_bib(&bib_path).expect("open standalone bib");
        assert_eq!(session.entry_item_map.len(), 2);

        // Verify Citation Key is pinned in extra.
        let edited_key = session
            .entry_item_map
            .get("edited2021")
            .expect("edited2021 mapped")
            .clone();
        let detail = get_item_detail(&db, &edited_key)
            .expect("item detail")
            .expect("item exists");
        assert!(
            detail
                .data
                .get("extra")
                .and_then(Value::as_str)
                .is_some_and(|e| e.contains("Citation Key: edited2021")),
            "expected Citation Key in extra: {:?}",
            detail.data.get("extra")
        );

        // Edit in Zinc -> poll saves surgically back to disk.
        let mut patch = serde_json::Map::new();
        patch.insert("title".to_owned(), json!("Updated in zinc"));
        patch_item(&db, &edited_key, &patch).expect("patch item");

        let saved = poll_live_bib_sync(&db, &mut session, true).expect("poll save");
        assert_eq!(saved, LiveBibSyncOutcome::SavedToDisk { written: 2 });

        let after_save = fs::read_to_string(&bib_path).expect("read after save");
        assert!(after_save.contains(
            "% Project Bibliography\n@string{JMLR = {Journal of Machine Learning Research}}\n\n"
        ));
        assert!(after_save.contains("\tTITLE = {Keep Me Byte Exact},"));
        assert!(after_save.contains("Updated in zinc"));
        assert!(after_save.contains("bdsk-url-1 = {https://example.com/bob.pdf}"));

        // Immediate next poll must be Unchanged (no self-reload loop).
        assert_eq!(
            poll_live_bib_sync(&db, &mut session, true).expect("poll after save"),
            LiveBibSyncOutcome::Unchanged
        );

        // Simulate external editor adding a new entry and editing edited2021.
        let externally_edited = format!(
            "{}\n@article{{external2024,\n  title = {{Added externally in editor}},\n  author = {{Gamma, Grace}},\n  year = {{2024}}\n}}\n",
            after_save.replace("Updated in zinc", "Edited externally on disk")
        );
        fs::write(&bib_path, &externally_edited).expect("write external edit");

        let reloaded = poll_live_bib_sync(&db, &mut session, true).expect("poll reload");
        assert_eq!(
            reloaded,
            LiveBibSyncOutcome::ReloadedFromDisk {
                added: 1,
                updated: 1,
                removed: 0,
                kept: 0,
            }
        );

        // Verify updated title and newly added entry in DB.
        let updated_detail = get_item_detail(&db, &edited_key)
            .expect("get updated")
            .expect("exists");
        assert_eq!(
            updated_detail.data.get("title").and_then(Value::as_str),
            Some("Edited externally on disk")
        );
        assert!(session.entry_item_map.contains_key("external2024"));

        // Immediate next poll after reload must be Unchanged (no bounce-back loop).
        assert_eq!(
            poll_live_bib_sync(&db, &mut session, true).expect("poll after reload"),
            LiveBibSyncOutcome::Unchanged
        );
    }

    #[test]
    fn linked_bib_collection_syncs_bidirectionally_in_both_directions() {
        let dir = TempDir::new();
        let bib_path = dir.file("thesis.bib");
        let db = RusqliteBackend::open_library(":memory:").expect("open in-memory db");

        let coll = create_collection(
            &db,
            "Thesis",
            None,
            None,
            CreateCollectionOptions::default(),
        )
        .expect("create collection");

        let mut paper = serde_json::Map::new();
        paper.insert("itemType".to_owned(), json!("journalArticle"));
        paper.insert("title".to_owned(), json!("Original Linked Paper"));
        paper.insert("citationKey".to_owned(), json!("smith2020"));
        paper.insert(
            "creators".to_owned(),
            json!([{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }]),
        );
        paper.insert("date".to_owned(), json!("2020"));
        let created = create_item(&db, &paper, None, CreateItemOptions::default()).expect("create");
        let item_key = created
            .data
            .get("key")
            .and_then(Value::as_str)
            .expect("key")
            .to_owned();
        add_items_to_collection(&db, &coll.key, std::slice::from_ref(&item_key))
            .expect("add to collection");

        // Write initial bib with comment + custom field and attach linked session.
        let initial_bib = concat!(
            "% Thesis references\n\n",
            "@article{smith2020,\n",
            "  title = {Original Linked Paper},\n",
            "  author = {Smith, Ann},\n",
            "  year = {2020},\n",
            "  groups = {Chapter1}\n",
            "}\n"
        );
        fs::write(&bib_path, initial_bib).expect("write initial linked bib");

        let mut session = attach_linked_bib(
            &db,
            &LinkedBib {
                export_id: None,
                collection_key: Some(coll.key.clone()),
                ..linked_to(&bib_path)
            },
        )
        .expect("attach linked bib");
        assert_eq!(session.entry_item_map.get("smith2020"), Some(&item_key));

        // Direction 1: Zinc -> Disk.
        let mut patch = serde_json::Map::new();
        patch.insert("title".to_owned(), json!("Updated in zinc collection"));
        patch_item(&db, &item_key, &patch).expect("patch item");

        let saved = poll_live_bib_sync(&db, &mut session, true).expect("sync zinc->disk");
        assert_eq!(saved, LiveBibSyncOutcome::SavedToDisk { written: 1 });
        let on_disk = fs::read_to_string(&bib_path).expect("read linked bib");
        assert!(on_disk.contains("% Thesis references"));
        assert!(on_disk.contains("Updated in zinc collection"));
        assert!(on_disk.contains("groups = {Chapter1}"));

        // Direction 2: Disk -> Zinc (add new entry externally).
        let with_new = format!(
            "{on_disk}\n@article{{jones2025,\n  title = {{External Collection Addition}},\n  author = {{Jones, Jordan}},\n  year = {{2025}}\n}}\n"
        );
        fs::write(&bib_path, &with_new).expect("write external addition");

        assert_eq!(poll(&db, &mut session), reloaded(1, 0, 0, 0));

        let jones_key = session
            .entry_item_map
            .get("jones2025")
            .expect("jones2025 added")
            .clone();
        let jones_detail = get_item_detail(&db, &jones_key)
            .expect("detail")
            .expect("exists");
        assert!(jones_detail.collections.contains(&coll.key));
        assert_eq!(
            poll_live_bib_sync(&db, &mut session, true).expect("idle after reload"),
            LiveBibSyncOutcome::Unchanged
        );

        let found = |word: &str| {
            zn_search::search::fts::search_items(&db, word, Default::default()).expect("search").total
        };
        assert_eq!(found("external addition"), 1, "a new entry");
        let edited = fs::read_to_string(&bib_path)
            .expect("read")
            .replace("External Collection Addition", "Quokka Census");
        fs::write(&bib_path, edited).expect("edit the entry");
        assert_eq!(poll(&db, &mut session), reloaded(0, 1, 0, 0));
        assert_eq!((found("quokka"), found("external")), (1, 0), "an edited entry");
    }

    fn reloaded(added: usize, updated: usize, removed: usize, kept: usize) -> LiveBibSyncOutcome {
        LiveBibSyncOutcome::ReloadedFromDisk {
            added,
            updated,
            removed,
            kept,
        }
    }

    fn poll(db: &RusqliteBackend, session: &mut LiveBibSession) -> LiveBibSyncOutcome {
        poll_live_bib_sync(db, session, true).expect("poll")
    }

    fn data_of(db: &RusqliteBackend, key: &str) -> serde_json::Value {
        let detail = get_item_detail(db, key).expect("detail").expect("exists");
        serde_json::Value::Object(detail.data)
    }

    fn entry(citekey: &str, title: &str) -> String {
        format!(
            "@article{{{citekey},\n  title = {{{title}}},\n  author = {{Doe, Jane}},\n  year = {{2020}}\n}}\n"
        )
    }

    #[test]
    fn editing_one_field_on_disk_keeps_what_the_file_does_not_carry() {
        let dir = TempDir::new();
        let bib_path = dir.file("merge.bib");
        fs::write(&bib_path, entry("doe2020", "Before")).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let key = session.entry_item_map["doe2020"].clone();

        let patch = json!({
            "language": "fr",
            "rights": "CC-BY",
            "extra": "Citation Key: doe2020\nMy own note",
        });
        patch_item(&db, &key, patch.as_object().expect("object")).expect("patch");
        poll(&db, &mut session);
        let saved = fs::read_to_string(&bib_path).expect("read");
        fs::write(&bib_path, saved.replace("Before", "After")).expect("edit");

        assert_eq!(poll(&db, &mut session), reloaded(0, 1, 0, 0));
        let data = data_of(&db, &key);
        assert_eq!(data["title"], "After");
        assert_eq!(data["itemType"], "journalArticle");
        assert_eq!(data["language"], "fr");
        assert_eq!(data["rights"], "CC-BY");
        assert!(
            data["extra"].as_str().is_some_and(|e| e.contains("My own note")),
            "{data}"
        );
    }

    #[test]
    fn a_half_written_file_trashes_nothing_and_a_removal_waits_for_a_second_read() {
        let dir = TempDir::new();
        let bib_path = dir.file("partial.bib");
        let both = format!("{}\n{}", entry("a2020", "First"), entry("b2020", "Second"));
        fs::write(&bib_path, &both).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let second = session.entry_item_map["b2020"].clone();

        for partial in ["".to_owned(), both[..both.len() - 4].to_owned()] {
            fs::write(&bib_path, partial).expect("write partial");
            for _ in 0..2 {
                let paused = LiveBibSyncOutcome::Paused {
                    path: bib_path.clone(),
                };
                assert_eq!(poll(&db, &mut session), paused);
            }
        }
        assert!(data_of(&db, &second).get("deleted").is_none());

        fs::write(&bib_path, entry("a2020", "First")).expect("remove one");
        assert_eq!(poll(&db, &mut session), LiveBibSyncOutcome::Unchanged);
        assert!(data_of(&db, &second).get("deleted").is_none());
        assert_eq!(poll(&db, &mut session), reloaded(0, 0, 1, 0));
        assert_eq!(data_of(&db, &second)["deleted"], 1);
    }

    #[test]
    fn a_renamed_citation_key_keeps_its_item() {
        let dir = TempDir::new();
        let bib_path = dir.file("rename.bib");
        fs::write(&bib_path, entry("old2020", "Same Title")).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let key = session.entry_item_map["old2020"].clone();

        fs::write(&bib_path, entry("new2020", "Same Title")).expect("rename");
        assert_eq!(poll(&db, &mut session), LiveBibSyncOutcome::Unchanged);
        assert_eq!(poll(&db, &mut session), reloaded(0, 1, 0, 0));
        assert_eq!(session.entry_item_map["new2020"], key);
        assert_eq!(data_of(&db, &key)["citationKey"], "new2020");
    }

    #[test]
    fn many_entries_vanishing_at_once_keeps_their_items() {
        let dir = TempDir::new();
        let bib_path = dir.file("mass.bib");
        let all: String = (0..7)
            .map(|i| entry(&format!("k{i}"), &format!("Paper {i}")))
            .collect();
        fs::write(&bib_path, all).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let dropped = session.entry_item_map["k6"].clone();

        fs::write(&bib_path, entry("k0", "Paper 0")).expect("drop six");
        assert_eq!(poll(&db, &mut session), LiveBibSyncOutcome::Unchanged);
        assert_eq!(poll(&db, &mut session), reloaded(0, 0, 0, 6));
        assert!(data_of(&db, &dropped).get("deleted").is_none());
    }

    fn linked_to(bib_path: &Path) -> LinkedBib {
        LinkedBib {
            export_id: Some(1),
            bib_path: bib_path.to_path_buf(),
            format: BbtExportFormat::BetterBibtex,
            collection_key: None,
            ascii: None,
            include_notes: false,
            base_dir: None,
            written_hash: None,
        }
    }

    fn set_title(db: &RusqliteBackend, key: &str, title: &str) {
        let patch = json!({ "title": title });
        patch_item(db, key, patch.as_object().expect("object")).expect("patch");
    }

    #[test]
    fn saving_merges_disk_edits_that_were_not_polled_and_never_writes_into_a_broken_file() {
        let dir = TempDir::new();
        let bib_path = dir.file("save.bib");
        fs::write(&bib_path, entry("doe2020", "Before")).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let key = session.entry_item_map["doe2020"].clone();

        set_title(&db, &key, "changed in zinc");
        let disk = format!("{}\n{}", entry("doe2020", "Before"), entry("new2021", "Disk only"));
        fs::write(&bib_path, disk).expect("edit without a poll");
        save_live_bib_now(&db, &mut session, true).expect("save");
        let saved = fs::read_to_string(&bib_path).expect("read");
        assert!(saved.contains("changed in zinc"), "{saved}");
        assert!(saved.contains("Disk only"), "{saved}");
        assert!(session.entry_item_map.contains_key("new2021"));

        let broken = &saved[..saved.len() - 4];
        fs::write(&bib_path, broken).expect("half-written");
        set_title(&db, &key, "changed again");
        assert!(save_live_bib_now(&db, &mut session, true).is_err());
        assert_eq!(fs::read_to_string(&bib_path).expect("read"), broken);
        let copy = save_recovery_copy(&db, &session).expect("copy");
        assert!(fs::read_to_string(copy).expect("copy").contains("changed again"));
    }

    #[test]
    fn a_restart_keeps_the_baseline_and_the_removal_rules() {
        let dir = TempDir::new();
        let bib_path = dir.file("restart.bib");
        let db = RusqliteBackend::open_library(":memory:").expect("open db");
        let keys: Vec<String> = [("a2020", "First"), ("b2020", "Second")]
            .into_iter()
            .map(|(citekey, title)| {
                let item = json!({
                    "itemType": "journalArticle",
                    "title": title,
                    "citationKey": citekey,
                    "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Doe" }],
                    "date": "2020",
                });
                let item = item.as_object().expect("object");
                let made = create_item(&db, item, None, CreateItemOptions::default()).expect("item");
                made.data["key"].as_str().expect("key").to_owned()
            })
            .collect();
        let both = format!("{}\n{}", entry("a2020", "First"), entry("b2020", "Second"));
        fs::write(&bib_path, &both).expect("write");
        // Every `attach` stands for a fresh start of Zinc.
        let restart = || attach_linked_bib(&db, &linked_to(&bib_path)).expect("attach");
        drop(restart());

        fs::write(&bib_path, both.replace("First", "First, revised")).expect("edit while closed");
        assert_eq!(poll(&db, &mut restart()), reloaded(0, 1, 0, 0));
        assert_eq!(data_of(&db, &keys[0])["title"], "First, revised");

        fs::write(&bib_path, entry("a2020", "First, revised")).expect("remove while closed");
        assert_eq!(poll(&db, &mut restart()), LiveBibSyncOutcome::Unchanged);
        assert!(data_of(&db, &keys[1]).get("deleted").is_none());
        assert_eq!(poll(&db, &mut restart()), reloaded(0, 0, 1, 0));
        assert_eq!(data_of(&db, &keys[1])["deleted"], 1);
    }

    #[test]
    fn a_write_is_refused_when_the_file_is_not_the_one_that_was_read() {
        let dir = TempDir::new();
        let path = dir.file("race.bib");
        fs::write(&path, "newer").expect("write");
        let stale = Some(content_fingerprint(b"older"));
        assert!(!native::replace_if_unchanged(&path, "mine", stale).expect("check"));
        assert!(!native::replace_if_unchanged(&path, "mine", None).expect("check"));
        assert_eq!(fs::read_to_string(&path).expect("read"), "newer");
    }

    #[test]
    fn an_entry_with_comment_lines_is_read_and_keeps_them() {
        let dir = TempDir::new();
        let bib_path = dir.file("comments.bib");
        let file = "@article{doe2020,\n  % checked by hand\n  title = {Before},\n  author = {Doe, Jane},\n  year = {2020}\n  % end of entry\n}\n";
        fs::write(&bib_path, file).expect("write");
        let (db, mut session) = open_standalone_bib(&bib_path).expect("open");
        let key = session.entry_item_map["doe2020"].clone();
        assert_eq!(data_of(&db, &key)["title"], "Before");

        fs::write(&bib_path, file.replace("Before", "After")).expect("edit");
        assert_eq!(poll(&db, &mut session), reloaded(0, 1, 0, 0));
        assert_eq!(data_of(&db, &key)["title"], "After");

        set_title(&db, &key, "changed in zinc");
        poll(&db, &mut session);
        let saved = fs::read_to_string(&bib_path).expect("read");
        for line in ["% checked by hand", "changed in zinc", "% end of entry"] {
            assert!(saved.contains(line), "{saved}");
        }
    }

    #[test]
    fn idle_poll_is_unchanged_when_neither_file_nor_db_changed() {
        let dir = TempDir::new();
        let bib_path = dir.file("idle.bib");
        fs::write(
            &bib_path,
            "@article{idle2023,\n  title = {Idle Test},\n  year = {2023}\n}\n",
        )
        .expect("write idle bib");

        let (db, mut session) = open_standalone_bib(&bib_path).expect("open standalone");
        for _ in 0..5 {
            assert_eq!(
                poll_live_bib_sync(&db, &mut session, true).expect("idle poll"),
                LiveBibSyncOutcome::Unchanged
            );
        }

        // Touching the file with identical content must also return Unchanged (fingerprint check).
        let existing = fs::read_to_string(&bib_path).expect("read");
        fs::write(&bib_path, &existing).expect("rewrite identical content");
        assert_eq!(
            poll_live_bib_sync(&db, &mut session, true).expect("touch poll"),
            LiveBibSyncOutcome::Unchanged
        );
    }
}
