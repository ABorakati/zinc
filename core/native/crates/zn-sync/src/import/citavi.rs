// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native pure-Rust Citavi 5/6/7 (`.ctv5`, `.ctv6`, project folder, and `.ctv6bak` ZIP backup)
//! SQLite library importer.
//!
//! All schema mapping, path normalization, quad/color parsing, and `SqlBackend`-based import logic
//! compile on both native targets and `wasm32-unknown-unknown`. Filesystem & `RusqliteBackend`
//! entrypoints are gated behind `#[cfg(not(target_arch = "wasm32"))]`.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::{creator_type_for, field_for, has_field};
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};
use zn_base::util::venue::venue_of;
use zn_db::files::storage::{
    FilesConfig, StorageView, generate_key, guess_content_type, now_iso_utc, path_basename,
    safe_filename, sha256_bytes, storage_target_for_with, stored_form_for_new_link,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{own_storage_dir, storage_view};
use zn_epub::zip::ZipArchive;
#[cfg(not(target_arch = "wasm32"))]
use zn_epub::zip::{ZipLimits, normalize_zip_path};

use crate::import::zotero::ImportProgress;

const DEFAULT_HIGHLIGHT_COLOR: &str = "#ffd400";

fn default_true() -> bool {
    true
}

/// Options controlling a Citavi 5/6/7 import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitaviImportOptions {
    /// When `true` (default), copy local attachments into Zinc's storage directory.
    /// When `false`, link to files on disk (`linked_file`). Note: attachments extracted from a
    /// `.ctv6bak` ZIP backup are always copied into Zinc storage so they remain accessible after
    /// the temporary extraction directory is removed.
    #[serde(default = "default_true")]
    pub copy_files: bool,
    /// When `true`, parse the Citavi database and compute counts without writing to `target_db`
    /// or copying any files.
    #[serde(default)]
    pub dry_run: bool,
    /// Optional path to the target Zinc library SQLite file (used to locate sibling `storage/`
    /// and `files.json` configuration).
    #[serde(default)]
    pub target_db_file: Option<String>,
    /// Optional root collection name:
    /// - `None`: create `"Imported Citavi <YYYY-MM-DD>"`
    /// - `Some(None)`: import categories and groups at top level (no wrapper collection)
    /// - `Some(Some(name))`: wrap imported items and collections under `name`
    #[serde(default)]
    pub collection_name: Option<Option<String>>,
    /// Existing Zinc collection key to import into (takes precedence over `collection_name`).
    #[serde(default)]
    pub collection_key: Option<String>,
    /// Explicit override for the `Citavi Attachments/` directory.
    #[serde(default)]
    pub attachments_dir: Option<String>,
    /// Optional Zotero profiles directory for resolving custom storage / base attachment prefs.
    #[serde(default)]
    pub profiles_dir: Option<String>,
}

impl Default for CitaviImportOptions {
    fn default() -> Self {
        Self {
            copy_files: true,
            dry_run: false,
            target_db_file: None,
            collection_name: None,
            collection_key: None,
            attachments_dir: None,
            profiles_dir: None,
        }
    }
}

/// Summary report returned by [`import_citavi`] and [`import_citavi_backends`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitaviImportReport {
    pub format: String,
    pub dry_run: bool,
    pub created: usize,
    pub skipped: usize,
    pub collections: usize,
    pub tags: usize,
    pub notes: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub missing_files: usize,
    pub collection_key: Option<String>,
    pub items_by_type: BTreeMap<String, usize>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------- dynamic schema introspection

/// Case-insensitive catalog of tables and columns discovered via `sqlite_master` and
/// `PRAGMA table_info(...)` so the importer tolerates Citavi 5/6/7 schema differences.
struct TableCatalog {
    tables: HashMap<String, String>,
    columns: HashMap<String, HashSet<String>>,
}

impl TableCatalog {
    fn load(src: &dyn SqlBackend) -> CoreResult<Self> {
        let mut tables = HashMap::new();
        let mut columns = HashMap::new();
        for row in src.query_rows(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view')",
            &[],
        )? {
            if let Some(name) = row.get_str("name") {
                let lower = name.to_ascii_lowercase();
                tables.insert(lower.clone(), name.to_owned());
                let quoted = quote_ident(name);
                if let Ok(info) = src.query_rows(&format!("PRAGMA table_info({quoted})"), &[]) {
                    let cols: HashSet<String> = info
                        .iter()
                        .filter_map(|r| r.get_str("name").map(str::to_ascii_lowercase))
                        .collect();
                    columns.insert(lower, cols);
                }
            }
        }
        Ok(Self { tables, columns })
    }

    fn table(&self, name: &str) -> Option<&str> {
        self.tables.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    fn has_column(&self, table: &str, col: &str) -> bool {
        self.columns
            .get(&table.to_ascii_lowercase())
            .is_some_and(|cols| cols.contains(&col.to_ascii_lowercase()))
    }

    fn select_all(&self, src: &dyn SqlBackend, table: &str) -> Vec<SqlRow> {
        let Some(actual) = self.table(table) else {
            return Vec::new();
        };
        let quoted = quote_ident(actual);
        src.query_rows(&format!("SELECT * FROM {quoted}"), &[])
            .unwrap_or_default()
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn sql_val_to_string(v: &SqlValue) -> String {
    match v {
        SqlValue::Null => String::new(),
        SqlValue::Integer(i) => i.to_string(),
        SqlValue::Real(f) => {
            if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                (*f as i64).to_string()
            } else {
                f.to_string()
            }
        }
        SqlValue::Text(s) => s.clone(),
        SqlValue::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

fn row_val_ci<'a>(row: &'a SqlRow, candidates: &[&str]) -> Option<&'a SqlValue> {
    for cand in candidates {
        if let Some(v) = row.get(cand)
            && !matches!(v, SqlValue::Null)
        {
            return Some(v);
        }
    }
    for cand in candidates {
        for (name, val) in row.iter() {
            if name.eq_ignore_ascii_case(cand) && !matches!(val, SqlValue::Null) {
                return Some(val);
            }
        }
    }
    None
}

fn row_str_ci(row: &SqlRow, candidates: &[&str]) -> String {
    row_val_ci(row, candidates)
        .map(sql_val_to_string)
        .unwrap_or_default()
}

fn row_i64_ci(row: &SqlRow, candidates: &[&str]) -> Option<i64> {
    match row_val_ci(row, candidates)? {
        SqlValue::Integer(i) => Some(*i),
        SqlValue::Real(f) if f.is_finite() => Some(*f as i64),
        SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn is_truthy_row(row: &SqlRow, candidates: &[&str]) -> bool {
    match row_val_ci(row, candidates) {
        Some(SqlValue::Integer(i)) => *i != 0,
        Some(SqlValue::Text(s)) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
        }
        _ => false,
    }
}

fn target_has_column(db: &dyn SqlBackend, table: &str, col: &str) -> bool {
    db.query_rows(&format!("PRAGMA table_info({})", quote_ident(table)), &[])
        .map(|rows| {
            rows.iter()
                .any(|r| r.get_str("name").is_some_and(|n| n.eq_ignore_ascii_case(col)))
        })
        .unwrap_or(false)
}

// ---------------------------------------------------------------- pure mapping & parsing helpers

/// Maps a Citavi `ReferenceType` string to a canonical Zinc `itemType`.
pub fn map_citavi_reference_type(raw: &str) -> &'static str {
    let norm: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match norm.as_str() {
        "journalarticle" => "journalArticle",
        "book" | "bookedited" | "collectedworks" | "monograph" => "book",
        "contribution" | "contributioninbook" | "booksection" | "bookchapter" => "bookSection",
        "internetdocument" | "webpage" | "website" => "webpage",
        "thesis" | "dissertation" => "thesis",
        "conferencepaper"
        | "conferenceproceedings"
        | "contributioninconferenceproceedings"
        | "proceedingspaper" => "conferencePaper",
        "report" | "greyliterature" | "researchreport" | "workingpaper" => "report",
        "newspaperarticle" => "newspaperArticle",
        "magazinearticle" => "magazineArticle",
        "patent" => "patent",
        "courtdecision" | "case" => "case",
        "statuteorregulation" | "statute" => "statute",
        "bill" => "bill",
        "interviewmaterial" | "interview" => "interview",
        "broadcast" | "radioortvprogram" | "tvbroadcast" => "tvBroadcast",
        "radioplay" | "radiobroadcast" => "radioBroadcast",
        "movie" | "film" => "film",
        "videorecording" => "videoRecording",
        "audiobook" | "musictrack" | "musicalbum" | "soundrecording" | "audiorecording" => {
            "audioRecording"
        }
        "computerprogram" | "software" => "computerProgram",
        "map" => "map",
        "manuscript" | "archivematerial" | "unpublishedwork" => "manuscript",
        "personalcommunication" | "letter" => "letter",
        "standard" => "standard",
        "presentation" | "lecture" => "presentation",
        "encyclopediaarticle" => "encyclopediaArticle",
        "dictionaryentry" => "dictionaryEntry",
        "blogpost" => "blogPost",
        "preprint" => "preprint",
        "dataset" => "dataset",
        _ => "document",
    }
}

/// Extracts a human-readable page range from Citavi's `PageRange` field, which may be plain text
/// (e.g. `"12-34"`) or Citavi XML (`<PageRange>...<OriginalString>12-34</OriginalString>...</PageRange>`
/// or `<sp>12</sp><ep>34</ep>`).
pub fn parse_citavi_page_range(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !trimmed.contains('<') {
        return trimmed.to_owned();
    }
    if let Some(orig) = extract_xml_tag_text(trimmed, "OriginalString")
        .or_else(|| extract_xml_tag_text(trimmed, "os"))
    {
        let clean = orig.trim();
        if !clean.is_empty() {
            return clean.to_owned();
        }
    }
    let start = extract_xml_tag_text(trimmed, "StartPage")
        .or_else(|| extract_xml_tag_text(trimmed, "sp"))
        .unwrap_or_default();
    let end = extract_xml_tag_text(trimmed, "EndPage")
        .or_else(|| extract_xml_tag_text(trimmed, "ep"))
        .unwrap_or_default();
    let s = start.trim();
    let e = end.trim();
    match (s.is_empty(), e.is_empty()) {
        (false, false) if s != e => format!("{s}-{e}"),
        (false, _) => s.to_owned(),
        (true, false) => e.to_owned(),
        (true, true) => zn_base::html::strip_html(trimmed),
    }
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let lower_xml = xml.to_ascii_lowercase();
    let lower_open = open.to_ascii_lowercase();
    let lower_close = close.to_ascii_lowercase();

    let start_pos = lower_xml.find(&lower_open)?;
    let after_open = xml.get(start_pos + open.len()..)?;
    let gt_rel = after_open.find('>')?;
    // Handle self-closing tags like `<OriginalString/>`.
    if after_open.as_bytes().get(gt_rel.saturating_sub(1)) == Some(&b'/') {
        return None;
    }
    let content_start = start_pos + open.len() + gt_rel + 1;
    let rest_lower = lower_xml.get(content_start..)?;
    let end_rel = rest_lower.find(&lower_close)?;
    let inner = xml.get(content_start..content_start + end_rel)?;
    Some(decode_basic_xml_entities(inner))
}

fn decode_basic_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Parses Citavi's `Location.Address` value, which across Citavi 5/6/7 may be:
/// - a plain file path or URL,
/// - a JSON object (`{"UriString": "paper.pdf", "LinkedResourceType": 1}`), or
/// - an XML snippet (`<AddressInfo><UriString>paper.pdf</UriString></AddressInfo>`).
pub fn parse_citavi_location_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        for key in [
            "UriString",
            "uriString",
            "OriginalString",
            "originalString",
            "Address",
            "address",
            "Path",
            "path",
            "Url",
            "url",
        ] {
            if let Some(s) = map.get(key).and_then(Value::as_str).map(str::trim)
                && !s.is_empty()
            {
                return Some(s.to_owned());
            }
        }
    }
    if trimmed.starts_with('<') {
        for tag in ["UriString", "OriginalString", "Address", "Path", "Url"] {
            if let Some(s) = extract_xml_tag_text(trimmed, tag) {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_owned());
                }
            }
        }
    }
    Some(trimmed.to_owned())
}

/// Validates and normalizes a relative attachment subpath, rejecting NUL bytes, drive prefixes,
/// leading slashes, UNC paths, and `..` traversal segments.
pub fn sanitize_relative_subpath(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let unified = trimmed.replace('\\', "/");
    let bytes = unified.as_bytes();
    if unified.starts_with('/') || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in unified.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn is_http_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_file_url(s: &str) -> bool {
    s.trim().to_ascii_lowercase().starts_with("file:")
}

fn is_safe_web_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(colon) = trimmed.find(':') else {
        return false;
    };
    let scheme = &trimmed[..colon];
    if scheme.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return false;
    }
    let lower = scheme.to_ascii_lowercase();
    matches!(lower.as_str(), "http" | "https" | "ftp" | "ftps")
}

