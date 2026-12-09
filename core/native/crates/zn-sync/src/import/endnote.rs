// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native pure-Rust EndNote 20/21/25 (`.enl` + `.Data/` & `.enlx` ZIP) SQLite importer.
//!
//! Reads EndNote 20/21/25's SQLite database (`<Library>.Data/sdb/sdb.eni`) read-only via a
//! safe snapshot, dynamically inspects table schemas (`PRAGMA table_info`) so minor schema
//! differences across EndNote 20, 21, and 25 never crash, imports references, creators,
//! keywords/tags, child notes, nested Group Sets / Custom Groups, and `.Data/PDF/` file
//! attachments, and unpacks `.enlx` compressed libraries safely using `zn-epub`'s
//! zip-bomb- and path-traversal-guarded `ZipArchive`.
//!
//! Legacy EndNote X9 and earlier libraries (which store references in MyISAM `.MYD`/`.frm`
//! binary tables rather than SQLite 3) are detected and rejected with an actionable guide
//! instructing the user to export **File > Export > XML** alongside `.Data/PDF/`.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::import::zotero::ImportProgress;
use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::{creator_type_for, field_for, has_field, has_item_type};
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::join_path;
use zn_base::util::venue::venue_of;
use zn_db::files::storage::{
    FilesConfig, StorageView, generate_key, guess_content_type, now_iso_utc, path_basename,
    safe_filename, secs_to_iso_utc, storage_target_for_with, stored_form_for_new_link,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{own_storage_dir, storage_view};

/// SQLite 3 file magic header (first 16 bytes of every valid SQLite 3 database).
pub const SQLITE3_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Default safety limits when unpacking `.enlx` ZIP archives.
#[cfg(not(target_arch = "wasm32"))]
pub const ENLX_DEFAULT_ZIP_LIMITS: zn_epub::ZipLimits = zn_epub::ZipLimits {
    max_entry_bytes: 256 * 1024 * 1024,            // 256 MiB per file
    max_total_uncompressed_bytes: 2 * 1024 * 1024 * 1024, // 2 GiB total
    max_entries: 100_000,
};

fn default_true() -> bool {
    true
}

/// Options controlling a native EndNote 20/21/25 library import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndnoteImportOptions {
    /// Copy attachment files into Zinc's storage folder (`true`, default) or link to them
    /// in place (`false`). For `.enlx` archives, files are always copied because the unpacked
    /// archive lives in a temporary directory.
    #[serde(default = "default_true")]
    pub copy_files: bool,
    /// Parse, validate, and compute counts without modifying `target_db` or copying files.
    #[serde(default)]
    pub dry_run: bool,
    /// Optional root collection name:
    /// - `None`: create a default root collection (`"Imported YYYY-MM-DD"` or library name).
    /// - `Some(None)`: do not wrap imported items/groups in a root collection.
    /// - `Some(Some(name))`: create a root collection with `name`.
    #[serde(default)]
    pub collection_name: Option<Option<String>>,
    /// Existing collection key in `target_db` to import into.
    #[serde(default)]
    pub collection_key: Option<String>,
    /// Target Zinc library SQLite file path (used to locate `<db_dir>/storage` for copied files).
    #[serde(default)]
    pub db_file: Option<String>,
    /// Optional Zotero profiles directory for relative-link base path resolution.
    #[serde(default)]
    pub profiles_dir: Option<String>,
    /// Optional explicit attachment storage directory override (takes precedence over `db_file`).
    #[serde(default)]
    pub storage_dir: Option<String>,
}

impl Default for EndnoteImportOptions {
    fn default() -> Self {
        Self {
            copy_files: true,
            dry_run: false,
            collection_name: None,
            collection_key: None,
            db_file: None,
            profiles_dir: None,
            storage_dir: None,
        }
    }
}

/// Summary report returned by [`import_endnote`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndnoteImportReport {
    /// `"endnote"` for `.enl`/`.Data`/`sdb.eni` or `"endnote-enlx"` for `.enlx` archives.
    pub format: String,
    /// Number of top-level bibliographic items created (or that would be created in `dry_run`).
    pub created: usize,
    /// Total references skipped (duplicates + invalid/empty records).
    pub skipped: usize,
    /// References skipped because they already exist in Zinc (`endnoteDB:<id>` or DOI).
    pub duplicates: usize,
    /// References excluded because they are in EndNote's Trash (`trash_refs` / `trash_state`).
    pub trashed: usize,
    /// Number of collections (Group Sets + Custom Groups, excluding root) created.
    pub collections: usize,
    /// Number of child note items created (from `notes` and `research_notes`).
    pub notes: usize,
    /// Number of item tags created (from `keywords`).
    pub tags: usize,
    /// Number of file attachments imported (copied or linked).
    pub attachments: usize,
    /// Number of attachment references whose underlying file could not be found on disk.
    pub missing_files: usize,
    /// Counts of imported top-level items grouped by canonical Zinc `itemType`.
    pub items_by_type: BTreeMap<String, usize>,
    /// Root collection key used for this import, if any.
    pub collection_key: Option<String>,
    /// Whether this run was a dry run.
    pub dry_run: bool,
    /// Non-fatal per-record or per-attachment warnings/errors.
    pub errors: Vec<String>,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

// ---------------------------------------------------------------- header & legacy detection

/// Returns `true` if `header` begins with the 16-byte SQLite 3 magic string.
pub fn is_sqlite3_header(header: &[u8]) -> bool {
    header.len() >= SQLITE3_HEADER.len() && &header[..SQLITE3_HEADER.len()] == SQLITE3_HEADER
}

/// Plain-language actionable error message for legacy EndNote X9 and earlier libraries.
pub fn legacy_endnote_error_message() -> String {
    "This EndNote library uses the legacy EndNote X9 (or earlier) MyISAM binary database format, \
     which cannot be read directly. In EndNote, export your library using File > Export > XML \
     alongside your .Data/PDF/ folder, then import that XML file in Zinc."
        .to_owned()
}

// ---------------------------------------------------------------- reference type & field helpers

/// Maps an EndNote numeric `reference_type` ID (EndNote 20/21/25 SQLite & XML IDs) to a
/// canonical Zotero/Zinc `itemType`.
pub fn map_endnote_ref_type(ref_type: i64) -> &'static str {
    let mapped = match ref_type {
        // EndNote 20/21/25 SQLite uses 0 for Journal Article; XML uses 17; 43 is Electronic Article.
        0 | 17 | 43 => "journalArticle",
        2 => "artwork",
        3 | 21 => "film",
        4 => "bill",
        5 => "bookSection",
        6 | 28 | 44 => "book",
        7 => "case",
        9 => "computerProgram",
        10 | 47 => "conferencePaper",
        12 => "webpage",
        13 | 45 | 55 => "document",
        14 => "hearing",
        19 => "magazineArticle",
        20 => "map",
        23 => "newspaperArticle",
        25 => "patent",
        26 => "letter",
        27 | 46 | 53 => "report",
        31 | 50 => "statute",
        32 => "thesis",
        34 | 36 => "manuscript",
        48 => "videoRecording",
        51 => "dictionaryEntry",
        52 => "encyclopediaArticle",
        54 => "audioRecording",
        56 => "blogPost",
        58 => "standard",
        59 => "dataset",
        60 => "podcast",
        63 => "interview",
        66 => "tvBroadcast",
        _ => "document",
    };
    if has_item_type(mapped) {
        mapped
    } else {
        "document"
    }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Parses an EndNote newline-delimited creator field (`author`, `secondary_author`,
/// `tertiary_author`, etc.) into Zotero/Zinc creator JSON objects.
///
/// Handles:
/// - `"Last, First"` / `"Last, First M."` -> `{ creatorType, firstName, lastName }`
/// - `"World Health Organization"` (no comma) -> `{ creatorType, name }`
/// - `"World Health Organization,"` (EndNote trailing-comma institutional syntax) -> `{ creatorType, name }`
/// - `"Department of Health,, UK"` (EndNote double-comma institutional syntax) -> `{ creatorType, name: "Department of Health, UK" }`
pub fn parse_endnote_creators(raw: &str, creator_type: &str) -> Vec<Value> {
    let norm = normalize_newlines(raw);
    let mut out = Vec::new();
    for line in norm.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut obj = Map::new();
        obj.insert(
            "creatorType".to_owned(),
            Value::String(creator_type.to_owned()),
        );
        if trimmed.contains(",,") {
            let org = trimmed.replace(",,", ",").trim_end_matches(',').trim().to_owned();
            if !org.is_empty() {
                obj.insert("name".to_owned(), Value::String(org));
                out.push(Value::Object(obj));
            }
        } else if let Some(comma) = trimmed.find(',') {
            let before = trimmed[..comma].trim();
            let after = trimmed[comma + 1..].trim();
            if after.is_empty() {
                // EndNote trailing comma marks a single-field corporate/institutional author.
                let org = before.trim_end_matches(',').trim();
                if !org.is_empty() {
                    obj.insert("name".to_owned(), Value::String(org.to_owned()));
                    out.push(Value::Object(obj));
                }
            } else if before.is_empty() {
                obj.insert("name".to_owned(), Value::String(after.to_owned()));
                out.push(Value::Object(obj));
            } else {
                obj.insert("firstName".to_owned(), Value::String(after.to_owned()));
                obj.insert("lastName".to_owned(), Value::String(before.to_owned()));
                out.push(Value::Object(obj));
            }
        } else {
            obj.insert("name".to_owned(), Value::String(trimmed.to_owned()));
            out.push(Value::Object(obj));
        }
    }
    out
}

/// Parses EndNote newline-separated (and optionally semicolon-separated) keywords into
/// deduplicated tag strings.
pub fn parse_endnote_keywords(raw: &str) -> Vec<String> {
    let norm = normalize_newlines(raw);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in norm.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(';') {
            for part in trimmed.split(';') {
                let p = part.trim();
                if !p.is_empty() && seen.insert(p.to_owned()) {
                    out.push(p.to_owned());
                }
            }
        } else if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Converts a plain-text EndNote note (`notes` or `research_notes`) into safe Zinc HTML.
pub fn endnote_note_to_html(raw: &str) -> String {
    let norm = normalize_newlines(raw);
    let trimmed = norm.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let escape = |s: &str| -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                _ => out.push(ch),
            }
        }
        out
    };
    let paragraphs: Vec<String> = trimmed
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let body = p
                .split('\n')
                .map(|l| escape(l.trim_end()))
                .collect::<Vec<_>>()
                .join("<br/>");
            format!("<p>{body}</p>")
        })
        .collect();
    paragraphs.join("\n")
}

fn month_number(tok: &str) -> Option<u32> {
    match tok.trim_end_matches('.').to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_day_token(tok: &str) -> Option<u32> {
    let clean = tok.trim_matches(|c: char| !c.is_ascii_digit());
    if clean.is_empty() || clean.len() > 2 {
        return None;
    }
    let d: u32 = clean.parse().ok()?;
    (1..=31).contains(&d).then_some(d)
}

/// Combines EndNote's `year` and `date` columns into a clean bibliographic date string.
pub fn normalize_endnote_date(year_raw: &str, date_raw: &str) -> String {
    let year = year_raw.trim();
    let date = date_raw.trim();
    if year.is_empty() {
        return date.to_owned();
    }
    if date.is_empty() {
        return year.to_owned();
    }
    let year4 = if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) {
        Some(year)
    } else {
        None
    };

    if let Some(y) = year4 {
        // If `date` already starts with or contains `y`, avoid duplicating the year.
        if date.contains(y) {
            return date.to_owned();
        }
        // Try parsing simple `"Mar 15"`, `"15 Mar"`, `"March"`, `"03/15"`, `"03-15"` patterns.
        let tokens: Vec<&str> = date
            .split(|c: char| c.is_ascii_whitespace() || c == ',' || c == '/' || c == '-')
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.len() == 1
            && let Some(m) = month_number(tokens[0])
        {
            return format!("{y}-{m:02}");
        }
        if tokens.len() == 2 {
            if let (Some(m), Some(d)) = (month_number(tokens[0]), parse_day_token(tokens[1])) {
                return format!("{y}-{m:02}-{d:02}");
            }
            if let (Some(d), Some(m)) = (parse_day_token(tokens[0]), month_number(tokens[1])) {
                return format!("{y}-{m:02}-{d:02}");
            }
        }
        return format!("{y} {date}");
    }

    if date.contains(year) {
        date.to_owned()
    } else {
        format!("{year} {date}")
    }
}

