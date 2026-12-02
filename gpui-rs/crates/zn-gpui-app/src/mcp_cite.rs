//! Bibliography formatter for `zinc-gpui --mcp-stdio`, backed by `zn-cite-runtime` (`citeproc-rs`).

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_cite_runtime::{CiteRuntime, StyleDownloadError};
use zn_mcp::mcp::tools::{BibliographyFormatter, BibliographyRequest};

const FALLBACK_STYLE: &str = "vancouver";

/// Implements `zn-mcp`'s [`BibliographyFormatter`] using `zn-cite-runtime` (`citeproc-rs`).
///
/// Style resolution order:
/// 1. Explicit `req.style` if provided and non-empty.
/// 2. The user's saved Quick Copy style (`cite_style` in `prefs.json`), else `"vancouver"`.
/// 3. Bundled and user-installed styles resolve locally; missing styles are downloaded once from
///    the Zotero style repository into `user_styles_dir()`. A style whose download failed is not
///    requested again until the process restarts, so a typo costs one network request.
#[derive(Default)]
pub struct CiteBibliographyFormatter {
    runtime: OnceLock<CiteRuntime>,
    /// Normalised ids (see [`style_cache_key`]) of styles whose download failed.
    failed_downloads: Mutex<HashSet<String>>,
}

impl CiteBibliographyFormatter {
    /// Formatter for production `--mcp-stdio`: uses the saved Quick Copy style (else
    /// `"vancouver"`) and downloads missing styles from zotero.org on first use.
    pub fn new() -> Self {
        Self::default()
    }

    fn resolve_default_style(&self) -> String {
        read_saved_quick_copy_style().unwrap_or_else(|| FALLBACK_STYLE.to_owned())
    }
}

/// Key for `failed_downloads`: the style id as the style registry reads it (no `.csl`, lowercase).
fn style_cache_key(style: &str) -> String {
    let trimmed = style.trim();
    trimmed
        .strip_suffix(".csl")
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

impl BibliographyFormatter for CiteBibliographyFormatter {
    fn format(&self, db: &dyn SqlBackend, req: &BibliographyRequest) -> CoreResult<String> {
        let items = load_items_for_citation(db, &req.keys)?;
        if items.is_empty() {
            return Err(CoreError::http(
                404,
                "none of the items exist (or they are notes / in the trash)",
            ));
        }

        let style = req
            .style
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.resolve_default_style());

        let mode = req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("bibliography");

        let runtime = self.runtime.get_or_init(CiteRuntime::new);
        let style_key = style_cache_key(&style);
        let allow_download = !self
            .failed_downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&style_key);
        runtime
            .format_items_citeproc_rs_for(&style, &items, mode, &req.format, allow_download)
            .map_err(|e| {
                if e.downcast_ref::<StyleDownloadError>().is_some() {
                    self.failed_downloads
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(style_key);
                }
                CoreError::InvalidInput(e.to_string())
            })
    }
}

/// Read the user's saved Quick Copy style (`cite_style`) from `prefs.json`, checking the current
/// config folder first and the legacy folder second. Returns `None` when absent or empty.
fn read_saved_quick_copy_style() -> Option<String> {
    if let Some(path) = zn_ui_state::backend::prefs_path() {
        if let Some(style) = read_quick_copy_style_from(&path) {
            return Some(style);
        }
    }
    if let Some(legacy_dir) = zn_ui_state::backend::platform_config_dir("zotero-next-gpui-rs") {
        let legacy_path = legacy_dir.join("prefs.json");
        if let Some(style) = read_quick_copy_style_from(&legacy_path) {
            return Some(style);
        }
    }
    None
}

