// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native pure-Rust Papers 3 (`.papers3` bundle & `Database.papersdb`) CoreData SQLite importer.
//!
//! All CoreData schema introspection, date/type/bounds parsing, path-traversal validation, and
//! `SqlBackend`-based import logic compile on both native targets and `wasm32-unknown-unknown`.
//! Filesystem & `RusqliteBackend` entrypoints are gated behind `#[cfg(not(target_arch = "wasm32"))]`.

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
    safe_filename, secs_to_iso_utc, storage_target_for_with, stored_form_for_new_link,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{own_storage_dir, storage_view};

use crate::import::zotero::ImportProgress;

/// Seconds between Unix epoch (`1970-01-01T00:00:00Z`) and Apple CoreData epoch (`2001-01-01T00:00:00Z`).
pub const COREDATA_EPOCH_OFFSET_SECS: i64 = 978_307_200;

const DEFAULT_HIGHLIGHT_COLOR: &str = "#ffd400";

fn default_true() -> bool {
    true
}

/// Options controlling a Papers 3 (`.papers3` / `Database.papersdb`) import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Papers3ImportOptions {
    /// When `true` (default), copy local PDFs/files from `Files/` into Zinc's storage directory.
    /// When `false`, create `linked_file` attachments pointing directly at `<Library>.papers3/Files/...`.
    #[serde(default = "default_true")]
    pub copy_files: bool,
    /// When `true`, parse the Papers 3 database and compute report counts without modifying
    /// `target_db` or copying any files.
    #[serde(default)]
    pub dry_run: bool,
    /// Optional path to the target Zinc library SQLite file (used to locate sibling `storage/`
    /// and `files.json` configuration).
    #[serde(default)]
    pub target_db_file: Option<String>,
    /// Optional root collection name:
    /// - `None`: create `"Imported Papers 3 <YYYY-MM-DD>"`
    /// - `Some(None)`: import collections at top level (no wrapper collection)
    /// - `Some(Some(name))`: wrap imported items and collections under `name`
    #[serde(default)]
    pub collection_name: Option<Option<String>>,
    /// Existing Zinc collection key to import into (takes precedence over `collection_name`).
    #[serde(default)]
    pub collection_key: Option<String>,
    /// Explicit override for the `<Library>.papers3/Files/` directory.
    #[serde(default)]
    pub files_dir: Option<String>,
    /// Optional Zotero profiles directory for resolving custom storage / base attachment prefs.
    #[serde(default)]
    pub profiles_dir: Option<String>,
}

impl Default for Papers3ImportOptions {
    fn default() -> Self {
        Self {
            copy_files: true,
            dry_run: false,
            target_db_file: None,
            collection_name: None,
            collection_key: None,
            files_dir: None,
            profiles_dir: None,
        }
    }
}

/// Summary report returned by [`import_papers3`] and [`import_papers3_backends`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Papers3ImportReport {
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

// ---------------------------------------------------------------- dynamic CoreData introspection

struct CoreDataCatalog {
    tables: HashMap<String, String>,
    columns: HashMap<String, HashSet<String>>,
}

impl CoreDataCatalog {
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
        Some(SqlValue::Real(f)) => *f != 0.0,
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

// ---------------------------------------------------------------- Papers 3 mapping & parsing

/// Maps Papers 3 `ZTYPE` / `ZSUBTYPE` (integer CoreData enums or text labels) to a canonical
/// Zinc `itemType`.
pub fn map_papers3_type(
    ztype: Option<&SqlValue>,
    zsubtype: Option<&SqlValue>,
    has_bundle: bool,
) -> &'static str {
    // Handle text type names if present in simplified/exported databases.
    for val in [zsubtype, ztype].into_iter().flatten() {
        if let SqlValue::Text(s) = val
            && let Some(mapped) = map_papers3_type_str(s)
        {
            return mapped;
        }
    }

    let t = ztype.and_then(sql_val_to_i64);
    let st = zsubtype.and_then(sql_val_to_i64);

    // Check Papers 3 canonical 100-based subtype codes first (most specific).
    if let Some(sub) = st {
        match sub {
            400 | 404 | 405 | 406 => return "journalArticle",
            401 => return "magazineArticle",
            402 => return "newspaperArticle",
            403 => return "conferencePaper",
            407 => return "letter",
            410 => return "preprint",
            1 | 201 => return "bookSection",
            3 | 702 => return "thesis",
            4 | 204 => return "conferencePaper",
            500 => return "film",
            501 => return "artwork",
            502 => return "audioRecording",
            503 => return "tvBroadcast",
            600 => return "patent",
            601 => return "case",
            602 => return "statute",
            603 => return "bill",
            700 | 703 => return "report",
            701 => return "manuscript",
            704 => return "standard",
            800 => return "webpage",
            801 => return "blogPost",
            802 => return "computerProgram",
            803 => return "dataset",
            900 => return "encyclopediaArticle",
            901 => return "dictionaryEntry",
            _ => {}
        }
    }

    match t {
        Some(400) => "journalArticle",
        Some(0) => {
            if has_bundle && st == Some(1) {
                "bookSection"
            } else {
                "book"
            }
        }
        Some(1) => "bookSection",
        Some(2) => "journalArticle",
        Some(3) => "conferencePaper",
        Some(4) => "thesis",
        Some(5) => "report",
        Some(6) => "webpage",
        Some(7) => "patent",
        Some(8) => "newspaperArticle",
        Some(9) => "magazineArticle",
        Some(10) => "preprint",
        Some(11) => "computerProgram",
        Some(12) => "manuscript",
        Some(200) => "book",
        Some(500) => "film",
        Some(600) => "patent",
        Some(700) => "report",
        Some(800) => "webpage",
        Some(900) => "encyclopediaArticle",
        _ => {
            if has_bundle {
                "journalArticle"
            } else {
                "document"
            }
        }
    }
}

fn sql_val_to_i64(v: &SqlValue) -> Option<i64> {
    match v {
        SqlValue::Integer(i) => Some(*i),
        SqlValue::Real(f) if f.is_finite() => Some(*f as i64),
        SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn map_papers3_type_str(raw: &str) -> Option<&'static str> {
    let norm: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    Some(match norm.as_str() {
        "article" | "journalarticle" | "paper" => "journalArticle",
        "book" | "monograph" | "editedbook" => "book",
        "bookchapter" | "booksection" | "chapter" | "inbook" | "incollection" => "bookSection",
        "conferencepaper" | "proceedingspaper" | "inproceedings" | "conference" => {
            "conferencePaper"
        }
        "thesis" | "dissertation" | "phdthesis" | "mastersthesis" => "thesis",
        "report" | "techreport" | "technicalreport" | "workingpaper" => "report",
        "webpage" | "website" | "web" => "webpage",
        "blogpost" => "blogPost",
        "newspaperarticle" | "newspaper" => "newspaperArticle",
        "magazinearticle" | "magazine" => "magazineArticle",
        "patent" => "patent",
        "preprint" => "preprint",
        "manuscript" | "unpublished" => "manuscript",
        "computerprogram" | "software" => "computerProgram",
        "dataset" => "dataset",
        "film" | "movie" => "film",
        "case" => "case",
        "statute" => "statute",
        "bill" => "bill",
        "letter" => "letter",
        "standard" => "standard",
        "encyclopediaarticle" => "encyclopediaArticle",
        "dictionaryentry" => "dictionaryEntry",
        _ => return None,
    })
}

/// Parses a Papers 3 `ZPUBLICATIONDATE` value, supporting:
/// - Apple CoreData timestamps (seconds since `2001-01-01T00:00:00Z`),
/// - Papers 3 `MTDate` strings (`99YYYYMMDD...`),
/// - plain 4-digit year integers or strings (`2021`), and
/// - ISO/free-form date strings (`"2021-05-14"`).
pub fn parse_papers3_date(val: Option<&SqlValue>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    match v {
        SqlValue::Null | SqlValue::Blob(_) => String::new(),
        SqlValue::Integer(n) => {
            if (1000..=2999).contains(n) {
                n.to_string()
            } else {
                let iso = secs_to_iso_utc(n.saturating_add(COREDATA_EPOCH_OFFSET_SECS));
                iso.get(..10).unwrap_or(&iso).to_owned()
            }
        }
        SqlValue::Real(f) if f.is_finite() => {
            if f.fract() == 0.0 && *f >= 1000.0 && *f <= 2999.0 {
                (*f as i64).to_string()
            } else {
                let unix_secs = (*f as i64).saturating_add(COREDATA_EPOCH_OFFSET_SECS);
                let iso = secs_to_iso_utc(unix_secs);
                iso.get(..10).unwrap_or(&iso).to_owned()
            }
        }
        SqlValue::Real(_) => String::new(),
        SqlValue::Text(s) => parse_papers3_date_str(s),
    }
}

fn parse_papers3_date_str(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    // Papers 3 MTDate encoding: `99YYYYMMDD...` (e.g. `9920200315120000000000222000`).
    let b = t.as_bytes();
    if b.len() >= 10 && &b[0..2] == b"99" && b[2..6].iter().all(u8::is_ascii_digit) {
        let year = &t[2..6];
        let month = if b.len() >= 8 && b[6..8].iter().all(u8::is_ascii_digit) {
            let m = &t[6..8];
            if m != "00" && m <= "12" { Some(m) } else { None }
        } else {
            None
        };
        let day = if month.is_some() && b.len() >= 10 && b[8..10].iter().all(u8::is_ascii_digit) {
            let d = &t[8..10];
            if d != "00" && d <= "31" { Some(d) } else { None }
        } else {
            None
        };
        return match (month, day) {
            (Some(m), Some(d)) => format!("{year}-{m}-{d}"),
            (Some(m), None) => format!("{year}-{m}"),
            _ => year.to_owned(),
        };
    }
    // Numeric CoreData timestamp serialized as string.
    if let Ok(f) = t.parse::<f64>()
        && f.is_finite()
    {
        if f.fract() == 0.0 && (1000.0..=2999.0).contains(&f) {
            return (f as i64).to_string();
        }
        // Only treat large numbers as CoreData timestamps (avoid misreading small numbers).
        if f.abs() >= 10_000.0 {
            let unix_secs = (f as i64).saturating_add(COREDATA_EPOCH_OFFSET_SECS);
            let iso = secs_to_iso_utc(unix_secs);
            return iso.get(..10).unwrap_or(&iso).to_owned();
        }
    }
    t.to_owned()
}

fn coredata_timestamp_to_iso(val: Option<&SqlValue>) -> Option<String> {
    match val? {
        SqlValue::Integer(n) => Some(secs_to_iso_utc(n.saturating_add(COREDATA_EPOCH_OFFSET_SECS))),
        SqlValue::Real(f) if f.is_finite() => {
            Some(secs_to_iso_utc((*f as i64).saturating_add(COREDATA_EPOCH_OFFSET_SECS)))
        }
        SqlValue::Text(s) => {
            let t = s.trim();
            if let Ok(f) = t.parse::<f64>()
                && f.is_finite()
            {
                return Some(secs_to_iso_utc(
                    (f as i64).saturating_add(COREDATA_EPOCH_OFFSET_SECS),
                ));
            }
            let b = t.as_bytes();
            if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' {
                let mut iso = t.replace(' ', "T");
                if iso.len() == 10 {
                    iso.push_str("T00:00:00Z");
                } else if !iso.ends_with('Z') && !iso.contains('+') {
                    iso.push('Z');
                }
                return Some(iso);
            }
            None
        }
        _ => None,
    }
}

