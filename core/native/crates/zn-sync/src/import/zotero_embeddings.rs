//! Zotero `#6012` `embeddings.sqlite` zero-reindex importer.
//!
//! Reads pre-computed 256-dim symmetric `i8` Matryoshka vectors directly from a Zotero
//! `embeddings.sqlite` database, maps Zotero integer `itemID`s to Zotero/Zinc `item_key`s,
//! preserves `embeddingsMeta` (`modelVersion`, `storageVersion`, `localUserKey`), and writes
//! them straight into Zinc's semantic vector tables without re-embedding any PDF.
//!
//! The core importer (`import_zotero_embeddings_from_backends`) is pure `&dyn SqlBackend`
//! and compiles cleanly on both native and single-threaded stable `wasm32-unknown-unknown`.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::CoreError;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::join_path;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::semantic::store::{
    StoredChunk, ensure_semantic_schema, set_meta, upsert_item_chunks,
};

/// Exact byte length of each Zotero `#6012` quantized `Int8Array` embedding BLOB.
const ZOTERO_EMBED_DIM: usize = 256;
const DEFAULT_IMPORTED_MODEL_VERSION: &str = "zotero-imported";

/// Summary returned after importing embeddings from Zotero's `embeddings.sqlite`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedEmbeddingsSummary {
    pub imported_items: usize,
    pub imported_chunks: usize,
    pub skipped_invalid: usize,
    pub model_version: Option<String>,
}

struct IndexState {
    source_key: Option<String>,
    content_hash: Option<String>,
}

fn table_exists(db: &dyn SqlBackend, table: &str) -> bool {
    db.query_rows(
        "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = ? LIMIT 1",
        &[SqlValue::Text(table.to_owned())],
    )
    .is_ok_and(|rows| !rows.is_empty())
}