/// Strips `doi:`, `https://doi.org/`, `http://dx.doi.org/` prefixes and trims whitespace.
pub fn normalize_doi(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi.org/",
        "doi:",
    ] {
        if lower.starts_with(prefix) {
            s = s[prefix.len()..].trim();
            break;
        }
    }
    if s.starts_with("10.") && s.contains('/') && s.len() >= 7 {
        Some(s.to_owned())
    } else {
        None
    }
}

/// Returns `true` if `s` looks like an 8-character ISSN (`NNNN-NNNX` or `NNNNNNNX`).
fn is_issn(s: &str) -> bool {
    let clean = s.trim();
    let b = clean.as_bytes();
    if b.len() == 9
        && b[4] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..8].iter().all(u8::is_ascii_digit)
        && (b[8].is_ascii_digit() || matches!(b[8], b'X' | b'x'))
    {
        return true;
    }
    if b.len() == 8
        && b[0..7].iter().all(u8::is_ascii_digit)
        && (b[7].is_ascii_digit() || matches!(b[7], b'X' | b'x'))
    {
        return true;
    }
    false
}

/// Sanitizes an EndNote `internal-pdf://...` (or relative) path into safe POSIX relative
/// path segments beneath `<Library>.Data/PDF/`.
///
/// Rejects empty paths, NUL bytes, Windows drive prefixes, absolute paths, and `..`
/// path traversal segments.
pub fn sanitize_internal_pdf_path(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty attachment path".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("attachment path contains NUL byte".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = if lower.starts_with("internal-pdf://") {
        &trimmed["internal-pdf://".len()..]
    } else if lower.starts_with("internal-pdf:/") {
        &trimmed["internal-pdf:/".len()..]
    } else if lower.starts_with("internal-pdf:") {
        &trimmed["internal-pdf:".len()..]
    } else {
        trimmed
    };

    let unified = stripped.replace('\\', "/");
    let without_leading = unified.trim_start_matches('/');
    let b = without_leading.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Err(format!(
            "internal-pdf path must not contain a drive prefix: {raw}"
        ));
    }

    let mut segs = Vec::new();
    for seg in without_leading.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!(
                "attachment path attempts directory traversal: {raw}"
            ));
        }
        segs.push(seg.to_owned());
    }
    if segs.is_empty() {
        return Err(format!("attachment path has no file component: {raw}"));
    }
    Ok(segs)
}

fn sql_val_string(v: &SqlValue) -> String {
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

fn row_str(row: &SqlRow, col: &str) -> String {
    row.get(col).map(sql_val_string).unwrap_or_default()
}

fn row_i64(row: &SqlRow, col: &str) -> Option<i64> {
    match row.get(col)? {
        SqlValue::Integer(i) => Some(*i),
        SqlValue::Real(f) if f.is_finite() => Some(*f as i64),
        SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn append_extra(data: &mut Map<String, Value>, line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let cur = data
        .get("extra")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if cur.split('\n').any(|l| l == trimmed) {
        return;
    }
    let next = if cur.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{cur}\n{trimmed}")
    };
    data.insert("extra".to_owned(), Value::String(next));
}

fn set_schema_field(
    data: &mut Map<String, Value>,
    item_type: &str,
    base_field: &str,
    value: &str,
    extra_label: Option<&str>,
) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(target) = field_for(item_type, base_field) {
        data.entry(target.to_owned())
            .or_insert_with(|| Value::String(trimmed.to_owned()));
        return true;
    }
    if let Some(label) = extra_label {
        append_extra(data, &format!("{label}: {trimmed}"));
    }
    false
}

fn set_first_supported_field(
    data: &mut Map<String, Value>,
    item_type: &str,
    candidates: &[&str],
    value: &str,
    extra_label: Option<&str>,
) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    for &cand in candidates {
        if has_field(item_type, cand) {
            data.entry(cand.to_owned())
                .or_insert_with(|| Value::String(trimmed.to_owned()));
            return true;
        }
    }
    if let Some(label) = extra_label {
        append_extra(data, &format!("{label}: {trimmed}"));
    }
    false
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

fn parse_timestamp_iso(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<i64>() {
        if n > 0 {
            return Some(secs_to_iso_utc(n));
        }
        return None;
    }
    // Accept ISO-like date/time strings directly.
    if t.len() >= 10 && t.as_bytes()[4] == b'-' && t.as_bytes()[7] == b'-' {
        if t.contains('T') {
            return Some(t.to_owned());
        }
        return Some(format!("{}Z", t.replace(' ', "T")));
    }
    None
}

// ---------------------------------------------------------------- dynamic SQLite schema inspection

#[derive(Debug, Default)]
struct SchemaIndex {
    /// lower_table_name -> actual table name
    tables: HashMap<String, String>,
    /// lower_table_name -> (lower_col_name -> actual col name)
    columns: HashMap<String, HashMap<String, String>>,
}

impl SchemaIndex {
    fn inspect(src: &dyn SqlBackend) -> CoreResult<Self> {
        let mut idx = Self::default();
        let rows = src.query_rows(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view')",
            &[],
        )?;
        for r in rows {
            if let Some(name) = r.get_str("name") {
                let lower = name.to_ascii_lowercase();
                idx.tables.insert(lower.clone(), name.to_owned());
                let pragma_sql = format!("PRAGMA table_info(\"{}\")", name.replace('"', "\"\""));
                if let Ok(col_rows) = src.query_rows(&pragma_sql, &[]) {
                    let mut col_map = HashMap::new();
                    for cr in col_rows {
                        if let Some(cname) = cr.get_str("name") {
                            col_map.insert(cname.to_ascii_lowercase(), cname.to_owned());
                        }
                    }
                    idx.columns.insert(lower, col_map);
                }
            }
        }
        Ok(idx)
    }

    fn table(&self, name: &str) -> Option<&str> {
        self.tables.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    fn col(&self, table: &str, col: &str) -> Option<&str> {
        self.columns
            .get(&table.to_ascii_lowercase())?
            .get(&col.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn first_col(&self, table: &str, candidates: &[&str]) -> Option<&str> {
        for &c in candidates {
            if let Some(actual) = self.col(table, c) {
                return Some(actual);
            }
        }
        None
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// ---------------------------------------------------------------- Zinc SQL write helpers

fn create_collection_sql(
    db: &dyn SqlBackend,
    name: &str,
    parent_key: Option<&str>,
) -> CoreResult<String> {
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let parent_val = parent_key
        .map(|s| SqlValue::Text(s.to_owned()))
        .unwrap_or(SqlValue::Null);
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, 1)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name.trim().to_owned()),
            parent_val,
        ],
    )?;
    Ok(key)
}

fn insert_item_sql(
    db: &dyn SqlBackend,
    mut data: Map<String, Value>,
    parent_key: Option<&str>,
    collections: &[String],
) -> CoreResult<String> {
    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let now = now_iso_utc();
    let date_added = data
        .get("dateAdded")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&now)
        .to_owned();
    let date_modified = data
        .get("dateModified")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&now)
        .to_owned();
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
        .unwrap_or("")
        .to_owned();
    if title.is_empty()
        && item_type == "note"
        && let Some(note_html) = data.get("note").and_then(Value::as_str)
    {
        title = zn_search::extract::html::strip_html(note_html)
            .chars()
            .take(120)
            .collect();
    }
    let creators_summary = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|cs| derive_creators_summary(cs))
        .unwrap_or_default();
    let year = parse_year_4(data.get("date").and_then(Value::as_str));
    let publication = venue_of(&data, Some(&item_type));
    let data_json = Value::Object(data).to_string();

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

    for (t, ty) in clean_tags {
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(t),
                SqlValue::Integer(ty),
            ],
        )?;
    }
    for ck in uniq_colls {
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(ck), SqlValue::Text(key.clone())],
        )?;
    }
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn add_endnote_file_sql(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    copy_files: bool,
    src_path: &str,
    parent_key: &str,
    orig_name: &str,
    display_title: Option<&str>,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<()> {
    let raw_name = if orig_name.is_empty() {
        path_basename(src_path)
    } else {
        orig_name
    };
    let name = safe_filename(raw_name);
    let content_type = guess_content_type(&name);

    let mut key = generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = generate_key();
    }
    let now = now_iso_utc();
    let stored: String;
    let final_mode: String;
    let mut title = display_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.clone());
    let mut tag: Option<String> = None;

    let db_path: String = if copy_files {
        let t = storage_target_for_with(
            db,
            storage_v,
            own_dir,
            &zn_db::files::storage::TargetRequest {
                key: key.clone(),
                name: name.clone(),
                parent_key: Some(parent_key.to_owned()),
                collection_key: None,
                force: false,
                keep_name: false,
            },
            &|p| fs.exists(p),
        )?;
        final_mode = t.mode;
        stored = t.path;
        if let Some(ti) = t.title {
            title = ti;
        }
        tag = t.tag;
        fs.create_dir_all(&t.dir)?;
        copy_verified(src_path, &stored)?;
        if let Some(copy_to) = t.copy_to {
            let _ = fs.create_dir_all(&copy_to.dir);
            let _ = copy_verified(&stored, &copy_to.path);
        }
        if final_mode == "linked_file" {
            stored_form_for_new_link(cfg, zotero_base, &stored)
        } else {
            stored.clone()
        }
    } else {
        final_mode = "linked_file".to_owned();
        stored = src_path.to_owned();
        stored.clone()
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
    Ok(())
}

// ---------------------------------------------------------------- group hierarchy model

