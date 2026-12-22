//! Zotero-#6012-compatible Semantic & Hybrid Search runtime state and backend actions.
//!
//! Works offline and on single-threaded `wasm32-unknown-unknown` using `LexicalHashEmbedder`
//! out of the box, with an optional OpenAI-compatible local `/v1/embeddings` HTTP client
//! on native targets (e.g. llama.cpp `bekko-embedding-v1-a8m-GGUF` or Ollama).

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{AppContext as _, AsyncApp, Context, WeakEntity};
use serde_json::Value;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{ItemDetail, ItemSummary, get_item_detail};
use zn_search::search::fts::{SearchOpts, search_items};
use zn_search::semantic::simd::{ChunkMeta, VectorArena};
use zn_search::semantic::store::{
    StoredChunk, enrich_hybrid_hits, ensure_semantic_schema, fuse_rrf, get_index_stats,
    get_item_content_hash, load_arena, set_meta, upsert_item_chunks,
};
use zn_search::semantic::{
    BEKKO_LOCAL_MODEL, BEKKO_REMOTE_MODEL, EMBED_DIM, LexicalHashEmbedder, SemanticModelSpec,
    TextEmbedder, chunk_text_with_pages, content_hash_hex,
};

use super::AppState;
use crate::types::{QuickSearchMode, SimilarLibraryItem, ToastKind};

const CHUNK_MAX_CHARS: usize = 900;
const CHUNK_OVERLAP_CHARS: usize = 120;
const MAX_CHUNKS_PER_ITEM: usize = 32;
const SEMANTIC_QUERY_LIMIT: usize = 80;
const LEXICAL_QUERY_LIMIT: i64 = 80;
#[cfg(not(target_arch = "wasm32"))]
const REMOTE_EMBED_BATCH_SIZE: usize = 16;

/// Live semantic search configuration, vector arena, and indexing stats stored on [`AppState`].
#[derive(Debug, Clone)]
pub struct SemanticRuntimeState {
    pub enabled: bool,
    pub index_pdf_chunks: bool,
    pub endpoint_url: String,
    pub model_name: String,
    pub arena: Arc<VectorArena>,
    pub indexing: bool,
    pub indexed_items: usize,
    pub total_items: usize,
    pub indexed_chunks: usize,
    pub index_bytes: u64,
    pub onnx_compiled: bool,
    pub model_downloaded: bool,
    pub model_downloading: bool,
    pub active_backend_label: String,
    /// Monotonic generation token cancelling stale async query-embedding tasks.
    pub query_gen: u64,
    pub last_error: Option<String>,
}

