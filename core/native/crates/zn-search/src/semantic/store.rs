//! Zotero `#6012`-compatible SQLite embedding persistence and Reciprocal Rank Fusion (RRF).
//!
//! Operates strictly over `&dyn SqlBackend` so the same code runs on native `RusqliteBackend`
//! and single-threaded `wasm32` `sqlite-wasm`.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

use super::simd::{ChunkMeta, SemanticHit, VectorArena};
use super::{EMBED_DIM, LONG_QUERY_TERMS, RRF_K, SemanticModelSpec};
use crate::search::fts::{SearchHit, with_tx};
use crate::search::query::MatchedIn;

/// Ensures the Zotero `#6012`-compatible embedding tables exist in `db`.
pub fn ensure_semantic_schema(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS itemEmbeddings (
            item_key TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            embedding BLOB,
            attachment_key TEXT,
            page_num INTEGER,
            zotero_item_id INTEGER,
            PRIMARY KEY (item_key, chunk_index)
        );
        CREATE TABLE IF NOT EXISTS embeddingsMeta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS itemIndexState (
            item_key TEXT PRIMARY KEY,
            source_key TEXT,
            content_hash TEXT,
            extractor TEXT,
            model_version TEXT,
            updated_at TEXT
        );",
    )
}

/// A quantized chunk embedding ready to persist in `itemEmbeddings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChunk {
    pub chunk_index: i32,
    pub embedding: [i8; EMBED_DIM],
    pub attachment_key: Option<String>,
    pub page_num: Option<u32>,
    pub zotero_item_id: Option<i64>,
}

/// Summary statistics for the semantic embedding store.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SemanticIndexStats {
    pub indexed_items: usize,
    pub indexed_chunks: usize,
    pub index_bytes: u64,
    pub model_version: Option<String>,
}

/// Writes or replaces a metadata entry in `embeddingsMeta`.
pub fn set_meta(db: &dyn SqlBackend, key: &str, value: &str) -> CoreResult<()> {
    db.execute(
        "INSERT INTO embeddingsMeta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(value.to_owned()),
        ],
    )?;
    Ok(())
}

/// Reads a metadata entry from `embeddingsMeta`.
pub fn get_meta(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT value FROM embeddingsMeta WHERE key = ?1",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|r| r.get_str("value").map(str::to_owned)))
}

/// Atomically replaces all stored embedding chunks and index state for `item_key`.
pub fn upsert_item_chunks(
    db: &dyn SqlBackend,
    item_key: &str,
    content_hash: &str,
    model_version: &str,
    chunks: &[StoredChunk],
) -> CoreResult<()> {
    with_tx(db, || {
        db.execute(
            "DELETE FROM itemEmbeddings WHERE item_key = ?1",
            &[SqlValue::Text(item_key.to_owned())],
        )?;

        for chunk in chunks {
            let blob: Vec<u8> = chunk.embedding.iter().map(|&v| v as u8).collect();
            db.execute(
                "INSERT INTO itemEmbeddings(item_key, chunk_index, embedding, attachment_key, page_num, zotero_item_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                &[
                    SqlValue::Text(item_key.to_owned()),
                    SqlValue::Integer(chunk.chunk_index as i64),
                    SqlValue::Blob(blob),
                    chunk
                        .attachment_key
                        .as_ref()
                        .map_or(SqlValue::Null, |k| SqlValue::Text(k.clone())),
                    chunk
                        .page_num
                        .map_or(SqlValue::Null, |p| SqlValue::Integer(p as i64)),
                    chunk
                        .zotero_item_id
                        .map_or(SqlValue::Null, SqlValue::Integer),
                ],
            )?;
        }

        let source_key = chunks
            .iter()
            .find_map(|c| c.attachment_key.as_ref())
            .map_or(SqlValue::Null, |k| SqlValue::Text(k.clone()));

        db.execute(
            "INSERT INTO itemIndexState(item_key, source_key, content_hash, extractor, model_version, updated_at)
             VALUES(?1, ?2, ?3, 'zinc', ?4, datetime('now'))
             ON CONFLICT(item_key) DO UPDATE SET
                 source_key = excluded.source_key,
                 content_hash = excluded.content_hash,
                 extractor = excluded.extractor,
                 model_version = excluded.model_version,
                 updated_at = excluded.updated_at",
            &[
                SqlValue::Text(item_key.to_owned()),
                source_key,
                SqlValue::Text(content_hash.to_owned()),
                SqlValue::Text(model_version.to_owned()),
            ],
        )?;

        Ok(())
    })
}

