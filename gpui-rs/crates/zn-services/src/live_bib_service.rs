//! Bidirectional `.bib` synchronization service powering Standalone `.bib` Library mode
//! and Two-Way Linked Collections.
//!
//! Idle polls stat `(mtime_nanos, byte_len)` and check a single-row SQLite change counter
//! (`bbt_state.changes`) so unchanged ticks take ~1 microsecond with zero file reads and
//! zero full-table scans.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use serde::Deserialize;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlValue;
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::export_bibtex::{BbtExportItem, BibOptions, bib_entry};
use zn_bbt::live_bib::LiveBibDocument;
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::live_bib::{content_fingerprint, merge_live_bib, parse_live_bib};
#[cfg(not(target_arch = "wasm32"))]
use zn_bbt::text::{TexFlavor, parse_extra, strip_citation_key_line};
use zn_bbt::types::BbtExportFormat;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::collections::remove_items_from_collection;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::{CreateItemOptions, create_item, patch_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_io::bibtex::parse_bibtex_json;
#[cfg(not(target_arch = "wasm32"))]
use zn_zport::bbt_rpc::{flush_dirty, gather_bbt_items, get_bbt_settings, get_key_infos};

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
    },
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
}

// ---------------------------------------------------------------------------------------------
// Native implementation
// ---------------------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;

    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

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

    fn metadata_stamp(meta: &std::fs::Metadata) -> (u128, u64) {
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

    fn write_atomic(path: &Path, text: &str) -> CoreResult<()> {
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
        let write_res =
            std::fs::write(&tmp, text.as_bytes()).and_then(|()| std::fs::rename(&tmp, path));
        if let Err(err) = write_res {
            if let Err(rm_err) = std::fs::remove_file(&tmp) {
                log::debug!(
                    "live_bib_service: failed to remove temp file {}: {rm_err}",
                    tmp.display()
                );
            }
            return Err(CoreError::Io(err.to_string()));
        }
        Ok(())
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

    fn patch_item_from_bib(
        db: &dyn SqlBackend,
        item_key: &str,
        citekey: &str,
        new_data: &Map<String, Value>,
    ) -> CoreResult<()> {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        let existing_data: Map<String, Value> = rows
            .first()
            .and_then(|r| r.get_str("data"))
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut patch = Map::new();
        for (k, v) in new_data {
            if matches!(
                k.as_str(),
                "key"
                    | "dateAdded"
                    | "dateModified"
                    | "version"
                    | "collections"
                    | "relations"
                    | "parentItem"
                    | "deleted"
                    | "inPublications"
            ) {
                continue;
            }
            patch.insert(k.clone(), v.clone());
        }
        ensure_pinned_citekey(&mut patch, citekey);

        for (k, existing_val) in &existing_data {
            if patch.contains_key(k)
                || matches!(
                    k.as_str(),
                    "key"
                        | "itemType"
                        | "dateAdded"
                        | "dateModified"
                        | "version"
                        | "collections"
                        | "relations"
                        | "parentItem"
                        | "deleted"
                        | "inPublications"
                )
            {
                continue;
            }
            if k == "tags" || k == "creators" {
                patch.insert(k.clone(), Value::Array(Vec::new()));
            } else if existing_val.as_str().is_some_and(|s| !s.is_empty()) {
                patch.insert(k.clone(), Value::String(String::new()));
            }
        }

        let _ = patch_item(db, item_key, &patch)?;
        Ok(())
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

        Ok((
            db,
            LiveBibSession {
                bib_path: bib_path.to_path_buf(),
                format,
                collection_key: None,
                last_file_meta,
                last_db_seq,
                baseline_doc,
                entry_item_map,
                item_hashes,
            },
        ))
    }

    pub(super) fn attach_linked_bib(
        db: &dyn SqlBackend,
        bib_path: &Path,
        collection_key: Option<String>,
        format: BbtExportFormat,
    ) -> CoreResult<LiveBibSession> {
        let st = get_bbt_settings(db)?;
        let items = gather_bbt_items(db, None, collection_key.as_deref(), st.export_notes, None)?;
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

        let mut entry_item_map = HashMap::new();
        let (baseline_doc, last_file_meta) = match read_file_with_meta(bib_path)? {
            Some((text, meta)) => {
                let doc = parse_live_bib(&text);
                let parsed_by_key = parse_bibtex_items_by_key(&text);
                for entry in doc.entries() {
                    if entry.citekey.is_empty() || entry_item_map.contains_key(&entry.citekey) {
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
                    if let Some(ik) = matched {
                        entry_item_map.insert(entry.citekey.clone(), ik.clone());
                    }
                }
                (doc, Some(meta))
            }
            None => {
                for (ck, ik) in &by_citekey {
                    entry_item_map.insert(ck.clone(), ik.clone());
                }
                (LiveBibDocument::default(), None)
            }
        };

        let mut item_to_mapped_ck: HashMap<&str, &str> =
            HashMap::with_capacity(entry_item_map.len());
        for (ck, ik) in &entry_item_map {
            item_to_mapped_ck.insert(ik.as_str(), ck.as_str());
        }
        let mut item_hashes = HashMap::with_capacity(items.len());
        for (ik, item) in item_by_key {
            let ck = resolve_item_citekey(
                &ik,
                infos.get(&ik).and_then(|o| o.as_ref()),
                &item_to_mapped_ck,
            );
            item_hashes.insert(ik, canonical_item_hash(item, &ck));
        }

        let last_db_seq = current_db_seq(db);

        Ok(LiveBibSession {
            bib_path: bib_path.to_path_buf(),
            format,
            collection_key,
            last_file_meta,
            last_db_seq,
            baseline_doc,
            entry_item_map,
            item_hashes,
        })
    }

    fn reload_from_disk(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        text: &str,
        new_meta: LiveBibSnapshotMeta,
    ) -> CoreResult<LiveBibSyncOutcome> {
        let new_doc = parse_live_bib(text);
        let mut parsed_by_key = parse_bibtex_items_by_key(text);

        let old_raw_by_key: HashMap<String, String> = session
            .baseline_doc
            .entries()
            .map(|e| (e.citekey.clone(), e.raw_source.clone()))
            .collect();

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

        let mut added = 0usize;
        let mut updated = 0usize;
        let mut removed = 0usize;
        let mut seen_disk_keys: HashSet<String> = HashSet::new();

        for entry in new_doc.entries() {
            if entry.citekey.is_empty() || !seen_disk_keys.insert(entry.citekey.clone()) {
                continue;
            }
            let mapped_key = session
                .entry_item_map
                .get(&entry.citekey)
                .cloned()
                .or_else(|| scope_by_ck.get(&entry.citekey).cloned());

            if let Some(item_key) = mapped_key
                && is_item_active(db, &item_key)?
            {
                let raw_unchanged = old_raw_by_key
                    .get(&entry.citekey)
                    .is_some_and(|old_raw| old_raw == &entry.raw_source);
                session
                    .entry_item_map
                    .insert(entry.citekey.clone(), item_key.clone());
                if !raw_unchanged {
                    let data = parsed_by_key
                        .remove(&entry.citekey)
                        .unwrap_or_else(|| fallback_entry_data(&entry.citekey));
                    patch_item_from_bib(db, &item_key, &entry.citekey, &data)?;
                    updated += 1;
                }
            } else {
                let mut data = parsed_by_key
                    .remove(&entry.citekey)
                    .unwrap_or_else(|| fallback_entry_data(&entry.citekey));
                ensure_pinned_citekey(&mut data, &entry.citekey);
                if let Some(ref ck) = session.collection_key {
                    data.insert(
                        "collections".to_owned(),
                        Value::Array(vec![Value::String(ck.clone())]),
                    );
                }
                let created = create_item(db, &data, None, CreateItemOptions::default())?;
                if let Some(ik) = created.data.get("key").and_then(Value::as_str) {
                    session
                        .entry_item_map
                        .insert(entry.citekey.clone(), ik.to_owned());
                    added += 1;
                }
            }
        }

        let removed_pairs: Vec<(String, String)> = session
            .entry_item_map
            .iter()
            .filter(|(ck, _)| !seen_disk_keys.contains(ck.as_str()))
            .map(|(ck, ik)| (ck.clone(), ik.clone()))
            .collect();

        for (ck, item_key) in removed_pairs {
            session.entry_item_map.remove(&ck);
            session.item_hashes.remove(&item_key);
            if let Some(ref coll_key) = session.collection_key {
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
        session.item_hashes = compute_scope_hashes(
            db,
            session.collection_key.as_deref(),
            &session.entry_item_map,
        )?;
        session.last_db_seq = current_db_seq(db);

        Ok(LiveBibSyncOutcome::ReloadedFromDisk {
            added,
            updated,
            removed,
        })
    }

    pub(super) fn save_live_bib_internal(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete_on_save: bool,
        force_write: bool,
    ) -> CoreResult<LiveBibSyncOutcome> {
        let st = get_bbt_settings(db)?;
        let items = gather_bbt_items(
            db,
            None,
            session.collection_key.as_deref(),
            st.export_notes,
            None,
        )?;
        let item_keys: Vec<String> = items
            .iter()
            .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let infos = get_key_infos(db, &item_keys)?;

        let flavor = match session.format {
            BbtExportFormat::BetterBiblatex => TexFlavor::Biblatex,
            _ => TexFlavor::Bibtex,
        };
        let bib_opts = BibOptions::default();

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

        let mut rendered: Vec<(String, String, bool)> = Vec::with_capacity(items.len());
        let mut new_entry_item_map: HashMap<String, String> = HashMap::with_capacity(items.len());
        let mut new_item_hashes: HashMap<String, u64> = HashMap::with_capacity(items.len());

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

            let formatted = if is_unchanged {
                String::new()
            } else {
                bib_entry(item, &citekey, flavor, &st, &bib_opts)
            };
            new_entry_item_map.insert(citekey.clone(), ik.to_owned());
            new_item_hashes.insert(ik.to_owned(), hash);
            rendered.push((citekey, formatted, is_unchanged));
        }

        let merged = merge_live_bib(&session.baseline_doc, &rendered, allow_delete_on_save);
        let new_hash = content_fingerprint(merged.as_bytes());
        let written = rendered.len();

        let same_as_disk = session
            .last_file_meta
            .as_ref()
            .is_some_and(|m| m.content_hash == new_hash)
            && session.bib_path.exists();

        if !force_write && same_as_disk {
            session.entry_item_map = new_entry_item_map;
            session.item_hashes = new_item_hashes;
            session.last_db_seq = current_db_seq(db);
            return Ok(LiveBibSyncOutcome::Unchanged);
        }

        write_atomic(&session.bib_path, &merged)?;
        let fs_meta =
            std::fs::metadata(&session.bib_path).map_err(|e| CoreError::Io(e.to_string()))?;
        let (mtime_nanos, byte_len) = metadata_stamp(&fs_meta);

        session.baseline_doc = parse_live_bib(&merged);
        session.last_file_meta = Some(LiveBibSnapshotMeta {
            mtime_nanos,
            byte_len,
            content_hash: new_hash,
        });
        session.entry_item_map = new_entry_item_map;
        session.item_hashes = new_item_hashes;
        session.last_db_seq = current_db_seq(db);

        Ok(LiveBibSyncOutcome::SavedToDisk { written })
    }

    pub(super) fn poll_live_bib_sync(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete_on_save: bool,
    ) -> CoreResult<LiveBibSyncOutcome> {
        let db_seq = current_db_seq(db);

        match std::fs::metadata(&session.bib_path) {
            Ok(fs_meta) => {
                let (mtime_nanos, byte_len) = metadata_stamp(&fs_meta);
                let stat_unchanged = session
                    .last_file_meta
                    .as_ref()
                    .is_some_and(|m| m.mtime_nanos == mtime_nanos && m.byte_len == byte_len);

                // ~1 us fast-path: zero file reads, zero SQLite table scans.
                if stat_unchanged && db_seq == session.last_db_seq {
                    return Ok(LiveBibSyncOutcome::Unchanged);
                }

                if !stat_unchanged {
                    let bytes = std::fs::read(&session.bib_path)
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                    let content_hash = content_fingerprint(&bytes);
                    let content_unchanged = session
                        .last_file_meta
                        .as_ref()
                        .is_some_and(|m| m.content_hash == content_hash);

                    if !content_unchanged {
                        let text = String::from_utf8(bytes)
                            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                        let new_meta = LiveBibSnapshotMeta {
                            mtime_nanos,
                            byte_len,
                            content_hash,
                        };
                        return reload_from_disk(db, session, &text, new_meta);
                    }

                    // mtime/len touch without content change: refresh cached stat stamp.
                    session.last_file_meta = Some(LiveBibSnapshotMeta {
                        mtime_nanos,
                        byte_len,
                        content_hash,
                    });
                    if db_seq == session.last_db_seq {
                        return Ok(LiveBibSyncOutcome::Unchanged);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if db_seq == session.last_db_seq {
                    return Ok(LiveBibSyncOutcome::Unchanged);
                }
            }
            Err(e) => return Err(CoreError::Io(e.to_string())),
        }

        if db_seq != session.last_db_seq {
            return save_live_bib_internal(db, session, allow_delete_on_save, false);
        }

        Ok(LiveBibSyncOutcome::Unchanged)
    }

    pub(super) fn save_live_bib_now(
        db: &dyn SqlBackend,
        session: &mut LiveBibSession,
        allow_delete_on_save: bool,
    ) -> CoreResult<usize> {
        match save_live_bib_internal(db, session, allow_delete_on_save, true)? {
            LiveBibSyncOutcome::SavedToDisk { written } => Ok(written),
            _ => Ok(session.entry_item_map.len()),
        }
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

/// Initializes a [`LiveBibSession`] for an existing auto-export linked `.bib` file on `db`,
/// matching existing items by citation key, DOI, or title and capturing initial file/DB stamps.
pub fn attach_linked_bib(
    db: &dyn SqlBackend,
    bib_path: &Path,
    collection_key: Option<String>,
    format: BbtExportFormat,
) -> CoreResult<LiveBibSession> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::attach_linked_bib(db, bib_path, collection_key, format)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, bib_path, collection_key, format);
        Err(CoreError::Unsupported(
            "live .bib synchronization requires the desktop app".into(),
        ))
    }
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
            &bib_path,
            Some(coll.key.clone()),
            BbtExportFormat::BetterBibtex,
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

        let reloaded = poll_live_bib_sync(&db, &mut session, true).expect("sync disk->zinc");
        assert_eq!(
            reloaded,
            LiveBibSyncOutcome::ReloadedFromDisk {
                added: 1,
                updated: 0,
                removed: 0,
            }
        );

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
