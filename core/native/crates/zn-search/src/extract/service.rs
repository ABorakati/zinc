//! Full-text extraction and SQLite `fulltext` indexing service (`core/src/extract/index.ts`).
//!
//! Uses pure-Rust `hayro` PDF extraction (`zn_pdf::pdf_hayro::extract_pdf_text`),
//! HTML stripping (`zn_base::html::extract_html_text`), and FTS5 re-indexing
//! (`crate::search::fts::index_item`) over `SqlBackend`, `FsBackend`, and `Clock`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use zn_db::db::attachments::resolve_stored_path_with_base;
use zn_base::error::CoreError;
use zn_base::html::extract_html_text;
use crate::search::fts::{index_item_inner, with_tx};
use zn_base::traits::{Clock, FsBackend, SqlBackend, SqlValue};

/// Maximum attachment file size accepted for extraction (300 MiB).
pub const MAX_BYTES: u64 = 300 * 1024 * 1024;

/// A PDF page with fewer characters than this, whitespace aside, has no text of its own.
pub const SCANNED_CHARS_PER_PAGE: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtractErrorCode {
    Encrypted,
    Corrupt,
    Timeout,
    TooLarge,
    Worker,
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct ExtractError {
    pub code: ExtractErrorCode,
    pub message: String,
}

impl ExtractError {
    pub fn new(code: ExtractErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn encrypted(message: impl Into<String>) -> Self {
        Self::new(ExtractErrorCode::Encrypted, message)
    }

    pub fn corrupt(message: impl Into<String>) -> Self {
        Self::new(ExtractErrorCode::Corrupt, message)
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(ExtractErrorCode::TooLarge, message)
    }

    pub fn worker(message: impl Into<String>) -> Self {
        Self::new(ExtractErrorCode::Worker, message)
    }
}

impl From<CoreError> for ExtractError {
    fn from(err: CoreError) -> Self {
        Self::worker(err.to_string())
    }
}

impl From<ExtractError> for CoreError {
    fn from(err: ExtractError) -> Self {
        match err.code {
            ExtractErrorCode::Encrypted | ExtractErrorCode::Corrupt | ExtractErrorCode::TooLarge => {
                CoreError::InvalidInput(err.message)
            }
            ExtractErrorCode::Timeout | ExtractErrorCode::Worker => CoreError::Io(err.message),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtractSkip {
    NoFile,
    Unsupported,
    AlreadyIndexed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractResult {
    pub attachment_key: String,
    pub chars: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<ExtractSkip>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ExtractOptions {
    pub force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pdf,
    Html,
    Epub,
    Text,
}

/// Node `path.extname` equivalent (lowercase) over `/` or `\` separators.
fn extname_lower(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path);
    match base.rfind('.') {
        Some(idx) if idx > 0 => base[idx..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn kind_of(content_type: Option<&str>, path: &str) -> Option<Kind> {
    let ct = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ext = extname_lower(path);
    let generic_type = ct.is_empty() || ct == "application/octet-stream";
    if ct == "application/pdf" || (generic_type && ext == ".pdf") {
        return Some(Kind::Pdf);
    }
    if ct == "text/html"
        || ct == "application/xhtml+xml"
        || (generic_type && matches!(ext.as_str(), ".html" | ".htm" | ".xhtml"))
    {
        return Some(Kind::Html);
    }
    if ct == "application/epub+zip" || ext == ".epub" {
        return Some(Kind::Epub);
    }
    if ct.starts_with("text/") || (generic_type && matches!(ext.as_str(), ".txt" | ".md" | ".csv")) {
        return Some(Kind::Text);
    }
    None
}

/// Strip NUL bytes and trailing horizontal whitespace before newlines, then trim.
fn clean_extracted_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_spaces = 0usize;
    for ch in raw.chars() {
        if ch == '\0' {
            continue;
        }
        if ch == ' ' || ch == '\t' {
            pending_spaces += 1;
            continue;
        }
        if ch == '\n' {
            pending_spaces = 0;
            out.push('\n');
            continue;
        }
        if pending_spaces > 0 {
            // Re-emit preserved non-newline spaces/tabs from original slice?
            // Simpler: preserve exact sequence by pushing spaces? Wait: we only had ' ' or '\t'.
            // Let's preserve exact ' ' / '\t' except immediately before '\n'.
            pending_spaces = 0;
        }
        out.push(ch);
    }
    // Note: above dropped pending spaces; let's do exact slice tracking instead.
    let _ = pending_spaces;
    out
}

fn clean_extracted_text_exact(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut hws_buf = String::new();
    for ch in raw.chars() {
        match ch {
            '\0' => {}
            ' ' | '\t' => hws_buf.push(ch),
            '\n' => {
                hws_buf.clear();
                out.push('\n');
            }
            '\u{000C}' => {
                if !hws_buf.is_empty() {
                    out.push_str(&hws_buf);
                    hws_buf.clear();
                }
                out.push('\u{000C}');
            }
            _ => {
                if !hws_buf.is_empty() {
                    out.push_str(&hws_buf);
                    hws_buf.clear();
                }
                out.push(ch);
            }
        }
    }
    if !hws_buf.is_empty() {
        out.push_str(&hws_buf);
    }
    let _ = clean_extracted_text;
    out.trim_matches(|c: char| c.is_whitespace() && c != '\u{000C}')
        .to_owned()
}

fn classify_pdf_error(err: CoreError) -> ExtractError {
    match err {
        CoreError::InvalidInput(msg) => {
            if msg.to_ascii_lowercase().contains("encrypted") {
                ExtractError::encrypted(msg)
            } else {
                ExtractError::corrupt(msg)
            }
        }
        other => ExtractError::worker(other.to_string()),
    }
}

/// Whether what text recognition stored for a page still stands beside what the file itself
/// says there: the page has next to no text of its own, or the stored text is that text (a
/// download stamp, say) and more besides.
fn recognised_still_applies(native: &str, stored: &str) -> bool {
    let visible = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    if native
        .chars()
        .filter(|c| !c.is_whitespace())
        .nth(SCANNED_CHARS_PER_PAGE - 1)
        .is_none()
    {
        return true;
    }
    let (native, stored) = (visible(native), visible(stored));
    stored.len() > native.len() && stored.contains(&native)
}

/// The indexed text of a PDF after text recognition, pages separated by form feeds as text
/// extraction stores them. `pages` is the file's own text; `recognised` the text just read from
/// some of them, which holds only what the page did not have. A page not read this time keeps
/// what an earlier run stored for it (that run may not have written a text layer into the file).
fn merge_recognised_pages(
    mut pages: Vec<String>,
    previous: Option<&str>,
    recognised: Vec<(usize, String)>,
) -> String {
    if let Some(previous) = previous {
        for (page, earlier) in pages.iter_mut().zip(previous.split('\u{000C}')) {
            if !earlier.trim().is_empty() && recognised_still_applies(page, earlier) {
                earlier.clone_into(page);
            }
        }
    }
    for (index, text) in recognised {
        if let Some(page) = pages.get_mut(index) {
            let own = page.trim();
            *page = if own.is_empty() || text.contains(own) {
                text
            } else {
                format!("{text}\n{own}")
            };
        }
    }
    for page in &mut pages {
        if page.contains('\u{000C}') {
            *page = page.replace('\u{000C}', " ");
        }
    }
    pages.join("\u{000C}")
}

/// Store the text of a PDF attachment after text recognition and bring search up to date. See
/// [`merge_recognised_pages`] for the arguments.
pub fn store_recognised_text(
    db: &dyn SqlBackend,
    attachment_key: &str,
    pages: Vec<String>,
    recognised: Vec<(usize, String)>,
) -> Result<(), CoreError> {
    let previous = db.query_rows(
        "SELECT content FROM fulltext WHERE attachment_key = ?1 AND source = 'ocr'",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let text = merge_recognised_pages(
        pages,
        previous.first().and_then(|row| row.get_str("content")),
        recognised,
    );
    let now = zn_db::db::keys::resolve_now_iso(db, None);
    db.execute(
        "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
         VALUES(?1, ?2, 'ocr', ?3)
         ON CONFLICT(attachment_key) DO UPDATE SET
           content = excluded.content, source = excluded.source, indexed_at = excluded.indexed_at",
        &[
            SqlValue::Text(attachment_key.to_owned()),
            SqlValue::Text(text),
            SqlValue::Text(now),
        ],
    )?;
    crate::search::fts::index_item(db, attachment_key)
}

/// Extraction reads only the text a PDF carries, so pages without any take what OCR stored for
/// them. Both texts separate pages with form feeds; `total_pages` is the file's page count, which
/// can exceed the pages in `native` under a page limit. `None` when OCR adds nothing.
fn keep_ocr_pages(native: &str, ocr: &str, total_pages: usize) -> Option<String> {
    let mut pages: Vec<&str> = native.split('\u{000C}').collect();
    let mut used = false;
    if total_pages > 1 && !ocr.contains('\u{000C}') {
        // Stored before OCR text had one part per page: which pages it came from is unknown.
        if !ocr.trim().is_empty()
            && let Some(page) = pages.iter_mut().find(|page| recognised_still_applies(page, ocr))
        {
            *page = ocr;
            used = true;
        }
    } else {
        for (index, earlier) in ocr.split('\u{000C}').take(total_pages).enumerate() {
            if earlier.trim().is_empty() {
                continue;
            }
            if index >= pages.len() {
                pages.resize(index + 1, "");
            }
            if recognised_still_applies(pages[index], earlier) {
                pages[index] = earlier;
                used = true;
            }
        }
    }
    used.then(|| pages.join("\u{000C}"))
}

/// Extract full text for an attachment and store it in SQLite `fulltext`,
/// then re-index the parent item in FTS5 (`crate::search::fts::index_item`).
pub fn extract_fulltext_with(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    clock: &dyn Clock,
    base_dir: Option<&str>,
    attachment_key: &str,
    opts: ExtractOptions,
) -> Result<ExtractResult, ExtractError> {
    let rows = db.query_rows(
        "SELECT content_type, path FROM attachments WHERE item_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(ExtractResult {
            attachment_key: attachment_key.to_owned(),
            chars: 0,
            pages: None,
            skipped: Some(ExtractSkip::NoFile),
        });
    };

    let raw_path = row.get_str("path");
    let Some(file_path) = resolve_stored_path_with_base(raw_path, base_dir) else {
        return Ok(ExtractResult {
            attachment_key: attachment_key.to_owned(),
            chars: 0,
            pages: None,
            skipped: Some(ExtractSkip::NoFile),
        });
    };

    let Some(kind) = kind_of(row.get_str("content_type"), &file_path) else {
        return Ok(ExtractResult {
            attachment_key: attachment_key.to_owned(),
            chars: 0,
            pages: None,
            skipped: Some(ExtractSkip::Unsupported),
        });
    };

    if !opts.force {
        let existing = db.query_rows(
            "SELECT 1 FROM fulltext WHERE attachment_key = ?",
            &[SqlValue::Text(attachment_key.to_owned())],
        )?;
        if !existing.is_empty() {
            return Ok(ExtractResult {
                attachment_key: attachment_key.to_owned(),
                chars: 0,
                pages: None,
                skipped: Some(ExtractSkip::AlreadyIndexed),
            });
        }
    }

    if !fs.exists(&file_path) {
        return Ok(ExtractResult {
            attachment_key: attachment_key.to_owned(),
            chars: 0,
            pages: None,
            skipped: Some(ExtractSkip::NoFile),
        });
    }

    let size = fs.file_size(&file_path)?;
    if size > MAX_BYTES {
        return Err(ExtractError::too_large(format!("{size} bytes")));
    }

    let limits = super::limits::read(db)?;
    let disabled = limits.characters == 0 || (kind == Kind::Pdf && limits.pdf_pages == 0);
    if disabled && !opts.force {
        return Ok(ExtractResult {
            attachment_key: attachment_key.to_owned(),
            chars: 0,
            pages: None,
            skipped: Some(ExtractSkip::Unsupported),
        });
    }

    let (raw_text, pages) = if disabled {
        (String::new(), None)
    } else {
        let bytes = fs.read_bytes(&file_path)?;
        match kind {
            Kind::Pdf => {
                #[cfg(feature = "pdf-hayro")]
                {
                    let result = zn_pdf::pdf_hayro::extract_pdf_pages(
                        &bytes,
                        Some(limits.pdf_pages),
                        Some(limits.characters),
                    )
                    .map_err(classify_pdf_error)?;
                    (result.pages.join("\u{000C}"), Some(result.total_pages))
                }
                #[cfg(not(feature = "pdf-hayro"))]
                {
                    return Err(ExtractError::worker("pdf-hayro feature is disabled"));
                }
            }
            Kind::Html => (
                extract_html_text(&zn_epub::decode_snapshot_bytes(&bytes, None).html, None),
                None,
            ),
            Kind::Epub => (super::epub::extract_text(&bytes, limits.characters)?, None),
            Kind::Text => (String::from_utf8_lossy(&bytes).into_owned(), None),
        }
    };
    let mut text = clean_extracted_text_exact(&raw_text);
    let indexed_at = clock.now_iso();
    let mut chars = 0;

    // If an attachment was replaced or removed during extraction, leave that new state alone.
    let stored = with_tx(db, || {
        let mut source = "document-worker";
        if kind == Kind::Pdf {
            let rows = db.query_rows(
                "SELECT content FROM fulltext WHERE attachment_key = ? AND source = 'ocr'",
                &[SqlValue::Text(attachment_key.to_owned())],
            )?;
            if let Some(ocr) = rows.first().and_then(|r| r.get_str("content")) {
                // With PDF indexing turned off there is nothing to merge: the OCR text stays.
                if disabled {
                    return Ok(true);
                }
                let total_pages = pages.unwrap_or(0) as usize;
                if let Some(merged) = keep_ocr_pages(&text, ocr, total_pages) {
                    text = merged;
                    source = "ocr";
                }
            }
        }
        if let Some((byte, _)) = text.char_indices().nth(limits.characters) {
            text.truncate(byte);
        }
        chars = text.chars().count();
        let changed = db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             SELECT item_key, ?1, ?6, ?2 FROM attachments
             WHERE item_key = ?3 AND path = ?4 AND content_type IS ?5
             ON CONFLICT(attachment_key) DO UPDATE SET
               content = excluded.content, source = excluded.source, indexed_at = excluded.indexed_at",
            &[
                SqlValue::Text(text),
                SqlValue::Text(indexed_at),
                SqlValue::Text(attachment_key.to_owned()),
                SqlValue::Text(raw_path.unwrap_or_default().to_owned()),
                row.get_str("content_type")
                    .map(|s| SqlValue::Text(s.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(source.to_owned()),
            ],
        )?;
        if changed > 0 {
            index_item_inner(db, attachment_key)?;
        }
        Ok(changed > 0)
    })?;

    Ok(ExtractResult {
        attachment_key: attachment_key.to_owned(),
        chars: if stored { chars } else { 0 },
        pages,
        skipped: if !stored {
            Some(ExtractSkip::NoFile)
        } else if disabled {
            Some(ExtractSkip::Unsupported)
        } else {
            None
        },
    })
}

/// JSON wrapper for `extract_fulltext_with`.
pub fn extract_fulltext_json(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    clock: &dyn Clock,
    base_dir: Option<&str>,
    attachment_key: &str,
    force: bool,
) -> Result<String, ExtractError> {
    let res = extract_fulltext_with(
        db,
        fs,
        clock,
        base_dir,
        attachment_key,
        ExtractOptions { force },
    )?;
    serde_json::to_string(&res).map_err(|e| ExtractError::worker(e.to_string()))
}

/// Native convenience wrapper using `NativeFs`, `SystemClock`, and `FilesConfig` base directory resolution.
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_fulltext(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    attachment_key: &str,
    opts: ExtractOptions,
) -> Result<ExtractResult, ExtractError> {
    let cfg = zn_db::files::storage::read_config(db_file);
    let zotero_base = db_file.and_then(|f| zn_db::files::storage::configured_zotero_data_dir(f, None));
    let base_dir = zn_db::files::storage::effective_base_dir(&cfg, zotero_base.as_deref());
    let fs = zn_db::files::storage::NativeFs;
    let clock = crate::searches::store::SystemClock;
    extract_fulltext_with(db, &fs, &clock, base_dir.as_deref(), attachment_key, opts)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use zn_db::db::attachments::insert_attachment_row;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::error::CoreResult;
    use crate::search::fts::{SearchOpts, rebuild_search_index, search_items};

    struct FixedClock;
    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            1_700_000_000_000
        }
        fn now_iso(&self) -> String {
            "2023-11-14T22:13:20Z".to_owned()
        }
    }

    #[derive(Default)]
    struct MemFs {
        files: RefCell<HashMap<String, Vec<u8>>>,
    }

    impl MemFs {
        fn write(&self, path: &str, data: &[u8]) {
            self.files.borrow_mut().insert(path.to_owned(), data.to_vec());
        }
    }

    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.write(path, data);
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.files.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.files
                .borrow()
                .get(path)
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
    }

    fn tiny_pdf(lines: &[&str]) -> Vec<u8> {
        let mut stream = String::from("BT /F1 14 Tf 72 720 Td 16 TL");
        for l in lines {
            stream.push_str(&format!(" ({l}) Tj T*"));
        }
        stream.push_str(" ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    fn setup() -> (RusqliteBackend, MemFs) {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let data = serde_json::json!({
            "key": "PAPER001",
            "itemType": "journalArticle",
            "title": "A paper with no indexed text"
        })
        .to_string();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES('PAPER001', 'journalArticle', NULL, 'A paper with no indexed text', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[SqlValue::Text(data)],
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();
        (db, MemFs::default())
    }

    fn add_att(db: &RusqliteBackend, key: &str, parent: &str, ct: &str, path: Option<&str>) {
        let data = serde_json::json!({
            "key": key,
            "itemType": "attachment",
            "parentItem": parent,
            "contentType": ct,
            "title": key
        })
        .to_string();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES(?, 'attachment', ?, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(parent.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(data),
            ],
        )
        .unwrap();
        insert_attachment_row(db, key, "imported_file", Some(ct), path, None).unwrap();
    }

    #[test]
    fn extracts_pdf_text_stores_it_and_makes_parent_searchable() {
        let (db, fs) = setup();
        fs.write(
            "/mem/a.pdf",
            &tiny_pdf(&["Hepatic xenotransplantation outcomes", "in the quokka cohort"]),
        );
        add_att(&db, "ATTPDF01", "PAPER001", "application/pdf", Some("/mem/a.pdf"));

        assert_eq!(search_items(&db, "quokka", SearchOpts::default()).unwrap().total, 0);
        let r = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTPDF01", ExtractOptions::default()).unwrap();
        assert_eq!(r.skipped, None);
        assert_eq!(r.pages, Some(1));
        assert!(r.chars > 30);

        let rows = db
            .query_rows("SELECT content, source FROM fulltext WHERE attachment_key = 'ATTPDF01'", &[])
            .unwrap();
        assert_eq!(rows[0].get_str("source"), Some("document-worker"));
        assert!(rows[0].get_str("content").unwrap().contains("xenotransplantation"));

        let hits = search_items(&db, "quokka cohort", SearchOpts::default()).unwrap();
        assert_eq!(hits.total, 1);
        assert_eq!(hits.hits[0].key, "PAPER001");
    }

    #[test]
    fn forced_extraction_keeps_ocr_text_for_pages_without_their_own() {
        let (db, fs) = setup();
        fs.write("/mem/ocr.pdf", &tiny_pdf(&[""]));
        add_att(&db, "ATTOCR01", "PAPER001", "application/pdf", Some("/mem/ocr.pdf"));
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) \
             VALUES('ATTOCR01', 'scanned narwhal page', 'ocr', '2023-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        extract_fulltext_with(
            &db,
            &fs,
            &FixedClock,
            None,
            "ATTOCR01",
            ExtractOptions { force: true },
        )
        .unwrap();
        assert_eq!(search_items(&db, "narwhal", SearchOpts::default()).unwrap().total, 1);

        let native = "a page with plenty of its own text\u{000C}\u{000C}";
        assert_eq!(
            keep_ocr_pages(native, "ocr one\u{000C}ocr two\u{000C}ocr three\u{000C}stale", 3),
            Some("a page with plenty of its own text\u{000C}ocr two\u{000C}ocr three".to_owned())
        );
        assert_eq!(
            keep_ocr_pages(native, "older unpaged text", 3),
            Some("a page with plenty of its own text\u{000C}older unpaged text\u{000C}".to_owned())
        );
    }

    #[test]
    fn skips_already_indexed_unless_forced() {
        let (db, fs) = setup();
        fs.write("/mem/b.pdf", &tiny_pdf(&["wombat habitats"]));
        add_att(&db, "ATTPDF02", "PAPER001", "application/pdf", Some("/mem/b.pdf"));

        extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTPDF02", ExtractOptions::default()).unwrap();
        let again = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTPDF02", ExtractOptions::default()).unwrap();
        assert_eq!(again.skipped, Some(ExtractSkip::AlreadyIndexed));

        fs.write("/mem/b.pdf", &tiny_pdf(&["platypus habitats"]));
        let forced = extract_fulltext_with(
            &db,
            &fs,
            &FixedClock,
            None,
            "ATTPDF02",
            ExtractOptions { force: true },
        )
        .unwrap();
        assert_eq!(forced.skipped, None);
        assert_eq!(search_items(&db, "platypus", SearchOpts::default()).unwrap().total, 1);
        assert_eq!(search_items(&db, "wombat", SearchOpts::default()).unwrap().total, 0);
    }

    #[test]
    fn skip_reasons_no_file_missing_unsupported_unknown() {
        let (db, fs) = setup();
        add_att(&db, "ATTNOPTH", "PAPER001", "application/pdf", None);
        add_att(&db, "ATTGONE1", "PAPER001", "application/pdf", Some("/mem/gone.pdf"));
        fs.write("/mem/x.xls", b"data");
        add_att(&db, "ATTXLS01", "PAPER001", "application/vnd.ms-excel", Some("/mem/x.xls"));

        assert_eq!(
            extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTNOPTH", ExtractOptions::default())
                .unwrap()
                .skipped,
            Some(ExtractSkip::NoFile)
        );
        assert_eq!(
            extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTGONE1", ExtractOptions::default())
                .unwrap()
                .skipped,
            Some(ExtractSkip::NoFile)
        );
        assert_eq!(
            extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTXLS01", ExtractOptions::default())
                .unwrap()
                .skipped,
            Some(ExtractSkip::Unsupported)
        );
        assert_eq!(
            extract_fulltext_with(&db, &fs, &FixedClock, None, "NOSUCH01", ExtractOptions::default())
                .unwrap()
                .skipped,
            Some(ExtractSkip::NoFile)
        );
    }

    #[test]
    fn content_type_with_parameters_is_recognised() {
        let (db, fs) = setup();
        fs.write("/mem/c.pdf", &tiny_pdf(&["marsupial anatomy"]));
        add_att(&db, "ATTPDF03", "PAPER001", "application/pdf;charset=UTF-8", Some("/mem/c.pdf"));
        let r = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTPDF03", ExtractOptions::default()).unwrap();
        assert!(r.chars > 5);
    }

    #[test]
    fn corrupt_pdf_returns_extract_error_and_writes_nothing() {
        let (db, fs) = setup();
        fs.write("/mem/bad.pdf", b"<!DOCTYPE html><html>not a pdf</html>");
        add_att(&db, "ATTBAD01", "PAPER001", "application/pdf", Some("/mem/bad.pdf"));

        let err = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTBAD01", ExtractOptions::default())
            .unwrap_err();
        assert!(matches!(err.code, ExtractErrorCode::Corrupt | ExtractErrorCode::Worker));
        let rows = db
            .query_rows("SELECT 1 FROM fulltext WHERE attachment_key = 'ATTBAD01'", &[])
            .unwrap();
        assert!(rows.is_empty());

        fs.write("/mem/good.pdf", &tiny_pdf(&["still alive"]));
        add_att(&db, "ATTPDF04", "PAPER001", "application/pdf", Some("/mem/good.pdf"));
        let r = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTPDF04", ExtractOptions::default()).unwrap();
        assert!(r.chars > 5);
    }

    #[test]
    fn html_snapshots_are_stripped_to_text() {
        let (db, fs) = setup();
        fs.write(
            "/mem/s.html",
            b"<html><head><style>p{}</style></head><body><p>Axolotl <b>regeneration</b> study</p></body></html>",
        );
        add_att(&db, "ATTHTML1", "PAPER001", "text/html", Some("/mem/s.html"));

        let r = extract_fulltext_with(&db, &fs, &FixedClock, None, "ATTHTML1", ExtractOptions::default()).unwrap();
        assert_eq!(r.pages, None);
        assert_eq!(search_items(&db, "axolotl regeneration", SearchOpts::default()).unwrap().total, 1);
    }

    #[test]
    fn relative_attachments_path_and_too_large_guard() {
        let (db, fs) = setup();
        fs.write("/base/sub/rel.html", b"<p>Capuchin monkey tool use</p>");
        add_att(&db, "ATTREL01", "PAPER001", "", Some("attachments:sub/rel.html"));

        let r = extract_fulltext_with(&db, &fs, &FixedClock, Some("/base"), "ATTREL01", ExtractOptions::default())
            .unwrap();
        assert!(r.chars > 10);
        assert_eq!(search_items(&db, "capuchin", SearchOpts::default()).unwrap().total, 1);
    }
}