/// Removes all stored embeddings and index state for `item_key`.
pub fn delete_item_embeddings(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    with_tx(db, || {
        db.execute(
            "DELETE FROM itemEmbeddings WHERE item_key = ?1",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        db.execute(
            "DELETE FROM itemIndexState WHERE item_key = ?1",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        Ok(())
    })
}

/// Loads all valid 256-byte embeddings from SQLite into a contiguous [`VectorArena`].
pub fn load_arena(db: &dyn SqlBackend) -> CoreResult<VectorArena> {
    let rows = db.query_rows(
        "SELECT item_key, chunk_index, embedding, attachment_key, page_num
         FROM itemEmbeddings
         WHERE embedding IS NOT NULL
         ORDER BY item_key ASC, chunk_index ASC",
        &[],
    )?;

    let mut arena = VectorArena::with_capacity(rows.len());
    for row in rows {
        let Some(item_key) = row.get_str("item_key") else {
            continue;
        };
        let Some(blob) = row.get_blob("embedding") else {
            continue;
        };
        if blob.len() != EMBED_DIM {
            continue;
        }
        let chunk_index = row.get_i64("chunk_index").unwrap_or(0) as i32;
        let attachment_key = row.get_str("attachment_key").map(str::to_owned);
        let page_num = row
            .get_i64("page_num")
            .and_then(|p| u32::try_from(p).ok());

        let mut vec = [0i8; EMBED_DIM];
        for (dst, &src) in vec.iter_mut().zip(blob.iter()) {
            *dst = src as i8;
        }

        arena.push(
            ChunkMeta {
                item_key: item_key.to_owned(),
                chunk_index,
                attachment_key,
                page_num,
            },
            &vec,
        );
    }

    Ok(arena)
}

/// Returns item count, chunk count, total blob bytes, and active model version.
pub fn get_index_stats(db: &dyn SqlBackend) -> CoreResult<SemanticIndexStats> {
    let rows = db.query_rows(
        "SELECT COUNT(DISTINCT item_key) AS items,
                COUNT(*) AS chunks,
                COALESCE(SUM(length(embedding)), 0) AS bytes
         FROM itemEmbeddings
         WHERE embedding IS NOT NULL",
        &[],
    )?;

    let (indexed_items, indexed_chunks, index_bytes) = rows
        .into_iter()
        .next()
        .map_or((0, 0, 0), |r| {
            let items = r.get_i64("items").unwrap_or(0).max(0) as usize;
            let chunks = r.get_i64("chunks").unwrap_or(0).max(0) as usize;
            let bytes = r.get_i64("bytes").unwrap_or(0).max(0) as u64;
            (items, chunks, bytes)
        });

    let mut model_version = get_meta(db, "modelVersion")?;
    if model_version.is_none() {
        let ver_rows = db.query_rows(
            "SELECT model_version FROM itemIndexState
             WHERE model_version IS NOT NULL
             ORDER BY updated_at DESC
             LIMIT 1",
            &[],
        )?;
        model_version = ver_rows
            .into_iter()
            .next()
            .and_then(|r| r.get_str("model_version").map(str::to_owned));
    }

    Ok(SemanticIndexStats {
        indexed_items,
        indexed_chunks,
        index_bytes,
        model_version,
    })
}

/// Returns the stored content hash for `item_key`, if previously indexed.
pub fn get_item_content_hash(db: &dyn SqlBackend, item_key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT content_hash FROM itemIndexState WHERE item_key = ?1",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|r| r.get_str("content_hash").map(str::to_owned)))
}

/// Combined lexical (FTS5) and semantic search result ranked with Reciprocal Rank Fusion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HybridSearchHit {
    pub key: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    pub snippet: String,
    pub matched_in: Vec<MatchedIn>,
    pub matched_attachment_key: Option<String>,
    pub matched_page: Option<u32>,
    pub lexical_rank: Option<usize>,
    pub semantic_score: Option<f32>,
    /// Normalized 0.0..=1.0 relevance bar value calibrated to `min_score..max_display_score`.
    pub relevance: f32,
    pub hybrid_score: f32,
}

#[inline]
fn normalize_relevance(score: f32, model: SemanticModelSpec) -> f32 {
    let span = model.max_display_score - model.min_score;
    if span <= f32::EPSILON {
        return if score >= model.min_score { 1.0 } else { 0.0 };
    }
    ((score - model.min_score) / span).clamp(0.0, 1.0)
}

/// Fuses lexical FTS5 hits and semantic hits using Reciprocal Rank Fusion (RRF).
///
/// - When `query_term_count > LONG_QUERY_TERMS` (10), ranks purely by semantic score (matching
///   Zotero `#6012` `bestMatch.js`).
/// - Otherwise adds `1.0 / (RRF_K + lex_rank)` and `1.0 / (RRF_K + sem_rank)` so dual matches
///   consistently float to the top.
/// - Semantic-only hits are returned with empty `title`/`creators_summary` and `year: None`;
///   call [`enrich_hybrid_hits`] to hydrate them from the `items` table.
pub fn fuse_rrf(
    lexical_hits: &[SearchHit],
    semantic_hits: &[SemanticHit],
    query_term_count: usize,
    model: SemanticModelSpec,
    limit: usize,
) -> Vec<HybridSearchHit> {
    if limit == 0 {
        return Vec::new();
    }

    if query_term_count > LONG_QUERY_TERMS {
        let lex_by_key: HashMap<&str, (usize, &SearchHit)> = lexical_hits
            .iter()
            .enumerate()
            .map(|(i, h)| (h.key.as_str(), (i + 1, h)))
            .collect();

        let mut seen: HashMap<&str, usize> = HashMap::with_capacity(semantic_hits.len());
        let mut out: Vec<HybridSearchHit> = Vec::with_capacity(semantic_hits.len());

        for sh in semantic_hits {
            if let Some(&existing_idx) = seen.get(sh.item_key.as_str()) {
                if let Some(existing) = out.get_mut(existing_idx) {
                    if sh.score > existing.hybrid_score {
                        existing.semantic_score = Some(sh.score);
                        existing.hybrid_score = sh.score;
                        existing.relevance = normalize_relevance(sh.score, model);
                        if sh.matched_attachment_key.is_some() {
                            existing.matched_attachment_key = sh.matched_attachment_key.clone();
                            existing.matched_page = sh.matched_page;
                        }
                    }
                }
                continue;
            }

            let lex = lex_by_key.get(sh.item_key.as_str()).copied();
            let hit = match lex {
                Some((lex_rank, lh)) => HybridSearchHit {
                    key: sh.item_key.clone(),
                    title: lh.title.clone(),
                    creators_summary: lh.creators_summary.clone(),
                    year: lh.year,
                    snippet: lh.snippet.clone(),
                    matched_in: lh.matched_in.clone(),
                    matched_attachment_key: sh
                        .matched_attachment_key
                        .clone()
                        .or_else(|| lh.matched_attachment_key.clone()),
                    matched_page: sh.matched_page.or(lh.matched_page),
                    lexical_rank: Some(lex_rank),
                    semantic_score: Some(sh.score),
                    relevance: normalize_relevance(sh.score, model),
                    hybrid_score: sh.score,
                },
                None => HybridSearchHit {
                    key: sh.item_key.clone(),
                    title: String::new(),
                    creators_summary: String::new(),
                    year: None,
                    snippet: String::new(),
                    matched_in: Vec::new(),
                    matched_attachment_key: sh.matched_attachment_key.clone(),
                    matched_page: sh.matched_page,
                    lexical_rank: None,
                    semantic_score: Some(sh.score),
                    relevance: normalize_relevance(sh.score, model),
                    hybrid_score: sh.score,
                },
            };

            seen.insert(sh.item_key.as_str(), out.len());
            out.push(hit);
        }

        out.sort_by(|a, b| {
            b.hybrid_score
                .total_cmp(&a.hybrid_score)
                .then_with(|| a.key.cmp(&b.key))
        });
        out.truncate(limit);
        return out;
    }

    let mut index_by_key: HashMap<&str, usize> =
        HashMap::with_capacity(lexical_hits.len().saturating_add(semantic_hits.len()));
    let mut out: Vec<HybridSearchHit> =
        Vec::with_capacity(lexical_hits.len().saturating_add(semantic_hits.len()));

    for (idx, lh) in lexical_hits.iter().enumerate() {
        let lex_rank = idx + 1;
        let rrf = 1.0f32 / (RRF_K + lex_rank as f32);
        if index_by_key.contains_key(lh.key.as_str()) {
            continue;
        }
        index_by_key.insert(lh.key.as_str(), out.len());
        out.push(HybridSearchHit {
            key: lh.key.clone(),
            title: lh.title.clone(),
            creators_summary: lh.creators_summary.clone(),
            year: lh.year,
            snippet: lh.snippet.clone(),
            matched_in: lh.matched_in.clone(),
            matched_attachment_key: lh.matched_attachment_key.clone(),
            matched_page: lh.matched_page,
            lexical_rank: Some(lex_rank),
            semantic_score: None,
            relevance: 0.0,
            hybrid_score: rrf,
        });
    }

    for (idx, sh) in semantic_hits.iter().enumerate() {
        let sem_rank = idx + 1;
        let rrf = 1.0f32 / (RRF_K + sem_rank as f32);
        let rel = normalize_relevance(sh.score, model);

        if let Some(&existing_idx) = index_by_key.get(sh.item_key.as_str()) {
            if let Some(entry) = out.get_mut(existing_idx) {
                if entry.semantic_score.is_none() {
                    entry.hybrid_score += rrf;
                    entry.semantic_score = Some(sh.score);
                    entry.relevance = rel;
                } else if sh.score > entry.semantic_score.unwrap_or(f32::NEG_INFINITY) {
                    entry.semantic_score = Some(sh.score);
                    entry.relevance = rel;
                }
                if entry.matched_attachment_key.is_none() && sh.matched_attachment_key.is_some() {
                    entry.matched_attachment_key = sh.matched_attachment_key.clone();
                    entry.matched_page = sh.matched_page;
                } else if entry.matched_page.is_none() && sh.matched_page.is_some() {
                    entry.matched_page = sh.matched_page;
                }
            }
        } else {
            index_by_key.insert(sh.item_key.as_str(), out.len());
            out.push(HybridSearchHit {
                key: sh.item_key.clone(),
                title: String::new(),
                creators_summary: String::new(),
                year: None,
                snippet: String::new(),
                matched_in: Vec::new(),
                matched_attachment_key: sh.matched_attachment_key.clone(),
                matched_page: sh.matched_page,
                lexical_rank: None,
                semantic_score: Some(sh.score),
                relevance: rel,
                hybrid_score: rrf,
            });
        }
    }

    out.sort_by(|a, b| {
        b.hybrid_score
            .total_cmp(&a.hybrid_score)
            .then_with(|| {
                b.semantic_score
                    .unwrap_or(-1.0)
                    .total_cmp(&a.semantic_score.unwrap_or(-1.0))
            })
            .then_with(|| a.key.cmp(&b.key))
    });
    out.truncate(limit);
    out
}

/// Populates `title`, `creators_summary`, and `year` from the `items` table for semantic-only hits.
pub fn enrich_hybrid_hits(db: &dyn SqlBackend, hits: &mut [HybridSearchHit]) -> CoreResult<()> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut missing_keys: Vec<String> = Vec::new();
    for h in hits.iter() {
        if (h.lexical_rank.is_none() || h.title.is_empty())
            && !h.key.is_empty()
            && seen.insert(h.key.as_str())
        {
            missing_keys.push(h.key.clone());
        }
    }
    if missing_keys.is_empty() {
        return Ok(());
    }

    let mut metadata: HashMap<String, (String, String, Option<i64>)> =
        HashMap::with_capacity(missing_keys.len());

    for batch in missing_keys.chunks(500) {
        let placeholders = (1..=batch.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT key, title, creators_summary, year FROM items WHERE key IN ({placeholders})"
        );
        let params: Vec<SqlValue> = batch.iter().cloned().map(SqlValue::Text).collect();
        let rows = db.query_rows(&sql, &params)?;
        for row in rows {
            let Some(key) = row.get_str("key") else {
                continue;
            };
            let title = row.get_str("title").unwrap_or("").to_owned();
            let creators = row.get_str("creators_summary").unwrap_or("").to_owned();
            let year = row.get_i64("year");
            metadata.insert(key.to_owned(), (title, creators, year));
        }
    }

    for hit in hits.iter_mut() {
        if let Some((title, creators, year)) = metadata.get(&hit.key) {
            if hit.title.is_empty() {
                hit.title = title.clone();
            }
            if hit.creators_summary.is_empty() {
                hit.creators_summary = creators.clone();
            }
            if hit.year.is_none() {
                hit.year = *year;
            }
        }
    }

    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::semantic::BEKKO_LOCAL_MODEL;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn make_vec(val: i8, idx: usize) -> [i8; EMBED_DIM] {
        let mut v = [0i8; EMBED_DIM];
        v[idx] = val;
        v
    }

    fn make_search_hit(key: &str, title: &str) -> SearchHit {
        SearchHit {
            key: key.to_owned(),
            title: title.to_owned(),
            creators_summary: "Smith".to_owned(),
            year: Some(2024),
            snippet: format!("<mark>{title}</mark>"),
            matched_in: vec![MatchedIn::Metadata],
            rank: -1.0,
            matched_attachment_key: None,
            matched_page: None,
        }
    }

    #[test]
    fn schema_upsert_load_arena_stats_and_delete_roundtrip() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        ensure_semantic_schema(&db).unwrap();
        ensure_semantic_schema(&db).unwrap(); // Idempotent.

        assert_eq!(get_meta(&db, "storageVersion").unwrap(), None);
        set_meta(&db, "storageVersion", "1").unwrap();
        set_meta(&db, "modelVersion", "bekko-embedding-v1-a8m/1").unwrap();
        assert_eq!(get_meta(&db, "storageVersion").unwrap().as_deref(), Some("1"));

        let chunks_a = vec![
            StoredChunk {
                chunk_index: 0,
                embedding: make_vec(127, 0),
                attachment_key: Some("ATT1".to_owned()),
                page_num: Some(1),
                zotero_item_id: Some(42),
            },
            StoredChunk {
                chunk_index: 1,
                embedding: make_vec(127, 1),
                attachment_key: Some("ATT1".to_owned()),
                page_num: Some(3),
                zotero_item_id: Some(42),
            },
        ];
        upsert_item_chunks(&db, "ITEMA", "hash_a", "bekko-embedding-v1-a8m/1", &chunks_a).unwrap();
        upsert_item_chunks(
            &db,
            "ITEMB",
            "hash_b",
            "bekko-embedding-v1-a8m/1",
            &[StoredChunk {
                chunk_index: 0,
                embedding: make_vec(127, 2),
                attachment_key: None,
                page_num: None,
                zotero_item_id: None,
            }],
        )
        .unwrap();

        assert_eq!(
            get_item_content_hash(&db, "ITEMA").unwrap().as_deref(),
            Some("hash_a")
        );
        assert_eq!(get_item_content_hash(&db, "MISSING").unwrap(), None);

        let stats = get_index_stats(&db).unwrap();
        assert_eq!(stats.indexed_items, 2);
        assert_eq!(stats.indexed_chunks, 3);
        assert_eq!(stats.index_bytes, (3 * EMBED_DIM) as u64);
        assert_eq!(
            stats.model_version.as_deref(),
            Some("bekko-embedding-v1-a8m/1")
        );

        let arena = load_arena(&db).unwrap();
        assert_eq!(arena.len(), 3);
        let hits = arena.score_query(&make_vec(127, 1), 0.5, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item_key, "ITEMA");
        assert_eq!(hits[0].best_chunk_index, 1);
        assert_eq!(hits[0].matched_page, Some(3));
        assert_eq!(hits[0].matched_attachment_key.as_deref(), Some("ATT1"));

        delete_item_embeddings(&db, "ITEMA").unwrap();
        assert_eq!(get_item_content_hash(&db, "ITEMA").unwrap(), None);
        let stats_after = get_index_stats(&db).unwrap();
        assert_eq!(stats_after.indexed_items, 1);
        assert_eq!(stats_after.indexed_chunks, 1);
    }

    #[test]
    fn fuse_rrf_boosts_dual_matches_and_respects_long_query_mode() {
        let lex = vec![
            make_search_hit("ONLY_LEX", "Lexical Winner"),
            make_search_hit("BOTH", "Dual Match"),
        ];
        let sem = vec![
            SemanticHit {
                item_key: "ONLY_SEM".to_owned(),
                score: 0.60,
                best_chunk_index: 0,
                matched_attachment_key: Some("ATT_SEM".to_owned()),
                matched_page: Some(4),
            },
            SemanticHit {
                item_key: "BOTH".to_owned(),
                score: 0.44,
                best_chunk_index: 2,
                matched_attachment_key: Some("ATT_BOTH".to_owned()),
                matched_page: Some(7),
            },
        ];

        // Normal query (<= 10 terms): dual match MUST outrank single-modality #1 hits.
        let hybrid = fuse_rrf(&lex, &sem, 3, BEKKO_LOCAL_MODEL, 10);
        assert_eq!(hybrid.len(), 3);
        assert_eq!(hybrid[0].key, "BOTH");
        assert_eq!(hybrid[0].lexical_rank, Some(2));
        assert_eq!(hybrid[0].semantic_score, Some(0.44));
        assert_eq!(hybrid[0].matched_page, Some(7));
        assert!((hybrid[0].relevance - 0.5).abs() < 1e-4);
        assert!(hybrid[0].hybrid_score > hybrid[1].hybrid_score);

        // Long query (> 10 terms): ranks purely by semantic score.
        let long_hits = fuse_rrf(&lex, &sem, LONG_QUERY_TERMS + 1, BEKKO_LOCAL_MODEL, 10);
        assert_eq!(long_hits.len(), 2);
        assert_eq!(long_hits[0].key, "ONLY_SEM");
        assert_eq!(long_hits[0].relevance, 1.0);
        assert_eq!(long_hits[1].key, "BOTH");
        assert!(!long_hits.iter().any(|h| h.key == "ONLY_LEX"));
    }

    #[test]
    fn enrich_hybrid_hits_hydrates_semantic_only_rows() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, deleted)
             VALUES('SEMKEY1', 'journalArticle', 'Semantic Paper', 'Alice and Bob', 2023, '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[],
        )
        .unwrap();

        let sem = vec![SemanticHit {
            item_key: "SEMKEY1".to_owned(),
            score: 0.54,
            best_chunk_index: 0,
            matched_attachment_key: Some("ATT9".to_owned()),
            matched_page: Some(2),
        }];
        let mut hits = fuse_rrf(&[], &sem, 2, BEKKO_LOCAL_MODEL, 5);
        assert!(hits[0].title.is_empty());

        enrich_hybrid_hits(&db, &mut hits).unwrap();
        assert_eq!(hits[0].title, "Semantic Paper");
        assert_eq!(hits[0].creators_summary, "Alice and Bob");
        assert_eq!(hits[0].year, Some(2023));
        assert_eq!(hits[0].matched_page, Some(2));
    }
}