/// Normalizes a Citavi color (hex `#RRGGBB` / `#AARRGGBB`, named color, or 32-bit ARGB integer)
/// into a canonical `#rrggbb` string.
pub fn normalize_citavi_color(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_HIGHLIGHT_COLOR.to_owned();
    }
    if let Some(hex) = trimmed.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", hex.to_ascii_lowercase());
        }
        if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            // Citavi .NET Color stores #AARRGGBB; strip alpha.
            return format!("#{}", hex[2..].to_ascii_lowercase());
        }
    }
    if let Ok(argb) = trimmed.parse::<i64>() {
        let bits = argb as u32;
        let r = (bits >> 16) & 0xff;
        let g = (bits >> 8) & 0xff;
        let b = bits & 0xff;
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "yellow" | "gold" | "lightyellow" => "#ffd400".to_owned(),
        "red" | "crimson" | "salmon" | "pink" => "#ff6666".to_owned(),
        "green" | "lightgreen" | "lime" => "#5fb236".to_owned(),
        "blue" | "lightblue" | "deepskyblue" | "cyan" => "#2ea8e5".to_owned(),
        "purple" | "violet" | "magenta" => "#a28ae5".to_owned(),
        "orange" | "darkorange" => "#f19837".to_owned(),
        "gray" | "grey" | "silver" => "#aaaaaa".to_owned(),
        _ => DEFAULT_HIGHLIGHT_COLOR.to_owned(),
    }
}

/// Parses Citavi `Annotation.Quads` into `(page_index_0based, rects)` where each rect is
/// `[x1, y1, x2, y2]`.
pub fn parse_citavi_quads(raw: &str, fallback_page: i64) -> (i64, Vec<[f64; 4]>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (fallback_page.max(0), Vec::new());
    }

    let mut page_index: Option<i64> = None;
    let mut rects: Vec<[f64; 4]> = Vec::new();

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        extract_rects_from_json(&val, &mut page_index, &mut rects);
        return (page_index.unwrap_or(fallback_page).max(0), rects);
    }

    // Fallback: semicolon/pipe/newline-separated tuples (`page;x1;y1;x2;y2` or `x1,y1,x2,y2`).
    for segment in trimmed.split(['|', '\n']) {
        let nums: Vec<f64> = segment
            .split([';', ',', ' '])
            .filter_map(|tok| tok.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .collect();
        if nums.len() >= 5 {
            if page_index.is_none() {
                page_index = Some((nums[0] as i64).max(0));
            }
            rects.push(normalize_rect(nums[1], nums[2], nums[3], nums[4]));
        } else if nums.len() == 4 {
            rects.push(normalize_rect(nums[0], nums[1], nums[2], nums[3]));
        }
    }

    (page_index.unwrap_or(fallback_page).max(0), rects)
}

fn normalize_rect(a: f64, b: f64, c: f64, d: f64) -> [f64; 4] {
    [a.min(c), b.min(d), a.max(c), b.max(d)]
}

fn json_f64_ci(obj: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    for want in keys {
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(want)
                && let Some(f) = v.as_f64().filter(|f| f.is_finite())
            {
                return Some(f);
            }
        }
    }
    None
}

fn json_i64_ci(obj: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for want in keys {
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(want) {
                if let Some(i) = v.as_i64() {
                    return Some(i);
                }
                if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                    return Some(f as i64);
                }
            }
        }
    }
    None
}

fn extract_rects_from_json(val: &Value, page_index: &mut Option<i64>, rects: &mut Vec<[f64; 4]>) {
    match val {
        Value::Array(arr) => {
            if arr.len() == 4
                && arr.iter().all(Value::is_number)
                && let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    arr[0].as_f64(),
                    arr[1].as_f64(),
                    arr[2].as_f64(),
                    arr[3].as_f64(),
                )
            {
                rects.push(normalize_rect(x1, y1, x2, y2));
                return;
            }
            for item in arr {
                extract_rects_from_json(item, page_index, rects);
            }
        }
        Value::Object(obj) => {
            // Skip container bounding boxes if Citavi marks `IsContainer: true` and sibling quads exist.
            let is_container = obj
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("isContainer") && v.as_bool() == Some(true));
            if page_index.is_none() {
                if let Some(pi) = json_i64_ci(obj, &["pageIndex", "page_index"]) {
                    *page_index = Some(pi.max(0));
                } else if let Some(pn) = json_i64_ci(obj, &["pageNumber", "page_number", "page"]) {
                    *page_index = Some((pn - 1).max(0));
                }
            }
            if !is_container {
                if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    json_f64_ci(obj, &["x1", "minX", "left"]),
                    json_f64_ci(obj, &["y1", "minY", "bottom"]),
                    json_f64_ci(obj, &["x2", "maxX", "right"]),
                    json_f64_ci(obj, &["y2", "maxY", "top"]),
                ) {
                    rects.push(normalize_rect(x1, y1, x2, y2));
                    return;
                }
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    json_f64_ci(obj, &["x"]),
                    json_f64_ci(obj, &["y"]),
                    json_f64_ci(obj, &["width", "w"]),
                    json_f64_ci(obj, &["height", "h"]),
                ) {
                    rects.push(normalize_rect(x, y, x + w, y + h));
                    return;
                }
            }
            for key in ["rects", "quads", "items"] {
                for (k, v) in obj {
                    if k.eq_ignore_ascii_case(key) {
                        extract_rects_from_json(v, page_index, rects);
                    }
                }
            }
        }
        _ => {}
    }
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_knowledge_item_html(
    core_statement: &str,
    text: &str,
    quotation_type: &str,
    page_range: &str,
) -> String {
    let mut parts = Vec::new();
    let cs = core_statement.trim();
    let body = text.trim();
    let qt = map_quotation_type_label(quotation_type);
    let pr = parse_citavi_page_range(page_range);

    if !cs.is_empty() {
        parts.push(format!("<p><strong>{}</strong></p>", escape_html(cs)));
    }
    if !qt.is_empty() || !pr.is_empty() {
        let mut meta = Vec::new();
        if !qt.is_empty() {
            meta.push(qt.to_owned());
        }
        if !pr.is_empty() {
            meta.push(format!("p. {pr}"));
        }
        parts.push(format!("<p><em>{}</em></p>", escape_html(&meta.join(" · "))));
    }
    if !body.is_empty() {
        for para in body.split('\n') {
            let line = para.trim();
            if !line.is_empty() {
                parts.push(format!("<p>{}</p>", escape_html(line)));
            }
        }
    }
    parts.join("\n")
}

fn map_quotation_type_label(raw: &str) -> &'static str {
    let t = raw.trim();
    match t {
        "0" => "Direct quotation",
        "1" => "Indirect quotation",
        "2" => "Summary",
        "3" => "Comment",
        "4" => "Image quotation",
        "5" => "Highlight",
        _ => match t.to_ascii_lowercase().as_str() {
            "directquotation" | "direct" => "Direct quotation",
            "indirectquotation" | "indirect" => "Indirect quotation",
            "summary" => "Summary",
            "comment" | "thought" | "idea" => "Comment",
            "imagequotation" | "image" => "Image quotation",
            "highlight" => "Highlight",
            _ => "",
        },
    }
}

fn normalize_iso_timestamp(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Common ISO formats: "2024-05-01 12:30:00", "2024-05-01T12:30:00Z", "2024-05-01T12:30:00.123"
    let b = trimmed.as_bytes();
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        let mut s = trimmed.replace(' ', "T");
        if s.len() == 10 {
            s.push_str("T00:00:00Z");
        } else if !s.ends_with('Z') && !s.contains('+') {
            s.push('Z');
        }
        return Some(s);
    }
    None
}

fn parse_year_4(date: Option<&str>) -> Option<i64> {
    let s = date?;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut d = 0;
            while i + d < b.len() && b[i + d].is_ascii_digit() {
                d += 1;
            }
            if d == 4 {
                return s[i..i + 4].parse().ok();
            }
            i += d;
        } else {
            i += 1;
        }
    }
    None
}