/// Parse `cite_style` out of a `prefs.json` file without falling back to `PersistedPrefs::default()`.
pub(crate) fn read_quick_copy_style_from(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("cite_style")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// How many parent links to follow from a requested key: annotation -> attachment -> item.
const MAX_PARENT_HOPS: usize = 2;

/// Load top-level item JSON objects for `keys` in request order. Child attachments, notes and
/// annotations resolve to their top-level item (up to [`MAX_PARENT_HOPS`] links). Missing keys,
/// trashed entries (the requested row or any parent), standalone notes and repeats are skipped.
fn load_items_for_citation(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<Value>> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(keys.len());

    for raw_key in keys {
        let k = raw_key.trim();
        if k.is_empty() {
            continue;
        }
        let Some(row) = resolve_top_level_row(db, k)? else {
            continue;
        };
        if !seen.insert(row.key.clone()) {
            continue;
        }
        let mut data: Map<String, Value> = serde_json::from_str(&row.data)?;
        data.insert("key".to_owned(), Value::String(row.key));
        out.push(Value::Object(data));
    }

    Ok(out)
}

/// The citable top-level row for `key`, or `None` when it is missing, trashed, a standalone note,
/// has a trashed or missing parent, or sits more than [`MAX_PARENT_HOPS`] links below its item.
fn resolve_top_level_row(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemRow>> {
    let Some(mut row) = fetch_item_row(db, key)? else {
        return Ok(None);
    };
    for hop in 0..=MAX_PARENT_HOPS {
        if row.deleted != 0 {
            return Ok(None);
        }
        let Some(parent_key) = row.parent_key.as_deref().filter(|p| !p.is_empty()) else {
            return Ok((row.item_type != "note").then_some(row));
        };
        if hop == MAX_PARENT_HOPS {
            return Ok(None);
        }
        let Some(parent) = fetch_item_row(db, parent_key)? else {
            return Ok(None);
        };
        row = parent;
    }
    Ok(None)
}

struct ItemRow {
    key: String,
    item_type: String,
    parent_key: Option<String>,
    data: String,
    deleted: i64,
}

fn fetch_item_row(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemRow>> {
    let rows = db.query_rows(
        "SELECT key, item_type, parent_key, data, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let Some(row_key) = r.get_str("key") else {
        return Ok(None);
    };
    let Some(data) = r.get_str("data") else {
        return Ok(None);
    };
    Ok(Some(ItemRow {
        key: row_key.to_owned(),
        item_type: r.get_str("item_type").unwrap_or("").to_owned(),
        parent_key: r.get_str("parent_key").map(str::to_owned),
        data: data.to_owned(),
        deleted: r.get_i64("deleted").unwrap_or(0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;
    use zn_db::db::items::create_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_mcp::mcp::stdio::serve_reader_writer;
    use zn_mcp::mcp::tools::McpOptions;

    fn seed_two_items(db: &dyn SqlBackend) -> (String, String) {
        let mut item1 = Map::new();
        item1.insert("itemType".into(), json!("journalArticle"));
        item1.insert("title".into(), json!("Hepatic graft survival trends"));
        item1.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
        );
        item1.insert("publicationTitle".into(), json!("Lancet"));
        item1.insert("volume".into(), json!("395"));
        item1.insert("pages".into(), json!("100-110"));
        item1.insert("date".into(), json!("2020"));
        let d1 = create_item(db, &item1, None, Default::default()).unwrap();
        let k1 = d1.data.get("key").unwrap().as_str().unwrap().to_owned();

        let mut item2 = Map::new();
        item2.insert("itemType".into(), json!("journalArticle"));
        item2.insert("title".into(), json!("Normothermic perfusion outcomes"));
        item2.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }]),
        );
        item2.insert("publicationTitle".into(), json!("Nature Medicine"));
        item2.insert("volume".into(), json!("27"));
        item2.insert("pages".into(), json!("412-420"));
        item2.insert("date".into(), json!("2021"));
        let d2 = create_item(db, &item2, None, Default::default()).unwrap();
        let k2 = d2.data.get("key").unwrap().as_str().unwrap().to_owned();

        (k1, k2)
    }

    #[test]
    fn formats_apa_bibliography_and_citation_from_temp_library() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = CiteBibliographyFormatter::new();

        // APA text bibliography
        let bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "text".into(),
                    mode: Some("bibliography".into()),
                },
            )
            .unwrap();
        assert!(bib.contains("Smith"), "expected Smith in bibliography: {bib}");
        assert!(bib.contains("2020"), "expected 2020 in bibliography: {bib}");
        assert!(bib.contains("Jones"), "expected Jones in bibliography: {bib}");
        assert!(bib.contains("2021"), "expected 2021 in bibliography: {bib}");

        // APA text citation (one in-text citation covering both items)
        let cite = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "text".into(),
                    mode: Some("citation".into()),
                },
            )
            .unwrap();
        assert!(cite.contains("Smith, 2020"), "expected Smith, 2020 in citation: {cite}");
        assert!(cite.contains("Jones, 2021"), "expected Jones, 2021 in citation: {cite}");
        assert!(
            cite.starts_with('(') && cite.ends_with(')') && cite.contains("; "),
            "expected combined APA in-text citation: {cite}"
        );

        // HTML and RTF formats also succeed
        let html_bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1.clone(), k2.clone()],
                    style: Some("apa".into()),
                    format: "html".into(),
                    mode: None,
                },
            )
            .unwrap();
        assert!(html_bib.contains("csl-entry"), "expected HTML csl-entry: {html_bib}");

        let rtf_bib = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec![k1, k2],
                    style: Some("apa".into()),
                    format: "rtf".into(),
                    mode: None,
                },
            )
            .unwrap();
        assert!(rtf_bib.starts_with("{\\rtf1"), "expected RTF header: {rtf_bib}");
        assert!(rtf_bib.ends_with('}'), "expected RTF closing brace: {rtf_bib}");
    }

    #[test]
    fn stdio_serve_reader_writer_formats_bibliography_with_citeproc_rs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = CiteBibliographyFormatter::new();
        let opts = McpOptions {
            cite: Some(&formatter),
            ..Default::default()
        };

        let input = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "format_bibliography",
                    "arguments": {
                        "keys": [k1, k2],
                        "style": "apa",
                        "format": "text",
                        "mode": "bibliography"
                    }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "format_bibliography",
                    "arguments": {
                        "keys": [k1, k2],
                        "style": "apa",
                        "format": "text",
                        "mode": "citation"
                    }
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);

        let bib_res = &lines[1]["result"];
        assert!(bib_res["isError"].is_null(), "unexpected MCP error: {bib_res}");
        let bib_text = bib_res["content"][0]["text"].as_str().unwrap();
        assert!(
            !bib_text.contains("not configured"),
            "unexpected unconfigured message: {bib_text}"
        );
        assert!(bib_text.contains("Smith") && bib_text.contains("2020"), "{bib_text}");
        assert!(bib_text.contains("Jones") && bib_text.contains("2021"), "{bib_text}");

        let cite_res = &lines[2]["result"];
        assert!(cite_res["isError"].is_null(), "unexpected MCP error: {cite_res}");
        let cite_text = cite_res["content"][0]["text"].as_str().unwrap();
        assert!(cite_text.contains("Smith, 2020") && cite_text.contains("Jones, 2021"), "{cite_text}");
    }

    #[test]
    fn reads_quick_copy_style_from_prefs_and_handles_missing_keys() {
        let tmp = std::env::temp_dir().join(format!(
            "zinc-mcp-cite-prefs-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let prefs = tmp.join("prefs.json");
        assert_eq!(read_quick_copy_style_from(&prefs), None);

        std::fs::write(&prefs, r#"{"cite_style": "nature"}"#).unwrap();
        assert_eq!(read_quick_copy_style_from(&prefs), Some("nature".into()));

        std::fs::write(&prefs, r#"{"cite_style": "  "}"#).unwrap();
        assert_eq!(read_quick_copy_style_from(&prefs), None);

        let _ = std::fs::remove_dir_all(&tmp);

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let formatter = CiteBibliographyFormatter::new();
        let err = formatter
            .format(
                &db,
                &BibliographyRequest {
                    keys: vec!["NOPE0001".into()],
                    style: None,
                    format: "text".into(),
                    mode: None,
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("none of the items exist"), "{err}");
    }

    const NO_BIBLIOGRAPHY_STYLE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">
  <info>
    <title>Title only</title>
    <id>http://www.example.org/styles/title-only</id>
    <updated>2020-01-01T00:00:00+00:00</updated>
  </info>
  <citation>
    <layout>
      <text variable="title"/>
    </layout>
  </citation>
</style>"#;

    /// Insert a child row (attachment, annotation, note) directly; `deleted` is 0 or 1.
    fn insert_child(db: &dyn SqlBackend, key: &str, item_type: &str, parent: &str, deleted: i64) {
        let data = json!({ "itemType": item_type, "title": format!("child {key}") }).to_string();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, data, date_added, date_modified, deleted) \
             VALUES(?, ?, ?, ?, '', ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(item_type.to_owned()),
                SqlValue::Text(parent.to_owned()),
                SqlValue::Text(format!("child {key}")),
                SqlValue::Text(data),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();
    }

    fn trash(db: &dyn SqlBackend, key: &str) {
        db.execute(
            "UPDATE items SET deleted = 1 WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    }

    fn bibliography_request(keys: Vec<String>, style: &str, mode: &str) -> BibliographyRequest {
        BibliographyRequest {
            keys,
            style: Some(style.into()),
            format: "text".into(),
            mode: Some(mode.into()),
        }
    }

    fn loaded_keys(db: &dyn SqlBackend, keys: &[&str]) -> Vec<String> {
        let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        load_items_for_citation(db, &keys)
            .unwrap()
            .iter()
            .map(|v| v["key"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn bibliography_follows_the_requested_key_order() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        let formatter = CiteBibliographyFormatter::new();

        // k2 (Jones) first, then k1 (Smith): the numbered list must follow that order.
        let bib = formatter
            .format(&db, &bibliography_request(vec![k2, k1], "vancouver", "bibliography"))
            .unwrap();
        let one = bib.find("1.").expect(&bib);
        let jones = bib.find("Jones").expect(&bib);
        let two = bib.find("2.").expect(&bib);
        let smith = bib.find("Smith").expect(&bib);
        assert!(one < jones && jones < two && two < smith, "wrong order: {bib}");
    }

    #[test]
    fn trashed_items_and_trashed_children_are_skipped() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, k2) = seed_two_items(&db);
        insert_child(&db, "TRASHATT", "attachment", &k2, 1);
        trash(&db, &k1);

        // k1 is trashed; the trashed attachment of the live item k2 must not resolve to k2.
        assert_eq!(loaded_keys(&db, &[k1.as_str(), "TRASHATT"]), Vec::<String>::new());
        assert_eq!(loaded_keys(&db, &[k1.as_str(), k2.as_str()]), vec![k2.clone()]);

        // A live child of a trashed parent is skipped too.
        insert_child(&db, "LIVEATT1", "attachment", &k1, 0);
        assert_eq!(loaded_keys(&db, &["LIVEATT1"]), Vec::<String>::new());

        let err = CiteBibliographyFormatter::new()
            .format(&db, &bibliography_request(vec![k1, "TRASHATT".into()], "vancouver", "bibliography"))
            .unwrap_err();
        assert!(err.to_string().contains("none of the items exist"), "{err}");
    }

    #[test]
    fn child_attachment_and_annotation_format_their_parent_item() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        insert_child(&db, "ATTACH01", "attachment", &k1, 0);
        insert_child(&db, "ANNOT001", "annotation", "ATTACH01", 0);
        insert_child(&db, "NOTE0001", "note", &k1, 0);

        assert_eq!(loaded_keys(&db, &["ATTACH01"]), vec![k1.clone()]);
        assert_eq!(loaded_keys(&db, &["ANNOT001"]), vec![k1.clone()]);
        assert_eq!(loaded_keys(&db, &["NOTE0001"]), vec![k1.clone()]);

        let bib = CiteBibliographyFormatter::new()
            .format(&db, &bibliography_request(vec!["ATTACH01".into()], "vancouver", "bibliography"))
            .unwrap();
        assert!(bib.contains("Smith"), "expected the parent's author: {bib}");
    }

    #[test]
    fn a_repeated_key_appears_once() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        insert_child(&db, "ATTACH01", "attachment", &k1, 0);

        // The same item, once directly (twice) and once through its attachment.
        assert_eq!(
            loaded_keys(&db, &[k1.as_str(), k1.as_str(), "ATTACH01"]),
            vec![k1.clone()]
        );
        let bib = CiteBibliographyFormatter::new()
            .format(
                &db,
                &bibliography_request(vec![k1.clone(), k1, "ATTACH01".into()], "vancouver", "bibliography"),
            )
            .unwrap();
        assert_eq!(bib.matches("Smith").count(), 1, "expected one entry: {bib}");
    }

    #[test]
    fn journal_article_with_pages_and_url_prints_no_available_from() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!("Hepatic graft survival trends"));
        item.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }]),
        );
        item.insert("publicationTitle".into(), json!("Lancet"));
        item.insert("volume".into(), json!("395"));
        item.insert("pages".into(), json!("100-110"));
        item.insert("date".into(), json!("2020"));
        item.insert("url".into(), json!("https://example.org/graft-survival"));
        let detail = create_item(&db, &item, None, Default::default()).unwrap();
        let key = detail.data.get("key").unwrap().as_str().unwrap().to_owned();

        let bib = CiteBibliographyFormatter::new()
            .format(&db, &bibliography_request(vec![key], "vancouver", "bibliography"))
            .unwrap();
        assert!(bib.contains("Smith"), "{bib}");
        assert!(!bib.contains("Available from"), "unexpected URL text: {bib}");
    }

    #[test]
    fn style_without_bibliography_asks_for_citation_mode() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (k1, _k2) = seed_two_items(&db);
        let formatter = CiteBibliographyFormatter::new();

        let err = formatter
            .format(
                &db,
                &bibliography_request(vec![k1.clone()], NO_BIBLIOGRAPHY_STYLE, "bibliography"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("mode \"citation\""), "{err}");

        let cite = formatter
            .format(&db, &bibliography_request(vec![k1], NO_BIBLIOGRAPHY_STYLE, "citation"))
            .unwrap();
        assert!(cite.contains("Hepatic"), "{cite}");
    }
}