/// Validates and normalizes a relative path inside `<Library>.papers3/Files/`, blocking path
/// traversal (`..`), absolute paths, Windows drive prefixes, and NUL bytes.
pub fn sanitize_papers3_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let unified = trimmed.replace('\\', "/");
    let bytes = unified.as_bytes();
    if unified.starts_with('/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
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

fn normalize_papers3_color(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return DEFAULT_HIGHLIGHT_COLOR.to_owned();
    }
    if let Some(hex) = t.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", hex.to_ascii_lowercase());
        }
        if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", hex[..6].to_ascii_lowercase());
        }
    }
    // Papers 3 integer color palette codes (0=yellow, 1=red, 2=green, 3=blue, 4=purple, 5=orange)
    match t.to_ascii_lowercase().as_str() {
        "0" | "yellow" => "#ffd400".to_owned(),
        "1" | "red" | "pink" => "#ff6666".to_owned(),
        "2" | "green" => "#5fb236".to_owned(),
        "3" | "blue" => "#2ea8e5".to_owned(),
        "4" | "purple" | "violet" => "#a28ae5".to_owned(),
        "5" | "orange" => "#f19837".to_owned(),
        "6" | "gray" | "grey" => "#aaaaaa".to_owned(),
        _ => DEFAULT_HIGHLIGHT_COLOR.to_owned(),
    }
}

fn map_papers3_annotation_type(raw: &str, has_rects: bool) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "highlight" | "0" | "1" => {
            if has_rects {
                "highlight"
            } else {
                "note"
            }
        }
        "underline" | "2" => {
            if has_rects {
                "underline"
            } else {
                "note"
            }
        }
        "note" | "sticky" | "stickynote" | "text" | "3" => "note",
        "strikethrough" | "strikeout" | "4" => {
            if has_rects {
                "highlight"
            } else {
                "note"
            }
        }
        _ => {
            if has_rects {
                "highlight"
            } else {
                "note"
            }
        }
    }
}