fn sql_value_to_string(v: &SqlValue) -> Option<String> {
    match v {
        SqlValue::Null => None,
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        SqlValue::Text(s) => Some(s.clone()),
        SqlValue::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

fn read_embeddings_meta(db: &dyn SqlBackend) -> (Vec<(String, String)>, Option<String>) {
    if !table_exists(db, "embeddingsMeta") {
        return (Vec::new(), None);
    }
    let Ok(rows) = db.query_rows("SELECT key, value FROM embeddingsMeta", &[]) else {
        return (Vec::new(), None);
    };
    let mut entries = Vec::with_capacity(rows.len());
    let mut model_version = None;
    for row in rows {
        let Some(key) = row.get_str("key").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(val) = row.get("value").and_then(sql_value_to_string) else {
            continue;
        };
        if key == "modelVersion" && !val.is_empty() {
            model_version = Some(val.clone());
        }
        entries.push((key.to_owned(), val));
    }
    (entries, model_version)
}

fn read_item_index_states(db: &dyn SqlBackend) -> HashMap<i64, IndexState> {
    let mut out = HashMap::new();
    if !table_exists(db, "itemIndexState") {
        return out;
    }
    let Ok(info_rows) = db.query_rows("PRAGMA table_info(\"itemIndexState\")", &[]) else {
        return out;
    };
    let cols: HashSet<String> = info_rows
        .into_iter()
        .filter_map(|r| r.get_str("name").map(str::to_owned))
        .collect();
    if !cols.contains("itemID") {
        return out;
    }

    let has_source_key = cols.contains("sourceKey");
    let has_content_hash = cols.contains("contentHash");
    let mut select_cols = vec!["itemID"];
    if has_source_key {
        select_cols.push("sourceKey");
    }
    if has_content_hash {
        select_cols.push("contentHash");
    }
    let sql = format!("SELECT {} FROM itemIndexState", select_cols.join(", "));
    let Ok(rows) = db.query_rows(&sql, &[]) else {
        return out;
    };

    for row in rows {
        let Some(item_id) = row.get_i64("itemID") else {
            continue;
        };
        let source_key = if has_source_key {
            row.get_str("sourceKey")
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        let content_hash = if has_content_hash {
            row.get_str("contentHash")
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        out.insert(
            item_id,
            IndexState {
                source_key,
                content_hash,
            },
        );
    }
    out
}

fn read_dest_item_keys(dest_db: &dyn SqlBackend) -> Option<HashSet<String>> {
    if !table_exists(dest_db, "items") {
        return None;
    }
    let rows = dest_db.query_rows("SELECT key FROM items", &[]).ok()?;
    let keys: HashSet<String> = rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    if keys.is_empty() {
        None
    } else {
        Some(keys)
    }
}

/// Import pre-computed Zotero `#6012` embeddings directly across portable [`SqlBackend`]s.
///
/// Works identically on native and `wasm32` targets. Maps `itemID` via `zotero_db.items`,
/// validates each BLOB is exactly 256 bytes, preserves raw signed `i8` bytes verbatim, and
/// persists metadata and per-item chunk batches via [`upsert_item_chunks`] (which wraps
/// each item upsert in its own SQLite transaction via `with_tx`).
pub fn import_zotero_embeddings_from_backends(
    dest_db: &dyn SqlBackend,
    zotero_db: &dyn SqlBackend,
    zotero_embeddings_db: &dyn SqlBackend,
) -> CoreResult<ImportedEmbeddingsSummary> {
    ensure_semantic_schema(dest_db)?;

    let (meta_entries, model_version) = read_embeddings_meta(zotero_embeddings_db);
    let mut summary = ImportedEmbeddingsSummary {
        model_version: model_version.clone(),
        ..Default::default()
    };

    let mut item_key_of: HashMap<i64, String> = HashMap::new();
    for row in zotero_db.query_rows("SELECT itemID, key FROM items", &[])? {
        if let (Some(id), Some(key)) = (row.get_i64("itemID"), row.get_str("key"))
            && !key.is_empty()
        {
            item_key_of.insert(id, key.to_owned());
        }
    }

    let dest_keys = read_dest_item_keys(dest_db);
    let index_states = read_item_index_states(zotero_embeddings_db);

    let mut grouped: BTreeMap<String, (String, Vec<StoredChunk>)> = BTreeMap::new();
    if table_exists(zotero_embeddings_db, "itemEmbeddings") {
        let rows = zotero_embeddings_db.query_rows(
            "SELECT itemID, chunkIndex, embedding FROM itemEmbeddings WHERE embedding IS NOT NULL ORDER BY itemID, chunkIndex",
            &[],
        )?;

        for row in rows {
            let Some(SqlValue::Blob(bytes)) = row.get("embedding") else {
                summary.skipped_invalid += 1;
                continue;
            };
            if bytes.len() != ZOTERO_EMBED_DIM {
                summary.skipped_invalid += 1;
                continue;
            }
            let Some(item_id) = row.get_i64("itemID") else {
                summary.skipped_invalid += 1;
                continue;
            };
            let Some(chunk_index) = row.get_i64("chunkIndex").and_then(|v| i32::try_from(v).ok())
            else {
                summary.skipped_invalid += 1;
                continue;
            };

            let Some(item_key) = item_key_of.get(&item_id) else {
                continue;
            };
            if let Some(ref valid_keys) = dest_keys
                && !valid_keys.contains(item_key)
            {
                continue;
            }

            let mut embedding = [0i8; ZOTERO_EMBED_DIM];
            for (dst, &b) in embedding.iter_mut().zip(bytes.iter()) {
                *dst = b as i8;
            }

            let state = index_states.get(&item_id);
            let attachment_key = state.and_then(|s| s.source_key.clone());
            let content_hash = state.and_then(|s| s.content_hash.as_deref()).unwrap_or("");

            let entry = grouped
                .entry(item_key.clone())
                .or_insert_with(|| (content_hash.to_owned(), Vec::new()));
            if entry.0.is_empty() && !content_hash.is_empty() {
                entry.0 = content_hash.to_owned();
            }
            entry.1.push(StoredChunk {
                chunk_index,
                embedding,
                attachment_key,
                page_num: None,
                zotero_item_id: Some(item_id),
            });
        }
    }

    let effective_model_version = model_version
        .as_deref()
        .unwrap_or(DEFAULT_IMPORTED_MODEL_VERSION);

    // Note: `upsert_item_chunks` opens its own transaction via `with_tx(dest_db, ...)`,
    // so we must NOT open an outer `begin_transaction()` (SQLite rejects nested `BEGIN`).
    for (k, v) in &meta_entries {
        set_meta(dest_db, &format!("zotero_imported_{k}"), v)?;
        if k == "modelVersion" {
            set_meta(dest_db, "modelVersion", v)?;
        }
    }
    let mut imported_items = 0usize;
    let mut imported_chunks = 0usize;
    for (item_key, (content_hash, chunks)) in &grouped {
        upsert_item_chunks(
            dest_db,
            item_key,
            content_hash,
            effective_model_version,
            chunks,
        )?;
        imported_items += 1;
        imported_chunks += chunks.len();
    }
    summary.imported_items = imported_items;
    summary.imported_chunks = imported_chunks;
    Ok(summary)
}

#[cfg(not(target_arch = "wasm32"))]
struct TempSnapshotDir(PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl TempSnapshotDir {
    fn create() -> CoreResult<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zinc-zotero-embeddings-{}-{nanos}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| CoreError::Io(e.to_string()))?;
        Ok(Self(dir))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TempSnapshotDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_embeddings_db(src_path: &str, work_dir: &Path) -> CoreResult<String> {
    let vac = work_dir.join("embeddings-snapshot.sqlite");
    let vac_str = vac.to_string_lossy().into_owned();
    if let Ok(ro) = RusqliteBackend::open_readonly(src_path) {
        if ro
            .execute("VACUUM INTO ?", &[SqlValue::Text(vac_str.clone())])
            .is_ok()
        {
            return Ok(vac_str);
        }
        let _ = std::fs::remove_file(&vac);
    }

    let copy_dir = work_dir.join("copy");
    std::fs::create_dir_all(&copy_dir).map_err(|e| CoreError::Io(e.to_string()))?;
    for ext in ["", "-wal", "-shm"] {
        let from = format!("{src_path}{ext}");
        if Path::new(&from).exists() {
            let to = copy_dir.join(format!("embeddings.sqlite{ext}"));
            std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }
    Ok(copy_dir
        .join("embeddings.sqlite")
        .to_string_lossy()
        .into_owned())
}

/// If `<zotero_dir>/embeddings.sqlite` exists, snapshot it safely (without locking a live
/// Zotero process) and import its pre-computed vectors into `dest_db`.
///
/// Returns `Ok(None)` when `embeddings.sqlite` is absent.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_zotero_embeddings_if_present(
    dest_db: &dyn SqlBackend,
    zotero_dir: &str,
    zotero_db: &dyn SqlBackend,
) -> CoreResult<Option<ImportedEmbeddingsSummary>> {
    let src_path = join_path(zotero_dir, &["embeddings.sqlite"]);
    if !Path::new(&src_path).exists() {
        return Ok(None);
    }
    let work_dir = TempSnapshotDir::create()?;
    let snap_path = snapshot_embeddings_db(&src_path, &work_dir.0)?;
    let emb_db = RusqliteBackend::open_file(&snap_path)?;
    let summary = import_zotero_embeddings_from_backends(dest_db, zotero_db, &emb_db)?;
    Ok(Some(summary))
}

#[cfg(target_arch = "wasm32")]
pub fn import_zotero_embeddings_if_present(
    _dest_db: &dyn SqlBackend,
    _zotero_dir: &str,
    _zotero_db: &dyn SqlBackend,
) -> CoreResult<Option<ImportedEmbeddingsSummary>> {
    Ok(None)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_search::semantic::store::load_arena;

    fn i8_to_blob(vec: &[i8; ZOTERO_EMBED_DIM]) -> Vec<u8> {
        vec.iter().map(|&v| v as u8).collect()
    }

    #[test]
    fn imports_zotero_embeddings_byte_for_byte_and_skips_corrupt_blobs() {
        let zotero_db = RusqliteBackend::open_in_memory().unwrap();
        zotero_db
            .execute_batch(
                "CREATE TABLE items (itemID INTEGER PRIMARY KEY, key TEXT NOT NULL);
                 INSERT INTO items VALUES (10, 'ITEM0001'), (20, 'ITEM0002');",
            )
            .unwrap();

        let emb_db = RusqliteBackend::open_in_memory().unwrap();
        emb_db
            .execute_batch(
                "CREATE TABLE embeddingsMeta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO embeddingsMeta VALUES
                   ('modelVersion', 'bekko-v1-mrl256'),
                   ('storageVersion', '1'),
                   ('localUserKey', 'user-123');
                 CREATE TABLE itemIndexState (
                   itemID INTEGER PRIMARY KEY,
                   sourceKey TEXT,
                   contentHash TEXT,
                   extractor TEXT
                 );
                 INSERT INTO itemIndexState VALUES
                   (10, 'ATT00001', 'sha256:abc123', 'pdf'),
                   (20, 'ATT00002', 'sha256:def456', 'pdf');
                 CREATE TABLE itemEmbeddings (
                   itemID INTEGER NOT NULL,
                   chunkIndex INTEGER NOT NULL,
                   embedding BLOB,
                   PRIMARY KEY (itemID, chunkIndex)
                 );",
            )
            .unwrap();

        let mut vec_a = [0i8; ZOTERO_EMBED_DIM];
        let mut vec_b = [0i8; ZOTERO_EMBED_DIM];
        for i in 0..ZOTERO_EMBED_DIM {
            // Exercise negative, zero, and positive signed i8 values including extremes.
            vec_a[i] = match i {
                0 => -128,
                1 => 127,
                2 => -1,
                _ => ((i as i32 * 3) % 100 - 50) as i8,
            };
            vec_b[i] = if i % 2 == 0 { 64 } else { -32 };
        }

        emb_db
            .execute(
                "INSERT INTO itemEmbeddings (itemID, chunkIndex, embedding) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(10),
                    SqlValue::Integer(0),
                    SqlValue::Blob(i8_to_blob(&vec_a)),
                ],
            )
            .unwrap();
        emb_db
            .execute(
                "INSERT INTO itemEmbeddings (itemID, chunkIndex, embedding) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(10),
                    SqlValue::Integer(1),
                    SqlValue::Blob(vec![42u8; 128]), // corrupt wrong-length BLOB
                ],
            )
            .unwrap();
        emb_db
            .execute(
                "INSERT INTO itemEmbeddings (itemID, chunkIndex, embedding) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(20),
                    SqlValue::Integer(0),
                    SqlValue::Blob(i8_to_blob(&vec_b)),
                ],
            )
            .unwrap();
        emb_db
            .execute(
                "INSERT INTO itemEmbeddings (itemID, chunkIndex, embedding) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(20),
                    SqlValue::Integer(1),
                    SqlValue::Text("not-a-blob".to_owned()), // wrong SQL type
                ],
            )
            .unwrap();

        let dest_db = RusqliteBackend::open_library(":memory:").unwrap();
        dest_db
            .execute_batch(
                "INSERT INTO items (key, item_type, data, date_added, date_modified)
                 VALUES ('ITEM0001', 'journalArticle', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
                        ('ITEM0002', 'journalArticle', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
            )
            .unwrap();

        let summary = import_zotero_embeddings_from_backends(&dest_db, &zotero_db, &emb_db).unwrap();
        assert_eq!(summary.imported_items, 2);
        assert_eq!(summary.imported_chunks, 2);
        assert_eq!(summary.skipped_invalid, 2);
        assert_eq!(summary.model_version.as_deref(), Some("bekko-v1-mrl256"));

        let arena = load_arena(&dest_db).unwrap();
        let hits = arena.score_query(&vec_a, 0.0, 2);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].item_key, "ITEM0001");
        assert!(
            (hits[0].score - 1.0).abs() < 1e-5,
            "expected cosine == 1.0 for exact imported vector, got {}",
            hits[0].score
        );
    }

    #[test]
    fn tolerates_missing_meta_and_index_state_tables() {
        let zotero_db = RusqliteBackend::open_in_memory().unwrap();
        zotero_db
            .execute_batch(
                "CREATE TABLE items (itemID INTEGER PRIMARY KEY, key TEXT NOT NULL);
                 INSERT INTO items VALUES (1, 'ONLYITEM');",
            )
            .unwrap();

        let emb_db = RusqliteBackend::open_in_memory().unwrap();
        emb_db
            .execute_batch(
                "CREATE TABLE itemEmbeddings (itemID INTEGER, chunkIndex INTEGER, embedding BLOB);",
            )
            .unwrap();
        let mut vec_v = [0i8; ZOTERO_EMBED_DIM];
        vec_v[0] = 127;
        emb_db
            .execute(
                "INSERT INTO itemEmbeddings VALUES (1, 0, ?)",
                &[SqlValue::Blob(i8_to_blob(&vec_v))],
            )
            .unwrap();

        let dest_db = RusqliteBackend::open_library(":memory:").unwrap();
        dest_db
            .execute_batch(
                "INSERT INTO items (key, item_type, data, date_added, date_modified)
                 VALUES ('ONLYITEM', 'journalArticle', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
            )
            .unwrap();

        let summary = import_zotero_embeddings_from_backends(&dest_db, &zotero_db, &emb_db).unwrap();
        assert_eq!(summary.imported_items, 1);
        assert_eq!(summary.imported_chunks, 1);
        assert_eq!(summary.skipped_invalid, 0);
        assert_eq!(summary.model_version, None);
    }

    #[test]
    fn import_if_present_returns_none_when_file_absent() {
        let zotero_db = RusqliteBackend::open_in_memory().unwrap();
        zotero_db
            .execute_batch("CREATE TABLE items (itemID INTEGER PRIMARY KEY, key TEXT);")
            .unwrap();
        let dest_db = RusqliteBackend::open_library(":memory:").unwrap();
        let res = import_zotero_embeddings_if_present(
            &dest_db,
            "/definitely-does-not-exist-zinc-zotero-dir",
            &zotero_db,
        )
        .unwrap();
        assert_eq!(res, None);
    }
}