fn derive_creators_summary(creators: &[Value]) -> String {
    let authors: Vec<&Value> = creators
        .iter()
        .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .collect();
    let pool = if authors.is_empty() {
        creators.iter().collect::<Vec<_>>()
    } else {
        authors
    };
    let names: Vec<String> = pool
        .into_iter()
        .filter_map(|c| {
            let s = c
                .get("lastName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| c.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()))
                .or_else(|| {
                    c.get("firstName")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
                .map(str::trim)
                .unwrap_or("");
            if s.is_empty() {
                None
            } else {
                Some(s.to_owned())
            }
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

fn append_extra(data: &mut Map<String, Value>, line: &str) {
    let cur = data
        .get("extra")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if cur.split('\n').any(|l| l == line) {
        return;
    }
    let next = if cur.is_empty() {
        line.to_owned()
    } else {
        format!("{cur}\n{line}")
    };
    data.insert("extra".to_owned(), Value::String(next));
}

fn set_mapped_field(data: &mut Map<String, Value>, item_type: &str, base_field: &str, val: &str) {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(target_field) = field_for(item_type, base_field) {
        data.entry(target_field.to_owned())
            .or_insert_with(|| Value::String(trimmed.to_owned()));
    } else if has_field(item_type, base_field) {
        data.entry(base_field.to_owned())
            .or_insert_with(|| Value::String(trimmed.to_owned()));
    } else {
        append_extra(data, &format!("{base_field}: {trimmed}"));
    }
}

// ---------------------------------------------------------------- attachment source abstraction

/// Resolved attachment source (either a file path on disk or in-memory bytes from `.ctv6bak`).
pub enum AttachmentPayload {
    /// Local path on disk (can be copied or linked depending on `copy_files`).
    FilePath { path: String, filename: String },
    /// In-memory bytes extracted from a `.ctv6bak` ZIP archive (always copied into storage).
    Bytes { bytes: Vec<u8>, filename: String },
}

/// Callback interface for resolving local Citavi attachment addresses (disk or `.ctv6bak` ZIP).
pub trait CitaviAttachmentSource {
    fn resolve(&self, raw_address: &str) -> Result<Option<AttachmentPayload>, String>;
}

/// Attachment resolver backed by a `.ctv6bak` [`ZipArchive`].
pub struct ZipAttachmentSource<'a> {
    pub archive: &'a ZipArchive,
    /// Optional directory prefix of the `.ctv6` file inside the archive (e.g. `"MyProject"`).
    pub project_prefix: Option<String>,
}

impl CitaviAttachmentSource for ZipAttachmentSource<'_> {
    fn resolve(&self, raw_address: &str) -> Result<Option<AttachmentPayload>, String> {
        let Some(rel) = sanitize_relative_subpath(raw_address) else {
            return Err(format!("unsafe attachment path rejected: {raw_address}"));
        };
        let stripped = strip_citavi_attachments_prefix(&rel);
        let mut candidates = Vec::new();
        if let Some(prefix) = self.project_prefix.as_deref().filter(|p| !p.is_empty()) {
            candidates.push(format!("{prefix}/Citavi Attachments/{stripped}"));
            candidates.push(format!("{prefix}/Attachments/{stripped}"));
            candidates.push(format!("{prefix}/{rel}"));
        }
        candidates.push(format!("Citavi Attachments/{stripped}"));
        candidates.push(format!("Attachments/{stripped}"));
        candidates.push(rel.clone());

        for cand in &candidates {
            if let Ok(Some(found)) = self.archive.resolve_case_insensitive(cand) {
                let bytes = self
                    .archive
                    .read_bytes(found)
                    .map_err(|e| format!("failed to read ZIP entry {found}: {e}"))?;
                let filename = path_basename(found).to_owned();
                return Ok(Some(AttachmentPayload::Bytes { bytes, filename }));
            }
        }

        // Basename fallback strictly within Citavi Attachments directories inside the archive.
        let want_base = path_basename(stripped).to_ascii_lowercase();
        for entry in self.archive.entries() {
            if entry.is_directory {
                continue;
            }
            let lower = entry.name.to_ascii_lowercase();
            if (lower.contains("citavi attachments/") || lower.contains("attachments/"))
                && path_basename(&lower) == want_base
            {
                let bytes = self
                    .archive
                    .read_bytes(&entry.name)
                    .map_err(|e| format!("failed to read ZIP entry {}: {e}", entry.name))?;
                let filename = path_basename(&entry.name).to_owned();
                return Ok(Some(AttachmentPayload::Bytes { bytes, filename }));
            }
        }

        Ok(None)
    }
}

fn strip_citavi_attachments_prefix(rel: &str) -> &str {
    for prefix in ["Citavi Attachments/", "citavi attachments/", "Attachments/", "attachments/"] {
        if let Some(rest) = rel.strip_prefix(prefix) {
            return rest;
        }
    }
    rel
}

/// Attachment resolver backed by a local filesystem directory (`Citavi Attachments/` + project dir)
/// with strict path-traversal containment.
#[cfg(not(target_arch = "wasm32"))]
struct DiskAttachmentSource {
    attachments_dir: Option<PathBuf>,
    project_dir: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DiskAttachmentSource {
    fn safe_join_inside(base: &Path, rel: &str) -> Option<PathBuf> {
        let clean = sanitize_relative_subpath(rel)?;
        let candidate = base.join(&clean);
        if !candidate.is_file() {
            return None;
        }
        let canon_base = std::fs::canonicalize(base).ok()?;
        let canon_cand = std::fs::canonicalize(&candidate).ok()?;
        if canon_cand.starts_with(&canon_base) {
            Some(canon_cand)
        } else {
            None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl CitaviAttachmentSource for DiskAttachmentSource {
    fn resolve(&self, raw_address: &str) -> Result<Option<AttachmentPayload>, String> {
        let trimmed = raw_address.trim();
        if trimmed.contains('\0') {
            return Err(format!("unsafe attachment path rejected: {raw_address}"));
        }

        // Handle `file://` URIs safely: only allow if canonical target lives inside attachments_dir
        // or project_dir, or if its basename matches a file inside attachments_dir.
        if is_file_url(trimmed) {
            if let Some(decoded) = crate::import::mendeley::file_url_to_path(trimmed) {
                let p = Path::new(&decoded);
                if p.is_file()
                    && let Ok(canon) = std::fs::canonicalize(p)
                {
                    let inside_att = self
                        .attachments_dir
                        .as_deref()
                        .and_then(|d| std::fs::canonicalize(d).ok())
                        .is_some_and(|b| canon.starts_with(&b));
                    let inside_proj = self
                        .project_dir
                        .as_deref()
                        .and_then(|d| std::fs::canonicalize(d).ok())
                        .is_some_and(|b| canon.starts_with(&b));
                    if inside_att || inside_proj {
                        let path_s = canon.to_string_lossy().into_owned();
                        let filename = path_basename(&path_s).to_owned();
                        return Ok(Some(AttachmentPayload::FilePath {
                            path: path_s,
                            filename,
                        }));
                    }
                    return Err(format!(
                        "file URI outside Citavi project directory rejected: {raw_address}"
                    ));
                }
                if let Some(att_dir) = &self.attachments_dir {
                    let base = path_basename(&decoded);
                    if let Some(found) = Self::safe_join_inside(att_dir, base) {
                        let path_s = found.to_string_lossy().into_owned();
                        let filename = path_basename(&path_s).to_owned();
                        return Ok(Some(AttachmentPayload::FilePath {
                            path: path_s,
                            filename,
                        }));
                    }
                }
            }
            return Ok(None);
        }

        // Reject relative paths with `..` or absolute paths escaping the Citavi project tree.
        let Some(rel) = sanitize_relative_subpath(trimmed) else {
            return Err(format!("unsafe attachment path rejected: {raw_address}"));
        };
        let stripped = strip_citavi_attachments_prefix(&rel);

        if let Some(att_dir) = &self.attachments_dir
            && let Some(found) = Self::safe_join_inside(att_dir, stripped)
                .or_else(|| Self::safe_join_inside(att_dir, &rel))
        {
            let path_s = found.to_string_lossy().into_owned();
            let filename = path_basename(&path_s).to_owned();
            return Ok(Some(AttachmentPayload::FilePath {
                path: path_s,
                filename,
            }));
        }
        if let Some(proj_dir) = &self.project_dir
            && let Some(found) = Self::safe_join_inside(proj_dir, &rel)
        {
            let path_s = found.to_string_lossy().into_owned();
            let filename = path_basename(&path_s).to_owned();
            return Ok(Some(AttachmentPayload::FilePath {
                path: path_s,
                filename,
            }));
        }
        Ok(None)
    }
}

/// No-op attachment source for portable/in-memory imports without files.
pub struct NullAttachmentSource;

impl CitaviAttachmentSource for NullAttachmentSource {
    fn resolve(&self, raw_address: &str) -> Result<Option<AttachmentPayload>, String> {
        if sanitize_relative_subpath(raw_address).is_none() && !is_file_url(raw_address) {
            return Err(format!("unsafe attachment path rejected: {raw_address}"));
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------- SQL write helpers

fn generate_unique_key(db: &dyn SqlBackend, table: &str) -> CoreResult<String> {
    let mut key = generate_key();
    let sql = format!("SELECT 1 FROM {} WHERE key = ?", quote_ident(table));
    while !db.query_rows(&sql, &[SqlValue::Text(key.clone())])?.is_empty() {
        key = generate_key();
    }
    Ok(key)
}

fn create_collection_sql(
    db: &dyn SqlBackend,
    has_library_id: bool,
    name: &str,
    parent_key: Option<&str>,
) -> CoreResult<String> {
    let key = generate_unique_key(db, "collections")?;
    let parent_val = parent_key
        .map(|s| SqlValue::Text(s.to_owned()))
        .unwrap_or(SqlValue::Null);
    if has_library_id {
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(name.trim().to_owned()),
                parent_val,
            ],
        )?;
    } else {
        db.execute(
            "INSERT INTO collections(key, name, parent_key) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(name.trim().to_owned()),
                parent_val,
            ],
        )?;
    }
    Ok(key)
}

fn insert_item_sql(
    db: &dyn SqlBackend,
    has_library_id: bool,
    mut data: Map<String, Value>,
    parent_key: Option<&str>,
    collections: &[String],
) -> CoreResult<String> {
    let key = generate_unique_key(db, "items")?;
    let now = now_iso_utc();
    let date_added = data
        .get("dateAdded")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| now.clone());
    let date_modified = data
        .get("dateModified")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| now.clone());

    let item_type = data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("document")
        .to_owned();

    let mut clean_tags: Vec<(String, i64)> = Vec::new();
    let mut seen_tags = HashSet::new();
    if let Some(Value::Array(arr)) = data.get("tags") {
        for t in arr {
            let name = t
                .get("tag")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() || !seen_tags.insert(name.to_owned()) {
                continue;
            }
            let ty = t.get("type").and_then(Value::as_i64).unwrap_or(0);
            clean_tags.push((name.to_owned(), ty));
        }
    }
    let tag_values: Vec<Value> = clean_tags
        .iter()
        .map(|(t, ty)| {
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(t.clone()));
            if *ty != 0 {
                m.insert("type".to_owned(), Value::from(*ty));
            }
            Value::Object(m)
        })
        .collect();

    let uniq_colls: Vec<String> = if parent_key.is_some() {
        Vec::new()
    } else {
        let mut seen = HashSet::new();
        collections
            .iter()
            .filter(|c| seen.insert((*c).clone()))
            .cloned()
            .collect()
    };

    data.insert("key".to_owned(), Value::String(key.clone()));
    data.insert("dateAdded".to_owned(), Value::String(date_added.clone()));
    data.insert(
        "dateModified".to_owned(),
        Value::String(date_modified.clone()),
    );
    if let Some(pk) = parent_key {
        data.insert("parentItem".to_owned(), Value::String(pk.to_owned()));
    }
    data.insert("tags".to_owned(), Value::Array(tag_values));
    data.insert(
        "collections".to_owned(),
        Value::Array(uniq_colls.iter().cloned().map(Value::String).collect()),
    );
    if !data.get("relations").is_some_and(Value::is_object) {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }

    let mut title = data
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| data.get("caseName").and_then(Value::as_str))
        .or_else(|| data.get("nameOfAct").and_then(Value::as_str))
        .or_else(|| data.get("subject").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    if title.is_empty()
        && item_type == "note"
        && let Some(note_html) = data.get("note").and_then(Value::as_str)
    {
        title = zn_base::html::strip_html(note_html)
            .chars()
            .take(120)
            .collect();
    }
    let creators_summary = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|cs| derive_creators_summary(cs))
        .unwrap_or_default();
    let year = parse_year_4(
        data.get("date")
            .or_else(|| data.get("dateDecided"))
            .or_else(|| data.get("dateEnacted"))
            .and_then(Value::as_str),
    );
    let publication = venue_of(&data, Some(&item_type));
    let data_json = Value::Object(data.clone()).to_string();

    if has_library_id {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type.clone()),
                parent_key
                    .map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(creators_summary),
                year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(date_added),
                SqlValue::Text(date_modified),
            ],
        )?;
    } else {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type.clone()),
                parent_key
                    .map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(creators_summary),
                year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(date_added),
                SqlValue::Text(date_modified),
            ],
        )?;
    }

    for (t, ty) in clean_tags {
        db.execute(
            "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(t),
                SqlValue::Integer(ty),
            ],
        )?;
    }
    for ck in uniq_colls {
        db.execute(
            "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(ck), SqlValue::Text(key.clone())],
        )?;
    }
    if item_type == "attachment" {
        let link_mode = data
            .get("linkMode")
            .and_then(Value::as_str)
            .unwrap_or("linked_url");
        let ct = data
            .get("contentType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, NULL, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(link_mode.to_owned()),
                ct.map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                url.map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
            ],
        )?;
    }
    Ok(key)
}

struct StorageContext<'a> {
    cfg: &'a FilesConfig,
    storage_v: &'a StorageView,
    own_dir: Option<&'a str>,
    zotero_base: Option<&'a str>,
    fs: &'a dyn FsBackend,
    copy_verified: &'a dyn Fn(&str, &str) -> CoreResult<()>,
    has_library_id: bool,
}

fn write_verified_bytes(fs: &dyn FsBackend, path: &str, data: &[u8]) -> CoreResult<()> {
    fs.write_bytes(path, data)?;
    let written = fs.read_bytes(path)?;
    if written.len() != data.len() || sha256_bytes(&written) != sha256_bytes(data) {
        let _ = fs.remove_file(path);
        return Err(CoreError::Io(
            "the extracted attachment did not match the archive payload".to_owned(),
        ));
    }
    Ok(())
}

fn add_file_attachment_sql(
    db: &dyn SqlBackend,
    storage: &StorageContext<'_>,
    copy_files: bool,
    payload: AttachmentPayload,
    parent_key: &str,
    explicit_title: Option<&str>,
) -> CoreResult<String> {
    let orig_name = match &payload {
        AttachmentPayload::FilePath { filename, .. } | AttachmentPayload::Bytes { filename, .. } => {
            filename.as_str()
        }
    };
    let name = safe_filename(if orig_name.is_empty() {
        "attachment.pdf"
    } else {
        orig_name
    });
    let content_type = guess_content_type(&name);
    let key = generate_unique_key(db, "items")?;
    let now = now_iso_utc();

    let must_copy = copy_files || matches!(payload, AttachmentPayload::Bytes { .. });
    let mut title = explicit_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.clone());
    let mut tag: Option<String> = None;

    let (final_mode, stored, db_path) = if must_copy {
        let t = storage_target_for_with(
            db,
            storage.storage_v,
            storage.own_dir,
            &zn_db::files::storage::TargetRequest {
                key: key.clone(),
                name: name.clone(),
                parent_key: Some(parent_key.to_owned()),
                collection_key: None,
                force: false,
                keep_name: false,
            },
            &|p| storage.fs.exists(p),
        )?;
        let final_mode = t.mode;
        let stored = t.path;
        if let Some(ti) = t.title {
            title = ti;
        }
        tag = t.tag;
        storage.fs.create_dir_all(&t.dir)?;
        match &payload {
            AttachmentPayload::FilePath { path, .. } => {
                (storage.copy_verified)(path, &stored)?;
            }
            AttachmentPayload::Bytes { bytes, .. } => {
                write_verified_bytes(storage.fs, &stored, bytes)?;
            }
        }
        if let Some(copy_to) = t.copy_to {
            let _ = storage.fs.create_dir_all(&copy_to.dir);
            let _ = (storage.copy_verified)(&stored, &copy_to.path);
        }
        let db_path = if final_mode == "linked_file" {
            stored_form_for_new_link(storage.cfg, storage.zotero_base, &stored)
        } else {
            stored.clone()
        };
        (final_mode, stored, db_path)
    } else {
        let stored = match payload {
            AttachmentPayload::FilePath { path, .. } => path,
            AttachmentPayload::Bytes { .. } => unreachable!("Bytes forces must_copy"),
        };
        let db_path = stored.clone();
        ("linked_file".to_owned(), stored, db_path)
    };

    let file_name = path_basename(&stored).to_owned();
    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(key.clone()));
    data.insert(
        "itemType".to_owned(),
        Value::String("attachment".to_owned()),
    );
    data.insert("linkMode".to_owned(), Value::String(final_mode.clone()));
    data.insert("title".to_owned(), Value::String(title.clone()));
    data.insert(
        "contentType".to_owned(),
        Value::String(content_type.clone()),
    );
    data.insert("filename".to_owned(), Value::String(file_name));
    data.insert("tags".to_owned(), Value::Array(Vec::new()));
    data.insert("relations".to_owned(), Value::Object(Map::new()));
    data.insert("collections".to_owned(), Value::Array(Vec::new()));
    data.insert("dateAdded".to_owned(), Value::String(now.clone()));
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    data.insert(
        "parentItem".to_owned(),
        Value::String(parent_key.to_owned()),
    );
    if final_mode == "linked_file" {
        data.insert("path".to_owned(), Value::String(stored));
    }

    if storage.has_library_id {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(parent_key.to_owned()),
                SqlValue::Text(title),
                SqlValue::Text(Value::Object(data).to_string()),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now),
            ],
        )?;
    } else {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted)
             VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(parent_key.to_owned()),
                SqlValue::Text(title),
                SqlValue::Text(Value::Object(data).to_string()),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now),
            ],
        )?;
    }
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, NULL)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(final_mode),
            SqlValue::Text(content_type),
            SqlValue::Text(db_path),
        ],
    )?;
    if let Some(t) = tag {
        let _ = zn_db::files::storage::add_tags(db, &key, &[t]);
    }
    Ok(key)
}

fn add_url_attachment_sql(
    db: &dyn SqlBackend,
    has_library_id: bool,
    parent_key: &str,
    url: &str,
    title: &str,
) -> CoreResult<String> {
    let trimmed = url.trim();
    if !is_safe_web_url(trimmed) {
        return Err(CoreError::InvalidInput(format!("invalid URL: {trimmed}")));
    }
    let mut data = Map::new();
    data.insert(
        "itemType".to_owned(),
        Value::String("attachment".to_owned()),
    );
    data.insert(
        "linkMode".to_owned(),
        Value::String("linked_url".to_owned()),
    );
    data.insert(
        "title".to_owned(),
        Value::String(if title.trim().is_empty() {
            trimmed.to_owned()
        } else {
            title.trim().to_owned()
        }),
    );
    data.insert("url".to_owned(), Value::String(trimmed.to_owned()));
    data.insert("accessDate".to_owned(), Value::String(now_iso_utc()));
    data.insert("contentType".to_owned(), Value::String(String::new()));
    insert_item_sql(db, has_library_id, data, Some(parent_key), &[])
}

// ---------------------------------------------------------------- core portable importer

struct CitaviPerson {
    first_name: String,
    last_name: String,
    full_name: String,
}

struct CitaviPeriodical {
    name: String,
    issn: String,
    abbrev: String,
}