impl Default for SemanticRuntimeState {
    fn default() -> Self {
        let onnx_compiled = cfg!(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"));
        let model_downloaded = bekko_model_downloaded();
        let active_backend_label = compute_backend_label("", onnx_compiled, model_downloaded);
        Self {
            enabled: true,
            index_pdf_chunks: false,
            endpoint_url: String::new(),
            model_name: BEKKO_LOCAL_MODEL.name.to_owned(),
            arena: Arc::new(VectorArena::default()),
            indexing: false,
            indexed_items: 0,
            total_items: 0,
            indexed_chunks: 0,
            index_bytes: 0,
            onnx_compiled,
            model_downloaded,
            model_downloading: false,
            active_backend_label,
            query_gen: 0,
            last_error: None,
        }
    }
}

fn compute_backend_label(endpoint_url: &str, onnx_compiled: bool, model_downloaded: bool) -> String {
    if !endpoint_url.trim().is_empty() {
        return "Local HTTP /v1/embeddings".to_owned();
    }
    if onnx_compiled && model_downloaded {
        #[cfg(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"))]
        {
            let caps = zn_onnx::capabilities();
            return format!("ONNX Runtime ({})", caps.hardware_label);
        }
    }
    if onnx_compiled {
        return "Fast Local Hash (ONNX ready to download)".to_owned();
    }
    "Built-in Fast 256-dim SIMD".to_owned()
}

fn bekko_model_downloaded() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        bekko_model::is_model_downloaded()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod bekko_model {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use zn_http_fetch::http_client::UreqHttpBackend;

    pub const BEKKO_TOKENIZER_URL: &str =
        "https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/resolve/main/tokenizer.json";
    pub const BEKKO_ONNX_URL: &str =
        "https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/resolve/main/onnx/model.onnx";

    /// Safety cap for streaming model downloads (512 MiB; `bekko-embedding-v1-a8m/onnx/model.onnx` is ~124 MiB).
    const MAX_MODEL_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
    const MAX_TOKENIZER_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

    pub fn model_dir() -> Option<PathBuf> {
        let base = super::super::prefs_path()?.parent().map(|p| p.to_path_buf())?;
        Some(base.join("models").join("bekko-embedding-v1-a8m"))
    }

    pub fn model_paths_in(dir: &Path) -> (PathBuf, PathBuf) {
        (dir.join("onnx").join("model.onnx"), dir.join("tokenizer.json"))
    }

    pub fn model_paths() -> Option<(PathBuf, PathBuf)> {
        let dir = model_dir()?;
        Some(model_paths_in(&dir))
    }

    pub fn is_model_downloaded() -> bool {
        let Some((onnx_path, tok_path)) = model_paths() else {
            return false;
        };
        let onnx_ok = std::fs::metadata(&onnx_path)
            .map(|m| m.is_file() && m.len() > 1024)
            .unwrap_or(false);
        let tok_ok = std::fs::metadata(&tok_path)
            .map(|m| m.is_file() && m.len() > 256)
            .unwrap_or(false);
        onnx_ok && tok_ok
    }

    pub fn download_bekko_files_to(dir: &Path) -> Result<(PathBuf, PathBuf), String> {
        let (onnx_path, tok_path) = model_paths_in(dir);
        let client = UreqHttpBackend::new(8, Duration::from_secs(300));
        if !std::fs::metadata(&tok_path)
            .map(|m| m.is_file() && m.len() > 256)
            .unwrap_or(false)
        {
            client
                .download_to_path(
                    BEKKO_TOKENIZER_URL,
                    &tok_path,
                    MAX_TOKENIZER_DOWNLOAD_BYTES,
                    256,
                    Duration::from_secs(120),
                )
                .map_err(|e| format!("Tokenizer download failed: {e}"))?;
        }
        if !std::fs::metadata(&onnx_path)
            .map(|m| m.is_file() && m.len() > 1024)
            .unwrap_or(false)
        {
            client
                .download_to_path(
                    BEKKO_ONNX_URL,
                    &onnx_path,
                    MAX_MODEL_DOWNLOAD_BYTES,
                    1024 * 1024,
                    Duration::from_secs(600),
                )
                .map_err(|e| format!("ONNX model download failed: {e}"))?;
        }
        Ok((onnx_path, tok_path))
    }

    pub fn download_bekko_files() -> Result<(PathBuf, PathBuf), String> {
        let dir = model_dir()
            .ok_or_else(|| "Could not resolve local model cache directory.".to_owned())?;
        download_bekko_files_to(&dir)
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"))]
mod onnx_local {
    use std::sync::{Mutex, OnceLock};

    use zn_onnx::embed::{OnnxEmbedderConfig, OnnxTextEmbedder};
    use zn_search::semantic::tokenizer::BekkoTokenizer;
    use zn_search::semantic::{BEKKO_LOCAL_MODEL, EMBED_DIM};

    use super::bekko_model;

    struct LoadedBekko {
        tokenizer: BekkoTokenizer,
        embedder: OnnxTextEmbedder,
    }

    static BEKKO_ENGINE: OnceLock<Mutex<Option<LoadedBekko>>> = OnceLock::new();

    pub fn embed_batch_onnx(texts: &[String]) -> Result<(Vec<[i8; EMBED_DIM]>, String), String> {
        if texts.is_empty() {
            return Ok((Vec::new(), String::new()));
        }
        let (onnx_path, tok_path) = bekko_model::model_paths()
            .ok_or_else(|| "Model cache path unavailable.".to_owned())?;
        let lock = BEKKO_ENGINE.get_or_init(|| Mutex::new(None));
        let mut guard = lock
            .lock()
            .map_err(|_| "ONNX embedding engine lock poisoned.".to_owned())?;
        if guard.is_none() {
            let tok_json = std::fs::read_to_string(&tok_path)
                .map_err(|e| format!("Failed to read tokenizer.json: {e}"))?;
            let tokenizer = BekkoTokenizer::from_json_str(&tok_json)
                .map_err(|e| format!("Failed to parse tokenizer.json: {e}"))?;
            let embedder = OnnxTextEmbedder::load(&OnnxEmbedderConfig {
                model_path: onnx_path.to_string_lossy().into_owned(),
                dims: EMBED_DIM,
                use_gpu: true,
            })
            .map_err(|e| format!("Failed to load bekko ONNX model: {e}"))?;
            *guard = Some(LoadedBekko {
                tokenizer,
                embedder,
            });
        }
        let loaded = guard
            .as_mut()
            .ok_or_else(|| "ONNX embedding engine not initialized.".to_owned())?;
        let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let (input_ids, attention_mask) = loaded.tokenizer.encode_batch(
            &text_refs,
            BEKKO_LOCAL_MODEL.max_tokens,
            BEKKO_LOCAL_MODEL.leading_space,
        );
        let vecs = loaded
            .embedder
            .embed_tokens_batch(&input_ids, &attention_mask)
            .map_err(|e| format!("ONNX inference failed: {e}"))?;
        let provider = loaded.embedder.provider().to_owned();
        Ok((vecs, provider))
    }
}

/// Snapshot of a single top-level item's indexable text prepared on the UI thread for embedding.
#[derive(Debug, Clone)]
struct ItemTextSnapshot {
    item_key: String,
    content_hash: String,
    chunks: Vec<(Option<u32>, String)>,
}

/// Validated outcome of embedding one item's chunks.
struct EmbeddedItem {
    item_key: String,
    content_hash: String,
    chunks: Vec<StoredChunk>,
}

/// Validates an optional embeddings endpoint URL (`http://` or `https://` only).
/// An empty string is valid and selects the built-in offline `LexicalHashEmbedder`.
pub fn validate_endpoint_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Endpoint URL cannot contain spaces or control characters.".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(after) = lower.strip_prefix("http://") {
        after
    } else if let Some(after) = lower.strip_prefix("https://") {
        after
    } else {
        return Err("Endpoint URL must start with http:// or https://.".to_owned());
    };
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err("Endpoint URL must include a valid host name.".to_owned());
    }
    Ok(trimmed.to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_embeddings_url(base_or_full: &str) -> String {
    let trimmed = base_or_full.trim().trim_end_matches('/');
    if trimmed.ends_with("/embeddings") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/embeddings")
    } else {
        format!("{trimmed}/v1/embeddings")
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod remote {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use serde_json::{Value, json};
    use zn_base::traits::{HttpBackend, HttpRequest};
    use zn_search::semantic::EMBED_DIM;
    use zn_search::semantic::simd::quantize_i8_256;
    use zn_http_fetch::http_client::UreqHttpBackend;

    use super::{resolve_embeddings_url, validate_endpoint_url};

    /// Calls an OpenAI-compatible `/v1/embeddings` endpoint (llama.cpp, Ollama, etc.)
    /// and quantizes each returned embedding vector to `i8` via `quantize_i8_256`.
    pub(super) fn fetch_embeddings_i8(
        endpoint_url: &str,
        model_name: &str,
        inputs: &[String],
        timeout_ms: u64,
    ) -> Result<Vec<[i8; EMBED_DIM]>, String> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let validated = validate_endpoint_url(endpoint_url)?;
        if validated.is_empty() {
            return Err("No embeddings endpoint URL configured.".to_owned());
        }
        let url = resolve_embeddings_url(&validated);
        let payload = json!({
            "model": model_name,
            "input": inputs,
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("Failed to serialize embeddings request: {e}"))?;

        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        headers.insert("Accept".to_owned(), "application/json".to_owned());

        let client = UreqHttpBackend::new(2, Duration::from_millis(timeout_ms.max(1_000)));
        let response = client
            .send(HttpRequest {
                method: "POST".to_owned(),
                url,
                headers,
                body: Some(body),
                timeout_ms: Some(timeout_ms.max(1_000)),
            })
            .map_err(|e| format!("Embeddings endpoint request failed: {e}"))?;

        if !(200..=299).contains(&response.status) {
            let snippet = String::from_utf8_lossy(&response.body);
            let short: String = snippet.chars().take(160).collect();
            return Err(format!(
                "Embeddings endpoint returned HTTP {}: {}",
                response.status,
                short.trim()
            ));
        }

        let parsed: Value = serde_json::from_slice(&response.body)
            .map_err(|e| format!("Invalid JSON from embeddings endpoint: {e}"))?;
        let data = parsed
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| "Embeddings response is missing a 'data' array.".to_owned())?;

        if data.len() != inputs.len() {
            return Err(format!(
                "Embeddings endpoint returned {} vector(s) for {} input(s).",
                data.len(),
                inputs.len()
            ));
        }

        let mut indexed: Vec<(usize, [i8; EMBED_DIM])> = Vec::with_capacity(data.len());
        for (fallback_idx, entry) in data.iter().enumerate() {
            let idx = entry
                .get("index")
                .and_then(Value::as_u64)
                .map(|i| i as usize)
                .unwrap_or(fallback_idx);
            let arr = entry
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("Embedding entry {idx} is missing 'embedding' array."))?;
            let floats: Vec<f32> = arr
                .iter()
                .filter_map(|v| v.as_f64().map(|f| f as f32))
                .collect();
            if floats.is_empty() {
                return Err(format!("Embedding entry {idx} is empty."));
            }
            indexed.push((idx, quantize_i8_256(&floats, None)));
        }

        indexed.sort_by_key(|(idx, _)| *idx);
        Ok(indexed.into_iter().map(|(_, vec)| vec).collect())
    }
}

fn active_model_spec(endpoint_url: &str) -> SemanticModelSpec {
    if !endpoint_url.trim().is_empty() {
        return BEKKO_REMOTE_MODEL;
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"))]
    if bekko_model::is_model_downloaded() {
        return BEKKO_LOCAL_MODEL;
    }
    LexicalHashEmbedder::default().model_spec()
}

fn json_str(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn creators_text_from_map(data: &serde_json::Map<String, Value>) -> String {
    data.get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_object)
                .filter_map(|c| {
                    let name = json_str(c.get("name"));
                    if !name.is_empty() {
                        return Some(name);
                    }
                    let first = json_str(c.get("firstName"));
                    let last = json_str(c.get("lastName"));
                    let full = match (first.is_empty(), last.is_empty()) {
                        (true, true) => String::new(),
                        (false, true) => first,
                        (true, false) => last,
                        (false, false) => format!("{first} {last}"),
                    };
                    (!full.is_empty()).then_some(full)
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn creators_text_from_json(data: &Value) -> String {
    data.as_object()
        .map(creators_text_from_map)
        .unwrap_or_default()
}

fn build_metadata_text(
    title: &str,
    creators: &str,
    publication: &str,
    abstract_note: &str,
    tags: &[String],
    notes: &[String],
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(6);
    if !title.is_empty() {
        parts.push(title.to_owned());
    }
    if !creators.is_empty() {
        parts.push(creators.to_owned());
    }
    if !publication.is_empty() {
        parts.push(publication.to_owned());
    }
    if !abstract_note.is_empty() {
        parts.push(abstract_note.to_owned());
    }
    if !tags.is_empty() {
        parts.push(tags.join(" "));
    }
    if !notes.is_empty() {
        parts.push(notes.join(" "));
    }
    parts.join("\n")
}

fn collect_library_snapshots(
    db: &dyn SqlBackend,
    library_id: i64,
    include_pdf_chunks: bool,
) -> Vec<ItemTextSnapshot> {
    let Ok(item_rows) = db.query_rows(
        "SELECT key, title, publication, data
         FROM items
         WHERE library_id = ? AND deleted = 0 AND parent_key IS NULL
           AND item_type NOT IN ('attachment', 'note', 'annotation')
         ORDER BY key",
        &[SqlValue::Integer(library_id)],
    ) else {
        return Vec::new();
    };

    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(tag_rows) = db.query_rows(
        "SELECT it.item_key, it.tag
         FROM item_tags it
         JOIN items i ON i.key = it.item_key
         WHERE i.library_id = ? AND i.deleted = 0 AND i.parent_key IS NULL",
        &[SqlValue::Integer(library_id)],
    ) {
        for row in tag_rows {
            if let (Some(k), Some(t)) = (row.get_str("item_key"), row.get_str("tag")) {
                tags_by_item
                    .entry(k.to_owned())
                    .or_default()
                    .push(t.to_owned());
            }
        }
    }

    let mut notes_by_item: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(note_rows) = db.query_rows(
        "SELECT parent_key, data
         FROM items
         WHERE library_id = ? AND item_type = 'note' AND deleted = 0 AND parent_key IS NOT NULL",
        &[SqlValue::Integer(library_id)],
    ) {
        for row in note_rows {
            let (Some(parent), Some(raw)) = (row.get_str("parent_key"), row.get_str("data")) else {
                continue;
            };
            if let Ok(data) = serde_json::from_str::<Value>(raw) {
                let html = json_str(data.get("note"));
                let plain = zn_base::html::strip_html(&html);
                if !plain.trim().is_empty() {
                    notes_by_item
                        .entry(parent.to_owned())
                        .or_default()
                        .push(plain);
                }
            }
        }
    }

    let mut pdf_by_item: HashMap<String, Vec<String>> = HashMap::new();
    if include_pdf_chunks {
        if let Ok(ft_rows) = db.query_rows(
            "SELECT a.parent_key, f.content
             FROM items a
             JOIN fulltext f ON f.attachment_key = a.key
             WHERE a.library_id = ? AND a.deleted = 0 AND a.parent_key IS NOT NULL
               AND f.content IS NOT NULL AND f.content <> ''",
            &[SqlValue::Integer(library_id)],
        ) {
            for row in ft_rows {
                if let (Some(parent), Some(content)) =
                    (row.get_str("parent_key"), row.get_str("content"))
                {
                    if !content.trim().is_empty() {
                        pdf_by_item
                            .entry(parent.to_owned())
                            .or_default()
                            .push(content.to_owned());
                    }
                }
            }
        }
    }

    let mut snapshots = Vec::with_capacity(item_rows.len());
    for row in item_rows {
        let Some(key) = row.get_str("key").map(str::to_owned) else {
            continue;
        };
        let title = row.get_str("title").unwrap_or("").trim().to_owned();
        let publication = row.get_str("publication").unwrap_or("").trim().to_owned();
        let data: Value = row
            .get_str("data")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let creators = creators_text_from_json(&data);
        let abstract_note = json_str(data.get("abstractNote"));
        let tags = tags_by_item.remove(&key).unwrap_or_default();
        let notes = notes_by_item.remove(&key).unwrap_or_default();

        let meta_text = build_metadata_text(
            &title,
            &creators,
            &publication,
            &abstract_note,
            &tags,
            &notes,
        );
        if meta_text.trim().is_empty() {
            continue;
        }

        let mut chunks: Vec<(Option<u32>, String)> = Vec::new();
        for chunk in chunk_text_with_pages(&meta_text, CHUNK_MAX_CHARS, CHUNK_OVERLAP_CHARS) {
            if chunks.len() >= MAX_CHUNKS_PER_ITEM {
                break;
            }
            chunks.push((None, chunk.text));
        }
        if chunks.is_empty() {
            chunks.push((None, meta_text.clone()));
        }

        let mut hash_input = meta_text;
        if let Some(pdfs) = pdf_by_item.remove(&key) {
            for content in pdfs {
                hash_input.push('\x0c');
                hash_input.push_str(&content);
                for chunk in chunk_text_with_pages(&content, CHUNK_MAX_CHARS, CHUNK_OVERLAP_CHARS) {
                    if chunks.len() >= MAX_CHUNKS_PER_ITEM {
                        break;
                    }
                    chunks.push((chunk.page_num, chunk.text));
                }
            }
        }

        snapshots.push(ItemTextSnapshot {
            item_key: key,
            content_hash: content_hash_hex(&hash_input),
            chunks,
        });
    }

    snapshots
}

fn build_snapshot_from_summary(item: &ItemSummary) -> Option<ItemTextSnapshot> {
    let abstract_note = item
        .fields
        .as_ref()
        .and_then(|f| f.get("abstractNote"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let publication = item.publication.as_deref().unwrap_or("");
    let tags: Vec<String> = item
        .tags
        .as_ref()
        .map(|list| list.iter().map(|t| t.tag.clone()).collect())
        .unwrap_or_default();
    let meta_text = build_metadata_text(
        &item.title,
        &item.creators_summary,
        publication,
        abstract_note,
        &tags,
        &[],
    );
    if meta_text.trim().is_empty() {
        return None;
    }
    Some(ItemTextSnapshot {
        item_key: item.key.clone(),
        content_hash: content_hash_hex(&meta_text),
        chunks: vec![(None, meta_text)],
    })
}

fn embed_snapshots_local(snapshots: &[ItemTextSnapshot]) -> Vec<EmbeddedItem> {
    let embedder = LexicalHashEmbedder::default();
    let mut out = Vec::with_capacity(snapshots.len());
    for snap in snapshots {
        let mut stored = Vec::with_capacity(snap.chunks.len());
        for (idx, (page, text)) in snap.chunks.iter().enumerate() {
            let embedding = embedder.embed_one(text).unwrap_or([0i8; EMBED_DIM]);
            stored.push(StoredChunk {
                chunk_index: idx as i32,
                embedding,
                attachment_key: None,
                page_num: *page,
                zotero_item_id: None,
            });
        }
        out.push(EmbeddedItem {
            item_key: snap.item_key.clone(),
            content_hash: snap.content_hash.clone(),
            chunks: stored,
        });
    }
    out
}

fn embed_snapshots_configured(
    snapshots: &[ItemTextSnapshot],
    endpoint_url: &str,
    model_name: &str,
) -> Result<Vec<EmbeddedItem>, String> {
    #[cfg(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"))]
    if endpoint_url.trim().is_empty() && bekko_model::is_model_downloaded() {
        let mut all_texts: Vec<String> = Vec::new();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let start = all_texts.len();
            for (_, text) in &snap.chunks {
                all_texts.push(text.clone());
            }
            spans.push((start, all_texts.len()));
        }
        let mut all_vecs: Vec<[i8; EMBED_DIM]> = Vec::with_capacity(all_texts.len());
        for batch in all_texts.chunks(REMOTE_EMBED_BATCH_SIZE) {
            let (vecs, _provider) = onnx_local::embed_batch_onnx(batch)?;
            all_vecs.extend(vecs);
        }
        let mut out = Vec::with_capacity(snapshots.len());
        for (snap, (start, end)) in snapshots.iter().zip(spans.into_iter()) {
            let mut stored = Vec::with_capacity(end.saturating_sub(start));
            for (offset, vec) in all_vecs[start..end].iter().copied().enumerate() {
                let (page, _text) = &snap.chunks[offset];
                stored.push(StoredChunk {
                    chunk_index: offset as i32,
                    embedding: vec,
                    attachment_key: None,
                    page_num: *page,
                    zotero_item_id: None,
                });
            }
            out.push(EmbeddedItem {
                item_key: snap.item_key.clone(),
                content_hash: snap.content_hash.clone(),
                chunks: stored,
            });
        }
        return Ok(out);
    }

    if endpoint_url.trim().is_empty() {
        return Ok(embed_snapshots_local(snapshots));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = model_name;
        Ok(embed_snapshots_local(snapshots))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut all_texts: Vec<String> = Vec::new();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let start = all_texts.len();
            for (_, text) in &snap.chunks {
                all_texts.push(text.clone());
            }
            spans.push((start, all_texts.len()));
        }

        let mut all_vecs: Vec<[i8; EMBED_DIM]> = Vec::with_capacity(all_texts.len());
        for batch in all_texts.chunks(REMOTE_EMBED_BATCH_SIZE) {
            let vecs = remote::fetch_embeddings_i8(endpoint_url, model_name, batch, 15_000)?;
            all_vecs.extend(vecs);
        }

        let mut out = Vec::with_capacity(snapshots.len());
        for (snap, (start, end)) in snapshots.iter().zip(spans.into_iter()) {
            let mut stored = Vec::with_capacity(end.saturating_sub(start));
            for (offset, vec) in all_vecs[start..end].iter().copied().enumerate() {
                let (page, _text) = &snap.chunks[offset];
                stored.push(StoredChunk {
                    chunk_index: offset as i32,
                    embedding: vec,
                    attachment_key: None,
                    page_num: *page,
                    zotero_item_id: None,
                });
            }
            out.push(EmbeddedItem {
                item_key: snap.item_key.clone(),
                content_hash: snap.content_hash.clone(),
                chunks: stored,
            });
        }
        Ok(out)
    }
}

fn build_arena_from_embedded(items: &[EmbeddedItem]) -> VectorArena {
    let mut arena = VectorArena::default();
    for item in items {
        for chunk in &item.chunks {
            arena.push(
                ChunkMeta {
                    item_key: item.item_key.clone(),
                    chunk_index: chunk.chunk_index,
                    attachment_key: chunk.attachment_key.clone(),
                    page_num: chunk.page_num,
                },
                &chunk.embedding,
            );
        }
    }
    arena
}

fn similar_item_from_detail(detail: &ItemDetail, key: &str, score: f32) -> SimilarLibraryItem {
    let title = json_str(detail.data.get("title"));
    let creators_summary = creators_text_from_map(&detail.data);
    let year = detail
        .data
        .get("date")
        .and_then(Value::as_str)
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<i64>().ok());
    let item_type = json_str(detail.data.get("itemType"));
    SimilarLibraryItem {
        key: key.to_owned(),
        title,
        creators_summary,
        year,
        item_type,
        score,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn embed_query_vector_bg(
    query: &str,
    endpoint_url: &str,
    model: &SemanticModelSpec,
) -> ([i8; EMBED_DIM], Option<String>, Option<String>) {
    if !endpoint_url.trim().is_empty() {
        let inputs = [query.to_owned()];
        match remote::fetch_embeddings_i8(endpoint_url, model.name, &inputs, 5_000) {
            Ok(mut vecs) => {
                if let Some(v) = vecs.pop() {
                    return (v, None, None);
                }
            }
            Err(err) => {
                let fallback = LexicalHashEmbedder::default()
                    .embed_one(query)
                    .unwrap_or([0i8; EMBED_DIM]);
                return (fallback, None, Some(err));
            }
        }
    }
    #[cfg(feature = "onnx-embeddings")]
    if bekko_model::is_model_downloaded() {
        let inputs = [query.to_owned()];
        match onnx_local::embed_batch_onnx(&inputs) {
            Ok((mut vecs, provider)) => {
                if let Some(v) = vecs.pop() {
                    return (v, Some(provider), None);
                }
            }
            Err(err) => {
                let fallback = LexicalHashEmbedder::default()
                    .embed_one(query)
                    .unwrap_or([0i8; EMBED_DIM]);
                return (fallback, None, Some(err));
            }
        }
    }
    let _ = model;
    (
        LexicalHashEmbedder::default()
            .embed_one(query)
            .unwrap_or([0i8; EMBED_DIM]),
        None,
        None,
    )
}

impl AppState {
    /// Initializes the semantic vector schema and loads any stored embeddings into memory.
    ///
    /// In demo mode, if no embeddings are stored yet, synchronously indexes all demo items
    /// using the offline `LexicalHashEmbedder` so semantic search and Similar-in-Library work
    /// immediately in under a millisecond.
    pub fn init_semantic_index(&mut self) {
        if let Err(err) = ensure_semantic_schema(&*self.db) {
            self.semantic.last_error = Some(err.to_string());
            return;
        }
        if let Ok(arena) = load_arena(&*self.db) {
            self.semantic.arena = Arc::new(arena);
        }
        if let Ok(stats) = get_index_stats(&*self.db) {
            self.semantic.indexed_items = stats.indexed_items;
            self.semantic.indexed_chunks = stats.indexed_chunks;
            self.semantic.index_bytes = stats.index_bytes;
        }
        self.semantic.total_items = self.items.len().max(self.total_items.max(0) as usize);

        if self.is_demo && self.semantic.arena.is_empty() {
            let snapshots = collect_library_snapshots(&*self.db, self.library_id, false);
            if !snapshots.is_empty() {
                let embedded = embed_snapshots_local(&snapshots);
                let model = BEKKO_LOCAL_MODEL;
                let model_ver = model.model_version();
                for item in &embedded {
                    let _ = upsert_item_chunks(
                        &*self.db,
                        &item.item_key,
                        &item.content_hash,
                        &model_ver,
                        &item.chunks,
                    );
                }
                let _ = set_meta(&*self.db, "model_name", model.name);
                let _ = set_meta(&*self.db, "model_version", &model_ver);
                self.semantic.arena = Arc::new(build_arena_from_embedded(&embedded));
                self.semantic.total_items = snapshots.len();
                if let Ok(stats) = get_index_stats(&*self.db) {
                    self.semantic.indexed_items = stats.indexed_items;
                    self.semantic.indexed_chunks = stats.indexed_chunks;
                    self.semantic.index_bytes = stats.index_bytes;
                } else {
                    self.semantic.indexed_items = embedded.len();
                    self.semantic.indexed_chunks =
                        embedded.iter().map(|i| i.chunks.len()).sum();
                }
            }
        }
    }

    /// Enables or disables semantic & hybrid search, persists the preference, and triggers
    /// an index build when enabled with an empty vector arena.
    pub fn set_semantic_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.semantic.enabled = enabled;
        self.save_prefs_now();
        if enabled {
            if self.semantic.arena.is_empty() {
                self.rebuild_semantic_index(cx);
            }
        } else {
            if self.qmode == QuickSearchMode::Semantic {
                self.qmode = QuickSearchMode::TitleCreatorYear;
            }
            if !self.hybrid_search_hits.is_empty() {
                self.hybrid_search_hits.clear();
                self.bump_items_revision();
            }
        }
        cx.notify();
    }

    /// Downloads `hotchpotch/bekko-embedding-v1-a8m` (`tokenizer.json` + `onnx/model.onnx`) into
    /// the local model cache and automatically rebuilds the semantic index with hardware-accelerated
    /// ONNX Runtime (DirectML / CoreML / WebGPU / CPU).
    pub fn download_bekko_onnx_model(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            self.toast(
                "Desktop-only download",
                Some("In-process ONNX embeddings run in the Zinc desktop app; browser mode uses built-in 256-dim vector search.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.semantic.model_downloading {
                return;
            }
            self.semantic.model_downloading = true;
            self.semantic.last_error = None;
            self.toast(
                "Downloading bekko-embedding-v1-a8m…",
                Some("Fetching Zotero-compatible 256-dim ONNX model from Hugging Face.".to_owned()),
                ToastKind::Info,
                cx,
            );
            cx.notify();
            let job = cx.background_spawn(async move { bekko_model::download_bekko_files() });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = job.await;
                let _ = this.update(cx, |st, cx| {
                    st.semantic.model_downloading = false;
                    match res {
                        Ok(_) => {
                            st.semantic.model_downloaded = true;
                            st.semantic.active_backend_label = compute_backend_label(
                                &st.semantic.endpoint_url,
                                st.semantic.onnx_compiled,
                                true,
                            );
                            st.toast(
                                "ONNX model ready",
                                Some("bekko-embedding-v1-a8m downloaded; updating semantic index…".to_owned()),
                                ToastKind::Success,
                                cx,
                            );
                            if st.semantic.enabled {
                                st.rebuild_semantic_index(cx);
                            }
                        }
                        Err(err) => {
                            st.semantic.last_error = Some(err.clone());
                            st.toast("Model download failed", Some(err), ToastKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Configures whether `\x0c`-delimited PDF fulltext chunks are included when rebuilding
    /// the semantic index, and persists the preference.
    pub fn set_semantic_index_pdf_chunks(&mut self, include_pdfs: bool, cx: &mut Context<Self>) {
        self.semantic.index_pdf_chunks = include_pdfs;
        self.save_prefs_now();
        cx.notify();
    }

    /// Sets and validates the optional local OpenAI-compatible `/v1/embeddings` endpoint URL
    /// (`http://` or `https://` only; empty string uses the offline `LexicalHashEmbedder`).
    pub fn set_semantic_endpoint_url(&mut self, url: String, cx: &mut Context<Self>) {
        match validate_endpoint_url(&url) {
            Ok(validated) => {
                self.semantic.last_error = None;
                let model = active_model_spec(&validated);
                self.semantic.endpoint_url = validated;
                self.semantic.model_name = model.name.to_owned();
                self.save_prefs_now();
            }
            Err(err) => {
                self.semantic.last_error = Some(err.clone());
                self.toast("Invalid embeddings endpoint", Some(err), ToastKind::Error, cx);
            }
        }
        cx.notify();
    }

    /// Rebuilds the semantic vector index in the background for all non-deleted top-level
    /// items in the active library (skipping items whose content hash and model version match).
    pub fn rebuild_semantic_index(&mut self, cx: &mut Context<Self>) {
        if !self.semantic.enabled {
            self.toast(
                "Semantic search is turned off",
                Some("Enable Semantic & Hybrid Search in Settings to build the index.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }
        if self.semantic.indexing {
            self.toast(
                "Semantic index is already updating",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }
        let endpoint_url = match validate_endpoint_url(&self.semantic.endpoint_url) {
            Ok(url) => url,
            Err(err) => {
                self.semantic.last_error = Some(err.clone());
                self.toast("Invalid embeddings endpoint", Some(err), ToastKind::Error, cx);
                cx.notify();
                return;
            }
        };

        let _ = ensure_semantic_schema(&*self.db);
        let model = active_model_spec(&endpoint_url);
        let snapshots =
            collect_library_snapshots(&*self.db, self.library_id, self.semantic.index_pdf_chunks);
        let total_items = snapshots.len();

        let backend_tag = if !endpoint_url.is_empty() {
            "http"
        } else if cfg!(all(not(target_arch = "wasm32"), feature = "onnx-embeddings"))
            && bekko_model_downloaded()
        {
            "onnx"
        } else {
            "hash"
        };
        let model_version = format!("{}:{backend_tag}", model.model_version());
        let stored_model_version = zn_search::semantic::store::get_meta(&*self.db, "model_version")
            .ok()
            .flatten();
        let force_reembed = stored_model_version.as_deref() != Some(model_version.as_str());

        let pending: Vec<ItemTextSnapshot> = snapshots
            .into_iter()
            .filter(|snap| {
                force_reembed
                    || get_item_content_hash(&*self.db, &snap.item_key)
                        .ok()
                        .flatten()
                        .as_deref()
                        != Some(snap.content_hash.as_str())
            })
            .collect();

        self.semantic.indexing = true;
        self.semantic.total_items = total_items;
        self.semantic.last_error = None;
        cx.notify();

        let model_name = model.name.to_owned();
        let job = cx.background_spawn(async move {
            if pending.is_empty() {
                return Ok::<Vec<EmbeddedItem>, String>(Vec::new());
            }
            embed_snapshots_configured(&pending, &endpoint_url, &model_name)
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |state, cx| {
                state.semantic.indexing = false;
                match result {
                    Ok(embedded) => {
                        let updated_items = embedded.len();
                        let updated_chunks: usize =
                            embedded.iter().map(|i| i.chunks.len()).sum();
                        for item in &embedded {
                            let _ = upsert_item_chunks(
                                &*state.db,
                                &item.item_key,
                                &item.content_hash,
                                &model_version,
                                &item.chunks,
                            );
                        }
                        let _ = set_meta(&*state.db, "model_name", &state.semantic.model_name);
                        let _ = set_meta(&*state.db, "model_version", &model_version);
                        if let Ok(arena) = load_arena(&*state.db) {
                            state.semantic.arena = Arc::new(arena);
                        } else if !embedded.is_empty() {
                            state.semantic.arena =
                                Arc::new(build_arena_from_embedded(&embedded));
                        }
                        if let Ok(stats) = get_index_stats(&*state.db) {
                            state.semantic.indexed_items = stats.indexed_items;
                            state.semantic.indexed_chunks = stats.indexed_chunks;
                            state.semantic.index_bytes = stats.index_bytes;
                        }
                        state.semantic.last_error = None;
                        state.toast(
                            "Semantic index updated",
                            Some(format!(
                                "{updated_items} item(s), {updated_chunks} chunk(s) updated ({} total indexed)",
                                state.semantic.indexed_items
                            )),
                            ToastKind::Success,
                            cx,
                        );
                    }
                    Err(err) => {
                        state.semantic.last_error = Some(err.clone());
                        state.toast(
                            "Could not update semantic index",
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs hybrid semantic + BM25 search, fuses results with Reciprocal Rank Fusion (RRF),
    /// enriches metadata from SQLite, stores hits in `self.hybrid_search_hits`, and notifies.
    pub fn run_hybrid_semantic_search(&mut self, query: &str, cx: &mut Context<Self>) {
        if !self.semantic.enabled {
            if !self.hybrid_search_hits.is_empty() || self.search_pending {
                self.hybrid_search_hits.clear();
                self.search_pending = false;
                self.bump_items_revision();
                cx.notify();
            }
            return;
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.semantic.query_gen = self.semantic.query_gen.wrapping_add(1);
            if !self.hybrid_search_hits.is_empty() || self.search_pending {
                self.hybrid_search_hits.clear();
                self.search_pending = false;
                self.bump_items_revision();
                cx.notify();
            }
            return;
        }

        if self.semantic.arena.is_empty() {
            self.init_semantic_index();
            if self.semantic.arena.is_empty() && !self.items.is_empty() {
                let snapshots: Vec<ItemTextSnapshot> = self
                    .items
                    .iter()
                    .filter_map(build_snapshot_from_summary)
                    .collect();
                let embedded = embed_snapshots_local(&snapshots);
                self.semantic.arena = Arc::new(build_arena_from_embedded(&embedded));
                self.semantic.total_items = snapshots.len();
                self.semantic.indexed_items = embedded.len();
                self.semantic.indexed_chunks = embedded.iter().map(|i| i.chunks.len()).sum();
            }
        }

        let model = active_model_spec(&self.semantic.endpoint_url);
        let needs_async_embed = {
            #[cfg(target_arch = "wasm32")]
            {
                false
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                !self.semantic.endpoint_url.trim().is_empty()
                    || (cfg!(feature = "onnx-embeddings") && bekko_model::is_model_downloaded())
            }
        };

        if needs_async_embed {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.semantic.query_gen = self.semantic.query_gen.wrapping_add(1);
                let my_gen = self.semantic.query_gen;
                self.search_pending = true;
                cx.notify();

                let query_owned = trimmed.to_owned();
                let endpoint_url = self.semantic.endpoint_url.clone();
                let arena = Arc::clone(&self.semantic.arena);
                let job = cx.background_spawn(async move {
                    let (qvec, provider_opt, err_opt) =
                        embed_query_vector_bg(&query_owned, &endpoint_url, &model);
                    let sem_hits =
                        arena.score_query(&qvec, model.min_score, SEMANTIC_QUERY_LIMIT);
                    (sem_hits, provider_opt, err_opt)
                });
                let query_for_lex = trimmed.to_owned();
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let (sem_hits, provider_opt, err_opt) = job.await;
                    let _ = this.update(cx, |st, cx| {
                        if st.semantic.query_gen != my_gen
                            || !st.semantic.enabled
                            || st.qmode != QuickSearchMode::Semantic
                        {
                            return;
                        }
                        if let Some(provider) = provider_opt {
                            st.semantic.active_backend_label =
                                format!("ONNX Runtime ({provider})");
                        }
                        st.semantic.last_error = err_opt;

                        let lex_hits = search_items(
                            &*st.db,
                            &query_for_lex,
                            SearchOpts {
                                limit: Some(LEXICAL_QUERY_LIMIT),
                                offset: Some(0),
                                library: Some(st.library_id),
                            },
                        )
                        .map(|r| r.hits)
                        .unwrap_or_default();

                        let query_term_count = query_for_lex.split_whitespace().count();
                        let mut fused = fuse_rrf(
                            &lex_hits,
                            &sem_hits,
                            query_term_count,
                            model,
                            SEMANTIC_QUERY_LIMIT,
                        );
                        let _ = enrich_hybrid_hits(&*st.db, &mut fused);
                        st.hybrid_search_hits = fused;
                        st.search_pending = false;
                        st.bump_items_revision();
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
        }

        // Fast built-in LexicalHashEmbedder path (~5 us): runs immediately without frame delay.
        self.semantic.query_gen = self.semantic.query_gen.wrapping_add(1);
        let qvec = LexicalHashEmbedder::default()
            .embed_one(trimmed)
            .unwrap_or([0i8; EMBED_DIM]);
        let sem_hits =
            self.semantic
                .arena
                .score_query(&qvec, model.min_score, SEMANTIC_QUERY_LIMIT);

        let lex_hits = search_items(
            &*self.db,
            trimmed,
            SearchOpts {
                limit: Some(LEXICAL_QUERY_LIMIT),
                offset: Some(0),
                library: Some(self.library_id),
            },
        )
        .map(|r| r.hits)
        .unwrap_or_default();

        let query_term_count = trimmed.split_whitespace().count();
        let mut fused = fuse_rrf(
            &lex_hits,
            &sem_hits,
            query_term_count,
            model,
            SEMANTIC_QUERY_LIMIT,
        );
        let _ = enrich_hybrid_hits(&*self.db, &mut fused);
        self.hybrid_search_hits = fused;
        self.search_pending = false;
        self.bump_items_revision();
        cx.notify();
    }

    /// Finds the most semantically similar items in the active library using the in-memory
    /// vector arena, returning enriched [`SimilarLibraryItem`] summaries in under 1 ms.
    pub fn similar_items_in_library(
        &self,
        item_key: &str,
        limit: usize,
    ) -> Vec<SimilarLibraryItem> {
        if !self.semantic.enabled
            || limit == 0
            || item_key.trim().is_empty()
            || self.semantic.arena.is_empty()
        {
            return Vec::new();
        }
        let hits = self.semantic.arena.similar_to_item(item_key, limit);
        let mut results = Vec::with_capacity(hits.len());
        for hit in hits {
            if let Some(summary) = self.items.iter().find(|it| it.key == hit.item_key) {
                results.push(SimilarLibraryItem {
                    key: summary.key.clone(),
                    title: summary.title.clone(),
                    creators_summary: summary.creators_summary.clone(),
                    year: summary.year,
                    item_type: summary.item_type.clone(),
                    score: hit.score,
                });
            } else if let Ok(Some(detail)) = get_item_detail(&*self.db, &hit.item_key) {
                results.push(similar_item_from_detail(&detail, &hit.item_key, hit.score));
            }
        }
        results
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use crate::types::QuickSearchMode;

    #[test]
    fn endpoint_url_validation_accepts_http_and_https_only() {
        assert_eq!(validate_endpoint_url("").as_deref(), Ok(""));
        assert_eq!(validate_endpoint_url("   ").as_deref(), Ok(""));
        assert_eq!(
            validate_endpoint_url("http://127.0.0.1:8080").as_deref(),
            Ok("http://127.0.0.1:8080")
        );
        assert_eq!(
            validate_endpoint_url("https://embed.local/v1/embeddings").as_deref(),
            Ok("https://embed.local/v1/embeddings")
        );
        assert!(validate_endpoint_url("file:///etc/passwd").is_err());
        assert!(validate_endpoint_url("ftp://localhost:8080").is_err());
        assert!(validate_endpoint_url("javascript:alert(1)").is_err());
        assert!(validate_endpoint_url("http://").is_err());
        assert!(validate_endpoint_url("http://local host:8080").is_err());
    }

    #[test]
    fn resolve_embeddings_url_normalizes_paths() {
        assert_eq!(
            resolve_embeddings_url("http://localhost:8080"),
            "http://localhost:8080/v1/embeddings"
        );
        assert_eq!(
            resolve_embeddings_url("http://localhost:8080/"),
            "http://localhost:8080/v1/embeddings"
        );
        assert_eq!(
            resolve_embeddings_url("http://localhost:8080/v1"),
            "http://localhost:8080/v1/embeddings"
        );
        assert_eq!(
            resolve_embeddings_url("http://localhost:8080/v1/embeddings"),
            "http://localhost:8080/v1/embeddings"
        );
    }

    #[gpui::test]
    fn demo_init_hybrid_search_and_similar_items_work_offline(cx: &mut TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            assert!(!st.semantic.arena.is_empty(), "demo library should auto-index");
            assert!(st.semantic.indexed_items >= 6);
            assert!(st.semantic.indexed_chunks >= st.semantic.indexed_items);

            st.set_qmode(QuickSearchMode::Semantic, cx);
            st.set_filter_query("liver transplantation perioperative surgery".to_owned(), cx);
            assert!(st.is_semantic_results_mode());
            assert!(
                !st.hybrid_search_hits.is_empty(),
                "hybrid search should return ranked hits"
            );
            assert_eq!(st.hybrid_search_hits[0].key, "ITEM0002");

            let similar = st.similar_items_in_library("ITEM0001", 3);
            assert!(!similar.is_empty(), "similar items should return neighbors");
            assert!(
                similar.iter().all(|item| item.key != "ITEM0001"),
                "similar items must exclude the source item"
            );

            st.set_filter_query(String::new(), cx);
            assert!(!st.is_semantic_results_mode());
            assert!(st.hybrid_search_hits.is_empty());

            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            assert!(st.hybrid_search_hits.is_empty());

            // Semantic search is ON by default; toggling it OFF resets Semantic mode and clears hits,
            // while toggling it back ON resumes instantly without losing the stored index.
            assert!(st.semantic.enabled);
            st.set_qmode(QuickSearchMode::Semantic, cx);
            st.set_filter_query("liver transplantation".to_owned(), cx);
            assert!(!st.hybrid_search_hits.is_empty());

            st.set_semantic_enabled(false, cx);
            assert!(!st.semantic.enabled);
            assert_eq!(st.qmode, QuickSearchMode::TitleCreatorYear);
            assert!(st.hybrid_search_hits.is_empty());
            assert!(st.similar_items_in_library("ITEM0001", 3).is_empty());

            st.set_semantic_enabled(true, cx);
            assert!(st.semantic.enabled);
            assert!(!st.similar_items_in_library("ITEM0001", 3).is_empty());
        });
    }

    #[cfg(feature = "onnx-embeddings")]
    #[ignore = "downloads ~124 MB bekko-embedding-v1-a8m ONNX model from Hugging Face"]
    #[test]
    fn real_bekko_onnx_download_and_embed_end_to_end() {
        use std::path::PathBuf;
        use std::time::Instant;
        use zn_onnx::embed::{OnnxEmbedderConfig, OnnxTextEmbedder};
        use zn_search::semantic::simd::{ChunkMeta, VectorArena, cosine_i8_256};
        use zn_search::semantic::tokenizer::BekkoTokenizer;
        use zn_search::semantic::{BEKKO_LOCAL_MODEL, EMBED_DIM};

        let cache_dir = std::env::var("ZN_BEKKO_TEST_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("zinc-bekko-onnx-cache"));

        let t_dl = Instant::now();
        let (onnx_path, tok_path) = bekko_model::download_bekko_files_to(&cache_dir)
            .expect("bekko-embedding-v1-a8m streaming download should succeed");
        let dl_ms = t_dl.elapsed().as_millis();
        let onnx_bytes = std::fs::metadata(&onnx_path).expect("onnx file exists").len();
        let tok_bytes = std::fs::metadata(&tok_path).expect("tokenizer file exists").len();
        println!(
            "BEKKO_DOWNLOAD ms={dl_ms} onnx_mb={:.2} tok_mb={:.2} dir={}",
            onnx_bytes as f64 / (1024.0 * 1024.0),
            tok_bytes as f64 / (1024.0 * 1024.0),
            cache_dir.display()
        );

        let t_tok = Instant::now();
        let tok_json = std::fs::read_to_string(&tok_path).expect("read tokenizer.json");
        let tokenizer =
            BekkoTokenizer::from_json_str(&tok_json).expect("parse real bekko tokenizer.json");
        let tok_load_ms = t_tok.elapsed().as_millis();
        println!("BEKKO_TOKENIZER_LOAD ms={tok_load_ms}");

        let t_load = Instant::now();
        let mut embedder = OnnxTextEmbedder::load(&OnnxEmbedderConfig {
            model_path: onnx_path.to_string_lossy().into_owned(),
            dims: EMBED_DIM,
            use_gpu: true,
        })
        .expect("load real bekko-embedding-v1-a8m ONNX session");
        let session_load_ms = t_load.elapsed().as_millis();
        println!(
            "BEKKO_ONNX_SESSION provider={} dims={} load_ms={session_load_ms}",
            embedder.provider(),
            embedder.dims()
        );

        let corpus: &[(&str, &str)] = &[
            (
                "HEP_LIVER",
                "Machine perfusion reduces ischemia-reperfusion injury and early allograft dysfunction in orthotopic liver transplantation.",
            ),
            (
                "CRISPR_GENE",
                "Prime editing enables precise DNA base substitutions and small insertions without double-strand breaks in human hematopoietic cells.",
            ),
            (
                "TRANSFORMER_AI",
                "Sparse multi-head self-attention layers accelerate long-context language model pretraining on modern tensor accelerators.",
            ),
            (
                "QUANTUM_QEC",
                "Surface code syndrome decoding suppresses logical qubit error rates below the fault-tolerance threshold on superconducting processors.",
            ),
            (
                "CLIMATE_OCEAN",
                "Atlantic meridional overturning circulation slowdown alters North European winter precipitation and sea surface temperature anomalies.",
            ),
        ];

        let doc_texts: Vec<&str> = corpus.iter().map(|(_, t)| *t).collect();
        let t_enc = Instant::now();
        let (doc_ids, doc_mask) = tokenizer.encode_batch(
            &doc_texts,
            BEKKO_LOCAL_MODEL.max_tokens,
            BEKKO_LOCAL_MODEL.leading_space,
        );
        let enc_us = t_enc.elapsed().as_micros();

        let t_inf = Instant::now();
        let doc_vecs = embedder
            .embed_tokens_batch(&doc_ids, &doc_mask)
            .expect("real ONNX batch inference on corpus should succeed");
        let batch_ms = t_inf.elapsed().as_secs_f64() * 1000.0;
        println!(
            "BEKKO_CORPUS_EMBED docs={} max_seq_len={} tokenize_us={enc_us} infer_ms={batch_ms:.2} ms_per_doc={:.2}",
            doc_vecs.len(),
            doc_ids.first().map_or(0, Vec::len),
            batch_ms / doc_vecs.len().max(1) as f64
        );
        assert_eq!(doc_vecs.len(), corpus.len());
        for (idx, v) in doc_vecs.iter().enumerate() {
            assert!(
                v.iter().any(|&x| x != 0),
                "embedding vector {idx} must be non-zero"
            );
        }

        let mut arena = VectorArena::with_capacity(corpus.len());
        for ((key, _), vec) in corpus.iter().zip(doc_vecs.iter()) {
            arena.push(
                ChunkMeta {
                    item_key: (*key).to_owned(),
                    chunk_index: 0,
                    attachment_key: None,
                    page_num: None,
                },
                vec,
            );
        }

        // Zero-keyword-overlap semantic paraphrase queries across all 5 domains
        let queries: &[(&str, &str)] = &[
            ("HEP_LIVER", "keeping donor organs healthy before surgical graft implantation"),
            ("CRISPR_GENE", "rewriting genomic mutations in blood stem cells safely"),
            ("TRANSFORMER_AI", "faster neural network training for huge text windows"),
            ("QUANTUM_QEC", "fixing bit flips in cryogenic quantum computer circuits"),
            ("CLIMATE_OCEAN", "how Gulf Stream currents affect European weather patterns"),
        ];

        let mut query_latencies_ms = Vec::new();
        for &(expected_key, q) in queries {
            let t_q = Instant::now();
            let (q_ids, q_mask) = tokenizer.encode_batch(
                &[q],
                BEKKO_LOCAL_MODEL.max_tokens,
                BEKKO_LOCAL_MODEL.leading_space,
            );
            let q_vec = embedder
                .embed_tokens_batch(&q_ids, &q_mask)
                .expect("query ONNX inference")
                .pop()
                .expect("single query vector");
            let q_ms = t_q.elapsed().as_secs_f64() * 1000.0;
            query_latencies_ms.push(q_ms);

            let hits = arena.score_query(&q_vec, -1.0, 5);
            let top = &hits[0];
            let runner_up = &hits[1];
            let self_cos = cosine_i8_256(&q_vec, &q_vec);
            println!(
                "BEKKO_QUERY expected={expected_key} top1={}({:.3}) top2={}({:.3}) margin={:.3} query_ms={q_ms:.2} self_cos={self_cos:.3}",
                top.item_key,
                top.score,
                runner_up.item_key,
                runner_up.score,
                top.score - runner_up.score
            );
            assert_eq!(
                top.item_key, expected_key,
                "semantic paraphrase '{q}' should rank {expected_key} #1 (got {}={:.3} vs {}={:.3})",
                top.item_key, top.score, runner_up.item_key, runner_up.score
            );
            assert!(
                top.score > runner_up.score,
                "expected clear positive semantic margin for '{q}'"
            );
        }

        let avg_q_ms = query_latencies_ms.iter().sum::<f64>() / query_latencies_ms.len() as f64;
        println!("BEKKO_SUMMARY passed=5/5 avg_query_ms={avg_q_ms:.2}");
    }
}