/// Parses Papers 3 `ZANNOTATION` bounds/rects from JSON (`[[x1,y1,x2,y2]]` or `{x,y,width,height}`),
/// Cocoa `NSStringFromRect` (`{{x, y}, {w, h}}`), or comma/semicolon-separated numbers.
pub fn parse_papers3_bounds(raw: &str) -> Vec<[f64; 4]> {
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    let mut rects = Vec::new();
    if let Ok(val) = serde_json::from_str::<Value>(t) {
        extract_json_rects(&val, &mut rects);
        return rects;
    }
    // Cocoa NSRect syntax: `{{72, 600}, {240, 18}}` (may contain multiple rects separated by `;` or `\n`).
    if t.contains("{{") {
        for chunk in t.split("}}") {
            let nums: Vec<f64> = chunk
                .split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .collect();
            if nums.len() >= 4 {
                let (x, y, w, h) = (nums[0], nums[1], nums[2], nums[3]);
                rects.push([x.min(x + w), y.min(y + h), x.max(x + w), y.max(y + h)]);
            }
        }
        return rects;
    }
    // Plain `x1,y1,x2,y2` lines.
    for line in t.split(['|', '\n']) {
        let nums: Vec<f64> = line
            .split([',', ';', ' '])
            .filter_map(|tok| tok.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .collect();
        if nums.len() >= 4 {
            rects.push([
                nums[0].min(nums[2]),
                nums[1].min(nums[3]),
                nums[0].max(nums[2]),
                nums[1].max(nums[3]),
            ]);
        }
    }
    rects
}

fn extract_json_rects(val: &Value, rects: &mut Vec<[f64; 4]>) {
    match val {
        Value::Array(arr) => {
            if arr.len() == 4
                && arr.iter().all(Value::is_number)
                && let (Some(a), Some(b), Some(c), Some(d)) = (
                    arr[0].as_f64(),
                    arr[1].as_f64(),
                    arr[2].as_f64(),
                    arr[3].as_f64(),
                )
            {
                rects.push([a.min(c), b.min(d), a.max(c), b.max(d)]);
                return;
            }
            for item in arr {
                extract_json_rects(item, rects);
            }
        }
        Value::Object(obj) => {
            let get_f = |keys: &[&str]| -> Option<f64> {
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
            };
            if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                get_f(&["x1", "minX", "left"]),
                get_f(&["y1", "minY", "bottom"]),
                get_f(&["x2", "maxX", "right"]),
                get_f(&["y2", "maxY", "top"]),
            ) {
                rects.push([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]);
            } else if let (Some(x), Some(y), Some(w), Some(h)) = (
                get_f(&["x"]),
                get_f(&["y"]),
                get_f(&["width", "w"]),
                get_f(&["height", "h"]),
            ) {
                rects.push([x.min(x + w), y.min(y + h), x.max(x + w), y.max(y + h)]);
            }
            if let Some(v) = obj.get("rects") {
                extract_json_rects(v, rects);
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

fn format_note_html(title: &str, body: &str) -> String {
    let t = title.trim();
    let b = body.trim();
    if t.is_empty() && b.is_empty() {
        return String::new();
    }
    // Preserve already-HTML notes lightly, otherwise wrap plain-text paragraphs safely.
    if b.contains("<p>") || b.contains("<div>") || b.contains("<br") {
        if !t.is_empty() && !b.contains(t) {
            return format!("<p><strong>{}</strong></p>\n{b}", escape_html(t));
        }
        return b.to_owned();
    }
    let mut parts = Vec::new();
    if !t.is_empty() {
        parts.push(format!("<p><strong>{}</strong></p>", escape_html(t)));
    }
    for line in b.split('\n') {
        let l = line.trim();
        if !l.is_empty() {
            parts.push(format!("<p>{}</p>", escape_html(l)));
        }
    }
    parts.join("\n")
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

/// Callback interface for safely resolving Papers 3 `ZPDF.ZPATH` entries inside `Files/`.
pub trait Papers3FileSource {
    /// Returns `Ok(Some((resolved_path, filename)))`, `Ok(None)` if missing, or `Err(reason)` if
    /// the path is unsafe / escapes `Files/`.
    fn resolve(&self, raw_zpath: &str) -> Result<Option<(String, String)>, String>;
}

/// No-op file source for portable/in-memory imports without disk files.
pub struct NullPapers3FileSource;

impl Papers3FileSource for NullPapers3FileSource {
    fn resolve(&self, raw_zpath: &str) -> Result<Option<(String, String)>, String> {
        if sanitize_papers3_rel_path(raw_zpath).is_none() {
            return Err(format!("unsafe Papers 3 file path rejected: {raw_zpath}"));
        }
        Ok(None)
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct DiskPapers3FileSource {
    files_dir: Option<PathBuf>,
    bundle_dir: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DiskPapers3FileSource {
    fn safe_join_inside(base: &Path, rel: &str) -> Option<PathBuf> {
        let clean = sanitize_papers3_rel_path(rel)?;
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
impl Papers3FileSource for DiskPapers3FileSource {
    fn resolve(&self, raw_zpath: &str) -> Result<Option<(String, String)>, String> {
        let Some(rel) = sanitize_papers3_rel_path(raw_zpath) else {
            return Err(format!("unsafe Papers 3 file path rejected: {raw_zpath}"));
        };
        let stripped = rel
            .strip_prefix("Files/")
            .or_else(|| rel.strip_prefix("files/"))
            .unwrap_or(&rel);

        if let Some(files_dir) = &self.files_dir
            && let Some(found) = Self::safe_join_inside(files_dir, stripped)
                .or_else(|| Self::safe_join_inside(files_dir, &rel))
        {
            let p = found.to_string_lossy().into_owned();
            let name = path_basename(&p).to_owned();
            return Ok(Some((p, name)));
        }
        if let Some(bundle_dir) = &self.bundle_dir
            && let Some(found) = Self::safe_join_inside(bundle_dir, &rel)
        {
            let p = found.to_string_lossy().into_owned();
            let name = path_basename(&p).to_owned();
            return Ok(Some((p, name)));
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
                SqlValue::Text(item_type),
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
                SqlValue::Text(item_type),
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

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper mirroring mendeley file attachment insertion"
)]
fn add_papers3_file_sql(
    db: &dyn SqlBackend,
    storage: &StorageContext<'_>,
    copy_files: bool,
    src_path: &str,
    orig_name: &str,
    explicit_mime: Option<&str>,
    explicit_title: Option<&str>,
    parent_key: &str,
) -> CoreResult<String> {
    let name = safe_filename(if orig_name.is_empty() {
        path_basename(src_path)
    } else {
        orig_name
    });
    let content_type = explicit_mime
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| guess_content_type(&name));
    let key = generate_unique_key(db, "items")?;
    let now = now_iso_utc();

    let mut title = explicit_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.clone());
    let mut tag: Option<String> = None;

    let (final_mode, stored, db_path) = if copy_files {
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
        (storage.copy_verified)(src_path, &stored)?;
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
        let stored = src_path.to_owned();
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

// ---------------------------------------------------------------- core portable importer

struct Papers3Author {
    first_name: String,
    last_name: String,
    full_name: String,
    institutional: bool,
}

struct Papers3Collection {
    name: String,
    parent_pk: Option<i64>,
}

struct Papers3Pdf {
    pk: i64,
    pub_pk: i64,
    zpath: String,
    caption: String,
    mime_type: String,
    is_primary: bool,
}

struct Papers3Note {
    title: String,
    body: String,
    created: Option<String>,
    modified: Option<String>,
}

struct Papers3Annotation {
    pdf_pk: Option<i64>,
    pub_pk: Option<i64>,
    ann_type: String,
    text: String,
    comment: String,
    color: String,
    page_index: i64,
    bounds: String,
    author: String,
    modified: Option<String>,
}

struct BundleMeta {
    title: String,
    issn: String,
    isbn: String,
    publisher: String,
    ztype: Option<i64>,
    zsubtype: Option<i64>,
}

/// Portable Papers 3 CoreData SQLite importer over [`SqlBackend`] + [`FsBackend`] +
/// [`Papers3FileSource`].
///
/// Compiles and runs identically on native targets and `wasm32-unknown-unknown`.
#[allow(clippy::too_many_arguments, reason = "portable backend entrypoint matching zotero/mendeley")]
pub fn import_papers3_backends(
    target_db: &dyn SqlBackend,
    src_db: &dyn SqlBackend,
    storage_cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
    files: &dyn Papers3FileSource,
    options: &Papers3ImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<Papers3ImportReport> {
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

    let catalog = CoreDataCatalog::load(src_db)?;
    if catalog.table("ZPUBLICATION").is_none() {
        return Err(CoreError::InvalidInput(
            "the file is not a Papers 3 database (no ZPUBLICATION table)".to_owned(),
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

    progress("read", None, None, Some("reading Papers 3 CoreData database"));

    // 1. Authors + OrderedAuthors.
    let mut authors: HashMap<i64, Papers3Author> = HashMap::new();
    for r in catalog.select_all(src_db, "ZAUTHOR") {
        let Some(pk) = row_i64_ci(&r, &["Z_PK"]) else {
            continue;
        };
        let pre = row_str_ci(&r, &["ZPREFIRSTNAME"]);
        let first = row_str_ci(&r, &["ZFIRSTNAME"]);
        let first_name = match (pre.trim(), first.trim()) {
            ("", "") => row_str_ci(&r, &["ZINITIALS"]).trim().to_owned(),
            (p, "") => p.to_owned(),
            ("", f) => f.to_owned(),
            (p, f) => format!("{p} {f}"),
        };
        let last_name = row_str_ci(&r, &["ZLASTNAME", "ZSURNAME"]).trim().to_owned();
        let full_name = row_str_ci(&r, &["ZFULLNAME", "ZSTANDARDNAME", "ZNAME"])
            .trim()
            .to_owned();
        let institutional = is_truthy_row(&r, &["ZINSTITUTIONAL", "ZISINSTITUTION"]);
        authors.insert(
            pk,
            Papers3Author {
                first_name,
                last_name,
                full_name,
                institutional,
            },
        );
    }

    let mut pub_authors: HashMap<i64, Vec<(i64, usize, &'static str, i64)>> = HashMap::new();
    for (seq, r) in catalog.select_all(src_db, "ZORDEREDAUTHOR").into_iter().enumerate() {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZDELETED"]) {
            continue;
        }
        let Some(pub_pk) = row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION", "ZPUBLICATION2"]) else {
            continue;
        };
        let Some(auth_pk) = row_i64_ci(&r, &["ZAUTHOR"]) else {
            continue;
        };
        let priority = row_i64_ci(&r, &["ZPRIORITY", "ZINDEX", "ZORDER", "Z_PK"])
            .unwrap_or(seq as i64);
        let role = match row_i64_ci(&r, &["ZTYPE"]).unwrap_or(0) {
            1 => "editor",
            2 => "translator",
            _ => "author",
        };
        pub_authors
            .entry(pub_pk)
            .or_default()
            .push((priority, seq, role, auth_pk));
    }

    // 2. Collections + CollectionItems.
    let mut collections: HashMap<i64, Papers3Collection> = HashMap::new();
    let mut coll_order: Vec<i64> = Vec::new();
    for r in catalog.select_all(src_db, "ZCOLLECTION") {
        let Some(pk) = row_i64_ci(&r, &["Z_PK"]) else {
            continue;
        };
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZTRASHED", "ZDELETED"]) {
            continue;
        }
        // Skip smart/filter collections that define a predicate.
        if catalog.has_column("ZCOLLECTION", "ZPREDICATE")
            && !row_str_ci(&r, &["ZPREDICATE"]).trim().is_empty()
        {
            continue;
        }
        let name = row_str_ci(&r, &["ZNAME", "ZTITLE"]).trim().to_owned();
        if name.is_empty() {
            continue;
        }
        let parent_pk = row_i64_ci(&r, &["ZPARENT", "ZPARENTCOLLECTION"]).filter(|&p| p > 0);
        collections.insert(pk, Papers3Collection { name, parent_pk });
        coll_order.push(pk);
    }

    let mut pub_collections: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in catalog.select_all(src_db, "ZCOLLECTIONITEM") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZDELETED"]) {
            continue;
        }
        let Some(cid) = row_i64_ci(&r, &["ZCOLLECTION"]) else {
            continue;
        };
        let Some(pub_pk) = row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION"]) else {
            continue;
        };
        if collections.contains_key(&cid) {
            pub_collections.entry(pub_pk).or_default().push(cid);
        }
    }

    // 3. Keywords + KeywordItems (plus optional ZTAG/ZTAGITEM).
    let mut keywords: HashMap<i64, String> = HashMap::new();
    for r in catalog.select_all(src_db, "ZKEYWORD") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZDELETED"]) {
            continue;
        }
        let Some(pk) = row_i64_ci(&r, &["Z_PK"]) else {
            continue;
        };
        let name = row_str_ci(&r, &["ZNAME", "ZTITLE"]).trim().to_owned();
        if !name.is_empty() {
            keywords.insert(pk, name);
        }
    }
    let mut pub_keywords: HashMap<i64, Vec<String>> = HashMap::new();
    for r in catalog.select_all(src_db, "ZKEYWORDITEM") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZDELETED"]) {
            continue;
        }
        let Some(kid) = row_i64_ci(&r, &["ZKEYWORD"]) else {
            continue;
        };
        let Some(pub_pk) = row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION"]) else {
            continue;
        };
        if let Some(kw) = keywords.get(&kid) {
            pub_keywords.entry(pub_pk).or_default().push(kw.clone());
        }
    }

    // 4. PDFs (`ZPDF`).
    let mut pub_pdfs: HashMap<i64, Vec<Papers3Pdf>> = HashMap::new();
    for r in catalog.select_all(src_db, "ZPDF") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZTRASHED", "ZDELETED"]) {
            continue;
        }
        let Some(pk) = row_i64_ci(&r, &["Z_PK"]) else {
            continue;
        };
        let Some(pub_pk) = row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION"]) else {
            continue;
        };
        let zpath = row_str_ci(&r, &["ZPATH", "ZFILEPATH", "ZRELATIVEPATH"]);
        if zpath.trim().is_empty() {
            continue;
        }
        pub_pdfs.entry(pub_pk).or_default().push(Papers3Pdf {
            pk,
            pub_pk,
            zpath,
            caption: row_str_ci(&r, &["ZCAPTION", "ZORIGINALNAME", "ZNAME"]),
            mime_type: row_str_ci(&r, &["ZMIMETYPE"]),
            is_primary: is_truthy_row(&r, &["ZISPRIMARY"]),
        });
    }

    // 5. Notes (`ZNOTE`).
    let mut pub_notes: HashMap<i64, Vec<Papers3Note>> = HashMap::new();
    for r in catalog.select_all(src_db, "ZNOTE") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZTRASHED", "ZDELETED"]) {
            continue;
        }
        let Some(pub_pk) = row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION"]) else {
            continue;
        };
        let body = row_str_ci(&r, &["ZTEXT", "ZCONTENT", "ZNOTE", "ZBODY"]);
        let title = row_str_ci(&r, &["ZTITLE"]);
        if body.trim().is_empty() && title.trim().is_empty() {
            continue;
        }
        pub_notes.entry(pub_pk).or_default().push(Papers3Note {
            title,
            body,
            created: coredata_timestamp_to_iso(row_val_ci(&r, &["ZCREATIONDATE", "ZDATEADDED"])),
            modified: coredata_timestamp_to_iso(row_val_ci(
                &r,
                &["ZMODIFICATIONDATE", "ZDATEMODIFIED"],
            )),
        });
    }

    // 6. Annotations (`ZANNOTATION`).
    let mut p3_annotations: Vec<Papers3Annotation> = Vec::new();
    for r in catalog.select_all(src_db, "ZANNOTATION") {
        if is_truthy_row(&r, &["ZMARKEDDELETED", "ZTRASHED", "ZDELETED"]) {
            continue;
        }
        let page_index = if let Some(pi) = row_i64_ci(&r, &["ZPAGEINDEX"]) {
            pi.max(0)
        } else if let Some(pn) = row_i64_ci(&r, &["ZPAGENUMBER", "ZPAGE"]) {
            (pn - 1).max(0)
        } else {
            0
        };
        p3_annotations.push(Papers3Annotation {
            pdf_pk: row_i64_ci(&r, &["ZPDF"]),
            pub_pk: row_i64_ci(&r, &["ZOBJECT", "ZPUBLICATION"]),
            ann_type: row_str_ci(&r, &["ZTYPE", "ZANNOTATIONTYPE"]),
            text: row_str_ci(&r, &["ZTEXT", "ZSELECTEDTEXT", "ZQUOTEDTEXT"]),
            comment: row_str_ci(&r, &["ZNOTE", "ZCOMMENT", "ZCONTENTS"]),
            color: row_str_ci(&r, &["ZCOLOR"]),
            page_index,
            bounds: row_str_ci(&r, &["ZBOUNDS", "ZRECTS", "ZCOORDINATES", "ZPOSITION"]),
            author: row_str_ci(&r, &["ZAUTHOR", "ZUSERNAME"]),
            modified: coredata_timestamp_to_iso(row_val_ci(
                &r,
                &["ZMODIFICATIONDATE", "ZCREATIONDATE"],
            )),
        });
    }

    // 7. Publications (`ZPUBLICATION`) + bundle container resolution.
    let all_pubs: Vec<SqlRow> = catalog
        .select_all(src_db, "ZPUBLICATION")
        .into_iter()
        .filter(|r| !is_truthy_row(r, &["ZMARKEDDELETED", "ZTRASHED", "ZDELETED", "ZISDELETED"]))
        .collect();

    let mut bundle_meta_by_pk: HashMap<i64, BundleMeta> = HashMap::new();
    let mut referenced_bundle_pks: HashSet<i64> = HashSet::new();
    for r in &all_pubs {
        if let Some(pk) = row_i64_ci(r, &["Z_PK"]) {
            bundle_meta_by_pk.insert(
                pk,
                BundleMeta {
                    title: row_str_ci(r, &["ZTITLE", "ZABBREVIATION"]),
                    issn: row_str_ci(r, &["ZISSN"]),
                    isbn: row_str_ci(r, &["ZISBN"]),
                    publisher: row_str_ci(r, &["ZPUBLISHER"]),
                    ztype: row_i64_ci(r, &["ZTYPE"]),
                    zsubtype: row_i64_ci(r, &["ZSUBTYPE"]),
                },
            );
        }
        if let Some(bpk) = row_i64_ci(r, &["ZBUNDLE"]) {
            referenced_bundle_pks.insert(bpk);
        }
    }

    // Filter out pure container rows (e.g. Journal bundle entries with ZTYPE in {-100,-200,-300,100,300}
    // that are referenced as another publication's ZBUNDLE and have no authors/DOI/PDFs/collections).
    let publications: Vec<&SqlRow> = all_pubs
        .iter()
        .filter(|r| {
            let Some(pk) = row_i64_ci(r, &["Z_PK"]) else {
                return true;
            };
            if is_truthy_row(r, &["ZISBUNDLE"]) {
                return false;
            }
            let zt = row_i64_ci(r, &["ZTYPE"]);
            if matches!(zt, Some(-100 | -200 | -300)) {
                return false;
            }
            let is_container_type = matches!(zt, Some(100 | 300))
                || matches!(row_i64_ci(r, &["ZSUBTYPE"]), Some(100 | 300));
            if is_container_type
                && referenced_bundle_pks.contains(&pk)
                && !pub_authors.contains_key(&pk)
                && !pub_pdfs.contains_key(&pk)
                && !pub_collections.contains_key(&pk)
                && row_str_ci(r, &["ZDOI"]).trim().is_empty()
            {
                return false;
            }
            true
        })
        .collect();

    // Existing imported Papers 3 UUIDs for idempotency.
    let mut existing_ids: HashSet<String> = HashSet::new();
    if let Ok(rows) = target_db.query_rows(
        "SELECT json_extract(data, '$.relations.\"papers3:uuid\"') AS pid FROM items WHERE data LIKE '%papers3:uuid%'",
        &[],
    ) {
        for r in rows {
            if let Some(pid) = r.get_str("pid").filter(|s| !s.is_empty()) {
                existing_ids.insert(pid.to_owned());
            }
        }
    }

    let mut report = Papers3ImportReport {
        format: "papers3".to_owned(),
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

    // Dry-run path: compute counts without modifying target_db or copying files.
    if options.dry_run {
        report.collections = collections.len();
        let mut dry_pdf_attached: HashSet<i64> = HashSet::new();
        let mut dry_pub_has_att: HashSet<i64> = HashSet::new();
        for r in &publications {
            let pk = row_i64_ci(r, &["Z_PK"]).unwrap_or(0);
            let uid = papers3_unique_id(r, pk);
            if existing_ids.contains(&uid) {
                report.skipped += 1;
                continue;
            }
            let has_bundle = row_val_ci(r, &["ZBUNDLE"]).is_some();
            let item_type =
                map_papers3_type(row_val_ci(r, &["ZTYPE"]), row_val_ci(r, &["ZSUBTYPE"]), has_bundle);
            report.created += 1;
            *report.items_by_type.entry(item_type.to_owned()).or_insert(0) += 1;

            if let Some(kws) = pub_keywords.get(&pk) {
                let uniq: HashSet<&str> = kws.iter().map(String::as_str).collect();
                report.tags += uniq.len();
            }
            if let Some(ns) = pub_notes.get(&pk) {
                report.notes += ns.len();
            }
            if !row_str_ci(r, &["ZNOTES"]).trim().is_empty() {
                report.notes += 1;
            }
            if let Some(pdfs) = pub_pdfs.get(&pk) {
                for pdf in pdfs {
                    match files.resolve(&pdf.zpath) {
                        Ok(Some(_)) => {
                            report.attachments += 1;
                            dry_pdf_attached.insert(pdf.pk);
                            dry_pub_has_att.insert(pk);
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
        for ann in &p3_annotations {
            let matched = ann.pdf_pk.is_some_and(|p| dry_pdf_attached.contains(&p))
                || ann.pub_pk.is_some_and(|p| dry_pub_has_att.contains(&p));
            if matched {
                report.annotations += 1;
            }
        }
        return Ok(report);
    }

    // Optional root collection.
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
                custom.unwrap_or_else(|| format!("Imported Papers 3 {}", &now_iso_utc()[..10]));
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
    let mut coll_keys: HashMap<i64, String> = HashMap::new();
    let mut pdf_to_att_key: HashMap<i64, String> = HashMap::new();
    let mut pub_primary_att_key: HashMap<i64, String> = HashMap::new();

    #[allow(clippy::too_many_arguments, reason = "recursive hierarchy helper")]
    fn ensure_p3_collection(
        db: &dyn SqlBackend,
        has_lib: bool,
        pk: i64,
        depth: usize,
        root: Option<&str>,
        colls: &HashMap<i64, Papers3Collection>,
        keys: &mut HashMap<i64, String>,
        report: &mut Papers3ImportReport,
    ) -> CoreResult<Option<String>> {
        if let Some(k) = keys.get(&pk) {
            return Ok(Some(k.clone()));
        }
        if depth > 50 {
            return Ok(None);
        }
        let Some(c) = colls.get(&pk) else {
            return Ok(None);
        };
        let parent_key = if let Some(ppk) = c.parent_pk {
            if ppk == pk {
                root.map(str::to_owned)
            } else {
                ensure_p3_collection(db, has_lib, ppk, depth + 1, root, colls, keys, report)?
                    .or_else(|| root.map(str::to_owned))
            }
        } else {
            root.map(str::to_owned)
        };
        let key = create_collection_sql(db, has_lib, &c.name, parent_key.as_deref())?;
        report.collections += 1;
        keys.insert(pk, key.clone());
        Ok(Some(key))
    }

    target_db.begin_transaction()?;
    let tx_res = (|| -> CoreResult<()> {
        for &cid in &coll_order {
            let _ = ensure_p3_collection(
                target_db,
                has_colls_lib,
                cid,
                0,
                root_key.as_deref(),
                &collections,
                &mut coll_keys,
                &mut report,
            )?;
        }

        let total = publications.len();
        progress("items", Some(0), Some(total), Some("importing Papers 3 publications"));

        for (idx, r) in publications.iter().enumerate() {
            if (idx + 1) % 200 == 0 {
                progress("items", Some(idx + 1), Some(total), None);
            }
            let pk = row_i64_ci(r, &["Z_PK"]).unwrap_or(0);
            let uid = papers3_unique_id(r, pk);
            if existing_ids.contains(&uid) {
                report.skipped += 1;
                continue;
            }

            let bundle_val = row_val_ci(r, &["ZBUNDLE"]);
            let bundle_meta = bundle_val
                .and_then(sql_val_to_i64)
                .and_then(|bpk| bundle_meta_by_pk.get(&bpk));
            let bundle_text = match bundle_val {
                Some(SqlValue::Text(s)) if !s.trim().is_empty() => Some(s.trim()),
                _ => None,
            };
            let has_bundle = bundle_meta.is_some() || bundle_text.is_some();

            let mut item_type =
                map_papers3_type(row_val_ci(r, &["ZTYPE"]), row_val_ci(r, &["ZSUBTYPE"]), has_bundle);
            // Refine bookSection if container bundle is a book (type 0/200) and child has pages.
            if item_type == "journalArticle"
                && let Some(bm) = bundle_meta
                && matches!(bm.ztype, Some(0 | 200))
                && !matches!(bm.zsubtype, Some(100))
            {
                item_type = "bookSection";
            }

            let mut data = Map::new();
            data.insert("itemType".to_owned(), Value::String(item_type.to_owned()));

            // Title (+ optional Subtitle)
            let raw_title = row_str_ci(r, &["ZTITLE"]).trim().to_owned();
            let raw_sub = row_str_ci(r, &["ZSUBTITLE"]).trim().to_owned();
            let title = match (raw_title.is_empty(), raw_sub.is_empty()) {
                (false, false) => format!("{raw_title}: {raw_sub}"),
                (false, true) => raw_title,
                (true, false) => raw_sub,
                (true, true) => String::new(),
            };
            if !title.is_empty() {
                set_mapped_field(&mut data, item_type, "title", &title);
            }

            // Date (CoreData epoch, MTDate, or year string)
            let mut date_str = parse_papers3_date(row_val_ci(r, &["ZPUBLICATIONDATE"]));
            if date_str.is_empty() {
                date_str = row_str_ci(r, &["ZYEAR", "ZPUBLICATIONDATESTRING"])
                    .trim()
                    .to_owned();
            }
            if !date_str.is_empty() {
                set_mapped_field(&mut data, item_type, "date", &date_str);
            }

            // Container / Bundle metadata (journal / book title, ISSN/ISBN, publisher)
            if let Some(bm) = bundle_meta {
                set_mapped_field(&mut data, item_type, "publicationTitle", &bm.title);
                if row_str_ci(r, &["ZISSN"]).trim().is_empty() {
                    set_mapped_field(&mut data, item_type, "ISSN", &bm.issn);
                }
                if row_str_ci(r, &["ZISBN"]).trim().is_empty() {
                    set_mapped_field(&mut data, item_type, "ISBN", &bm.isbn);
                }
                if row_str_ci(r, &["ZPUBLISHER"]).trim().is_empty() {
                    set_mapped_field(&mut data, item_type, "publisher", &bm.publisher);
                }
            } else if let Some(btxt) = bundle_text {
                set_mapped_field(&mut data, item_type, "publicationTitle", btxt);
            } else {
                let journal_str = row_str_ci(r, &["ZJOURNAL", "ZPUBLICATIONTITLE"]);
                set_mapped_field(&mut data, item_type, "publicationTitle", &journal_str);
            }

            // Volume, Number/Issue, Pages
            set_mapped_field(&mut data, item_type, "volume", &row_str_ci(r, &["ZVOLUME"]));
            let num = row_str_ci(r, &["ZNUMBER", "ZISSUE"]);
            if !num.trim().is_empty() {
                if has_field(item_type, "issue") {
                    set_mapped_field(&mut data, item_type, "issue", &num);
                } else {
                    set_mapped_field(&mut data, item_type, "number", &num);
                }
            }
            let start_pg = row_str_ci(r, &["ZSTARTPAGE"]).trim().to_owned();
            let end_pg = row_str_ci(r, &["ZENDPAGE"]).trim().to_owned();
            let pages = match (start_pg.is_empty(), end_pg.is_empty()) {
                (false, false) if start_pg != end_pg => format!("{start_pg}-{end_pg}"),
                (false, _) => start_pg,
                (true, false) => end_pg,
                (true, true) => row_str_ci(r, &["ZPAGES"]).trim().to_owned(),
            };
            if !pages.is_empty() {
                set_mapped_field(&mut data, item_type, "pages", &pages);
            }

            set_mapped_field(&mut data, item_type, "DOI", &row_str_ci(r, &["ZDOI"]));
            set_mapped_field(&mut data, item_type, "ISBN", &row_str_ci(r, &["ZISBN"]));
            set_mapped_field(&mut data, item_type, "ISSN", &row_str_ci(r, &["ZISSN"]));
            set_mapped_field(
                &mut data,
                item_type,
                "abstractNote",
                &row_str_ci(r, &["ZSUMMARY", "ZABSTRACT"]),
            );
            set_mapped_field(&mut data, item_type, "url", &row_str_ci(r, &["ZURL"]));
            set_mapped_field(
                &mut data,
                item_type,
                "publisher",
                &row_str_ci(r, &["ZPUBLISHER"]),
            );
            set_mapped_field(&mut data, item_type, "place", &row_str_ci(r, &["ZPLACE"]));
            set_mapped_field(
                &mut data,
                item_type,
                "edition",
                &row_str_ci(r, &["ZEDITION"]),
            );
            set_mapped_field(
                &mut data,
                item_type,
                "language",
                &row_str_ci(r, &["ZLANGUAGE"]),
            );

            let citekey = row_str_ci(r, &["ZCITEKEY"]).trim().to_owned();
            if !citekey.is_empty() {
                if has_field(item_type, "citationKey") {
                    data.insert("citationKey".to_owned(), Value::String(citekey));
                } else {
                    append_extra(&mut data, &format!("Citation Key: {citekey}"));
                }
            }
            let pmid = row_str_ci(r, &["ZPMID"]).trim().to_owned();
            if !pmid.is_empty() {
                append_extra(&mut data, &format!("PMID: {pmid}"));
            }

            // Ordered authors (`ZORDEREDAUTHOR` -> `ZAUTHOR`).
            if let Some(mut links) = pub_authors.remove(&pk) {
                links.sort_by_key(|(prio, seq, _, _)| (*prio, *seq));
                let mut creators_json = Vec::new();
                for (_, _, role, auth_pk) in links {
                    let Some(a) = authors.get(&auth_pk) else {
                        continue;
                    };
                    let ct = creator_type_for(item_type, role, &["contributor", "author"]);
                    let mut cm = Map::new();
                    cm.insert("creatorType".to_owned(), Value::String(ct.to_owned()));
                    if a.institutional {
                        let org = if !a.full_name.is_empty() {
                            &a.full_name
                        } else if !a.last_name.is_empty() {
                            &a.last_name
                        } else {
                            &a.first_name
                        };
                        if org.is_empty() {
                            continue;
                        }
                        cm.insert("name".to_owned(), Value::String(org.clone()));
                    } else if !a.first_name.is_empty() && !a.last_name.is_empty() {
                        cm.insert("firstName".to_owned(), Value::String(a.first_name.clone()));
                        cm.insert("lastName".to_owned(), Value::String(a.last_name.clone()));
                    } else if !a.last_name.is_empty() {
                        cm.insert("name".to_owned(), Value::String(a.last_name.clone()));
                    } else if !a.full_name.is_empty() {
                        if let Some((last, first)) = a.full_name.split_once(',') {
                            cm.insert(
                                "firstName".to_owned(),
                                Value::String(first.trim().to_owned()),
                            );
                            cm.insert(
                                "lastName".to_owned(),
                                Value::String(last.trim().to_owned()),
                            );
                        } else {
                            cm.insert("name".to_owned(), Value::String(a.full_name.clone()));
                        }
                    } else if !a.first_name.is_empty() {
                        cm.insert("name".to_owned(), Value::String(a.first_name.clone()));
                    } else {
                        continue;
                    }
                    creators_json.push(Value::Object(cm));
                }
                if !creators_json.is_empty() {
                    data.insert("creators".to_owned(), Value::Array(creators_json));
                }
            }

            // Keywords -> tags (from ZKEYWORDITEM + optional ZKEYWORDSTRING).
            let mut tag_set = HashSet::new();
            let mut tvals = Vec::new();
            if let Some(kws) = pub_keywords.remove(&pk) {
                for kw in kws {
                    if tag_set.insert(kw.clone()) {
                        let mut tm = Map::new();
                        tm.insert("tag".to_owned(), Value::String(kw));
                        tvals.push(Value::Object(tm));
                    }
                }
            }
            for kw in row_str_ci(r, &["ZKEYWORDSTRING", "ZTAGSTRING"]).split([',', ';']) {
                let k = kw.trim();
                if !k.is_empty() && tag_set.insert(k.to_owned()) {
                    let mut tm = Map::new();
                    tm.insert("tag".to_owned(), Value::String(k.to_owned()));
                    tvals.push(Value::Object(tm));
                }
            }
            let tag_count = tvals.len();
            if !tvals.is_empty() {
                data.insert("tags".to_owned(), Value::Array(tvals));
            }

            // Timestamps.
            if let Some(iso) = coredata_timestamp_to_iso(row_val_ci(r, &["ZCREATIONDATE"])) {
                data.insert("dateAdded".to_owned(), Value::String(iso));
            }
            if let Some(iso) = coredata_timestamp_to_iso(row_val_ci(r, &["ZMODIFICATIONDATE"])) {
                data.insert("dateModified".to_owned(), Value::String(iso));
            }

            // Idempotency relation.
            let mut rels = Map::new();
            rels.insert("papers3:uuid".to_owned(), Value::String(uid.clone()));
            data.insert("relations".to_owned(), Value::Object(rels));

            // Collections.
            let mut item_colls: Vec<String> = Vec::new();
            if let Some(rk) = &root_key {
                item_colls.push(rk.clone());
            }
            if let Some(cids) = pub_collections.get(&pk) {
                for cid in cids {
                    if let Some(ck) = coll_keys.get(cid) {
                        item_colls.push(ck.clone());
                    }
                }
            }

            let item_key = insert_item_sql(target_db, has_items_lib, data, None, &item_colls)?;
            existing_ids.insert(uid);
            created_keys.push(item_key.clone());
            report.created += 1;
            report.tags += tag_count;
            *report.items_by_type.entry(item_type.to_owned()).or_insert(0) += 1;

            // Notes from ZNOTE + inline ZPUBLICATION.ZNOTES.
            if let Some(ns) = pub_notes.remove(&pk) {
                for n in ns {
                    let html = format_note_html(&n.title, &n.body);
                    if html.is_empty() {
                        continue;
                    }
                    let mut ndata = Map::new();
                    ndata.insert("itemType".to_owned(), Value::String("note".to_owned()));
                    ndata.insert("note".to_owned(), Value::String(html));
                    if !n.title.trim().is_empty() {
                        ndata.insert(
                            "title".to_owned(),
                            Value::String(n.title.trim().to_owned()),
                        );
                    }
                    if let Some(iso) = n.created {
                        ndata.insert("dateAdded".to_owned(), Value::String(iso));
                    }
                    if let Some(iso) = n.modified {
                        ndata.insert("dateModified".to_owned(), Value::String(iso));
                    }
                    insert_item_sql(target_db, has_items_lib, ndata, Some(&item_key), &[])?;
                    report.notes += 1;
                }
            }
            let inline_note = row_str_ci(r, &["ZNOTES"]);
            if !inline_note.trim().is_empty() {
                let html = format_note_html("", &inline_note);
                if !html.is_empty() {
                    let mut ndata = Map::new();
                    ndata.insert("itemType".to_owned(), Value::String("note".to_owned()));
                    ndata.insert("note".to_owned(), Value::String(html));
                    insert_item_sql(target_db, has_items_lib, ndata, Some(&item_key), &[])?;
                    report.notes += 1;
                }
            }

            // Attachments from ZPDF.
            if let Some(pdfs) = pub_pdfs.remove(&pk) {
                for pdf in pdfs {
                    match files.resolve(&pdf.zpath) {
                        Ok(Some((resolved_path, filename))) => {
                            match add_papers3_file_sql(
                                target_db,
                                &storage,
                                options.copy_files,
                                &resolved_path,
                                &filename,
                                Some(&pdf.mime_type),
                                Some(&pdf.caption),
                                &item_key,
                            ) {
                                Ok(att_key) => {
                                    report.attachments += 1;
                                    pdf_to_att_key.insert(pdf.pk, att_key.clone());
                                    if pdf.is_primary || !pub_primary_att_key.contains_key(&pdf.pub_pk)
                                    {
                                        pub_primary_att_key.insert(pdf.pub_pk, att_key);
                                    }
                                }
                                Err(e) => report
                                    .errors
                                    .push(format!("attachment {}: {e}", pdf.zpath)),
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

        // Annotations (`ZANNOTATION`) -> Zinc `annotations` table.
        progress("annotations", None, Some(p3_annotations.len()), None);
        for (idx, ann) in p3_annotations.into_iter().enumerate() {
            let att_key = ann
                .pdf_pk
                .and_then(|p| pdf_to_att_key.get(&p).cloned())
                .or_else(|| ann.pub_pk.and_then(|p| pub_primary_att_key.get(&p).cloned()));
            let Some(attachment_key) = att_key else {
                continue;
            };

            let rects = parse_papers3_bounds(&ann.bounds);
            let ann_type = map_papers3_annotation_type(&ann.ann_type, !rects.is_empty());
            let color = normalize_papers3_color(&ann.color);
            let ann_key = generate_unique_key(target_db, "annotations")?;
            let date_mod = ann.modified.unwrap_or_else(now_iso_utc);

            let mut pos = Map::new();
            pos.insert("pageIndex".to_owned(), Value::from(ann.page_index));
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
                Value::String(format!("{:05}|{:06}|00000", ann.page_index, idx)),
            );
            data.insert("position".to_owned(), Value::Object(pos));
            if !ann.text.trim().is_empty() {
                data.insert("text".to_owned(), Value::String(ann.text.trim().to_owned()));
            }
            if !ann.comment.trim().is_empty() {
                data.insert(
                    "comment".to_owned(),
                    Value::String(ann.comment.trim().to_owned()),
                );
            }
            data.insert("tags".to_owned(), Value::Array(Vec::new()));
            data.insert(
                "pageLabel".to_owned(),
                Value::String((ann.page_index + 1).to_string()),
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

    // Drop auto-created root collection if nothing was added to it.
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

fn papers3_unique_id(row: &SqlRow, pk: i64) -> String {
    let uuid = row_str_ci(row, &["ZUUID", "ZUNIQUENAME", "ZIMPORTEDID"])
        .trim()
        .to_owned();
    if !uuid.is_empty() {
        uuid
    } else {
        format!("pk:{pk}")
    }
}

// ---------------------------------------------------------------- native entrypoints

#[cfg(not(target_arch = "wasm32"))]
fn find_papers3_db_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("Database.papersdb");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if lower.ends_with(".papersdb") || lower == "database.sqlite" {
                found.push(p);
            }
        }
    }
    found.sort();
    found.into_iter().next()
}

#[cfg(not(target_arch = "wasm32"))]
fn find_papers3_files_dir(bundle_dir: &Path, explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = explicit.filter(|s| !s.trim().is_empty()) {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    for name in ["Files", "files"] {
        let cand = bundle_dir.join(name);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

/// Imports a legacy Papers 3 library from either:
/// - a `.papers3` bundle directory (containing `Database.papersdb` and `Files/`), or
/// - a `Database.papersdb` SQLite file directly (auto-detecting sibling `Files/`).
#[cfg(not(target_arch = "wasm32"))]
pub fn import_papers3(
    target_db: &dyn SqlBackend,
    source_path: impl AsRef<Path>,
    options: &Papers3ImportOptions,
) -> CoreResult<Papers3ImportReport> {
    import_papers3_with_progress(target_db, source_path, options, None)
}

/// Same as [`import_papers3`] with an optional progress callback.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_papers3_with_progress(
    target_db: &dyn SqlBackend,
    source_path: impl AsRef<Path>,
    options: &Papers3ImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<Papers3ImportReport> {
    let source = source_path.as_ref();
    if !source.exists() {
        return Err(CoreError::http(
            404,
            format!("Papers 3 source not found: {}", source.display()),
        ));
    }

    let (db_path, bundle_dir) = if source.is_dir() {
        let found = find_papers3_db_in_dir(source).ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "Database.papersdb not found in {}",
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

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work_dir =
        std::env::temp_dir().join(format!("zn-papers3-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&work_dir).map_err(|e| CoreError::Io(e.to_string()))?;

    let db_file = options.target_db_file.as_deref();
    let profiles_dir = options.profiles_dir.as_deref();
    let cfg = zn_db::files::storage::read_config(db_file);
    let sv = storage_view(&cfg, db_file, profiles_dir);
    let own = own_storage_dir(db_file);
    let z_base = zn_db::files::storage::zotero_base_pref(profiles_dir);
    let fs = zn_db::files::storage::NativeFs;

    let outcome = (|| -> CoreResult<Papers3ImportReport> {
        // Snapshot Database.papersdb (+ WAL/SHM) into temp dir to avoid mutating or locking source.
        let snap_db = work_dir.join("Database.papersdb");
        let src_str = db_path.to_string_lossy().into_owned();
        let snap_str = snap_db.to_string_lossy().into_owned();
        for ext in ["", "-wal", "-shm"] {
            let from = format!("{src_str}{ext}");
            if Path::new(&from).exists() {
                let to = format!("{snap_str}{ext}");
                std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
            }
        }

        let files_dir = find_papers3_files_dir(&bundle_dir, options.files_dir.as_deref());
        let file_src = DiskPapers3FileSource {
            files_dir,
            bundle_dir: Some(bundle_dir),
        };
        let src_db = zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&snap_str)?;
        import_papers3_backends(
            target_db,
            &src_db,
            &cfg,
            &sv,
            own.as_deref(),
            z_base.as_deref(),
            &fs,
            &zn_db::files::storage::copy_verified_sync,
            &file_src,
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
    use std::sync::atomic::{AtomicU64, Ordering};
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

    fn build_papers3_fixture(bundle_dir: &Path) -> PathBuf {
        let files_dir = bundle_dir.join("Files").join("2022").join("Curie");
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::write(files_dir.join("radium.pdf"), b"%PDF-1.5 papers3 radium").unwrap();
        std::fs::write(bundle_dir.join("outside.pdf"), b"escape attempt").unwrap();

        let db_path = bundle_dir.join("Database.papersdb");
        let db = RusqliteBackend::open_file(&db_path.to_string_lossy()).unwrap();
        db.execute_batch(
            "PRAGMA synchronous = OFF;
            BEGIN;
            CREATE TABLE ZPUBLICATION (
                Z_PK INTEGER PRIMARY KEY,
                ZUUID TEXT,
                ZTYPE INTEGER,
                ZSUBTYPE INTEGER,
                ZTITLE TEXT,
                ZPUBLICATIONDATE REAL,
                ZVOLUME TEXT,
                ZNUMBER TEXT,
                ZSTARTPAGE TEXT,
                ZENDPAGE TEXT,
                ZDOI TEXT,
                ZISBN TEXT,
                ZISSN TEXT,
                ZSUMMARY TEXT,
                ZURL TEXT,
                ZPUBLISHER TEXT,
                ZCITEKEY TEXT,
                ZBUNDLE INTEGER,
                ZCREATIONDATE REAL,
                ZMODIFICATIONDATE REAL,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );
            CREATE TABLE ZAUTHOR (
                Z_PK INTEGER PRIMARY KEY,
                ZFIRSTNAME TEXT,
                ZLASTNAME TEXT,
                ZFULLNAME TEXT,
                ZINSTITUTIONAL INTEGER DEFAULT 0
            );
            CREATE TABLE ZORDEREDAUTHOR (
                Z_PK INTEGER PRIMARY KEY,
                ZOBJECT INTEGER,
                ZAUTHOR INTEGER,
                ZPRIORITY INTEGER,
                ZTYPE INTEGER DEFAULT 0
            );
            CREATE TABLE ZCOLLECTION (
                Z_PK INTEGER PRIMARY KEY,
                ZNAME TEXT,
                ZPARENT INTEGER,
                ZPREDICATE TEXT,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );
            CREATE TABLE ZCOLLECTIONITEM (
                Z_PK INTEGER PRIMARY KEY,
                ZCOLLECTION INTEGER,
                ZOBJECT INTEGER,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );
            CREATE TABLE ZKEYWORD (
                Z_PK INTEGER PRIMARY KEY,
                ZNAME TEXT
            );
            CREATE TABLE ZKEYWORDITEM (
                Z_PK INTEGER PRIMARY KEY,
                ZKEYWORD INTEGER,
                ZOBJECT INTEGER
            );
            CREATE TABLE ZPDF (
                Z_PK INTEGER PRIMARY KEY,
                ZOBJECT INTEGER,
                ZPATH TEXT,
                ZCAPTION TEXT,
                ZMIMETYPE TEXT,
                ZISPRIMARY INTEGER DEFAULT 1,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );
            CREATE TABLE ZNOTE (
                Z_PK INTEGER PRIMARY KEY,
                ZOBJECT INTEGER,
                ZTITLE TEXT,
                ZTEXT TEXT,
                ZCREATIONDATE REAL,
                ZMODIFICATIONDATE REAL,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );
            CREATE TABLE ZANNOTATION (
                Z_PK INTEGER PRIMARY KEY,
                ZPDF INTEGER,
                ZOBJECT INTEGER,
                ZTYPE TEXT,
                ZTEXT TEXT,
                ZNOTE TEXT,
                ZCOLOR TEXT,
                ZPAGENUMBER INTEGER,
                ZBOUNDS TEXT,
                ZAUTHOR TEXT,
                ZMODIFICATIONDATE REAL,
                ZMARKEDDELETED INTEGER DEFAULT 0
            );

            -- Journal container bundle (ZTYPE=100, referenced by ZBUNDLE=10, no authors/PDFs -> not imported as standalone item)
            INSERT INTO ZPUBLICATION (Z_PK, ZUUID, ZTYPE, ZSUBTYPE, ZTITLE, ZISSN, ZPUBLISHER)
                VALUES (10, 'bundle-nature', 100, 100, 'Nature', '0028-0836', 'Nature Portfolio');

            -- Article 1: CoreData timestamp 662688000 = 2022-01-01T00:00:00Z (978307200 + 662688000 = 1640995200)
            INSERT INTO ZPUBLICATION (
                Z_PK, ZUUID, ZTYPE, ZSUBTYPE, ZTITLE, ZPUBLICATIONDATE, ZVOLUME, ZNUMBER,
                ZSTARTPAGE, ZENDPAGE, ZDOI, ZSUMMARY, ZURL, ZCITEKEY, ZBUNDLE,
                ZCREATIONDATE, ZMODIFICATIONDATE, ZMARKEDDELETED
            ) VALUES (
                1, 'p3-uuid-1', 400, 400, 'Isolation of Radium', 662688000.0, '601', '7891',
                '101', '109', '10.1038/s41586-022-00001-1', 'Radiochemistry findings.',
                'https://nature.example/radium', 'curie2022radium', 10,
                662700000.0, 662700000.0, 0
            );

            -- Book 2: plain year 2018
            INSERT INTO ZPUBLICATION (
                Z_PK, ZUUID, ZTYPE, ZSUBTYPE, ZTITLE, ZPUBLICATIONDATE, ZISBN, ZPUBLISHER, ZCITEKEY, ZMARKEDDELETED
            ) VALUES (
                2, 'p3-uuid-2', 0, 0, 'Principles of Radioactivity', 2018.0, '9780123456789',
                'Cambridge University Press', 'curie2018book', 0
            );

            -- Trashed publication 3 (must be excluded)
            INSERT INTO ZPUBLICATION (
                Z_PK, ZUUID, ZTYPE, ZSUBTYPE, ZTITLE, ZPUBLICATIONDATE, ZMARKEDDELETED
            ) VALUES (
                3, 'p3-uuid-deleted', 400, 400, 'Trashed Draft', 2020.0, 1
            );

            INSERT INTO ZAUTHOR VALUES
                (1, 'Marie', 'Curie', 'Marie Curie', 0),
                (2, 'Pierre', 'Curie', 'Pierre Curie', 0),
                (3, '', '', 'Institut du Radium', 1);

            -- Out-of-order rows sorted by ZPRIORITY
            INSERT INTO ZORDEREDAUTHOR VALUES
                (1, 1, 2, 2, 0),
                (2, 1, 1, 1, 0),
                (3, 1, 3, 3, 1),
                (4, 2, 1, 1, 0);

            INSERT INTO ZCOLLECTION VALUES
                (1, 'Physics', NULL, NULL, 0),
                (2, 'Nuclear', 1, NULL, 0),
                (3, 'Smart Recent', NULL, 'year > 2020', 0);
            INSERT INTO ZCOLLECTIONITEM VALUES (1, 2, 1, 0), (2, 1, 2, 0);

            INSERT INTO ZKEYWORD VALUES (1, 'Radiochemistry'), (2, 'Nobel');
            INSERT INTO ZKEYWORDITEM VALUES (1, 1, 1), (2, 2, 1);

            INSERT INTO ZPDF VALUES
                (1, 1, '2022/Curie/radium.pdf', 'Full Text PDF', 'application/pdf', 1, 0),
                (2, 1, '../outside.pdf', 'Traversal PDF', 'application/pdf', 0, 0);

            INSERT INTO ZNOTE VALUES
                (1, 1, 'Lab Note', 'Observed luminescence in pitchblende residue.', 662700000.0, 662700000.0, 0);

            INSERT INTO ZANNOTATION VALUES
                (1, 1, 1, 'highlight', 'Radium emits spontaneous radiation', 'Verify dose rate', '3', 2, '{{72, 600}, {240, 18}}', 'Marie', 662700000.0, 0);
            COMMIT;",
        )
        .unwrap();
        db_path
    }

    #[test]
    fn import_papers3_bundle_dry_run_copy_and_idempotency() {
        let tmp = TempDir::new("zn-p3-bundle");
        let bundle = tmp.0.join("Library.papers3");
        std::fs::create_dir_all(&bundle).unwrap();
        let db_path = build_papers3_fixture(&bundle);

        let target_db_file = tmp.0.join("zinc.sqlite").to_string_lossy().into_owned();
        let target_db = RusqliteBackend::open_library(&target_db_file).unwrap();

        // 1. Dry-run directly against Database.papersdb file path.
        let dry = import_papers3(
            &target_db,
            &db_path,
            &Papers3ImportOptions {
                dry_run: true,
                target_db_file: Some(target_db_file.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.format, "papers3");
        assert_eq!(dry.created, 2); // excludes bundle-only journal & trashed draft
        assert_eq!(dry.collections, 2); // excludes Smart Recent (has ZPREDICATE)
        assert_eq!(dry.tags, 2);
        assert_eq!(dry.notes, 1);
        assert_eq!(dry.attachments, 1);
        assert_eq!(dry.annotations, 1);
        assert_eq!(dry.missing_files, 1); // rejected `../outside.pdf`
        assert!(dry.warnings.iter().any(|w| w.contains("unsafe Papers 3 file path")));
        assert!(
            target_db
                .query_rows("SELECT * FROM items", &[])
                .unwrap()
                .is_empty()
        );

        // 2. Real import against `.papers3` bundle directory with progress callback.
        let phases = std::cell::RefCell::new(Vec::new());
        let report = import_papers3_with_progress(
            &target_db,
            &bundle,
            &Papers3ImportOptions {
                copy_files: true,
                target_db_file: Some(target_db_file.clone()),
                collection_name: Some(Some("Papers 3 Library".to_owned())),
                ..Default::default()
            },
            Some(&|p| phases.borrow_mut().push(p.phase.clone())),
        )
        .unwrap();
        let phases = phases.into_inner();

        assert!(!report.dry_run);
        assert_eq!(report.created, 2);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.collections, 2);
        assert_eq!(report.tags, 2);
        assert_eq!(report.notes, 1);
        assert_eq!(report.attachments, 1);
        assert_eq!(report.annotations, 1);
        assert_eq!(report.missing_files, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.items_by_type.get("journalArticle"), Some(&1));
        assert_eq!(report.items_by_type.get("book"), Some(&1));
        assert!(phases.contains(&"read".to_owned()));
        assert!(phases.contains(&"items".to_owned()));
        assert!(phases.contains(&"annotations".to_owned()));

        // Verify JournalArticle fields, CoreData epoch date, ZBUNDLE join, and ZPRIORITY author ordering.
        let rows = target_db
            .query_rows(
                "SELECT key, data FROM items WHERE title = 'Isolation of Radium'",
                &[],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        let art_key = rows[0].get_str("key").unwrap().to_owned();
        let art: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
        assert_eq!(art["itemType"], "journalArticle");
        assert_eq!(art["date"], "2022-01-01");
        assert_eq!(art["publicationTitle"], "Nature");
        assert_eq!(art["ISSN"], "0028-0836");
        assert_eq!(art["publisher"], "Nature Portfolio");
        assert_eq!(art["volume"], "601");
        assert_eq!(art["issue"], "7891");
        assert_eq!(art["pages"], "101-109");
        assert_eq!(art["DOI"], "10.1038/s41586-022-00001-1");
        assert_eq!(art["citationKey"], "curie2022radium");
        let creators = art["creators"].as_array().unwrap();
        assert_eq!(creators.len(), 3);
        assert_eq!(creators[0]["firstName"], "Marie");
        assert_eq!(creators[0]["lastName"], "Curie");
        assert_eq!(creators[1]["firstName"], "Pierre");
        assert_eq!(creators[1]["lastName"], "Curie");
        assert_eq!(creators[2]["name"], "Institut du Radium");

        // Verify trashed record was NOT imported.
        assert!(
            target_db
                .query_rows("SELECT 1 FROM items WHERE title = 'Trashed Draft'", &[])
                .unwrap()
                .is_empty()
        );

        // Verify nested collections (`Papers 3 Library` -> `Physics` -> `Nuclear`).
        let nested = target_db
            .query_rows(
                "SELECT c.name AS child, p.name AS parent FROM collections c JOIN collections p ON p.key = c.parent_key WHERE c.name = 'Nuclear'",
                &[],
            )
            .unwrap();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].get_str("parent"), Some("Physics"));

        // Verify child note imported.
        let notes = target_db
            .query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
                &[SqlValue::Text(art_key.clone())],
            )
            .unwrap();
        assert_eq!(notes.len(), 1);
        let note_data: Value = serde_json::from_str(notes[0].get_str("data").unwrap()).unwrap();
        assert!(note_data["note"].as_str().unwrap().contains("pitchblende residue"));

        // Verify PDF copied into Zinc storage & annotation linked to it.
        let atts = target_db
            .query_rows(
                "SELECT a.item_key, a.link_mode, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ?",
                &[SqlValue::Text(art_key)],
            )
            .unwrap();
        assert_eq!(atts.len(), 1);
        let att_key = atts[0].get_str("item_key").unwrap().to_owned();
        assert_eq!(atts[0].get_str("link_mode"), Some("imported_file"));
        let stored_path = atts[0].get_str("path").unwrap();
        assert!(Path::new(stored_path).exists());
        assert_eq!(std::fs::read(stored_path).unwrap(), b"%PDF-1.5 papers3 radium");

        let anns = target_db
            .query_rows(
                "SELECT data FROM annotations WHERE attachment_key = ?",
                &[SqlValue::Text(att_key)],
            )
            .unwrap();
        assert_eq!(anns.len(), 1);
        let ann: Value = serde_json::from_str(anns[0].get_str("data").unwrap()).unwrap();
        assert_eq!(ann["type"], "highlight");
        assert_eq!(ann["color"], "#2ea8e5"); // code "3" = blue
        assert_eq!(ann["position"]["pageIndex"], 1); // 1-based ZPAGENUMBER 2 -> 0-based 1
        assert_eq!(ann["position"]["rects"][0], serde_json::json!([72.0, 600.0, 312.0, 618.0]));
        assert_eq!(ann["text"], "Radium emits spontaneous radiation");
        assert_eq!(ann["comment"], "Verify dose rate");

        // Verify FTS index updated.
        let hits = target_db
            .query_rows(
                "SELECT count(*) AS c FROM search WHERE search MATCH 'Radium'",
                &[],
            )
            .unwrap()[0]
            .get_i64("c")
            .unwrap();
        assert_eq!(hits, 1);

        // 3. Re-import is idempotent (skips existing UUIDs).
        let reimport = import_papers3(
            &target_db,
            &bundle,
            &Papers3ImportOptions {
                target_db_file: Some(target_db_file),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reimport.created, 0);
        assert_eq!(reimport.skipped, 2);
    }

    #[test]
    fn papers3_helpers_parse_dates_bounds_types_and_block_traversal() {
        // CoreData epoch: 0.0 -> 2001-01-01
        assert_eq!(parse_papers3_date(Some(&SqlValue::Real(0.0))), "2001-01-01");
        // Plain year integer
        assert_eq!(parse_papers3_date(Some(&SqlValue::Integer(1999))), "1999");
        // Papers 3 MTDate string
        assert_eq!(
            parse_papers3_date(Some(&SqlValue::Text("9920200315120000000000222000".to_owned()))),
            "2020-03-15"
        );
        assert_eq!(
            parse_papers3_date(Some(&SqlValue::Text("9920190000000000000000000000".to_owned()))),
            "2019"
        );

        let rects = parse_papers3_bounds("{{10, 20}, {100, 15}}; {{10, 40}, {80, 15}}");
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0], [10.0, 20.0, 110.0, 35.0]);
        assert_eq!(rects[1], [10.0, 40.0, 90.0, 55.0]);

        assert_eq!(
            map_papers3_type(Some(&SqlValue::Integer(400)), Some(&SqlValue::Integer(403)), true),
            "conferencePaper"
        );
        assert_eq!(
            map_papers3_type(Some(&SqlValue::Integer(700)), Some(&SqlValue::Integer(702)), false),
            "thesis"
        );
        assert_eq!(
            map_papers3_type(Some(&SqlValue::Text("BookChapter".to_owned())), None, true),
            "bookSection"
        );

        assert!(sanitize_papers3_rel_path("../secret.pdf").is_none());
        assert!(sanitize_papers3_rel_path("/etc/passwd").is_none());
        assert!(sanitize_papers3_rel_path("C:\\evil.pdf").is_none());
        assert!(sanitize_papers3_rel_path("a\0b.pdf").is_none());
        assert_eq!(
            sanitize_papers3_rel_path("2022\\Curie\\radium.pdf").as_deref(),
            Some("2022/Curie/radium.pdf")
        );
    }

    #[test]
    fn import_papers3_alternate_schema_linked_files_and_error_cases() {
        let tmp = TempDir::new("zn-p3-alt");
        let files_dir = tmp.0.join("Files");
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::write(files_dir.join("alt.pdf"), b"%PDF-1.4 alt").unwrap();

        // Alternate Papers 3.x revision: text ZBUNDLE, ZINDEX on ZORDEREDAUTHOR, inline ZNOTES,
        // ZPAGEINDEX + JSON ZRECTS on ZANNOTATION.
        let db_path = tmp.0.join("Database.papersdb");
        let db = RusqliteBackend::open_file(&db_path.to_string_lossy()).unwrap();
        db.execute_batch(
            "CREATE TABLE ZPUBLICATION (
                Z_PK INTEGER PRIMARY KEY, ZTYPE TEXT, ZTITLE TEXT, ZPUBLICATIONDATE TEXT,
                ZBUNDLE TEXT, ZPAGES TEXT, ZNOTES TEXT, ZKEYWORDSTRING TEXT
             );
             CREATE TABLE ZAUTHOR (Z_PK INTEGER PRIMARY KEY, ZFULLNAME TEXT);
             CREATE TABLE ZORDEREDAUTHOR (Z_PK INTEGER PRIMARY KEY, ZPUBLICATION INTEGER, ZAUTHOR INTEGER, ZINDEX INTEGER);
             CREATE TABLE ZPDF (Z_PK INTEGER PRIMARY KEY, ZPUBLICATION INTEGER, ZPATH TEXT);
             CREATE TABLE ZANNOTATION (Z_PK INTEGER PRIMARY KEY, ZPUBLICATION INTEGER, ZTYPE TEXT, ZSELECTEDTEXT TEXT, ZCOMMENT TEXT, ZCOLOR TEXT, ZPAGEINDEX INTEGER, ZRECTS TEXT);
             INSERT INTO ZPUBLICATION VALUES (1, 'JournalArticle', 'MTDate Study', '9920210412000000000000222000', 'The BMJ', 'e1234', 'Inline observation', 'surgery, outcomes');
             INSERT INTO ZAUTHOR VALUES (1, 'Lovelace, Ada'), (2, 'Turing, Alan');
             INSERT INTO ZORDEREDAUTHOR VALUES (1, 1, 2, 2), (2, 1, 1, 1);
             INSERT INTO ZPDF VALUES (1, 1, 'Files/alt.pdf');
             INSERT INTO ZANNOTATION VALUES (1, 1, 'underline', 'Key passage', 'Check CI', '#ff6666', 4, '[[50, 100, 300, 115]]');",
        )
        .unwrap();

        let target_db = RusqliteBackend::open_library(":memory:").unwrap();

        // Missing source returns 404.
        let err404 = import_papers3(&target_db, tmp.0.join("missing.papers3"), &Papers3ImportOptions::default())
            .unwrap_err();
        assert!(matches!(err404, CoreError::Http { status: 404, .. }));

        let report = import_papers3(
            &target_db,
            &db_path,
            &Papers3ImportOptions {
                copy_files: false,
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.created, 1);
        assert_eq!(report.tags, 2);
        assert_eq!(report.notes, 1);
        assert_eq!(report.attachments, 1);
        assert_eq!(report.annotations, 1);
        assert!(report.errors.is_empty());

        let item_row = target_db
            .query_rows("SELECT data FROM items WHERE title = 'MTDate Study'", &[])
            .unwrap();
        let item: Value = serde_json::from_str(item_row[0].get_str("data").unwrap()).unwrap();
        assert_eq!(item["date"], "2021-04-12");
        assert_eq!(item["publicationTitle"], "The BMJ");
        assert_eq!(item["pages"], "e1234");
        assert_eq!(item["creators"][0]["firstName"], "Ada");
        assert_eq!(item["creators"][0]["lastName"], "Lovelace");
        assert_eq!(item["creators"][1]["lastName"], "Turing");

        let att_row = target_db
            .query_rows("SELECT link_mode, path FROM attachments", &[])
            .unwrap();
        assert_eq!(att_row[0].get_str("link_mode"), Some("linked_file"));
        assert!(att_row[0].get_str("path").unwrap().ends_with("alt.pdf"));

        let ann_row = target_db
            .query_rows("SELECT data FROM annotations", &[])
            .unwrap();
        let ann: Value = serde_json::from_str(ann_row[0].get_str("data").unwrap()).unwrap();
        assert_eq!(ann["type"], "underline");
        assert_eq!(ann["color"], "#ff6666");
        assert_eq!(ann["position"]["pageIndex"], 4);
    }
}