struct CitaviLocation {
    id: String,
    address: String,
    location_type: String,
    title: String,
}

struct CitaviKnowledgeItem {
    core_statement: String,
    text: String,
    quotation_type: String,
    page_range: String,
    created_on: String,
    modified_on: String,
}

struct CitaviAnnotation {
    location_id: String,
    reference_id: String,
    knowledge_item_id: String,
    quads: String,
    color: String,
    page_index: i64,
    text: String,
    comment: String,
    author: String,
    modified_on: String,
}

struct CitaviNode {
    name: String,
    parent_id: Option<String>,
}

/// Portable Citavi 5/6/7 importer over [`SqlBackend`] + [`FsBackend`] + [`CitaviAttachmentSource`].
///
/// Compiles and runs identically on native targets and `wasm32-unknown-unknown`.
#[allow(
    clippy::too_many_arguments,
    reason = "portable backend entrypoint matching zotero/mendeley"
)]
pub fn import_citavi_backends(
    target_db: &dyn SqlBackend,
    src_db: &dyn SqlBackend,
    storage_cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
    attachments: &dyn CitaviAttachmentSource,
    options: &CitaviImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<CitaviImportReport> {
    let progress = |phase: &str, done: Option<usize>, total: Option<usize>, msg: Option<&str>| {
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: phase.to_owned(),
                done,
                total,
                message: msg.map(str::to_owned),
            });
        }
    };

    let catalog = TableCatalog::load(src_db)?;
    if catalog.table("Reference").is_none() {
        return Err(CoreError::InvalidInput(
            "the file is not a Citavi database (no Reference table)".to_owned(),
        ));
    }

    if let Some(ck) = &options.collection_key {
        let rows = target_db.query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(ck.clone())],
        )?;
        if rows.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
    }

    progress("read", None, None, Some("reading Citavi database"));

    // 1. Load Periodicals, SeriesTitles, Publishers, Persons, Categories, Groups, Keywords.
    let mut periodicals: HashMap<String, CitaviPeriodical> = HashMap::new();
    for r in catalog.select_all(src_db, "Periodical") {
        let id = row_str_ci(&r, &["ID"]);
        if id.is_empty() {
            continue;
        }
        periodicals.insert(
            id,
            CitaviPeriodical {
                name: row_str_ci(&r, &["Name", "StandardAbbreviation"]),
                issn: row_str_ci(&r, &["Issn", "EIssn"]),
                abbrev: row_str_ci(&r, &["StandardAbbreviation", "UserAbbreviation1"]),
            },
        );
    }

    let mut series_titles: HashMap<String, String> = HashMap::new();
    for r in catalog.select_all(src_db, "SeriesTitle") {
        let id = row_str_ci(&r, &["ID"]);
        let name = row_str_ci(&r, &["Name"]);
        if !id.is_empty() && !name.is_empty() {
            series_titles.insert(id, name);
        }
    }

    let mut publishers: HashMap<String, String> = HashMap::new();
    for r in catalog.select_all(src_db, "Publisher") {
        let id = row_str_ci(&r, &["ID"]);
        let name = row_str_ci(&r, &["Name"]);
        if !id.is_empty() && !name.is_empty() {
            publishers.insert(id, name);
        }
    }
    let mut ref_publishers: HashMap<String, Vec<String>> = HashMap::new();
    for r in catalog.select_all(src_db, "ReferencePublisher") {
        let rid = row_str_ci(&r, &["ReferenceID"]);
        let pid = row_str_ci(&r, &["PublisherID"]);
        if let Some(pname) = publishers.get(&pid) {
            ref_publishers.entry(rid).or_default().push(pname.clone());
        }
    }

    let mut persons: HashMap<String, CitaviPerson> = HashMap::new();
    for r in catalog.select_all(src_db, "Person") {
        let id = row_str_ci(&r, &["ID"]);
        if id.is_empty() {
            continue;
        }
        let first = row_str_ci(&r, &["FirstName"]);
        let middle = row_str_ci(&r, &["MiddleName"]);
        let first_name = match (first.trim(), middle.trim()) {
            ("", "") => String::new(),
            (f, "") => f.to_owned(),
            ("", m) => m.to_owned(),
            (f, m) => format!("{f} {m}"),
        };
        let prefix = row_str_ci(&r, &["Prefix", "LastNamePrefix"]);
        let last = row_str_ci(&r, &["LastName"]);
        let last_name = match (prefix.trim(), last.trim()) {
            ("", "") => String::new(),
            ("", l) => l.to_owned(),
            (p, "") => p.to_owned(),
            (p, l) => format!("{p} {l}"),
        };
        let full_name = row_str_ci(&r, &["FullName", "Name"]);
        persons.insert(
            id,
            CitaviPerson {
                first_name,
                last_name,
                full_name,
            },
        );
    }

    // Load creator link tables ordered by Position/SortOrder.
    let mut ref_creators: HashMap<String, Vec<(&'static str, i64, usize, String)>> = HashMap::new();
    for (table_name, role) in [
        ("ReferenceAuthor", "author"),
        ("ReferenceEditor", "editor"),
        ("ReferenceCollaborator", "contributor"),
        ("ReferenceTranslator", "translator"),
    ] {
        for (seq, r) in catalog.select_all(src_db, table_name).into_iter().enumerate() {
            let rid = row_str_ci(&r, &["ReferenceID"]);
            let pid = row_str_ci(&r, &["PersonID"]);
            if rid.is_empty() || pid.is_empty() {
                continue;
            }
            let pos = row_i64_ci(&r, &["Position", "SortOrder", "OrderIndex"]).unwrap_or(seq as i64);
            ref_creators.entry(rid).or_default().push((role, pos, seq, pid));
        }
    }

    // Categories (hierarchical) & Groups.
    let mut categories: HashMap<String, CitaviNode> = HashMap::new();
    let mut category_order: Vec<String> = Vec::new();
    for r in catalog.select_all(src_db, "Category") {
        let id = row_str_ci(&r, &["ID"]);
        if id.is_empty() || is_truthy_row(&r, &["Deleted", "IsDeleted"]) {
            continue;
        }
        let name = row_str_ci(&r, &["Name"]);
        let parent = row_str_ci(&r, &["ParentID"]);
        categories.insert(
            id.clone(),
            CitaviNode {
                name: if name.trim().is_empty() {
                    "Category".to_owned()
                } else {
                    name
                },
                parent_id: if parent.is_empty() {
                    None
                } else {
                    Some(parent)
                },
            },
        );
        category_order.push(id);
    }
    let mut ref_categories: HashMap<String, Vec<String>> = HashMap::new();
    for r in catalog.select_all(src_db, "ReferenceCategory") {
        let rid = row_str_ci(&r, &["ReferenceID"]);
        let cid = row_str_ci(&r, &["CategoryID"]);
        if !rid.is_empty() && !cid.is_empty() {
            ref_categories.entry(rid).or_default().push(cid);
        }
    }

    let mut groups: HashMap<String, CitaviNode> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    for r in catalog.select_all(src_db, "Group") {
        let id = row_str_ci(&r, &["ID"]);
        if id.is_empty() || is_truthy_row(&r, &["Deleted", "IsDeleted"]) {
            continue;
        }
        let name = row_str_ci(&r, &["Name"]);
        let parent = row_str_ci(&r, &["ParentID"]);
        groups.insert(
            id.clone(),
            CitaviNode {
                name: if name.trim().is_empty() {
                    "Group".to_owned()
                } else {
                    name
                },
                parent_id: if parent.is_empty() {
                    None
                } else {
                    Some(parent)
                },
            },
        );
        group_order.push(id);
    }
    let mut ref_groups: HashMap<String, Vec<String>> = HashMap::new();
    for r in catalog.select_all(src_db, "ReferenceGroup") {
        let rid = row_str_ci(&r, &["ReferenceID"]);
        let gid = row_str_ci(&r, &["GroupID"]);
        if !rid.is_empty() && !gid.is_empty() {
            ref_groups.entry(rid).or_default().push(gid);
        }
    }

    // Keywords -> tags.
    let mut keywords: HashMap<String, String> = HashMap::new();
    for r in catalog.select_all(src_db, "Keyword") {
        let id = row_str_ci(&r, &["ID"]);
        let name = row_str_ci(&r, &["Name"]).trim().to_owned();
        if !id.is_empty() && !name.is_empty() {
            keywords.insert(id, name);
        }
    }
    let mut ref_keywords: HashMap<String, Vec<String>> = HashMap::new();
    for r in catalog.select_all(src_db, "ReferenceKeyword") {
        let rid = row_str_ci(&r, &["ReferenceID"]);
        let kid = row_str_ci(&r, &["KeywordID"]);
        if let Some(kw) = keywords.get(&kid) {
            ref_keywords.entry(rid).or_default().push(kw.clone());
        }
    }

    // Locations -> local files & web URLs.
    let mut ref_locations: HashMap<String, Vec<CitaviLocation>> = HashMap::new();
    for r in catalog.select_all(src_db, "Location") {
        if is_truthy_row(&r, &["Deleted", "IsDeleted"]) {
            continue;
        }
        let rid = row_str_ci(&r, &["ReferenceID"]);
        if rid.is_empty() {
            continue;
        }
        let raw_addr = row_str_ci(&r, &["Address", "AddressUri", "Path"]);
        let Some(address) = parse_citavi_location_address(&raw_addr) else {
            continue;
        };
        let loc = CitaviLocation {
            id: row_str_ci(&r, &["ID"]),
            address,
            location_type: row_str_ci(&r, &["LocationType", "LinkedResourceType"]),
            title: row_str_ci(&r, &["Title", "Label", "Notes"]),
        };
        ref_locations.entry(rid).or_default().push(loc);
    }

    // KnowledgeItems -> child notes + index by ID for linked Annotations.
    let mut ref_knowledge: HashMap<String, Vec<CitaviKnowledgeItem>> = HashMap::new();
    let mut knowledge_by_id: HashMap<String, (String, String)> = HashMap::new();
    for r in catalog.select_all(src_db, "KnowledgeItem") {
        if is_truthy_row(&r, &["Deleted", "IsDeleted"]) {
            continue;
        }
        let id = row_str_ci(&r, &["ID"]);
        let rid = row_str_ci(&r, &["ReferenceID"]);
        let core_statement = row_str_ci(&r, &["CoreStatement"]);
        let text = row_str_ci(&r, &["Text", "PlainText"]);
        let quotation_type = row_str_ci(&r, &["QuotationType", "KnowledgeItemType"]);
        let page_range = row_str_ci(&r, &["PageRange"]);
        if !id.is_empty() {
            knowledge_by_id.insert(id.clone(), (core_statement.clone(), text.clone()));
        }
        if rid.is_empty() || (core_statement.trim().is_empty() && text.trim().is_empty()) {
            continue;
        }
        ref_knowledge
            .entry(rid)
            .or_default()
            .push(CitaviKnowledgeItem {
                core_statement,
                text,
                quotation_type,
                page_range,
                created_on: row_str_ci(&r, &["CreatedOn"]),
                modified_on: row_str_ci(&r, &["ModifiedOn"]),
            });
    }

    // Optional EntityLink table (Citavi 6/7 links Annotation <-> KnowledgeItem via EntityLink).
    let mut annotation_to_ki: HashMap<String, String> = HashMap::new();
    for r in catalog.select_all(src_db, "EntityLink") {
        let src_id = row_str_ci(&r, &["SourceID"]);
        let tgt_id = row_str_ci(&r, &["TargetID"]);
        if src_id.is_empty() || tgt_id.is_empty() {
            continue;
        }
        if knowledge_by_id.contains_key(&src_id) {
            annotation_to_ki.insert(tgt_id, src_id);
        } else if knowledge_by_id.contains_key(&tgt_id) {
            annotation_to_ki.insert(src_id, tgt_id);
        }
    }

    // Annotations (when table present).
    let ann_has_ki_col = catalog.has_column("Annotation", "KnowledgeItemID");
    let mut citavi_annotations: Vec<CitaviAnnotation> = Vec::new();
    for r in catalog.select_all(src_db, "Annotation") {
        if is_truthy_row(&r, &["Deleted", "IsDeleted"]) {
            continue;
        }
        let ann_id = row_str_ci(&r, &["ID"]);
        let mut ki_id = if ann_has_ki_col {
            row_str_ci(&r, &["KnowledgeItemID"])
        } else {
            String::new()
        };
        if ki_id.is_empty()
            && let Some(linked) = annotation_to_ki.get(&ann_id)
        {
            ki_id = linked.clone();
        }
        let page_index = if let Some(pi) = row_i64_ci(&r, &["PageIndex"]) {
            pi.max(0)
        } else if let Some(pn) = row_i64_ci(&r, &["PageNumber"]) {
            (pn - 1).max(0)
        } else {
            0
        };
        citavi_annotations.push(CitaviAnnotation {
            location_id: row_str_ci(&r, &["LocationID"]),
            reference_id: row_str_ci(&r, &["ReferenceID"]),
            knowledge_item_id: ki_id,
            quads: row_str_ci(&r, &["Quads", "Position", "Rects"]),
            color: row_str_ci(&r, &["OriginalColor", "Color"]),
            page_index,
            text: row_str_ci(&r, &["Text", "QuotedText"]),
            comment: row_str_ci(&r, &["Comment", "Note"]),
            author: row_str_ci(&r, &["CreatedBy", "Author", "ModifiedBy"]),
            modified_on: row_str_ci(&r, &["ModifiedOn", "CreatedOn"]),
        });
    }

    // Read all References (and index titles by ID for ParentReferenceID container lookup).
    let raw_refs: Vec<SqlRow> = catalog
        .select_all(src_db, "Reference")
        .into_iter()
        .filter(|r| !is_truthy_row(r, &["Deleted", "IsDeleted"]))
        .collect();
    let mut ref_titles_by_id: HashMap<String, String> = HashMap::new();
    for r in &raw_refs {
        let id = row_str_ci(r, &["ID"]);
        let title = row_str_ci(r, &["Title"]);
        if !id.is_empty() && !title.is_empty() {
            ref_titles_by_id.insert(id, title);
        }
    }

    // Existing imported Citavi reference IDs (for idempotency).
    let mut existing_ids: HashSet<String> = HashSet::new();
    if let Ok(rows) = target_db.query_rows(
        "SELECT json_extract(data, '$.relations.\"citavi:referenceID\"') AS cid FROM items WHERE data LIKE '%citavi:referenceID%'",
        &[],
    ) {
        for r in rows {
            if let Some(cid) = r.get_str("cid").filter(|s| !s.is_empty()) {
                existing_ids.insert(cid.to_owned());
            }
        }
    }

    let mut report = CitaviImportReport {
        format: "citavi".to_owned(),
        dry_run: options.dry_run,
        ..Default::default()
    };

    let has_items_lib = target_has_column(target_db, "items", "library_id");
    let has_colls_lib = target_has_column(target_db, "collections", "library_id");
    let storage = StorageContext {
        cfg: storage_cfg,
        storage_v,
        own_dir,
        zotero_base,
        fs,
        copy_verified,
        has_library_id: has_items_lib,
    };

    // Dry-run path: compute exact report without mutating target_db or disk.
    if options.dry_run {
        report.collections = categories.len() + groups.len();
        let mut dry_loc_attached: HashSet<String> = HashSet::new();
        let mut dry_ref_has_att: HashSet<String> = HashSet::new();
        for r in &raw_refs {
            let rid = row_str_ci(r, &["ID"]);
            if !rid.is_empty() && existing_ids.contains(&rid) {
                report.skipped += 1;
                continue;
            }
            let item_type = map_citavi_reference_type(&row_str_ci(r, &["ReferenceType"]));
            report.created += 1;
            *report.items_by_type.entry(item_type.to_owned()).or_insert(0) += 1;
            if let Some(kws) = ref_keywords.get(&rid) {
                let uniq: HashSet<&str> = kws.iter().map(String::as_str).collect();
                report.tags += uniq.len();
            }
            if let Some(kis) = ref_knowledge.get(&rid) {
                report.notes += kis.len();
            }
            if let Some(locs) = ref_locations.get(&rid) {
                for loc in locs {
                    if is_http_url(&loc.address) {
                        if is_safe_web_url(&loc.address) {
                            report.attachments += 1;
                        }
                    } else {
                        match attachments.resolve(&loc.address) {
                            Ok(Some(_)) => {
                                report.attachments += 1;
                                if !loc.id.is_empty() {
                                    dry_loc_attached.insert(loc.id.clone());
                                }
                                dry_ref_has_att.insert(rid.clone());
                            }
                            Ok(None) => report.missing_files += 1,
                            Err(msg) => {
                                report.missing_files += 1;
                                report.warnings.push(msg);
                            }
                        }
                    }
                }
            }
        }
        for ann in &citavi_annotations {
            if (!ann.location_id.is_empty() && dry_loc_attached.contains(&ann.location_id))
                || (!ann.reference_id.is_empty() && dry_ref_has_att.contains(&ann.reference_id))
            {
                report.annotations += 1;
            }
        }
        return Ok(report);
    }

    // Create optional root collection.
    let mut root_key: Option<String> = options.collection_key.clone();
    let created_root = if root_key.is_none() {
        let skip_root = matches!(&options.collection_name, Some(None));
        if !skip_root {
            let custom = options
                .collection_name
                .as_ref()
                .and_then(|o| o.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let name =
                custom.unwrap_or_else(|| format!("Imported Citavi {}", &now_iso_utc()[..10]));
            let k = create_collection_sql(target_db, has_colls_lib, &name, None)?;
            root_key = Some(k);
            true
        } else {
            false
        }
    } else {
        false
    };
    report.collection_key = root_key.clone();

    let mut created_keys: Vec<String> = Vec::new();
    let mut cat_keys: HashMap<String, String> = HashMap::new();
    let mut grp_keys: HashMap<String, String> = HashMap::new();
    let mut location_to_att_key: HashMap<String, String> = HashMap::new();
    let mut ref_primary_att_key: HashMap<String, String> = HashMap::new();

    #[allow(clippy::too_many_arguments, reason = "recursive hierarchy helper")]
    fn ensure_node_collection(
        db: &dyn SqlBackend,
        has_lib: bool,
        id: &str,
        depth: usize,
        root: Option<&str>,
        nodes: &HashMap<String, CitaviNode>,
        keys: &mut HashMap<String, String>,
        report: &mut CitaviImportReport,
    ) -> CoreResult<Option<String>> {
        if let Some(k) = keys.get(id) {
            return Ok(Some(k.clone()));
        }
        if depth > 50 {
            return Ok(None);
        }
        let Some(node) = nodes.get(id) else {
            return Ok(None);
        };
        let parent_key = if let Some(pid) = node.parent_id.as_deref() {
            if pid == id {
                root.map(str::to_owned)
            } else {
                ensure_node_collection(db, has_lib, pid, depth + 1, root, nodes, keys, report)?
                    .or_else(|| root.map(str::to_owned))
            }
        } else {
            root.map(str::to_owned)
        };
        let key = create_collection_sql(db, has_lib, &node.name, parent_key.as_deref())?;
        report.collections += 1;
        keys.insert(id.to_owned(), key.clone());
        Ok(Some(key))
    }

    target_db.begin_transaction()?;
    let tx_res = (|| -> CoreResult<()> {
        // Materialize Category hierarchy and Group hierarchy.
        for cid in &category_order {
            let _ = ensure_node_collection(
                target_db,
                has_colls_lib,
                cid,
                0,
                root_key.as_deref(),
                &categories,
                &mut cat_keys,
                &mut report,
            )?;
        }
        for gid in &group_order {
            let _ = ensure_node_collection(
                target_db,
                has_colls_lib,
                gid,
                0,
                root_key.as_deref(),
                &groups,
                &mut grp_keys,
                &mut report,
            )?;
        }

        let total = raw_refs.len();
        progress("items", Some(0), Some(total), Some("importing Citavi references"));

        for (idx, r) in raw_refs.iter().enumerate() {
            if (idx + 1) % 200 == 0 {
                progress("items", Some(idx + 1), Some(total), None);
            }
            let rid = row_str_ci(r, &["ID"]);
            if !rid.is_empty() && existing_ids.contains(&rid) {
                report.skipped += 1;
                continue;
            }

            let raw_type = row_str_ci(r, &["ReferenceType"]);
            let item_type = map_citavi_reference_type(&raw_type);
            let mut data = Map::new();
            data.insert("itemType".to_owned(), Value::String(item_type.to_owned()));

            // Title + Subtitle
            let raw_title = row_str_ci(r, &["Title"]).trim().to_owned();
            let raw_sub = row_str_ci(r, &["Subtitle"]).trim().to_owned();
            let combined_title = match (raw_title.is_empty(), raw_sub.is_empty()) {
                (false, false) => {
                    if raw_title.ends_with([':', '?', '!', '.']) {
                        format!("{raw_title} {raw_sub}")
                    } else {
                        format!("{raw_title}: {raw_sub}")
                    }
                }
                (false, true) => raw_title,
                (true, false) => raw_sub,
                (true, true) => String::new(),
            };
            if !combined_title.is_empty() {
                set_mapped_field(&mut data, item_type, "title", &combined_title);
            }
            set_mapped_field(&mut data, item_type, "shortTitle", &row_str_ci(r, &["ShortTitle"]));

            // Date / Year / AccessDate
            let date_str = row_str_ci(r, &["Date"]);
            let year_str = row_str_ci(r, &["YearResolved", "Year"]);
            let effective_date = if !date_str.trim().is_empty() {
                date_str.trim().to_owned()
            } else {
                year_str.trim().to_owned()
            };
            if !effective_date.is_empty() {
                set_mapped_field(&mut data, item_type, "date", &effective_date);
            }
            let access_date = row_str_ci(r, &["AccessDate"]);
            if !access_date.trim().is_empty() {
                set_mapped_field(&mut data, item_type, "accessDate", &access_date);
            }

            // Bibliographic fields
            set_mapped_field(&mut data, item_type, "volume", &row_str_ci(r, &["Volume"]));
            let number_val = row_str_ci(r, &["Number"]);
            if !number_val.trim().is_empty() {
                if has_field(item_type, "issue") {
                    set_mapped_field(&mut data, item_type, "issue", &number_val);
                } else {
                    set_mapped_field(&mut data, item_type, "number", &number_val);
                }
            }
            let pages = parse_citavi_page_range(&row_str_ci(r, &["PageRange"]));
            if !pages.is_empty() {
                set_mapped_field(&mut data, item_type, "pages", &pages);
            }
            set_mapped_field(&mut data, item_type, "numPages", &row_str_ci(r, &["PageCount"]));
            set_mapped_field(&mut data, item_type, "DOI", &row_str_ci(r, &["Doi"]));
            set_mapped_field(&mut data, item_type, "ISBN", &row_str_ci(r, &["Isbn"]));
            set_mapped_field(
                &mut data,
                item_type,
                "abstractNote",
                &row_str_ci(r, &["Abstract"]),
            );
            set_mapped_field(
                &mut data,
                item_type,
                "url",
                &row_str_ci(r, &["OnlineAddress"]),
            );
            set_mapped_field(
                &mut data,
                item_type,
                "place",
                &row_str_ci(r, &["PlaceOfPublication"]),
            );
            set_mapped_field(&mut data, item_type, "edition", &row_str_ci(r, &["Edition"]));
            set_mapped_field(&mut data, item_type, "language", &row_str_ci(r, &["Language"]));

            let citekey = row_str_ci(r, &["CitationKey", "BibTeXKey"]);
            if !citekey.trim().is_empty() {
                if has_field(item_type, "citationKey") {
                    data.insert("citationKey".to_owned(), Value::String(citekey.trim().to_owned()));
                } else {
                    append_extra(&mut data, &format!("Citation Key: {}", citekey.trim()));
                }
            }
            let pmid = row_str_ci(r, &["PubMedId", "Pmid"]);
            if !pmid.trim().is_empty() {
                append_extra(&mut data, &format!("PMID: {}", pmid.trim()));
            }

            // Periodical join (Name, ISSN, abbreviation).
            let per_id = row_str_ci(r, &["PeriodicalID"]);
            if let Some(per) = periodicals.get(&per_id) {
                set_mapped_field(&mut data, item_type, "publicationTitle", &per.name);
                set_mapped_field(&mut data, item_type, "ISSN", &per.issn);
                set_mapped_field(&mut data, item_type, "journalAbbreviation", &per.abbrev);
            }

            // ParentReferenceID container title (e.g. Contribution inside an edited Book).
            let parent_ref_id = row_str_ci(r, &["ParentReferenceID"]);
            if !parent_ref_id.is_empty()
                && let Some(parent_title) = ref_titles_by_id.get(&parent_ref_id)
            {
                set_mapped_field(&mut data, item_type, "publicationTitle", parent_title);
            }

            // SeriesTitle join.
            let series_id = row_str_ci(r, &["SeriesTitleID"]);
            if let Some(sname) = series_titles.get(&series_id) {
                set_mapped_field(&mut data, item_type, "series", sname);
            }

            // Publisher (from ReferencePublisher join or direct Publisher/PublisherID column).
            let direct_pub = row_str_ci(r, &["Publisher"]);
            let pub_id = row_str_ci(r, &["PublisherID"]);
            if let Some(pubs) = ref_publishers.get(&rid)
                && !pubs.is_empty()
            {
                set_mapped_field(&mut data, item_type, "publisher", &pubs.join("; "));
            } else if let Some(pname) = publishers.get(&pub_id) {
                set_mapped_field(&mut data, item_type, "publisher", pname);
            } else if !direct_pub.trim().is_empty() {
                set_mapped_field(&mut data, item_type, "publisher", &direct_pub);
            }

            // Creators ordered by Position/SortOrder.
            if let Some(mut links) = ref_creators.remove(&rid) {
                links.sort_by_key(|(role, pos, seq, _)| {
                    let role_rank = match *role {
                        "author" => 0,
                        "editor" => 1,
                        "translator" => 2,
                        _ => 3,
                    };
                    (role_rank, *pos, *seq)
                });
                let mut creators_json = Vec::new();
                for (role, _, _, pid) in links {
                    let Some(p) = persons.get(&pid) else {
                        continue;
                    };
                    let ct = creator_type_for(item_type, role, &["contributor", "author"]);
                    let mut cm = Map::new();
                    cm.insert("creatorType".to_owned(), Value::String(ct.to_owned()));
                    if !p.first_name.is_empty() && !p.last_name.is_empty() {
                        cm.insert("firstName".to_owned(), Value::String(p.first_name.clone()));
                        cm.insert("lastName".to_owned(), Value::String(p.last_name.clone()));
                    } else if !p.last_name.is_empty() {
                        cm.insert("name".to_owned(), Value::String(p.last_name.clone()));
                    } else if !p.full_name.is_empty() {
                        cm.insert("name".to_owned(), Value::String(p.full_name.clone()));
                    } else if !p.first_name.is_empty() {
                        cm.insert("name".to_owned(), Value::String(p.first_name.clone()));
                    } else {
                        continue;
                    }
                    creators_json.push(Value::Object(cm));
                }
                if !creators_json.is_empty() {
                    data.insert("creators".to_owned(), Value::Array(creators_json));
                }
            }

            // Tags from Keywords.
            let mut item_tag_count = 0usize;
            if let Some(kws) = ref_keywords.remove(&rid) {
                let mut seen = HashSet::new();
                let mut tvals = Vec::new();
                for kw in kws {
                    if seen.insert(kw.clone()) {
                        let mut tm = Map::new();
                        tm.insert("tag".to_owned(), Value::String(kw));
                        tvals.push(Value::Object(tm));
                    }
                }
                item_tag_count = tvals.len();
                if !tvals.is_empty() {
                    data.insert("tags".to_owned(), Value::Array(tvals));
                }
            }

            // Timestamps.
            if let Some(iso) = normalize_iso_timestamp(&row_str_ci(r, &["CreatedOn"])) {
                data.insert("dateAdded".to_owned(), Value::String(iso));
            }
            if let Some(iso) = normalize_iso_timestamp(&row_str_ci(r, &["ModifiedOn"])) {
                data.insert("dateModified".to_owned(), Value::String(iso));
            }

            // Relations (idempotency marker).
            if !rid.is_empty() {
                let mut rels = Map::new();
                rels.insert("citavi:referenceID".to_owned(), Value::String(rid.clone()));
                data.insert("relations".to_owned(), Value::Object(rels));
            }

            // Collections: root + categories + groups.
            let mut item_colls: Vec<String> = Vec::new();
            if let Some(rk) = &root_key {
                item_colls.push(rk.clone());
            }
            if let Some(cids) = ref_categories.get(&rid) {
                for cid in cids {
                    if let Some(ck) = cat_keys.get(cid) {
                        item_colls.push(ck.clone());
                    }
                }
            }
            if let Some(gids) = ref_groups.get(&rid) {
                for gid in gids {
                    if let Some(gk) = grp_keys.get(gid) {
                        item_colls.push(gk.clone());
                    }
                }
            }

            let item_key = insert_item_sql(target_db, has_items_lib, data, None, &item_colls)?;
            if !rid.is_empty() {
                existing_ids.insert(rid.clone());
            }
            created_keys.push(item_key.clone());
            report.created += 1;
            report.tags += item_tag_count;
            *report.items_by_type.entry(item_type.to_owned()).or_insert(0) += 1;

            // KnowledgeItems -> child notes.
            if let Some(kis) = ref_knowledge.remove(&rid) {
                for ki in kis {
                    let html = format_knowledge_item_html(
                        &ki.core_statement,
                        &ki.text,
                        &ki.quotation_type,
                        &ki.page_range,
                    );
                    if html.is_empty() {
                        continue;
                    }
                    let mut ndata = Map::new();
                    ndata.insert("itemType".to_owned(), Value::String("note".to_owned()));
                    ndata.insert("note".to_owned(), Value::String(html));
                    if !ki.core_statement.trim().is_empty() {
                        ndata.insert(
                            "title".to_owned(),
                            Value::String(ki.core_statement.trim().to_owned()),
                        );
                    }
                    if let Some(iso) = normalize_iso_timestamp(&ki.created_on) {
                        ndata.insert("dateAdded".to_owned(), Value::String(iso));
                    }
                    if let Some(iso) = normalize_iso_timestamp(&ki.modified_on) {
                        ndata.insert("dateModified".to_owned(), Value::String(iso));
                    }
                    insert_item_sql(target_db, has_items_lib, ndata, Some(&item_key), &[])?;
                    report.notes += 1;
                }
            }

            // Locations -> file & URL attachments.
            if let Some(locs) = ref_locations.remove(&rid) {
                for loc in locs {
                    // LocationType == 0 (LibraryAddress) with no URL and no file extension is a
                    // physical library call number, not an electronic attachment.
                    let is_physical_library = loc.location_type == "0"
                        && !is_http_url(&loc.address)
                        && !is_file_url(&loc.address)
                        && !loc.address.contains('.');
                    if is_physical_library {
                        continue;
                    }
                    if is_http_url(&loc.address) {
                        match add_url_attachment_sql(
                            target_db,
                            has_items_lib,
                            &item_key,
                            &loc.address,
                            &loc.title,
                        ) {
                            Ok(_) => report.attachments += 1,
                            Err(e) => report.warnings.push(format!("URL {}: {e}", loc.address)),
                        }
                        continue;
                    }
                    match attachments.resolve(&loc.address) {
                        Ok(Some(payload)) => {
                            let is_pdf = match &payload {
                                AttachmentPayload::FilePath { filename, .. }
                                | AttachmentPayload::Bytes { filename, .. } => {
                                    filename.to_ascii_lowercase().ends_with(".pdf")
                                }
                            };
                            match add_file_attachment_sql(
                                target_db,
                                &storage,
                                options.copy_files,
                                payload,
                                &item_key,
                                Some(&loc.title),
                            ) {
                                Ok(att_key) => {
                                    report.attachments += 1;
                                    if !loc.id.is_empty() {
                                        location_to_att_key.insert(loc.id.clone(), att_key.clone());
                                    }
                                    if is_pdf || !ref_primary_att_key.contains_key(&rid) {
                                        ref_primary_att_key.insert(rid.clone(), att_key);
                                    }
                                }
                                Err(e) => report
                                    .errors
                                    .push(format!("attachment {}: {e}", loc.address)),
                            }
                        }
                        Ok(None) => {
                            report.missing_files += 1;
                        }
                        Err(msg) => {
                            report.missing_files += 1;
                            report.warnings.push(msg);
                        }
                    }
                }
            }
        }

        // Insert Citavi PDF annotations linked to imported PDF attachments.
        progress("annotations", None, Some(citavi_annotations.len()), None);
        for (idx, ann) in citavi_annotations.into_iter().enumerate() {
            let att_key = if !ann.location_id.is_empty() {
                location_to_att_key.get(&ann.location_id).cloned()
            } else {
                None
            }
            .or_else(|| ref_primary_att_key.get(&ann.reference_id).cloned());

            let Some(attachment_key) = att_key else {
                continue;
            };

            let (page_index, rects) = parse_citavi_quads(&ann.quads, ann.page_index);
            let ann_type = if rects.is_empty() { "note" } else { "highlight" };
            let color = normalize_citavi_color(&ann.color);

            // Combine annotation comment with linked KnowledgeItem (if any).
            let mut comment_parts = Vec::new();
            if !ann.comment.trim().is_empty() {
                comment_parts.push(ann.comment.trim().to_owned());
            }
            if !ann.knowledge_item_id.is_empty()
                && let Some((cs, txt)) = knowledge_by_id.get(&ann.knowledge_item_id)
            {
                let ki_combined = match (cs.trim(), txt.trim()) {
                    ("", "") => String::new(),
                    (c, "") => c.to_owned(),
                    ("", t) => t.to_owned(),
                    (c, t) => format!("{c}\n{t}"),
                };
                if !ki_combined.is_empty() && !comment_parts.contains(&ki_combined) {
                    comment_parts.push(ki_combined);
                }
            }
            let comment = comment_parts.join("\n");

            let ann_key = generate_unique_key(target_db, "annotations")?;
            let date_mod =
                normalize_iso_timestamp(&ann.modified_on).unwrap_or_else(now_iso_utc);
            let mut pos = Map::new();
            pos.insert("pageIndex".to_owned(), Value::from(page_index));
            pos.insert(
                "rects".to_owned(),
                Value::Array(
                    rects
                        .iter()
                        .map(|r| Value::Array(r.iter().copied().map(Value::from).collect()))
                        .collect(),
                ),
            );

            let mut data = Map::new();
            data.insert("id".to_owned(), Value::String(ann_key.clone()));
            data.insert("type".to_owned(), Value::String(ann_type.to_owned()));
            data.insert("color".to_owned(), Value::String(color));
            data.insert(
                "sortIndex".to_owned(),
                Value::String(format!("{:05}|{:06}|00000", page_index, idx)),
            );
            data.insert("position".to_owned(), Value::Object(pos));
            if !ann.text.trim().is_empty() {
                data.insert("text".to_owned(), Value::String(ann.text.trim().to_owned()));
            }
            if !comment.is_empty() {
                data.insert("comment".to_owned(), Value::String(comment));
            }
            data.insert("tags".to_owned(), Value::Array(Vec::new()));
            data.insert(
                "pageLabel".to_owned(),
                Value::String((page_index + 1).to_string()),
            );
            data.insert("dateModified".to_owned(), Value::String(date_mod.clone()));
            if !ann.author.trim().is_empty() {
                data.insert(
                    "authorName".to_owned(),
                    Value::String(ann.author.trim().to_owned()),
                );
            }

            target_db.execute(
                "INSERT OR REPLACE INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)",
                &[
                    SqlValue::Text(ann_key),
                    SqlValue::Text(attachment_key),
                    SqlValue::Text(Value::Object(data).to_string()),
                    SqlValue::Text(date_mod),
                ],
            )?;
            report.annotations += 1;
        }

        Ok(())
    })();

    if let Err(e) = tx_res {
        let _ = target_db.rollback();
        if created_root
            && let Some(rk) = root_key.as_deref()
        {
            let _ = target_db.execute(
                "DELETE FROM collections WHERE key = ?",
                &[SqlValue::Text(rk.to_owned())],
            );
        }
        return Err(e);
    }
    target_db.commit()?;

    // Drop auto-created root collection if nothing was placed in it (e.g. all items skipped).
    if created_root
        && let Some(rk) = root_key.as_deref()
    {
        let used = target_db
            .query_rows(
                "SELECT (SELECT count(*) FROM collection_items WHERE collection_key = ?1)
                      + (SELECT count(*) FROM collections WHERE parent_key = ?1) AS n",
                &[SqlValue::Text(rk.to_owned())],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("n")))
            .unwrap_or(0);
        if used == 0 {
            let _ = target_db.execute(
                "DELETE FROM collections WHERE key = ?",
                &[SqlValue::Text(rk.to_owned())],
            );
            report.collection_key = None;
        }
    }

    let keys: Vec<&str> = created_keys.iter().map(String::as_str).collect();
    if !keys.is_empty()
        && let Err(e) = zn_search::search::fts::index_items(target_db, &keys)
    {
        report
            .warnings
            .push(format!("the search index could not be updated: {e}"));
    }

    Ok(report)
}