#[derive(Debug, Clone)]
struct EndnoteGroupNode {
    name: String,
    parent: Option<GroupNodeId>,
    is_dynamic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GroupNodeId {
    Set(i64),
    Group(i64),
}

fn load_group_hierarchy(
    src: &dyn SqlBackend,
    schema: &SchemaIndex,
) -> (HashMap<GroupNodeId, EndnoteGroupNode>, HashMap<i64, Vec<i64>>) {
    let mut nodes: HashMap<GroupNodeId, EndnoteGroupNode> = HashMap::new();
    let mut ref_to_groups: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut groups_with_static_refs: HashSet<i64> = HashSet::new();

    // 1. Load static group_refs memberships first so we know which groups actually hold items.
    if let Some(gr_table) = schema.table("group_refs")
        && let (Some(gid_col), Some(rid_col)) = (
            schema.first_col(gr_table, &["group_id", "groups_id", "groupid"]),
            schema.first_col(gr_table, &["refs_id", "ref_id", "reference_id", "refid"]),
        )
    {
        let sql = format!(
            "SELECT {} AS gid, {} AS rid FROM {}",
            quote_ident(gid_col),
            quote_ident(rid_col),
            quote_ident(gr_table)
        );
        if let Ok(rows) = src.query_rows(&sql, &[]) {
            for r in rows {
                if let (Some(gid), Some(rid)) = (row_i64(&r, "gid"), row_i64(&r, "rid")) {
                    groups_with_static_refs.insert(gid);
                    let entry = ref_to_groups.entry(rid).or_default();
                    if !entry.contains(&gid) {
                        entry.push(gid);
                    }
                }
            }
        }
    }

    // 2. Load optional `group_sets` table.
    let has_group_sets_table = if let Some(gs_table) = schema.table("group_sets") {
        if let (Some(id_col), Some(name_col)) = (
            schema.first_col(gs_table, &["id", "group_set_id", "set_id"]),
            schema.first_col(gs_table, &["name", "title", "group_set_name"]),
        ) {
            let sql = format!(
                "SELECT {} AS id, {} AS name FROM {}",
                quote_ident(id_col),
                quote_ident(name_col),
                quote_ident(gs_table)
            );
            if let Ok(rows) = src.query_rows(&sql, &[]) {
                for r in rows {
                    if let Some(id) = row_i64(&r, "id") {
                        let name = row_str(&r, "name").trim().to_owned();
                        nodes.insert(
                            GroupNodeId::Set(id),
                            EndnoteGroupNode {
                                name: if name.is_empty() {
                                    format!("Group Set {id}")
                                } else {
                                    name
                                },
                                parent: None,
                                is_dynamic: false,
                            },
                        );
                    }
                }
            }
        }
        true
    } else {
        false
    };

    // 3. Load `groups` table.
    if let Some(g_table) = schema.table("groups")
        && let (Some(id_col), Some(name_col)) = (
            schema.first_col(g_table, &["id", "group_id"]),
            schema.first_col(g_table, &["name", "title", "group_name"]),
        )
    {
        let parent_col = schema.first_col(g_table, &["group_set_id", "parent_id", "set_id"]);
        let type_col = schema.first_col(g_table, &["type", "group_type"]);
        let query_col = schema.first_col(g_table, &["query", "search_criteria", "smart_query"]);
        let is_smart_col = schema.first_col(g_table, &["is_smart", "smart"]);

        let mut select_parts = vec![
            format!("{} AS id", quote_ident(id_col)),
            format!("{} AS name", quote_ident(name_col)),
        ];
        if let Some(c) = parent_col {
            select_parts.push(format!("{} AS parent_id", quote_ident(c)));
        }
        if let Some(c) = type_col {
            select_parts.push(format!("{} AS gtype", quote_ident(c)));
        }
        if let Some(c) = query_col {
            select_parts.push(format!("{} AS gquery", quote_ident(c)));
        }
        if let Some(c) = is_smart_col {
            select_parts.push(format!("{} AS is_smart", quote_ident(c)));
        }

        let sql = format!(
            "SELECT {} FROM {}",
            select_parts.join(", "),
            quote_ident(g_table)
        );
        if let Ok(rows) = src.query_rows(&sql, &[]) {
            for r in rows {
                let Some(id) = row_i64(&r, "id") else {
                    continue;
                };
                let name = row_str(&r, "name").trim().to_owned();
                let parent_raw = parent_col.and_then(|_| row_i64(&r, "parent_id"));
                let parent = parent_raw.filter(|&pid| pid > 0).map(|pid| {
                    if has_group_sets_table && nodes.contains_key(&GroupNodeId::Set(pid)) {
                        GroupNodeId::Set(pid)
                    } else {
                        GroupNodeId::Group(pid)
                    }
                });

                let mut is_dynamic = false;
                if is_smart_col.is_some() && row_i64(&r, "is_smart").unwrap_or(0) != 0 {
                    is_dynamic = true;
                }
                if query_col.is_some() && !row_str(&r, "gquery").trim().is_empty() {
                    is_dynamic = true;
                }
                if type_col.is_some() {
                    let gtype_str = row_str(&r, "gtype").trim().to_ascii_lowercase();
                    if gtype_str.contains("smart") || gtype_str.contains("combine") {
                        is_dynamic = true;
                    } else if let Ok(n) = gtype_str.parse::<i64>() {
                        // In EndNote SQLite, type 2 (Smart Group) and 3 (Combine Group) are dynamic.
                        if matches!(n, 2 | 3) {
                            is_dynamic = true;
                        }
                    }
                }
                // If static `group_refs` actually exist for this group, allow importing them.
                if groups_with_static_refs.contains(&id) {
                    is_dynamic = false;
                }

                nodes.insert(
                    GroupNodeId::Group(id),
                    EndnoteGroupNode {
                        name: if name.is_empty() {
                            format!("Group {id}")
                        } else {
                            name
                        },
                        parent,
                        is_dynamic,
                    },
                );
            }
        }
    }

    (nodes, ref_to_groups)
}

// ---------------------------------------------------------------- attachment loading

#[derive(Debug, Clone)]
struct EndnoteAttachmentRef {
    raw_path: String,
    title: Option<String>,
}

fn load_file_res(
    src: &dyn SqlBackend,
    schema: &SchemaIndex,
) -> HashMap<i64, Vec<EndnoteAttachmentRef>> {
    let mut by_ref: HashMap<i64, Vec<EndnoteAttachmentRef>> = HashMap::new();
    let Some(fr_table) = schema.table("file_res") else {
        return by_ref;
    };
    let Some(rid_col) = schema.first_col(fr_table, &["refs_id", "ref_id", "reference_id", "refid"])
    else {
        return by_ref;
    };
    let Some(path_col) = schema.first_col(fr_table, &["file_path", "path", "file_name", "filename"])
    else {
        return by_ref;
    };
    let title_col = schema.first_col(fr_table, &["title", "caption", "name"]);

    let mut select_parts = vec![
        format!("{} AS rid", quote_ident(rid_col)),
        format!("{} AS fpath", quote_ident(path_col)),
    ];
    if let Some(tc) = title_col {
        select_parts.push(format!("{} AS ftitle", quote_ident(tc)));
    }
    let sql = format!(
        "SELECT {} FROM {}",
        select_parts.join(", "),
        quote_ident(fr_table)
    );
    if let Ok(rows) = src.query_rows(&sql, &[]) {
        for r in rows {
            let Some(rid) = row_i64(&r, "rid") else {
                continue;
            };
            let raw_path = row_str(&r, "fpath").trim().to_owned();
            if raw_path.is_empty() {
                continue;
            }
            let title = title_col
                .map(|_| row_str(&r, "ftitle").trim().to_owned())
                .filter(|s| !s.is_empty());
            by_ref.entry(rid).or_default().push(EndnoteAttachmentRef {
                raw_path,
                title,
            });
        }
    }
    by_ref
}

fn load_trashed_ids(src: &dyn SqlBackend, schema: &SchemaIndex) -> HashSet<i64> {
    let mut trashed = HashSet::new();
    if let Some(tr_table) = schema.table("trash_refs")
        && let Some(rid_col) =
            schema.first_col(tr_table, &["refs_id", "ref_id", "reference_id", "id"])
    {
        let sql = format!(
            "SELECT {} AS rid FROM {}",
            quote_ident(rid_col),
            quote_ident(tr_table)
        );
        if let Ok(rows) = src.query_rows(&sql, &[]) {
            for r in rows {
                if let Some(rid) = row_i64(&r, "rid") {
                    trashed.insert(rid);
                }
            }
        }
    }
    trashed
}

fn load_existing_dedup_keys(db: &dyn SqlBackend) -> (HashSet<String>, HashSet<String>) {
    let mut existing_eids = HashSet::new();
    let mut existing_dois = HashSet::new();

    if let Ok(rows) = db.query_rows(
        "SELECT json_extract(data, '$.relations.\"endnoteDB:refID\"') AS eid
         FROM items
         WHERE deleted = 0 AND data LIKE '%endnoteDB:refID%'",
        &[],
    ) {
        for r in rows {
            let eid = row_str(&r, "eid").trim().to_owned();
            if !eid.is_empty() {
                existing_eids.insert(eid);
            }
        }
    }

    if let Ok(rows) = db.query_rows(
        "SELECT json_extract(data, '$.DOI') AS doi, json_extract(data, '$.extra') AS extra
         FROM items
         WHERE deleted = 0 AND parent_key IS NULL AND (data LIKE '%\"DOI\"%' OR data LIKE '%DOI:%')",
        &[],
    ) {
        for r in rows {
            if let Some(d) = normalize_doi(&row_str(&r, "doi")) {
                existing_dois.insert(d.to_ascii_lowercase());
            }
            for line in row_str(&r, "extra").split('\n') {
                let l = line.trim();
                if l.len() > 4 && l[..4].eq_ignore_ascii_case("doi:")
                    && let Some(d) = normalize_doi(&l[4..])
                {
                    existing_dois.insert(d.to_ascii_lowercase());
                }
            }
        }
    }

    (existing_eids, existing_dois)
}

// ---------------------------------------------------------------- ref row -> Zinc item mapping

struct ParsedEndnoteRef {
    ref_id: i64,
    external_id: String,
    item_type: String,
    normalized_doi: Option<String>,
    data: Map<String, Value>,
    notes: Vec<String>,
    tag_count: usize,
    inline_attachments: Vec<EndnoteAttachmentRef>,
}

fn col_val(row: &SqlRow, schema: &SchemaIndex, table: &str, candidates: &[&str]) -> String {
    for &c in candidates {
        if let Some(actual) = schema.col(table, c) {
            let v = row_str(row, actual);
            if !v.trim().is_empty() {
                return v;
            }
        }
    }
    String::new()
}

fn parse_ref_row(
    row: &SqlRow,
    schema: &SchemaIndex,
    refs_table: &str,
    id_col: &str,
) -> Option<ParsedEndnoteRef> {
    let ref_id = row_i64(row, id_col)?;
    let external_id = format!("endnoteDB:{ref_id}");

    let ref_type_num = schema
        .first_col(refs_table, &["reference_type", "ref_type"])
        .and_then(|c| row_i64(row, c))
        .unwrap_or(0);
    let item_type = map_endnote_ref_type(ref_type_num).to_owned();

    let mut data = Map::new();
    data.insert("itemType".to_owned(), Value::String(item_type.clone()));

    let title = col_val(row, schema, refs_table, &["title"]);
    set_schema_field(&mut data, &item_type, "title", &title, None);

    let secondary_title = col_val(row, schema, refs_table, &["secondary_title"]);
    if !secondary_title.trim().is_empty()
        && !set_schema_field(&mut data, &item_type, "publicationTitle", &secondary_title, None)
    {
        set_first_supported_field(
            &mut data,
            &item_type,
            &["series", "seriesTitle"],
            &secondary_title,
            Some("Secondary Title"),
        );
    }

    let tertiary_title = col_val(row, schema, refs_table, &["tertiary_title"]);
    set_first_supported_field(
        &mut data,
        &item_type,
        &["seriesTitle", "series"],
        &tertiary_title,
        Some("Tertiary Title"),
    );

    let alt_title = col_val(row, schema, refs_table, &["alt_title", "alternate_title"]);
    set_first_supported_field(&mut data, &item_type, &["journalAbbreviation"], &alt_title, None);

    let short_title = col_val(row, schema, refs_table, &["short_title"]);
    set_schema_field(&mut data, &item_type, "shortTitle", &short_title, None);

    let year_raw = col_val(row, schema, refs_table, &["year"]);
    let date_raw = col_val(row, schema, refs_table, &["date"]);
    let combined_date = normalize_endnote_date(&year_raw, &date_raw);
    set_schema_field(&mut data, &item_type, "date", &combined_date, None);

    let access_date = col_val(row, schema, refs_table, &["access_date"]);
    set_schema_field(&mut data, &item_type, "accessDate", &access_date, None);

    let volume = col_val(row, schema, refs_table, &["volume"]);
    set_schema_field(&mut data, &item_type, "volume", &volume, Some("Volume"));

    let number = col_val(row, schema, refs_table, &["number"]);
    set_first_supported_field(
        &mut data,
        &item_type,
        &[
            "issue",
            "reportNumber",
            "patentNumber",
            "documentNumber",
            "seriesNumber",
            "number",
        ],
        &number,
        Some("Number"),
    );

    let pages = col_val(row, schema, refs_table, &["pages"]);
    if !pages.trim().is_empty() && !set_schema_field(&mut data, &item_type, "pages", &pages, None) {
        set_first_supported_field(&mut data, &item_type, &["numPages"], &pages, Some("Pages"));
    }

    let section = col_val(row, schema, refs_table, &["section"]);
    set_schema_field(&mut data, &item_type, "section", &section, None);

    let edition = col_val(row, schema, refs_table, &["edition"]);
    set_schema_field(&mut data, &item_type, "edition", &edition, Some("Edition"));

    let publisher = col_val(row, schema, refs_table, &["publisher"]);
    set_schema_field(
        &mut data,
        &item_type,
        "publisher",
        &publisher,
        Some("Publisher"),
    );

    let place = col_val(row, schema, refs_table, &["place_published"]);
    set_schema_field(&mut data, &item_type, "place", &place, Some("Place"));

    let language = col_val(row, schema, refs_table, &["language"]);
    set_schema_field(&mut data, &item_type, "language", &language, Some("Language"));

    let abstract_text = col_val(row, schema, refs_table, &["abstract"]);
    set_schema_field(&mut data, &item_type, "abstractNote", &abstract_text, None);

    let call_number = col_val(row, schema, refs_table, &["call_number"]);
    set_schema_field(
        &mut data,
        &item_type,
        "callNumber",
        &call_number,
        Some("Call Number"),
    );

    let accession = col_val(row, schema, refs_table, &["accession_number"]);
    set_schema_field(
        &mut data,
        &item_type,
        "archiveLocation",
        &accession,
        Some("Accession Number"),
    );

    let type_of_work = col_val(row, schema, refs_table, &["type_of_work"]);
    set_schema_field(&mut data, &item_type, "type", &type_of_work, None);

    // ISBN / ISSN (may contain multiple lines)
    let isbn_raw = normalize_newlines(&col_val(row, schema, refs_table, &["isbn"]));
    for line in isbn_raw.split('\n') {
        let token = line.trim();
        if token.is_empty() {
            continue;
        }
        if is_issn(token) {
            set_schema_field(&mut data, &item_type, "ISSN", token, Some("ISSN"));
        } else {
            set_schema_field(&mut data, &item_type, "ISBN", token, Some("ISBN"));
        }
    }

    // DOI (`electronic_resource_number` or `doi`)
    let ern_raw = col_val(
        row,
        schema,
        refs_table,
        &["electronic_resource_number", "doi"],
    );
    let normalized_doi = normalize_doi(&ern_raw);
    if let Some(ref doi) = normalized_doi {
        set_schema_field(&mut data, &item_type, "DOI", doi, Some("DOI"));
    } else if !ern_raw.trim().is_empty() {
        append_extra(&mut data, &format!("Electronic Resource Number: {}", ern_raw.trim()));
    }

    // URL (newline-separated; first goes to `url`, extras go to `extra`)
    let url_raw = normalize_newlines(&col_val(row, schema, refs_table, &["url"]));
    let urls: Vec<&str> = url_raw
        .split('\n')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if let Some((&first, rest)) = urls.split_first() {
        set_schema_field(&mut data, &item_type, "url", first, Some("URL"));
        for extra_url in rest {
            append_extra(&mut data, &format!("URL: {extra_url}"));
        }
    }

    // Label
    let label = col_val(row, schema, refs_table, &["label"]);
    if !label.trim().is_empty() {
        append_extra(&mut data, &format!("Label: {}", label.trim()));
    }

    // Custom 1..8
    for n in 1..=8 {
        let snake = format!("custom_{n}");
        let compact = format!("custom{n}");
        let val = col_val(row, schema, refs_table, &[&snake, &compact]);
        if !val.trim().is_empty() {
            append_extra(&mut data, &format!("Custom {n}: {}", val.trim()));
        }
    }

    // Timestamps
    let added = col_val(row, schema, refs_table, &["added_to_library"]);
    if let Some(iso) = parse_timestamp_iso(&added) {
        data.insert("dateAdded".to_owned(), Value::String(iso));
    }
    let updated = col_val(row, schema, refs_table, &["record_last_updated"]);
    if let Some(iso) = parse_timestamp_iso(&updated) {
        data.insert("dateModified".to_owned(), Value::String(iso));
    }

    // Creators: author, secondary_author (editors), tertiary_author, translated_author, subsidiary_author
    let mut creators = Vec::new();
    let creator_specs: [(&[&str], &str, &[&str]); 5] = [
        (&["author"], "author", &[]),
        (&["secondary_author"], "editor", &["bookAuthor", "contributor"]),
        (&["tertiary_author"], "seriesEditor", &["editor", "contributor"]),
        (&["translated_author"], "translator", &["contributor"]),
        (&["subsidiary_author"], "contributor", &["translator"]),
    ];
    for (cols, wanted, fallbacks) in creator_specs {
        let raw = col_val(row, schema, refs_table, cols);
        if raw.trim().is_empty() {
            continue;
        }
        let ct = creator_type_for(&item_type, wanted, fallbacks);
        creators.extend(parse_endnote_creators(&raw, ct));
    }
    let has_creators = !creators.is_empty();
    if has_creators {
        data.insert("creators".to_owned(), Value::Array(creators));
    }

    // Keywords -> tags
    let kw_raw = col_val(row, schema, refs_table, &["keywords"]);
    let tags = parse_endnote_keywords(&kw_raw);
    let tag_count = tags.len();
    if !tags.is_empty() {
        let tvals: Vec<Value> = tags
            .into_iter()
            .map(|t| {
                let mut m = Map::new();
                m.insert("tag".to_owned(), Value::String(t));
                Value::Object(m)
            })
            .collect();
        data.insert("tags".to_owned(), Value::Array(tvals));
    }

    // External ID relation for idempotent re-imports
    let mut rels = Map::new();
    rels.insert(
        "endnoteDB:refID".to_owned(),
        Value::String(external_id.clone()),
    );
    data.insert("relations".to_owned(), Value::Object(rels));

    // Notes & research notes -> child note HTML entries
    let mut notes = Vec::new();
    let note_text = col_val(row, schema, refs_table, &["notes"]);
    let note_html = endnote_note_to_html(&note_text);
    if !note_html.is_empty() {
        notes.push(note_html);
    }
    let research_text = col_val(row, schema, refs_table, &["research_notes"]);
    let research_html = endnote_note_to_html(&research_text);
    if !research_html.is_empty() {
        notes.push(research_html);
    }

    // Optional inline `file_attachments` column on `refs`
    let mut inline_attachments = Vec::new();
    let fa_raw = normalize_newlines(&col_val(row, schema, refs_table, &["file_attachments"]));
    for line in fa_raw.split('\n') {
        let p = line.trim();
        if !p.is_empty() {
            inline_attachments.push(EndnoteAttachmentRef {
                raw_path: p.to_owned(),
                title: None,
            });
        }
    }

    let has_title = data
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_date = data
        .get("date")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_title && !has_creators && !has_date {
        return None;
    }

    Some(ParsedEndnoteRef {
        ref_id,
        external_id,
        item_type,
        normalized_doi,
        data,
        notes,
        tag_count,
        inline_attachments,
    })
}

// ---------------------------------------------------------------- portable backend importer

/// Portable core importer operating over `SqlBackend` + `FsBackend` + callbacks.
/// Compiles on both native targets and `wasm32-unknown-unknown`.
#[allow(clippy::too_many_arguments)]
pub fn import_endnote_from_backend(
    target_db: &dyn SqlBackend,
    src_db: &dyn SqlBackend,
    cfg: &FilesConfig,
    storage_v: &StorageView,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    options: &EndnoteImportOptions,
    format_label: &str,
    effective_copy_files: bool,
    default_root_name: Option<&str>,
    fs: &dyn FsBackend,
    resolve_attachment: &dyn Fn(&str) -> Result<Option<String>, String>,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<EndnoteImportReport> {
    let emit = |phase: &str, done: Option<usize>, total: Option<usize>, msg: Option<&str>| {
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: phase.to_owned(),
                done,
                total,
                message: msg.map(str::to_owned),
            });
        }
    };

    if let Some(ck) = &options.collection_key {
        let rows = target_db.query_rows(
            "SELECT 1 FROM collections WHERE key = ?",
            &[SqlValue::Text(ck.clone())],
        )?;
        if rows.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
    }

    emit("inspect", None, None, Some("inspecting EndNote database schema"));
    let schema = SchemaIndex::inspect(src_db)?;
    let Some(refs_table) = schema.table("refs").map(str::to_owned) else {
        return Err(CoreError::InvalidInput(
            "the file is not a valid EndNote 20/21/25 library (no refs table)".to_owned(),
        ));
    };
    let Some(id_col) = schema
        .first_col(&refs_table, &["id", "refs_id", "ref_id"])
        .map(str::to_owned)
    else {
        return Err(CoreError::InvalidInput(
            "EndNote refs table is missing an id column".to_owned(),
        ));
    };
    let trash_state_col = schema
        .first_col(&refs_table, &["trash_state", "is_trashed"])
        .map(str::to_owned);

    let mut report = EndnoteImportReport {
        format: format_label.to_owned(),
        dry_run: options.dry_run,
        ..Default::default()
    };

    emit("read", None, None, Some("reading EndNote references and groups"));
    let trashed_ids = load_trashed_ids(src_db, &schema);
    let (group_nodes, ref_to_groups) = load_group_hierarchy(src_db, &schema);
    let mut file_res_map = load_file_res(src_db, &schema);
    let (mut existing_eids, mut existing_dois) = load_existing_dedup_keys(target_db);

    let refs_sql = format!("SELECT * FROM {}", quote_ident(&refs_table));
    let ref_rows = src_db.query_rows(&refs_sql, &[])?;
    let total_rows = ref_rows.len();

    // Determine optional root collection (created only when not dry_run).
    let mut root_key: Option<String> = options.collection_key.clone();
    let created_root = if !options.dry_run && root_key.is_none() {
        let skip_root = matches!(&options.collection_name, Some(None));
        if !skip_root {
            let custom = options
                .collection_name
                .as_ref()
                .and_then(|o| o.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let name = custom
                .or_else(|| {
                    default_root_name
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| format!("Imported {}", &now_iso_utc()[..10]));
            root_key = Some(create_collection_sql(target_db, &name, None)?);
            true
        } else {
            false
        }
    } else {
        false
    };
    report.collection_key = root_key.clone();

    // Materialize or simulate group collections lazily for non-skipped items.
    let mut group_keys: HashMap<GroupNodeId, String> = HashMap::new();
    fn ensure_group_node(
        db: &dyn SqlBackend,
        node_id: GroupNodeId,
        depth: usize,
        dry_run: bool,
        root_key: Option<&str>,
        nodes: &HashMap<GroupNodeId, EndnoteGroupNode>,
        group_keys: &mut HashMap<GroupNodeId, String>,
        report: &mut EndnoteImportReport,
    ) -> CoreResult<Option<String>> {
        if let Some(k) = group_keys.get(&node_id) {
            return Ok(Some(k.clone()));
        }
        if depth > 50 {
            return Ok(None);
        }
        let Some(node) = nodes.get(&node_id) else {
            return Ok(None);
        };
        if node.is_dynamic {
            return Ok(None);
        }
        let parent_key = if let Some(pid) = node.parent {
            ensure_group_node(
                db,
                pid,
                depth + 1,
                dry_run,
                root_key,
                nodes,
                group_keys,
                report,
            )?
            .or_else(|| root_key.map(str::to_owned))
        } else {
            root_key.map(str::to_owned)
        };
        let key = if dry_run {
            format!("DRY_{:?}", node_id)
        } else {
            create_collection_sql(db, &node.name, parent_key.as_deref())?
        };
        report.collections += 1;
        group_keys.insert(node_id, key.clone());
        Ok(Some(key))
    }

    let mut created_keys: Vec<String> = Vec::new();
    if !options.dry_run {
        target_db.begin_transaction()?;
    }

    let run_res: CoreResult<()> = (|| {
        for (idx, row) in ref_rows.iter().enumerate() {
            if idx % 50 == 0 {
                emit("import", Some(idx), Some(total_rows), None);
            }

            let Some(ref_id) = row_i64(row, &id_col) else {
                report.skipped += 1;
                continue;
            };

            let is_trashed = trashed_ids.contains(&ref_id)
                || trash_state_col
                    .as_deref()
                    .and_then(|c| row_i64(row, c))
                    .is_some_and(|v| v != 0);
            if is_trashed {
                report.trashed += 1;
                continue;
            }

            let Some(parsed) = parse_ref_row(row, &schema, &refs_table, &id_col) else {
                report.skipped += 1;
                report
                    .errors
                    .push(format!("reference {ref_id}: skipped (no title, author, or date)"));
                continue;
            };

            // Deduplicate by `endnoteDB:<ref_id>` or normalized DOI.
            let dup_by_eid = existing_eids.contains(&parsed.external_id);
            let dup_by_doi = parsed
                .normalized_doi
                .as_deref()
                .is_some_and(|d| existing_dois.contains(&d.to_ascii_lowercase()));
            if dup_by_eid || dup_by_doi {
                report.duplicates += 1;
                report.skipped += 1;
                continue;
            }

            // Collect collections for this item.
            let mut item_colls = Vec::new();
            if let Some(rk) = root_key.as_deref() {
                item_colls.push(rk.to_owned());
            }
            if let Some(gids) = ref_to_groups.get(&parsed.ref_id) {
                for &gid in gids {
                    if let Some(ck) = ensure_group_node(
                        target_db,
                        GroupNodeId::Group(gid),
                        0,
                        options.dry_run,
                        root_key.as_deref(),
                        &group_nodes,
                        &mut group_keys,
                        &mut report,
                    )? {
                        item_colls.push(ck);
                    }
                }
            }

            // Combine attachments from `file_res` and optional inline `file_attachments`, deduplicating raw paths.
            let mut att_refs = file_res_map.remove(&parsed.ref_id).unwrap_or_default();
            let mut seen_raw: HashSet<String> = att_refs
                .iter()
                .map(|a| a.raw_path.to_ascii_lowercase())
                .collect();
            for inline in parsed.inline_attachments {
                if seen_raw.insert(inline.raw_path.to_ascii_lowercase()) {
                    att_refs.push(inline);
                }
            }

            let parent_key = if options.dry_run {
                String::new()
            } else {
                insert_item_sql(target_db, parsed.data, None, &item_colls)?
            };

            existing_eids.insert(parsed.external_id);
            if let Some(d) = parsed.normalized_doi {
                existing_dois.insert(d.to_ascii_lowercase());
            }

            report.created += 1;
            report.tags += parsed.tag_count;
            *report
                .items_by_type
                .entry(parsed.item_type)
                .or_insert(0) += 1;
            if !options.dry_run {
                created_keys.push(parent_key.clone());
            }

            // Child notes (`notes` and `research_notes`)
            for note_html in parsed.notes {
                if !options.dry_run {
                    let mut ndata = Map::new();
                    ndata.insert("itemType".to_owned(), Value::String("note".to_owned()));
                    ndata.insert("note".to_owned(), Value::String(note_html));
                    insert_item_sql(target_db, ndata, Some(&parent_key), &[])?;
                }
                report.notes += 1;
            }

            // File attachments
            for att in att_refs {
                match resolve_attachment(&att.raw_path) {
                    Ok(Some(resolved_path)) => {
                        if options.dry_run {
                            report.attachments += 1;
                        } else {
                            let orig_name = path_basename(&resolved_path).to_owned();
                            match add_endnote_file_sql(
                                target_db,
                                cfg,
                                storage_v,
                                own_dir,
                                zotero_base,
                                effective_copy_files,
                                &resolved_path,
                                &parent_key,
                                &orig_name,
                                att.title.as_deref(),
                                fs,
                                copy_verified,
                            ) {
                                Ok(()) => report.attachments += 1,
                                Err(e) => report
                                    .errors
                                    .push(format!("attachment {orig_name}: {e}")),
                            }
                        }
                    }
                    Ok(None) => {
                        report.missing_files += 1;
                    }
                    Err(reason) => {
                        report.errors.push(format!(
                            "reference {} attachment {:?}: {reason}",
                            parsed.ref_id, att.raw_path
                        ));
                    }
                }
            }
        }
        Ok(())
    })();

    if !options.dry_run {
        match run_res {
            Ok(()) => target_db.commit()?,
            Err(e) => {
                let _ = target_db.rollback();
                if created_root && let Some(rk) = root_key.as_deref() {
                    let _ = target_db.execute(
                        "DELETE FROM collections WHERE key = ?",
                        &[SqlValue::Text(rk.to_owned())],
                    );
                }
                return Err(e);
            }
        }

        // Remove the auto-created root collection if nothing was imported into it.
        if created_root && let Some(rk) = root_key.as_deref() {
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

        // Update FTS search index so newly imported items are immediately searchable.
        if !created_keys.is_empty() {
            emit("index", None, None, Some("updating search index"));
            let keys: Vec<&str> = created_keys.iter().map(String::as_str).collect();
            if let Err(e) = zn_search::search::fts::index_items(target_db, &keys) {
                report
                    .errors
                    .push(format!("the search index could not be updated: {e}"));
            }
        }
    } else {
        run_res?;
    }

    emit("done", Some(total_rows), Some(total_rows), None);
    Ok(report)
}

// ---------------------------------------------------------------- native filesystem, .enlx & discovery

#[cfg(not(target_arch = "wasm32"))]
struct TempWorkDir(PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl TempWorkDir {
    fn new(prefix: &str) -> CoreResult<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| CoreError::Io(e.to_string()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct ResolvedEndnoteSource {
    sdb_path: PathBuf,
    pdf_dir: Option<PathBuf>,
    library_name: Option<String>,
    from_enlx: bool,
    /// RAII temporary extraction dir for `.enlx` archives (deleted automatically on drop).
    _enlx_temp: Option<TempWorkDir>,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file_header(path: &Path) -> CoreResult<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut buf = [0u8; 32];
    let n = f.read(&mut buf).map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(buf[..n].to_vec())
}

#[cfg(not(target_arch = "wasm32"))]
fn find_child_ci(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let exact = dir.join(target_name);
    if exact.exists() {
        return Some(exact);
    }
    let want = target_name.to_ascii_lowercase();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.to_ascii_lowercase() == want {
            return Some(entry.path());
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn dir_has_myisam_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".myd") || name.ends_with(".myi") || name.ends_with(".frm") {
            return true;
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_sqlite3_or_legacy_error(sdb_path: &Path, sdb_dir: Option<&Path>) -> CoreResult<()> {
    let header = read_file_header(sdb_path)?;
    if is_sqlite3_header(&header) {
        return Ok(());
    }
    if sdb_dir.is_some_and(dir_has_myisam_files) || !header.is_empty() {
        return Err(CoreError::Unsupported(legacy_endnote_error_message()));
    }
    Err(CoreError::Unsupported(legacy_endnote_error_message()))
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_from_data_dir(
    data_dir: &Path,
    library_name: Option<String>,
    from_enlx: bool,
    enlx_temp: Option<TempWorkDir>,
) -> CoreResult<ResolvedEndnoteSource> {
    let sdb_dir = find_child_ci(data_dir, "sdb").ok_or_else(|| {
        CoreError::InvalidInput(format!(
            "EndNote .Data folder does not contain an sdb/ directory: {}",
            data_dir.display()
        ))
    })?;

    if let Some(sdb_eni) = find_child_ci(&sdb_dir, "sdb.eni") {
        validate_sqlite3_or_legacy_error(&sdb_eni, Some(&sdb_dir))?;
        let pdf_dir = find_child_ci(data_dir, "PDF").filter(|p| p.is_dir());
        return Ok(ResolvedEndnoteSource {
            sdb_path: sdb_eni,
            pdf_dir,
            library_name,
            from_enlx,
            _enlx_temp: enlx_temp,
        });
    }

    if dir_has_myisam_files(&sdb_dir) {
        return Err(CoreError::Unsupported(legacy_endnote_error_message()));
    }

    Err(CoreError::InvalidInput(format!(
        "EndNote SQLite database (sdb/sdb.eni) not found in {}",
        data_dir.display()
    )))
}

#[cfg(not(target_arch = "wasm32"))]
fn find_data_dir_recursive(root: &Path, max_depth: usize) -> Option<PathBuf> {
    if find_child_ci(root, "sdb").is_some_and(|p| p.is_dir()) {
        return Some(root.to_path_buf());
    }
    if max_depth == 0 {
        return None;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return None;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| e.file_type().ok().filter(|ft| ft.is_dir()).map(|_| e.path()))
        .collect();
    // Prefer `*.Data` directories first.
    dirs.sort_by_key(|p| {
        let is_data = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().ends_with(".data"));
        (!is_data, p.clone())
    });
    for d in dirs {
        if let Some(found) = find_data_dir_recursive(&d, max_depth - 1) {
            return Some(found);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_enlx_to_temp(
    enlx_path: &Path,
    limits: zn_epub::ZipLimits,
) -> CoreResult<TempWorkDir> {
    let bytes = std::fs::read(enlx_path).map_err(|e| CoreError::Io(e.to_string()))?;
    let archive = zn_epub::ZipArchive::from_bytes_with_limits(bytes, limits).map_err(|e| {
        CoreError::InvalidInput(format!("failed to read EndNote .enlx archive: {e}"))
    })?;

    let temp = TempWorkDir::new("zn-enlx")?;
    let canonical_root = temp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| temp.path().to_path_buf());

    for entry in archive.entries() {
        if entry.is_directory {
            continue;
        }
        // `ZipArchive` already normalized and rejected `..`, absolute paths, drive prefixes, and NULs.
        let norm = zn_epub::normalize_zip_path(&entry.name)
            .map_err(|e| CoreError::InvalidInput(format!("unsafe .enlx entry path: {e}")))?;
        let mut dest = temp.path().to_path_buf();
        for seg in norm.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(CoreError::InvalidInput(format!(
                    "unsafe .enlx entry segment in {norm}"
                )));
            }
            dest.push(seg);
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
            let canon_parent = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
            if !canon_parent.starts_with(&canonical_root) {
                return Err(CoreError::InvalidInput(format!(
                    ".enlx entry escapes extraction directory: {}",
                    entry.name
                )));
            }
        }
        let data = archive.read_bytes(&entry.name).map_err(|e| {
            CoreError::InvalidInput(format!(
                "failed to extract {:?} from .enlx archive: {e}",
                entry.name
            ))
        })?;
        std::fs::write(&dest, data).map_err(|e| CoreError::Io(e.to_string()))?;
    }

    Ok(temp)
}

#[cfg(not(target_arch = "wasm32"))]
fn derive_library_name_from_data_dir(data_dir: &Path) -> Option<String> {
    let fname = data_dir.file_name()?.to_str()?;
    let lower = fname.to_ascii_lowercase();
    if let Some(stripped) = lower.strip_suffix(".data") {
        let stem = &fname[..stripped.len()];
        if !stem.is_empty() {
            return Some(stem.to_owned());
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_endnote_source(
    source_path: &Path,
    zip_limits: zn_epub::ZipLimits,
) -> CoreResult<ResolvedEndnoteSource> {
    if !source_path.exists() {
        return Err(CoreError::http(
            404,
            format!("EndNote library not found: {}", source_path.display()),
        ));
    }

    // 1. Directory input: `.Data` directory, `.enlp` package, or folder containing `.Data`.
    if source_path.is_dir() {
        let data_dir = find_data_dir_recursive(source_path, 2).ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "no EndNote .Data/sdb directory found inside {}",
                source_path.display()
            ))
        })?;
        let lib_name = derive_library_name_from_data_dir(&data_dir);
        return resolve_from_data_dir(&data_dir, lib_name, false, None);
    }

    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // 2. `.enlx` compressed library archive (or ZIP magic header).
    let header = read_file_header(source_path)?;
    let is_zip = header.len() >= 4 && &header[..4] == b"PK\x03\x04";
    if ext == "enlx" || (ext != "eni" && is_zip) {
        let temp = extract_enlx_to_temp(source_path, zip_limits)?;
        let data_dir = find_data_dir_recursive(temp.path(), 3).ok_or_else(|| {
            CoreError::InvalidInput(
                "the .enlx archive does not contain an EndNote .Data/sdb directory".to_owned(),
            )
        })?;
        let lib_name = derive_library_name_from_data_dir(&data_dir).or_else(|| {
            source_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        });
        return resolve_from_data_dir(&data_dir, lib_name, true, Some(temp));
    }

    // 3. `.enl` library marker file -> locate companion `<stem>.Data/`.
    if ext == "enl" {
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| CoreError::InvalidInput("invalid .enl file name".to_owned()))?;
        let parent = source_path.parent().unwrap_or_else(|| Path::new("."));
        let expected_data_name = format!("{stem}.Data");
        let data_dir = find_child_ci(parent, &expected_data_name)
            .filter(|p| p.is_dir())
            .ok_or_else(|| {
                CoreError::InvalidInput(format!(
                    "companion EndNote folder \"{expected_data_name}\" was not found next to {}",
                    source_path.display()
                ))
            })?;
        return resolve_from_data_dir(&data_dir, Some(stem.to_owned()), false, None);
    }

    // 4. Direct `sdb.eni` (or SQLite file) input.
    let sdb_dir = source_path.parent();
    validate_sqlite3_or_legacy_error(source_path, sdb_dir)?;
    let data_dir = sdb_dir.and_then(Path::parent);
    let pdf_dir = data_dir
        .and_then(|d| find_child_ci(d, "PDF"))
        .filter(|p| p.is_dir());
    let lib_name = data_dir.and_then(derive_library_name_from_data_dir);
    Ok(ResolvedEndnoteSource {
        sdb_path: source_path.to_path_buf(),
        pdf_dir,
        library_name: lib_name,
        from_enlx: false,
        _enlx_temp: None,
    })
}

/// Safely snapshots `sdb.eni` into `work_dir` so we never modify or fail on a locked live EndNote DB.
#[cfg(not(target_arch = "wasm32"))]
fn snapshot_endnote_db(sdb_path: &Path, work_dir: &Path) -> CoreResult<PathBuf> {
    let sdb_str = sdb_path.to_string_lossy().into_owned();
    let vac_path = work_dir.join("snapshot.sqlite");
    let vac_str = vac_path.to_string_lossy().into_owned();

    // First attempt: clean read-only SQLite VACUUM INTO snapshot.
    if let Ok(ro) = zn_db::db::rusqlite_backend::RusqliteBackend::open_readonly(&sdb_str) {
        if ro
            .execute("VACUUM INTO ?", &[SqlValue::Text(vac_str)])
            .is_ok()
        {
            return Ok(vac_path);
        }
        let _ = std::fs::remove_file(&vac_path);
    }

    // Fallback (e.g. locked by a running EndNote process): copy sdb.eni + optional -wal/-shm.
    let copy_dir = work_dir.join("copy");
    std::fs::create_dir_all(&copy_dir).map_err(|e| CoreError::Io(e.to_string()))?;
    let dest_db = copy_dir.join("sdb.eni");
    for ext in ["", "-wal", "-shm"] {
        let from = format!("{sdb_str}{ext}");
        if Path::new(&from).exists() {
            let to = format!("{}{ext}", dest_db.to_string_lossy());
            std::fs::copy(&from, &to).map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }
    Ok(dest_db)
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_case_insensitive_under(root: &Path, segments: &[String]) -> Option<PathBuf> {
    let mut exact = root.to_path_buf();
    for seg in segments {
        exact.push(seg);
    }
    if exact.is_file() {
        return Some(exact);
    }
    let mut cur = root.to_path_buf();
    for seg in segments {
        let next = find_child_ci(&cur, seg)?;
        cur = next;
    }
    cur.is_file().then_some(cur)
}

/// Resolves an EndNote `file_res.file_path` safely against `<Library>.Data/PDF/`.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_endnote_attachment_native(
    raw_path: &str,
    pdf_dir: Option<&Path>,
    from_enlx: bool,
) -> Result<Option<String>, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();

    // External `file://` URL (only permitted for local non-.enlx libraries).
    if lower.starts_with("file:") {
        if from_enlx {
            return Err("external file:// links are blocked inside .enlx archives".to_owned());
        }
        if trimmed.contains("..") || trimmed.contains('\0') {
            return Err("unsafe file:// attachment path".to_owned());
        }
        let Some(local) = crate::import::mendeley::file_url_to_path(trimmed) else {
            return Ok(None);
        };
        let p = Path::new(&local);
        return Ok(p.is_file().then_some(local));
    }

    // `internal-pdf://...` or relative path inside `<Library>.Data/PDF/`
    let is_internal = lower.starts_with("internal-pdf:");
    let is_abs_local = !is_internal
        && (trimmed.starts_with('/')
            || (trimmed.len() >= 3
                && trimmed.as_bytes()[0].is_ascii_alphabetic()
                && trimmed.as_bytes()[1] == b':'));

    if is_abs_local {
        if from_enlx {
            return Err("absolute attachment paths are blocked inside .enlx archives".to_owned());
        }
        if trimmed.contains("..") || trimmed.contains('\0') {
            return Err("unsafe attachment path".to_owned());
        }
        let p = Path::new(trimmed);
        return Ok(p.is_file().then(|| trimmed.to_owned()));
    }

    // Strictly confined inside `<Library>.Data/PDF/`.
    let segments = sanitize_internal_pdf_path(trimmed)?;
    let Some(base_pdf_dir) = pdf_dir else {
        return Ok(None);
    };
    let Some(found) = resolve_case_insensitive_under(base_pdf_dir, &segments) else {
        return Ok(None);
    };

    // Guard against symlink escapes out of `<Library>.Data/PDF/`.
    let canon_root = base_pdf_dir
        .canonicalize()
        .unwrap_or_else(|_| base_pdf_dir.to_path_buf());
    let canon_file = found.canonicalize().unwrap_or_else(|_| found.clone());
    if !canon_file.starts_with(&canon_root) {
        return Err(format!(
            "attachment path escapes .Data/PDF directory: {raw_path}"
        ));
    }

    Ok(Some(canon_file.to_string_lossy().into_owned()))
}

/// Imports an EndNote 20/21/25 library (`.enl`, `.Data/`, `sdb.eni`, or `.enlx` archive)
/// into `target_db`.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_endnote(
    target_db: &dyn SqlBackend,
    source_path: &Path,
    options: &EndnoteImportOptions,
) -> CoreResult<EndnoteImportReport> {
    import_endnote_with_progress(target_db, source_path, options, None)
}

/// Imports an EndNote 20/21/25 library with an optional progress callback.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_endnote_with_progress(
    target_db: &dyn SqlBackend,
    source_path: &Path,
    options: &EndnoteImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<EndnoteImportReport> {
    import_endnote_internal(
        target_db,
        source_path,
        options,
        ENLX_DEFAULT_ZIP_LIMITS,
        on_progress,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn import_endnote_internal(
    target_db: &dyn SqlBackend,
    source_path: &Path,
    options: &EndnoteImportOptions,
    zip_limits: zn_epub::ZipLimits,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<EndnoteImportReport> {
    let started = std::time::Instant::now();

    if let Some(cb) = on_progress {
        cb(&ImportProgress {
            phase: "prepare".to_owned(),
            done: None,
            total: None,
            message: Some("locating EndNote library".to_owned()),
        });
    }

    let resolved = resolve_endnote_source(source_path, zip_limits)?;
    let work = TempWorkDir::new("zn-endnote-snap")?;

    if let Some(cb) = on_progress {
        cb(&ImportProgress {
            phase: "snapshot".to_owned(),
            done: None,
            total: None,
            message: Some("snapshotting EndNote SQLite database".to_owned()),
        });
    }
    let snap_path = snapshot_endnote_db(&resolved.sdb_path, work.path())?;
    let snap_str = snap_path.to_string_lossy().into_owned();

    // Open our private snapshot copy read-only (falling back to read-write if WAL replay is needed).
    let src_db = zn_db::db::rusqlite_backend::RusqliteBackend::open_readonly(&snap_str)
        .or_else(|_| zn_db::db::rusqlite_backend::RusqliteBackend::open_file(&snap_str))?;

    let db_file = options.db_file.as_deref();
    let profiles_dir = options.profiles_dir.as_deref();
    let cfg = zn_db::files::storage::read_config(db_file);
    let sv = storage_view(&cfg, db_file, profiles_dir);
    let own = options
        .storage_dir
        .clone()
        .or_else(|| own_storage_dir(db_file));
    let z_base = zn_db::files::storage::zotero_base_pref(profiles_dir);
    let fs = zn_db::files::storage::NativeFs;

    let format_label = if resolved.from_enlx {
        "endnote-enlx"
    } else {
        "endnote"
    };
    // `.enlx` lives in a temporary directory that disappears when this function returns,
    // so attachments must be copied rather than linked.
    let effective_copy_files = options.copy_files || resolved.from_enlx;

    let pdf_dir = resolved.pdf_dir.as_deref();
    let from_enlx = resolved.from_enlx;
    let resolve_att = |raw: &str| resolve_endnote_attachment_native(raw, pdf_dir, from_enlx);

    let mut report = import_endnote_from_backend(
        target_db,
        &src_db,
        &cfg,
        &sv,
        own.as_deref(),
        z_base.as_deref(),
        options,
        format_label,
        effective_copy_files,
        resolved.library_name.as_deref(),
        &fs,
        &resolve_att,
        &zn_db::files::storage::copy_verified_sync,
        on_progress,
    )?;

    report.duration_ms = started.elapsed().as_millis() as u64;
    Ok(report)
}

// ---------------------------------------------------------------- library discovery

/// Scans `roots` (up to `max_depth` nested directories, skipping `.Data` and hidden folders)
/// for `.enl` and `.enlx` EndNote libraries.
#[cfg(not(target_arch = "wasm32"))]
pub fn discover_endnote_libraries_in(roots: &[PathBuf]) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 3;
    let mut found: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    fn walk(dir: &Path, depth: usize, seen: &mut HashSet<String>, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let lower = name.to_ascii_lowercase();
            if ft.is_dir() {
                // Never descend into `.Data` folders (which can hold thousands of PDFs) or build dirs.
                if depth < MAX_DEPTH
                    && !lower.ends_with(".data")
                    && !matches!(lower.as_str(), "node_modules" | "target" | ".git")
                {
                    walk(&path, depth + 1, seen, out);
                }
            } else if ft.is_file() && (lower.ends_with(".enl") || lower.ends_with(".enlx")) {
                let key = path
                    .canonicalize()
                    .unwrap_or_else(|_| path.clone())
                    .to_string_lossy()
                    .to_ascii_lowercase();
                if seen.insert(key) {
                    out.push(path);
                }
            }
        }
    }

    for root in roots {
        if root.is_dir() {
            walk(root, 0, &mut seen, &mut found);
        }
    }
    found.sort();
    found
}

/// Scans standard Documents and EndNote folders for `.enl` and `.enlx` libraries.
#[cfg(not(target_arch = "wasm32"))]
pub fn discover_endnote_libraries() -> Vec<PathBuf> {
    use zn_base::util::platform_dirs::{DirInput, data_dir_override, env_get, home_dir, platform_of};

    // Respect isolated test/portable sandboxes.
    if let Some(sandbox) = data_dir_override() {
        return discover_endnote_libraries_in(&[sandbox]);
    }

    let input = DirInput::default();
    let home = home_dir(&input);
    let platform = platform_of(&input);
    let mut roots: Vec<PathBuf> = Vec::new();

    if !home.is_empty() {
        roots.push(PathBuf::from(join_path(&home, &["Documents", "EndNote"])));
        roots.push(PathBuf::from(join_path(&home, &["Documents"])));
        roots.push(PathBuf::from(join_path(
            &home,
            &["OneDrive", "Documents", "EndNote"],
        )));
        roots.push(PathBuf::from(join_path(&home, &["OneDrive", "Documents"])));
        if platform == "darwin" {
            roots.push(PathBuf::from(join_path(
                &home,
                &["Library", "Application Support", "EndNote"],
            )));
        }
    }

    if platform == "win32" {
        if let Some(appdata) = env_get(&input, "APPDATA") {
            roots.push(PathBuf::from(join_path(&appdata, &["EndNote"])));
        }
        if let Some(local) = env_get(&input, "LOCALAPPDATA") {
            roots.push(PathBuf::from(join_path(&local, &["EndNote"])));
        }
    }

    discover_endnote_libraries_in(&roots)
}

// ---------------------------------------------------------------- unit tests

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::io::Write;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    /// Minimal ZIP writer (Stored + Deflate) for building synthetic `.enlx` test archives.
    fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;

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
            let flags: u16 = 1 << 11; // UTF-8

            // Local file header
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

            // Central Directory header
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

        // End of Central Directory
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

    /// Builds a realistic EndNote 20/21 SQLite library (`MyLib.enl` + `MyLib.Data/`).
    fn build_endnote20_fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let enl_path = root.join("MyLib.enl");
        let data_dir = root.join("MyLib.Data");
        let sdb_dir = data_dir.join("sdb");
        let pdf_dir = data_dir.join("PDF");
        let pdf_sub = pdf_dir.join("1234567890");
        std::fs::create_dir_all(&sdb_dir).unwrap();
        std::fs::create_dir_all(&pdf_sub).unwrap();
        std::fs::write(&enl_path, b"").unwrap();
        std::fs::write(pdf_sub.join("Smith2023.pdf"), b"%PDF-1.7 endnote test payload").unwrap();

        let sdb_path = sdb_dir.join("sdb.eni");
        let db = RusqliteBackend::open_file(&sdb_path.to_string_lossy()).unwrap();
        db.execute_batch(
            "PRAGMA synchronous = OFF;
             BEGIN;
             CREATE TABLE refs (
                 id INTEGER PRIMARY KEY,
                 reference_type INTEGER,
                 trash_state INTEGER DEFAULT 0,
                 author TEXT,
                 secondary_author TEXT,
                 tertiary_author TEXT,
                 title TEXT,
                 secondary_title TEXT,
                 tertiary_title TEXT,
                 alt_title TEXT,
                 short_title TEXT,
                 year TEXT,
                 date TEXT,
                 volume TEXT,
                 number TEXT,
                 pages TEXT,
                 publisher TEXT,
                 place_published TEXT,
                 isbn TEXT,
                 electronic_resource_number TEXT,
                 abstract TEXT,
                 url TEXT,
                 keywords TEXT,
                 notes TEXT,
                 research_notes TEXT,
                 accession_number TEXT,
                 call_number TEXT,
                 edition TEXT,
                 language TEXT,
                 label TEXT,
                 custom_1 TEXT,
                 custom_2 TEXT,
                 added_to_library INTEGER,
                 record_last_updated INTEGER
             );
             CREATE TABLE trash_refs (
                 refs_id INTEGER PRIMARY KEY
             );
             CREATE TABLE group_sets (
                 id INTEGER PRIMARY KEY,
                 name TEXT
             );
             CREATE TABLE groups (
                 id INTEGER PRIMARY KEY,
                 name TEXT,
                 group_set_id INTEGER,
                 type INTEGER,
                 query TEXT
             );
             CREATE TABLE group_refs (
                 group_id INTEGER,
                 refs_id INTEGER
             );
             CREATE TABLE file_res (
                 id INTEGER PRIMARY KEY,
                 refs_id INTEGER,
                 file_path TEXT,
                 title TEXT
             );

             INSERT INTO refs VALUES (
                 1, 0, 0,
                 'Smith, Alice\r\nJones, Bob\r\nWorld Health Organization,',
                 'Editor, Clara',
                 'Series, Dan',
                 'Pure Rust Reference Management',
                 'Journal of Scholarly Tools',
                 'Open Science Series',
                 'J Schol Tools',
                 'Rust Ref Mgmt',
                 '2023', 'Mar 15', '42', '3', '101-118',
                 'Academic Press', 'London',
                 '1234-5678',
                 'https://doi.org/10.1000/zinc.2023.001',
                 'An abstract about native EndNote 20/21 import.',
                 'https://example.org/rust-ref',
                 'rust\nendnote\nscholarly; metadata',
                 'Primary reading note.\nLine two with <angle> & ampersand.',
                 'Research note for chapter 2.',
                 'PMID-998877',
                 'QA76.73',
                 '2nd',
                 'English',
                 'smith2023rust',
                 'Clinical Cohort A',
                 'High Priority',
                 1700000000,
                 1700001000
             );

             INSERT INTO refs VALUES (
                 2, 5, 0,
                 'Lovelace, Ada',
                 'Babbage, Charles',
                 '',
                 'Analytical Engine Notes',
                 'Foundations of Computing',
                 '',
                 '',
                 '',
                 '1843', '', '', '', '666-731',
                 'Taylor & Francis', 'London',
                 '978-0-12-345678-9',
                 '',
                 '',
                 '',
                 'computing\nhistory',
                 '',
                 '',
                 '',
                 '',
                 '1st',
                 'English',
                 '',
                 '',
                 '',
                 1700000100,
                 1700000100
             );

             INSERT INTO refs VALUES (
                 3, 32, 0,
                 'Turing, Alan',
                 '',
                 '',
                 'Systems of Logic Based on Ordinals',
                 '',
                 '',
                 '',
                 '',
                 '1938', '', '', '', '161',
                 'Princeton University', 'Princeton, NJ',
                 '',
                 '',
                 '',
                 '',
                 'logic',
                 '',
                 '',
                 '',
                 '',
                 '',
                 '',
                 '',
                 '',
                 '',
                 1700000200,
                 1700000200
             );

             -- Trashed via trash_refs table
             INSERT INTO refs (id, reference_type, trash_state, author, title, year)
             VALUES (4, 0, 0, 'Deleted, One', 'Trashed via trash_refs', '2020');
             INSERT INTO trash_refs VALUES (4);

             -- Trashed via trash_state column
             INSERT INTO refs (id, reference_type, trash_state, author, title, year)
             VALUES (5, 0, 1, 'Deleted, Two', 'Trashed via trash_state', '2021');

             -- Group Sets & Custom Groups (+ Smart Group that must be ignored)
             INSERT INTO group_sets VALUES (10, 'PhD Chapters');
             INSERT INTO groups VALUES (100, 'Chapter 1: Intro', 10, 1, NULL);
             INSERT INTO groups VALUES (101, 'Standalone Group', 0, 1, NULL);
             INSERT INTO groups VALUES (102, 'Recent Smart Group', 10, 2, 'year >= 2022');
             INSERT INTO group_refs VALUES (100, 1), (101, 2);

             -- File attachments (valid Windows-slash internal-pdf, missing file, and traversal attack)
             INSERT INTO file_res VALUES (1, 1, 'internal-pdf://1234567890\\Smith2023.pdf', 'Main PDF');
             INSERT INTO file_res VALUES (2, 2, 'internal-pdf://9999999999/missing.pdf', 'Missing PDF');
             INSERT INTO file_res VALUES (3, 1, 'internal-pdf://../../etc/passwd', 'Evil Traversal');
             COMMIT;",
        )
        .unwrap();
        drop(db);

        (enl_path, data_dir, sdb_path)
    }

    #[test]
    fn reference_type_creator_date_and_path_helpers() {
        assert_eq!(map_endnote_ref_type(0), "journalArticle");
        assert_eq!(map_endnote_ref_type(17), "journalArticle");
        assert_eq!(map_endnote_ref_type(6), "book");
        assert_eq!(map_endnote_ref_type(5), "bookSection");
        assert_eq!(map_endnote_ref_type(10), "conferencePaper");
        assert_eq!(map_endnote_ref_type(47), "conferencePaper");
        assert_eq!(map_endnote_ref_type(32), "thesis");
        assert_eq!(map_endnote_ref_type(27), "report");
        assert_eq!(map_endnote_ref_type(12), "webpage");
        assert_eq!(map_endnote_ref_type(25), "patent");
        assert_eq!(map_endnote_ref_type(19), "magazineArticle");
        assert_eq!(map_endnote_ref_type(23), "newspaperArticle");
        assert_eq!(map_endnote_ref_type(13), "document");
        assert_eq!(map_endnote_ref_type(999), "document");

        let creators = parse_endnote_creators(
            "Doe, Jane A.\nNational Institutes of Health,\nDepartment of Health,, UK\nWHO",
            "author",
        );
        assert_eq!(creators.len(), 4);
        assert_eq!(creators[0]["lastName"], "Doe");
        assert_eq!(creators[0]["firstName"], "Jane A.");
        assert_eq!(creators[1]["name"], "National Institutes of Health");
        assert_eq!(creators[2]["name"], "Department of Health, UK");
        assert_eq!(creators[3]["name"], "WHO");

        assert_eq!(normalize_endnote_date("2023", "Mar 15"), "2023-03-15");
        assert_eq!(normalize_endnote_date("2023", "15 March"), "2023-03-15");
        assert_eq!(normalize_endnote_date("2023", "September"), "2023-09");
        assert_eq!(normalize_endnote_date("2023", "2023-05-01"), "2023-05-01");
        assert_eq!(normalize_endnote_date("2023", ""), "2023");

        assert_eq!(
            normalize_doi("https://doi.org/10.1000/abc.1").as_deref(),
            Some("10.1000/abc.1")
        );
        assert_eq!(normalize_doi("doi:10.1000/xyz").as_deref(), Some("10.1000/xyz"));
        assert_eq!(normalize_doi("not-a-doi"), None);

        assert_eq!(
            sanitize_internal_pdf_path("internal-pdf://123456\\Paper.pdf").unwrap(),
            vec!["123456", "Paper.pdf"]
        );
        assert!(sanitize_internal_pdf_path("internal-pdf://../../etc/passwd").is_err());
        assert!(sanitize_internal_pdf_path("internal-pdf://C:/Windows/win.ini").is_err());
        assert!(sanitize_internal_pdf_path("internal-pdf://a\0b.pdf").is_err());
    }

    #[test]
    fn import_endnote_enl_full_metadata_groups_notes_attachments_and_dedup() {
        let tmp = TempWorkDir::new("zn-en-full").unwrap();
        let (enl_path, _data_dir, _sdb_path) = build_endnote20_fixture(tmp.path());

        let db_file = tmp.path().join("zinc.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        // Dry run first: zero writes to target_db, full counts reported.
        let dry = import_endnote(
            &db,
            &enl_path,
            &EndnoteImportOptions {
                dry_run: true,
                db_file: Some(db_file.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.created, 3);
        assert_eq!(dry.trashed, 2);
        assert_eq!(dry.collections, 3); // Group Set + Chapter 1 + Standalone Group (Smart Group ignored)
        assert_eq!(dry.notes, 2);
        assert_eq!(dry.attachments, 1);
        assert_eq!(dry.missing_files, 1);
        assert_eq!(dry.errors.len(), 1); // path traversal blocked
        assert!(
            db.query_rows("SELECT 1 FROM items", &[]).unwrap().is_empty(),
            "dry_run must not insert any rows"
        );

        // Real import with progress callback
        let phases = std::cell::RefCell::new(Vec::<String>::new());
        let progress_cb = |p: &ImportProgress| {
            phases.borrow_mut().push(p.phase.clone());
        };
        let report = import_endnote_with_progress(
            &db,
            &enl_path,
            &EndnoteImportOptions {
                copy_files: true,
                dry_run: false,
                db_file: Some(db_file.clone()),
                ..Default::default()
            },
            Some(&progress_cb),
        )
        .unwrap();

        assert_eq!(report.format, "endnote");
        assert!(!report.dry_run);
        assert_eq!(report.created, 3);
        assert_eq!(report.trashed, 2);
        assert_eq!(report.duplicates, 0);
        assert_eq!(report.collections, 3);
        assert_eq!(report.notes, 2);
        assert_eq!(report.tags, 7); // 4 + 2 + 1
        assert_eq!(report.attachments, 1);
        assert_eq!(report.missing_files, 1);
        assert_eq!(report.items_by_type.get("journalArticle"), Some(&1));
        assert_eq!(report.items_by_type.get("bookSection"), Some(&1));
        assert_eq!(report.items_by_type.get("thesis"), Some(&1));
        assert!(phases.borrow().iter().any(|p| p == "done"));
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("traversal"));

        // Verify item 1 metadata, creators, tags, notes, attachment, and relation
        let rows = db
            .query_rows(
                "SELECT key, item_type, creators_summary, year, publication, data FROM items WHERE title = 'Pure Rust Reference Management'",
                &[],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        let item1_key = rows[0].get_str("key").unwrap().to_owned();
        assert_eq!(rows[0].get_str("item_type"), Some("journalArticle"));
        assert_eq!(rows[0].get_i64("year"), Some(2023));
        assert_eq!(
            rows[0].get_str("publication"),
            Some("Journal of Scholarly Tools")
        );
        let data: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
        assert_eq!(data["DOI"], "10.1000/zinc.2023.001");
        assert_eq!(data["ISSN"], "1234-5678");
        assert_eq!(data["volume"], "42");
        assert_eq!(data["issue"], "3");
        assert_eq!(data["pages"], "101-118");
        assert_eq!(data["date"], "2023-03-15");
        assert_eq!(data["shortTitle"], "Rust Ref Mgmt");
        assert_eq!(data["journalAbbreviation"], "J Schol Tools");
        assert_eq!(data["callNumber"], "QA76.73");
        assert_eq!(data["archiveLocation"], "PMID-998877");
        assert_eq!(data["language"], "English");
        assert_eq!(data["relations"]["endnoteDB:refID"], "endnoteDB:1");
        let extra = data["extra"].as_str().unwrap();
        assert!(extra.contains("Label: smith2023rust"));
        assert!(extra.contains("Custom 1: Clinical Cohort A"));
        assert!(extra.contains("Custom 2: High Priority"));

        let creators = data["creators"].as_array().unwrap();
        assert_eq!(creators[0]["lastName"], "Smith");
        assert_eq!(creators[0]["firstName"], "Alice");
        assert_eq!(creators[2]["name"], "World Health Organization");

        // Verify tags on item 1
        let tag_rows = db
            .query_rows(
                "SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag",
                &[SqlValue::Text(item1_key.clone())],
            )
            .unwrap();
        let tags: Vec<&str> = tag_rows.iter().filter_map(|r| r.get_str("tag")).collect();
        assert_eq!(tags, vec!["endnote", "metadata", "rust", "scholarly"]);

        // Verify child notes on item 1 (HTML-escaped)
        let note_rows = db
            .query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
                &[SqlValue::Text(item1_key.clone())],
            )
            .unwrap();
        assert_eq!(note_rows.len(), 2);
        let all_notes: String = note_rows
            .iter()
            .filter_map(|r| r.get_str("data"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_notes.contains("&lt;angle&gt; &amp; ampersand"));
        assert!(all_notes.contains("Research note for chapter 2."));

        // Verify PDF attachment was copied to Zinc storage with correct MIME type
        let att_rows = db
            .query_rows(
                "SELECT a.link_mode, a.content_type, a.path FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ?",
                &[SqlValue::Text(item1_key.clone())],
            )
            .unwrap();
        assert_eq!(att_rows.len(), 1);
        assert_eq!(att_rows[0].get_str("link_mode"), Some("imported_file"));
        assert_eq!(
            att_rows[0].get_str("content_type"),
            Some("application/pdf")
        );
        let copied_path = att_rows[0].get_str("path").unwrap();
        assert!(Path::new(copied_path).exists());
        assert_eq!(
            std::fs::read(copied_path).unwrap(),
            b"%PDF-1.7 endnote test payload"
        );

        // Verify bookSection mapping (`secondary_title` -> `bookTitle`, `isbn` -> `ISBN`)
        let book_sec = db
            .query_rows(
                "SELECT data FROM items WHERE title = 'Analytical Engine Notes'",
                &[],
            )
            .unwrap();
        let bs_data: Value = serde_json::from_str(book_sec[0].get_str("data").unwrap()).unwrap();
        assert_eq!(bs_data["itemType"], "bookSection");
        assert_eq!(bs_data["bookTitle"], "Foundations of Computing");
        assert_eq!(bs_data["ISBN"], "978-0-12-345678-9");

        // Verify nested Group Set -> Custom Group hierarchy and Smart Group exclusion
        let colls = db
            .query_rows("SELECT key, name, parent_key FROM collections", &[])
            .unwrap();
        let find_coll = |name: &str| {
            colls
                .iter()
                .find(|r| r.get_str("name") == Some(name))
        };
        let phd = find_coll("PhD Chapters").expect("Group Set collection");
        let ch1 = find_coll("Chapter 1: Intro").expect("Child Custom Group collection");
        assert_eq!(ch1.get_str("parent_key"), phd.get_str("key"));
        assert!(find_coll("Standalone Group").is_some());
        assert!(find_coll("Recent Smart Group").is_none());

        // Verify trashed references excluded
        assert!(
            db.query_rows(
                "SELECT 1 FROM items WHERE title LIKE 'Trashed via%'",
                &[]
            )
            .unwrap()
            .is_empty()
        );

        // Verify FTS search index updated
        let fts_hits = db
            .query_rows(
                "SELECT count(*) AS c FROM search WHERE search MATCH 'Scholarly'",
                &[],
            )
            .unwrap()[0]
            .get_i64("c")
            .unwrap();
        assert_eq!(fts_hits, 1);

        // Verify idempotency on re-import (dedup via `endnoteDB:<id>` and DOI)
        let report2 = import_endnote(
            &db,
            &enl_path,
            &EndnoteImportOptions {
                db_file: Some(db_file),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report2.created, 0);
        assert_eq!(report2.duplicates, 3);
        assert_eq!(report2.skipped, 3);
        assert_eq!(report2.collections, 0);
        assert_eq!(report2.attachments, 0);
    }

    #[test]
    fn import_endnote_enlx_zip_roundtrip_and_link_mode() {
        let tmp = TempWorkDir::new("zn-en-enlx").unwrap();
        let (_enl_path, data_dir, sdb_path) = build_endnote20_fixture(tmp.path());

        // Pack the synthetic library into a real Deflate `.enlx` archive
        let sdb_bytes = std::fs::read(&sdb_path).unwrap();
        let pdf_bytes = std::fs::read(data_dir.join("PDF/1234567890/Smith2023.pdf")).unwrap();
        let enlx_bytes = build_test_zip(&[
            ("MyLib.enl", b"", false),
            ("MyLib.Data/sdb/sdb.eni", &sdb_bytes, true),
            ("MyLib.Data/PDF/1234567890/Smith2023.pdf", &pdf_bytes, true),
        ]);
        let enlx_path = tmp.path().join("ExportedLib.enlx");
        std::fs::write(&enlx_path, enlx_bytes).unwrap();

        let db_file = tmp.path().join("zinc_enlx.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        // Even with copy_files = false, .enlx forces copying so files survive temp dir cleanup.
        let report = import_endnote(
            &db,
            &enlx_path,
            &EndnoteImportOptions {
                copy_files: false,
                db_file: Some(db_file),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.format, "endnote-enlx");
        assert_eq!(report.created, 3);
        assert_eq!(report.attachments, 1);

        let att = db
            .query_rows("SELECT link_mode, path FROM attachments", &[])
            .unwrap();
        assert_eq!(att.len(), 1);
        assert_eq!(att[0].get_str("link_mode"), Some("imported_file"));
        let stored_pdf = att[0].get_str("path").unwrap();
        assert!(
            Path::new(stored_pdf).exists(),
            "copied PDF from .enlx must survive temp directory cleanup"
        );
        assert_eq!(std::fs::read(stored_pdf).unwrap(), pdf_bytes);

        // Also test direct `.Data` directory & `sdb.eni` entrypoints in link mode (`copy_files: false`)
        let db2_file = tmp.path().join("zinc_link.sqlite").to_string_lossy().into_owned();
        let db2 = RusqliteBackend::open_library(&db2_file).unwrap();
        let link_rep = import_endnote(
            &db2,
            &data_dir,
            &EndnoteImportOptions {
                copy_files: false,
                collection_name: Some(None),
                db_file: Some(db2_file),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(link_rep.created, 3);
        assert_eq!(link_rep.attachments, 1);
        let link_att = db2
            .query_rows("SELECT link_mode, path FROM attachments", &[])
            .unwrap();
        assert_eq!(link_att[0].get_str("link_mode"), Some("linked_file"));
        assert!(Path::new(link_att[0].get_str("path").unwrap()).exists());

        // Direct `sdb.eni` path entrypoint
        let db3 = RusqliteBackend::open_library(":memory:").unwrap();
        let direct_rep = import_endnote(
            &db3,
            &sdb_path,
            &EndnoteImportOptions {
                copy_files: false,
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(direct_rep.created, 3);
        assert_eq!(direct_rep.attachments, 1);
    }

    #[test]
    fn legacy_endnote_x9_myisam_and_non_sqlite_return_actionable_error() {
        let tmp = TempWorkDir::new("zn-en-legacy").unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        // Case 1: Legacy EndNote X9 with MyISAM .MYD / .frm files and no sdb.eni
        let x9_enl = tmp.path().join("LegacyX9.enl");
        let x9_sdb = tmp.path().join("LegacyX9.Data").join("sdb");
        std::fs::create_dir_all(&x9_sdb).unwrap();
        std::fs::write(&x9_enl, b"").unwrap();
        std::fs::write(x9_sdb.join("refs.frm"), b"\xfe\x01\x09\x0c").unwrap();
        std::fs::write(x9_sdb.join("refs.MYD"), b"MyISAM binary data").unwrap();

        let err1 = import_endnote(&db, &x9_enl, &EndnoteImportOptions::default()).unwrap_err();
        let msg1 = err1.to_string();
        assert!(matches!(err1, CoreError::Unsupported(_)));
        assert!(msg1.contains("EndNote X9"), "unexpected error: {msg1}");
        assert!(msg1.contains("MyISAM"), "unexpected error: {msg1}");
        assert!(msg1.contains("File > Export > XML"), "unexpected error: {msg1}");

        // Case 2: Non-SQLite binary `sdb.eni`
        let bad_sdb_dir = tmp.path().join("BadLib.Data").join("sdb");
        std::fs::create_dir_all(&bad_sdb_dir).unwrap();
        let bad_sdb = bad_sdb_dir.join("sdb.eni");
        std::fs::write(&bad_sdb, b"NOT_SQLITE_BINARY_FORMAT_HEADER").unwrap();

        let err2 = import_endnote(&db, &bad_sdb, &EndnoteImportOptions::default()).unwrap_err();
        assert!(matches!(err2, CoreError::Unsupported(_)));
        assert!(err2.to_string().contains("File > Export > XML"));

        // Case 3: Legacy X9 packed inside an `.enlx` ZIP archive
        let legacy_enlx_bytes = build_test_zip(&[
            ("Old.enl", b"", false),
            ("Old.Data/sdb/refs.frm", b"\xfe\x01", false),
            ("Old.Data/sdb/refs.MYD", b"myisam", false),
        ]);
        let legacy_enlx = tmp.path().join("Old.enlx");
        std::fs::write(&legacy_enlx, legacy_enlx_bytes).unwrap();

        let err3 = import_endnote(&db, &legacy_enlx, &EndnoteImportOptions::default()).unwrap_err();
        assert!(matches!(err3, CoreError::Unsupported(_)));
        assert!(err3.to_string().contains("MyISAM"));
    }

    #[test]
    fn enlx_rejects_path_traversal_and_zip_bombs() {
        let tmp = TempWorkDir::new("zn-en-sec").unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        // Path traversal entry in `.enlx`
        let evil_zip = build_test_zip(&[("../../pwn.txt", b"nope", false)]);
        let evil_path = tmp.path().join("evil.enlx");
        std::fs::write(&evil_path, evil_zip).unwrap();
        let err = import_endnote(&db, &evil_path, &EndnoteImportOptions::default()).unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)));

        // Zip bomb exceeding tight limits
        let big = vec![b'A'; 8192];
        let bomb_zip = build_test_zip(&[("Big.Data/sdb/sdb.eni", &big, true)]);
        let bomb_path = tmp.path().join("bomb.enlx");
        std::fs::write(&bomb_path, bomb_zip).unwrap();
        let tight = zn_epub::ZipLimits {
            max_entry_bytes: 1024,
            max_total_uncompressed_bytes: 2048,
            max_entries: 10,
        };
        let err_bomb = import_endnote_internal(
            &db,
            &bomb_path,
            &EndnoteImportOptions::default(),
            tight,
            None,
        )
        .unwrap_err();
        assert!(matches!(err_bomb, CoreError::InvalidInput(_)));
    }

    #[test]
    fn discover_endnote_libraries_finds_enl_and_enlx_and_skips_data_dirs() {
        let tmp = TempWorkDir::new("zn-en-disc").unwrap();
        let docs = tmp.path().join("Documents");
        let endnote_dir = docs.join("EndNote");
        let nested_data = endnote_dir.join("Thesis.Data").join("PDF");
        std::fs::create_dir_all(&nested_data).unwrap();

        let lib1 = endnote_dir.join("Thesis.enl");
        let lib2 = docs.join("SharedBackup.enlx");
        let ignored = nested_data.join("ignored.enl");
        std::fs::write(&lib1, b"").unwrap();
        std::fs::write(&lib2, b"").unwrap();
        std::fs::write(&ignored, b"").unwrap();

        let found = discover_endnote_libraries_in(&[docs]);
        assert_eq!(found.len(), 2);
        assert!(found.contains(&lib1));
        assert!(found.contains(&lib2));
        assert!(!found.contains(&ignored));
    }

    #[test]
    fn schema_flexibility_handles_minimal_endnote25_variant_and_doi_dedup() {
        let tmp = TempWorkDir::new("zn-en-min").unwrap();
        let sdb_dir = tmp.path().join("Minimal.Data").join("sdb");
        std::fs::create_dir_all(&sdb_dir).unwrap();
        let sdb_path = sdb_dir.join("sdb.eni");

        // Minimal schema: no trash_refs, no group_sets, no file_res, uses `groups.parent_id` and `refs.doi`.
        let src = RusqliteBackend::open_file(&sdb_path.to_string_lossy()).unwrap();
        src.execute_batch(
            "CREATE TABLE refs (
                 id INTEGER PRIMARY KEY,
                 reference_type INTEGER,
                 author TEXT,
                 title TEXT,
                 year TEXT,
                 doi TEXT
             );
             CREATE TABLE groups (
                 id INTEGER PRIMARY KEY,
                 name TEXT,
                 parent_id INTEGER
             );
             CREATE TABLE group_refs (
                 group_id INTEGER,
                 ref_id INTEGER
             );
             INSERT INTO refs VALUES (10, 47, 'Hopper, Grace', 'Compiling Compilers', '1952', '10.1000/hopper.1952');
             INSERT INTO groups VALUES (1, 'History', 0), (2, 'Compilers', 1);
             INSERT INTO group_refs VALUES (2, 10);",
        )
        .unwrap();
        drop(src);

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let rep = import_endnote(
            &db,
            &sdb_path,
            &EndnoteImportOptions {
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.created, 1);
        assert_eq!(rep.collections, 2);
        assert_eq!(rep.items_by_type.get("conferencePaper"), Some(&1));

        // Second library with a DIFFERENT ref_id (99) but the SAME DOI must deduplicate via DOI.
        let sdb2_path = tmp.path().join("Other.Data").join("sdb").join("sdb.eni");
        std::fs::create_dir_all(sdb2_path.parent().unwrap()).unwrap();
        let src2 = RusqliteBackend::open_file(&sdb2_path.to_string_lossy()).unwrap();
        src2.execute_batch(
            "CREATE TABLE refs (id INTEGER PRIMARY KEY, reference_type INTEGER, title TEXT, electronic_resource_number TEXT);
             INSERT INTO refs VALUES (99, 0, 'Duplicate By DOI', 'https://doi.org/10.1000/HOPPER.1952');",
        )
        .unwrap();
        drop(src2);

        let rep2 = import_endnote(
            &db,
            &sdb2_path,
            &EndnoteImportOptions {
                collection_name: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep2.created, 0);
        assert_eq!(rep2.duplicates, 1);
        assert_eq!(rep2.skipped, 1);
    }
}