// ---------------------------------------------------------------- native entrypoints

#[cfg(not(target_arch = "wasm32"))]
fn is_zip_magic(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    magic == [0x50, 0x4b, 0x03, 0x04] || magic == [0x50, 0x4b, 0x05, 0x06]
}

#[cfg(not(target_arch = "wasm32"))]
fn find_citavi_db_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut ctv6 = Vec::new();
    let mut ctv5 = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".ctv6") {
            ctv6.push(path);
        } else if name.ends_with(".ctv5") {
            ctv5.push(path);
        }
    }
    ctv6.sort();
    ctv5.sort();
    ctv6.into_iter().next().or_else(|| ctv5.into_iter().next())
}

#[cfg(not(target_arch = "wasm32"))]
fn find_attachments_dir(project_dir: &Path, explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = explicit.filter(|s| !s.trim().is_empty()) {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    for name in ["Citavi Attachments", "citavi attachments", "Attachments"] {
        let cand = project_dir.join(name);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    // Case-insensitive scan for `Citavi Attachments` on case-sensitive Linux filesystems.
    if let Ok(entries) = std::fs::read_dir(project_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if lower == "citavi attachments" || lower == "attachments" {
                    return Some(entry.path());
                }
            }
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn find_citavi_db_in_zip(archive: &ZipArchive) -> Option<String> {
    let mut ctv6 = Vec::new();
    let mut ctv5 = Vec::new();
    for entry in archive.entries() {
        if entry.is_directory {
            continue;
        }
        let lower = entry.name.to_ascii_lowercase();
        if lower.ends_with(".ctv6") {
            ctv6.push(entry.name);
        } else if lower.ends_with(".ctv5") {
            ctv5.push(entry.name);
        }
    }
    ctv6.sort();
    ctv5.sort();
    ctv6.into_iter().next().or_else(|| ctv5.into_iter().next())
}

/// Imports a Citavi 5/6/7 project from:
/// - a `.ctv6` or `.ctv5` SQLite file (auto-detecting sibling `Citavi Attachments/`),
/// - a Citavi project folder containing `.ctv6`/`.ctv5` + `Citavi Attachments/`, or
/// - a `.ctv6bak` ZIP backup archive.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_citavi(
    target_db: &dyn SqlBackend,
    source_path: impl AsRef<Path>,
    options: &CitaviImportOptions,
) -> CoreResult<CitaviImportReport> {
    import_citavi_with_progress(target_db, source_path, options, None)
}

/// Same as [`import_citavi`] with an optional progress callback.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_citavi_with_progress(
    target_db: &dyn SqlBackend,
    source_path: impl AsRef<Path>,
    options: &CitaviImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<CitaviImportReport> {
    let source = source_path.as_ref();
    if !source.exists() {
        return Err(CoreError::http(
            404,
            format!("Citavi source not found: {}", source.display()),
        ));
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work_dir =
        std::env::temp_dir().join(format!("zn-citavi-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&work_dir).map_err(|e| CoreError::Io(e.to_string()))?;

    let db_file = options.target_db_file.as_deref();
    let profiles_dir = options.profiles_dir.as_deref();
    let cfg = zn_db::files::storage::read_config(db_file);
    let sv = storage_view(&cfg, db_file, profiles_dir);
    let own = own_storage_dir(db_file);
    let z_base = zn_db::files::storage::zotero_base_pref(profiles_dir);
    let fs = zn_db::files::storage::NativeFs;

    let outcome = (|| -> CoreResult<CitaviImportReport> {
        let lower_name = source
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        if source.is_file()
            && (lower_name.ends_with(".ctv6bak")
                || lower_name.ends_with(".ctv5bak")
                || lower_name.ends_with(".zip")
                || is_zip_magic(source))
        {
            if let Some(cb) = on_progress {
                cb(&ImportProgress {
                    phase: "extract".to_owned(),
                    done: None,
                    total: None,
                    message: Some("reading Citavi backup archive".to_owned()),
                });
            }
            let zip_bytes = std::fs::read(source).map_err(|e| CoreError::Io(e.to_string()))?;
            let limits = ZipLimits {
                max_entry_bytes: 256 * 1024 * 1024,
                max_total_uncompressed_bytes: 1024 * 1024 * 1024,
                max_entries: 50_000,
            };
            let archive = ZipArchive::from_bytes_with_limits(zip_bytes, limits)
                .map_err(|e| CoreError::InvalidInput(format!("invalid Citavi backup archive: {e}")))?;

            let db_entry = find_citavi_db_in_zip(&archive).ok_or_else(|| {
                CoreError::InvalidInput(
                    "Citavi backup archive does not contain a .ctv6 or .ctv5 database".to_owned(),
                )
            })?;
            let normalized_db_entry = normalize_zip_path(&db_entry)
                .map_err(|e| CoreError::InvalidInput(format!("unsafe database entry path: {e}")))?;
            let db_bytes = archive
                .read_bytes(&normalized_db_entry)
                .map_err(|e| CoreError::InvalidInput(format!("failed to extract Citavi database: {e}")))?;
            if db_bytes.len() < 16 || &db_bytes[..16] != b"SQLite format 3\0" {
                return Err(CoreError::InvalidInput(
                    "extracted Citavi entry is not a valid SQLite 3 database".to_owned(),
                ));
            }
            let extracted_db = work_dir.join("citavi.ctv6");
            std::fs::write(&extracted_db, &db_bytes)
                .map_err(|e| CoreError::Io(e.to_string()))?;

            let project_prefix = normalized_db_entry
                .rfind('/')
                .map(|idx| normalized_db_entry[..idx].to_owned());
            let zip_src = ZipAttachmentSource {
                archive: &archive,
                project_prefix,
            };
            let src_db = zn_db::db::rusqlite_backend::RusqliteBackend::open_readonly(
                &extracted_db.to_string_lossy(),
            )?;
            return import_citavi_backends(
                target_db,
                &src_db,
                &cfg,
                &sv,
                own.as_deref(),
                z_base.as_deref(),
                &fs,
                &zn_db::files::storage::copy_verified_sync,
                &zip_src,
                options,
                on_progress,
            );
        }

        // Project directory or direct `.ctv6`/`.ctv5` file.
        let (db_path, project_dir) = if source.is_dir() {
            let found = find_citavi_db_in_dir(source).ok_or_else(|| {
                CoreError::InvalidInput(format!(
                    "no .ctv6 or .ctv5 database found in {}",
                    source.display()
                ))
            })?;
            (found, source.to_path_buf())
        } else {
            let parent = source
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (source.to_path_buf(), parent)
        };

        // Copy SQLite file (+ WAL/SHM if present) into temp work_dir so we never lock/mutate user DB.
        let snap_db = work_dir.join("citavi.ctv6");
        let db_path_str = db_path.to_string_lossy().into_owned();
        let snap_db_str = snap_db.to_string_lossy().into_owned();
        for ext in ["", "-wal", "-shm"] {
            let from = format!("{db_path_str}{ext}");
            if Path::new(&from).exists() {
                let to = format!("{snap_db_str}{ext}");
                std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
            }
        }

        let att_dir = find_attachments_dir(&project_dir, options.attachments_dir.as_deref());
        let disk_src = DiskAttachmentSource {
            attachments_dir: att_dir,
            project_dir: Some(project_dir),
        };
        let src_db = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&snap_db_str)?;
        import_citavi_backends(
            target_db,
            &src_db,
            &cfg,
            &sv,
            own.as_deref(),
            z_base.as_deref(),
            &fs,
            &zn_db::files::storage::copy_verified_sync,
            &disk_src,
            options,
            on_progress,
        )
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    outcome
}

// ---------------------------------------------------------------- unit tests

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn build_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data, deflate) in entries {
            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            let crc = crc32fast::hash(data);
            let uncompressed_size = data.len() as u32;
            let (method, payload): (u16, Vec<u8>) = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            let compressed_size = payload.len() as u32;
            let flags: u16 = 1 << 11;

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&compressed_size.to_le_bytes());
            out.extend_from_slice(&uncompressed_size.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&compressed_size.to_le_bytes());
            cd.extend_from_slice(&uncompressed_size.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn build_citavi_fixture(project_dir: &Path) -> PathBuf {
        let att_dir = project_dir.join("Citavi Attachments");
        std::fs::create_dir_all(att_dir.join("sub")).unwrap();
        std::fs::write(att_dir.join("sub").join("trial.pdf"), b"%PDF-1.7 citavi trial").unwrap();
        std::fs::write(project_dir.join("secret.txt"), b"outside").unwrap();

        let db_path = project_dir.join("Research.ctv6");
        let db = RusqliteBackend::open_file(&db_path.to_string_lossy()).unwrap();
        db.execute_batch(
            "PRAGMA synchronous = OFF;
            BEGIN;
            CREATE TABLE Periodical (
                ID TEXT PRIMARY KEY,
                Name TEXT,
                Issn TEXT,
                StandardAbbreviation TEXT
            );
            CREATE TABLE Publisher (
                ID TEXT PRIMARY KEY,
                Name TEXT
            );
            CREATE TABLE Reference (
                ID TEXT PRIMARY KEY,
                ReferenceType TEXT,
                Title TEXT,
                Subtitle TEXT,
                ShortTitle TEXT,
                Year TEXT,
                Date TEXT,
                Volume TEXT,
                Number TEXT,
                PageRange TEXT,
                Doi TEXT,
                Isbn TEXT,
                Abstract TEXT,
                OnlineAddress TEXT,
                PlaceOfPublication TEXT,
                Edition TEXT,
                Language TEXT,
                CitationKey TEXT,
                PeriodicalID TEXT,
                ParentReferenceID TEXT,
                CreatedOn TEXT,
                ModifiedOn TEXT
            );
            CREATE TABLE ReferencePublisher (
                ReferenceID TEXT,
                PublisherID TEXT
            );
            CREATE TABLE Person (
                ID TEXT PRIMARY KEY,
                FirstName TEXT,
                MiddleName TEXT,
                LastName TEXT,
                Prefix TEXT
            );
            CREATE TABLE ReferenceAuthor (
                ReferenceID TEXT,
                PersonID TEXT,
                Position INTEGER
            );
            CREATE TABLE ReferenceEditor (
                ReferenceID TEXT,
                PersonID TEXT,
                Position INTEGER
            );
            CREATE TABLE ReferenceCollaborator (
                ReferenceID TEXT,
                PersonID TEXT,
                SortOrder INTEGER
            );
            CREATE TABLE Category (
                ID TEXT PRIMARY KEY,
                ParentID TEXT,
                Name TEXT
            );
            CREATE TABLE ReferenceCategory (
                ReferenceID TEXT,
                CategoryID TEXT
            );
            CREATE TABLE \"Group\" (
                ID TEXT PRIMARY KEY,
                Name TEXT
            );
            CREATE TABLE ReferenceGroup (
                ReferenceID TEXT,
                GroupID TEXT
            );
            CREATE TABLE Keyword (
                ID TEXT PRIMARY KEY,
                Name TEXT
            );
            CREATE TABLE ReferenceKeyword (
                ReferenceID TEXT,
                KeywordID TEXT
            );
            CREATE TABLE Location (
                ID TEXT PRIMARY KEY,
                ReferenceID TEXT,
                Address TEXT,
                LocationType INTEGER,
                Title TEXT
            );
            CREATE TABLE KnowledgeItem (
                ID TEXT PRIMARY KEY,
                ReferenceID TEXT,
                CoreStatement TEXT,
                Text TEXT,
                QuotationType INTEGER,
                PageRange TEXT,
                CreatedOn TEXT,
                ModifiedOn TEXT
            );
            CREATE TABLE Annotation (
                ID TEXT PRIMARY KEY,
                LocationID TEXT,
                ReferenceID TEXT,
                KnowledgeItemID TEXT,
                Quads TEXT,
                OriginalColor TEXT,
                PageIndex INTEGER,
                Text TEXT,
                Comment TEXT,
                CreatedBy TEXT,
                ModifiedOn TEXT
            );

            INSERT INTO Periodical VALUES ('per-1', 'New England Journal of Medicine', '0028-4793', 'N Engl J Med');
            INSERT INTO Publisher VALUES ('pub-1', 'Oxford University Press');

            INSERT INTO Reference VALUES (
                'ref-1', 'JournalArticle', 'Randomised Trial of Zinc', 'Five-Year Outcomes', 'Zinc Trial',
                '2023', '2023-06-15', '388', '24', '<PageRange><OriginalString>2210-2222</OriginalString></PageRange>',
                '10.1056/NEJMoa2300001', NULL, 'A multicentre trial.', 'https://example.org/trial',
                'Boston', NULL, 'en', 'smith2023zinc', 'per-1', NULL, '2024-01-10 09:00:00', '2024-01-12 10:00:00'
            );
            INSERT INTO Reference VALUES (
                'ref-2', 'Book', 'Clinical Epidemiology', NULL, NULL,
                '2021', NULL, NULL, NULL, NULL,
                NULL, '9780198765432', 'Comprehensive handbook.', NULL,
                'Oxford', '3rd', 'en', 'doe2021epi', NULL, NULL, '2024-01-11 09:00:00', '2024-01-11 09:00:00'
            );
            INSERT INTO Reference VALUES (
                'ref-3', 'Contribution', 'Confounding and Bias', NULL, NULL,
                '2021', NULL, NULL, NULL, '45-70',
                NULL, NULL, NULL, NULL,
                'Oxford', NULL, 'en', 'patel2021bias', NULL, 'ref-2', '2024-01-11 09:30:00', '2024-01-11 09:30:00'
            );

            INSERT INTO ReferencePublisher VALUES ('ref-2', 'pub-1'), ('ref-3', 'pub-1');

            INSERT INTO Person VALUES
                ('p-1', 'Alice', 'M.', 'Smith', NULL),
                ('p-2', 'Bob', NULL, 'Jones', 'van'),
                ('p-3', 'Cara', NULL, 'Doe', NULL),
                ('p-4', 'Dev', NULL, 'Patel', NULL),
                ('p-5', NULL, NULL, 'WHO Working Group', NULL);

            INSERT INTO ReferenceAuthor VALUES
                ('ref-1', 'p-2', 2),
                ('ref-1', 'p-1', 1),
                ('ref-3', 'p-4', 1);
            INSERT INTO ReferenceEditor VALUES ('ref-2', 'p-3', 1);
            INSERT INTO ReferenceCollaborator VALUES ('ref-1', 'p-5', 1);

            INSERT INTO Category VALUES
                ('cat-root', NULL, 'Clinical Trials'),
                ('cat-child', 'cat-root', 'Phase III');
            INSERT INTO ReferenceCategory VALUES ('ref-1', 'cat-child'), ('ref-2', 'cat-root');

            INSERT INTO \"Group\" VALUES ('grp-1', 'To Read');
            INSERT INTO ReferenceGroup VALUES ('ref-1', 'grp-1');

            INSERT INTO Keyword VALUES ('kw-1', 'RCT'), ('kw-2', 'Cardiology');
            INSERT INTO ReferenceKeyword VALUES ('ref-1', 'kw-1'), ('ref-1', 'kw-2');

            INSERT INTO Location VALUES
                ('loc-1', 'ref-1', '{\"UriString\":\"sub/trial.pdf\"}', 1, 'Main PDF'),
                ('loc-2', 'ref-1', 'https://example.org/supplement', 1, 'Supplement'),
                ('loc-evil', 'ref-1', '../secret.txt', 1, 'Traversal Attempt');

            INSERT INTO KnowledgeItem VALUES
                ('ki-1', 'ref-1', 'Primary endpoint met', 'Mortality fell by 18% at 5 years.', 0, '2215', '2024-01-10 10:00:00', '2024-01-10 10:00:00');

            INSERT INTO Annotation VALUES (
                'ann-1', 'loc-1', 'ref-1', 'ki-1',
                '[{\"PageIndex\":2,\"X1\":72.5,\"Y1\":600.0,\"X2\":310.0,\"Y2\":618.0}]',
                '#FFFFD400', 2, 'Mortality fell significantly', 'Key finding', 'Alice', '2024-01-12 11:00:00'
            );
            COMMIT;",
        )
        .unwrap();
        db_path
    }

    #[test]
    fn import_citavi_project_folder_and_dry_run_and_idempotency() {
        let tmp = TempDir::new("zn-citavi-dir");
        let project_dir = tmp.0.join("Project");
        std::fs::create_dir_all(&project_dir).unwrap();
        let _ctv6 = build_citavi_fixture(&project_dir);

        let target_db_file = tmp.0.join("zinc.sqlite").to_string_lossy().into_owned();
        let target_db = RusqliteBackend::open_library(&target_db_file).unwrap();

        // 1. Dry run reports full counts without modifying DB.
        let dry_report = import_citavi(
            &target_db,
            &project_dir,
            &CitaviImportOptions {
                dry_run: true,
                target_db_file: Some(target_db_file.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry_report.dry_run);
        assert_eq!(dry_report.format, "citavi");
        assert_eq!(dry_report.created, 3);
        assert_eq!(dry_report.collections, 3); // 2 categories + 1 group
        assert_eq!(dry_report.tags, 2);
        assert_eq!(dry_report.notes, 1);
        assert_eq!(dry_report.attachments, 2); // PDF + URL
        assert_eq!(dry_report.annotations, 1);
        assert_eq!(dry_report.missing_files, 1); // rejected `../secret.txt`
        assert!(dry_report.warnings.iter().any(|w| w.contains("unsafe attachment path")));
        assert!(
            target_db
                .query_rows("SELECT * FROM items", &[])
                .unwrap()
                .is_empty()
        );

        // 2. Real import with progress callback.
        let phases = std::cell::RefCell::new(Vec::new());
        let report = import_citavi_with_progress(
            &target_db,
            &project_dir,
            &CitaviImportOptions {
                copy_files: true,
                target_db_file: Some(target_db_file.clone()),
                collection_name: Some(Some("Citavi Import".to_owned())),
                ..Default::default()
            },
            Some(&|p| phases.borrow_mut().push(p.phase.clone())),
        )
        .unwrap();
        let phases = phases.into_inner();

        assert!(!report.dry_run);
        assert_eq!(report.created, 3);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.collections, 3);
        assert_eq!(report.tags, 2);
        assert_eq!(report.notes, 1);
        assert_eq!(report.attachments, 2);
        assert_eq!(report.annotations, 1);
        assert_eq!(report.missing_files, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.items_by_type.get("journalArticle"), Some(&1));
        assert_eq!(report.items_by_type.get("book"), Some(&1));
        assert_eq!(report.items_by_type.get("bookSection"), Some(&1));
        assert!(phases.contains(&"read".to_owned()));
        assert!(phases.contains(&"items".to_owned()));
        assert!(phases.contains(&"annotations".to_owned()));

        // Verify JournalArticle fields, author ordering, tags, collections.
        let rows = target_db
            .query_rows(
                "SELECT key, data FROM items WHERE title = 'Randomised Trial of Zinc: Five-Year Outcomes'",
                &[],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        let ref1_key = rows[0].get_str("key").unwrap().to_owned();
        let ref1: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
        assert_eq!(ref1["itemType"], "journalArticle");
        assert_eq!(ref1["publicationTitle"], "New England Journal of Medicine");
        assert_eq!(ref1["ISSN"], "0028-4793");
        assert_eq!(ref1["pages"], "2210-2222");
        assert_eq!(ref1["volume"], "388");
        assert_eq!(ref1["issue"], "24");
        assert_eq!(ref1["DOI"], "10.1056/NEJMoa2300001");
        assert_eq!(ref1["citationKey"], "smith2023zinc");
        let creators = ref1["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 3);
        assert_eq!(creators[0]["lastName"], "Smith");
        assert_eq!(creators[0]["firstName"], "Alice M.");
        assert_eq!(creators[1]["lastName"], "van Jones");
        assert_eq!(creators[2]["name"], "WHO Working Group");

        // Verify Contribution inherited parent Book title as bookTitle.
        let contrib_rows = target_db
            .query_rows(
                "SELECT data FROM items WHERE title = 'Confounding and Bias'",
                &[],
            )
            .unwrap();
        let contrib: Value =
            serde_json::from_str(contrib_rows[0].get_str("data").unwrap()).unwrap();
        assert_eq!(contrib["itemType"], "bookSection");
        assert_eq!(contrib["bookTitle"], "Clinical Epidemiology");
        assert_eq!(contrib["publisher"], "Oxford University Press");

        // Verify nested Category hierarchy (`Citavi Import` -> `Clinical Trials` -> `Phase III`) + Group (`To Read`).
        let child_cat = target_db
            .query_rows(
                "SELECT c.name AS child, p.name AS parent FROM collections c JOIN collections p ON p.key = c.parent_key WHERE c.name = 'Phase III'",
                &[],
            )
            .unwrap();
        assert_eq!(child_cat.len(), 1);
        assert_eq!(child_cat[0].get_str("parent"), Some("Clinical Trials"));

        // Verify KnowledgeItem imported as child note.
        let notes = target_db
            .query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
                &[SqlValue::Text(ref1_key.clone())],
            )
            .unwrap();
        assert_eq!(notes.len(), 1);
        let note_data: Value = serde_json::from_str(notes[0].get_str("data").unwrap()).unwrap();
        let note_html = note_data["note"].as_str().unwrap();
        assert!(note_html.contains("Primary endpoint met"));
        assert!(note_html.contains("Mortality fell by 18%"));
        assert!(note_html.contains("p. 2215"));

        // Verify PDF attachment copied into storage & annotation linked to it.
        let pdf_atts = target_db
            .query_rows(
                "SELECT a.item_key, a.link_mode, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ? AND a.link_mode = 'imported_file'",
                &[SqlValue::Text(ref1_key.clone())],
            )
            .unwrap();
        assert_eq!(pdf_atts.len(), 1);
        let pdf_key = pdf_atts[0].get_str("item_key").unwrap().to_owned();
        let copied_path = pdf_atts[0].get_str("path").unwrap();
        assert!(Path::new(copied_path).exists());
        assert_eq!(std::fs::read(copied_path).unwrap(), b"%PDF-1.7 citavi trial");

        let anns = target_db
            .query_rows(
                "SELECT data FROM annotations WHERE attachment_key = ?",
                &[SqlValue::Text(pdf_key)],
            )
            .unwrap();
        assert_eq!(anns.len(), 1);
        let ann: Value = serde_json::from_str(anns[0].get_str("data").unwrap()).unwrap();
        assert_eq!(ann["type"], "highlight");
        assert_eq!(ann["color"], "#ffd400");
        assert_eq!(ann["position"]["pageIndex"], 2);
        assert_eq!(ann["position"]["rects"][0][0], 72.5);
        assert_eq!(ann["text"], "Mortality fell significantly");
        assert!(ann["comment"].as_str().unwrap().contains("Key finding"));
        assert!(ann["comment"].as_str().unwrap().contains("Primary endpoint met"));

        // Verify FTS search works immediately.
        let hits = target_db
            .query_rows(
                "SELECT count(*) AS c FROM search WHERE search MATCH 'Randomised'",
                &[],
            )
            .unwrap()[0]
            .get_i64("c")
            .unwrap();
        assert_eq!(hits, 1);

        // 3. Re-import is idempotent (skips existing references).
        let reimport = import_citavi(
            &target_db,
            &project_dir,
            &CitaviImportOptions {
                target_db_file: Some(target_db_file),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reimport.created, 0);
        assert_eq!(reimport.skipped, 3);
    }

    #[test]
    fn import_citavi_ctv6bak_zip_backup() {
        let tmp = TempDir::new("zn-citavi-bak");
        let project_dir = tmp.0.join("SrcProject");
        std::fs::create_dir_all(&project_dir).unwrap();
        let ctv6_path = build_citavi_fixture(&project_dir);
        let db_bytes = std::fs::read(&ctv6_path).unwrap();
        let pdf_bytes = b"%PDF-1.7 citavi backup archive";

        let zip_bytes = build_zip(&[
            ("Research/Research.ctv6", &db_bytes, true),
            ("Research/Citavi Attachments/sub/trial.pdf", pdf_bytes, false),
        ]);
        let bak_path = tmp.0.join("Research.ctv6bak");
        std::fs::write(&bak_path, &zip_bytes).unwrap();

        let target_db_file = tmp.0.join("zinc_bak.sqlite").to_string_lossy().into_owned();
        let target_db = RusqliteBackend::open_library(&target_db_file).unwrap();

        // Even with copy_files = false, .ctv6bak attachments must be copied to Zinc storage.
        let report = import_citavi(
            &target_db,
            &bak_path,
            &CitaviImportOptions {
                copy_files: false,
                target_db_file: Some(target_db_file),
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(report.created, 3);
        assert_eq!(report.attachments, 2);
        assert_eq!(report.annotations, 1);
        assert_eq!(report.notes, 1);
        assert_eq!(report.missing_files, 1); // rejected `../secret.txt`
        assert!(report.errors.is_empty());

        let att_rows = target_db
            .query_rows(
                "SELECT link_mode, path FROM attachments WHERE link_mode = 'imported_file'",
                &[],
            )
            .unwrap();
        assert_eq!(att_rows.len(), 1);
        let stored_path = att_rows[0].get_str("path").unwrap();
        assert!(Path::new(stored_path).exists());
        assert_eq!(std::fs::read(stored_path).unwrap(), pdf_bytes);
    }

    #[test]
    fn citavi_helpers_parse_types_pages_quads_colors_and_block_traversal() {
        assert_eq!(map_citavi_reference_type("JournalArticle"), "journalArticle");
        assert_eq!(map_citavi_reference_type("Contribution"), "bookSection");
        assert_eq!(map_citavi_reference_type("InternetDocument"), "webpage");
        assert_eq!(map_citavi_reference_type("ConferencePaper"), "conferencePaper");
        assert_eq!(map_citavi_reference_type("NewspaperArticle"), "newspaperArticle");
        assert_eq!(map_citavi_reference_type("UnknownType"), "document");

        assert_eq!(
            parse_citavi_page_range("<PageRange><sp>10</sp><ep>25</ep></PageRange>"),
            "10-25"
        );
        assert_eq!(parse_citavi_page_range("12-19"), "12-19");

        assert_eq!(normalize_citavi_color("#FF5FB236"), "#5fb236");
        assert_eq!(normalize_citavi_color("Blue"), "#2ea8e5");
        assert_eq!(normalize_citavi_color("-256"), "#ffff00");

        let (pg, rects) = parse_citavi_quads("1;10.0;20.0;100.0;40.0|1;10.0;50.0;100.0;70.0", 0);
        assert_eq!(pg, 1);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0], [10.0, 20.0, 100.0, 40.0]);

        assert!(sanitize_relative_subpath("../etc/passwd").is_none());
        assert!(sanitize_relative_subpath("sub/../../escape.pdf").is_none());
        assert!(sanitize_relative_subpath("/abs/path.pdf").is_none());
        assert!(sanitize_relative_subpath("C:\\evil\\file.pdf").is_none());
        assert!(sanitize_relative_subpath("ok\0.pdf").is_none());
        assert_eq!(
            sanitize_relative_subpath("sub\\paper.pdf").as_deref(),
            Some("sub/paper.pdf")
        );
    }

    #[test]
    fn import_citavi_entity_link_linked_file_and_error_cases() {
        let tmp = TempDir::new("zn-citavi-v5");
        let att_dir = tmp.0.join("Citavi Attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("notes.pdf"), b"%PDF-1.4 citavi5").unwrap();

        let ctv5_path = tmp.0.join("Legacy.ctv5");
        let db = RusqliteBackend::open_file(&ctv5_path.to_string_lossy()).unwrap();
        db.execute_batch(
            "CREATE TABLE Reference (ID TEXT PRIMARY KEY, ReferenceType TEXT, Title TEXT, Year TEXT, Publisher TEXT);
             CREATE TABLE Location (ID TEXT PRIMARY KEY, ReferenceID TEXT, Address TEXT);
             CREATE TABLE KnowledgeItem (ID TEXT PRIMARY KEY, ReferenceID TEXT, CoreStatement TEXT, Text TEXT);
             CREATE TABLE EntityLink (SourceID TEXT, TargetID TEXT, Indication TEXT);
             CREATE TABLE Annotation (ID TEXT PRIMARY KEY, LocationID TEXT, Quads TEXT, Color TEXT, PageNumber INTEGER);
             INSERT INTO Reference VALUES ('r1', 'Thesis', 'Rust Memory Models', '2020', 'ETH Zurich');
             INSERT INTO Location VALUES ('l1', 'r1', '<AddressInfo><UriString>notes.pdf</UriString></AddressInfo>');
             INSERT INTO KnowledgeItem VALUES ('k1', 'r1', 'Linked Core', 'Linked explanation');
             INSERT INTO EntityLink VALUES ('k1', 'a1', 'PdfKnowledgeItem');
             INSERT INTO Annotation VALUES ('a1', 'l1', '[[10,20,200,35]]', 'Green', 3);",
        )
        .unwrap();

        let target_db = RusqliteBackend::open_library(":memory:").unwrap();

        // Missing source returns 404.
        let err404 = import_citavi(&target_db, tmp.0.join("nope.ctv6"), &CitaviImportOptions::default())
            .unwrap_err();
        assert!(matches!(err404, CoreError::Http { status: 404, .. }));

        // Direct `.ctv5` file with copy_files = false creates a linked_file attachment and links
        // Annotation <-> KnowledgeItem via EntityLink even when Annotation lacks KnowledgeItemID.
        let report = import_citavi(
            &target_db,
            &ctv5_path,
            &CitaviImportOptions {
                copy_files: false,
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.created, 1);
        assert_eq!(report.items_by_type.get("thesis"), Some(&1));
        assert_eq!(report.attachments, 1);
        assert_eq!(report.annotations, 1);
        assert!(report.errors.is_empty());

        let att = target_db
            .query_rows("SELECT link_mode, path FROM attachments", &[])
            .unwrap();
        assert_eq!(att[0].get_str("link_mode"), Some("linked_file"));
        assert!(att[0].get_str("path").unwrap().ends_with("notes.pdf"));

        let ann_row = target_db
            .query_rows("SELECT data FROM annotations", &[])
            .unwrap();
        let ann: Value = serde_json::from_str(ann_row[0].get_str("data").unwrap()).unwrap();
        assert_eq!(ann["color"], "#5fb236");
        assert_eq!(ann["position"]["pageIndex"], 2); // 1-based PageNumber 3 -> 0-based 2
        assert!(ann["comment"].as_str().unwrap().contains("Linked Core"));
    }
}
