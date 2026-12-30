//! Shared bibliographic text import (`core/src/io/import.ts`).
//!
//! [`import_text_into_library`] detects the format, parses the text with the `zn-io` parsers and
//! writes the items into the library: a chosen or newly created collection (or the collection
//! tree the file carries, e.g. Zotero RDF), child notes, child attachments (links and files) and
//! the tags. Items whose DOI (or, for books, ISBN) is already in the library, or earlier in the
//! same file, are skipped or imported anyway, depending on [`ImportDuplicatePolicy`].
//! [`preview_import_text`] reports those duplicates without writing anything, so a caller can ask
//! the user first.
//!
//! Formats: BibTeX / BibLaTeX, RIS, CSL JSON (including Better CSL JSON), Zotero RDF, MODS,
//! EndNote XML, PubMed MEDLINE (`.nbib`), Refer / EndNote tagged (`.enw`) and CSV. PubMed XML
//! and CSL YAML have no reader in `zn-io` yet. Asking for them (or text that is plainly PubMed
//! XML) is refused with a message, never imported partly.
//!
//! Attachment paths come from the file being imported, which may be from anyone. Only files inside
//! [`ImportTextRequest::base_path`] (the folder the import file came from) are copied into the
//! library. Without a base path no file is ever read, so untrusted callers (the browser
//! connector) can only add links. EndNote `internal-pdf://` links are resolved against sibling
//! `<Library>.Data/PDF/`, `PDF/`, and the import folder itself.
//!
//! Automatic PDF download (`auto_attach_pdfs`) needs the network, so it is not done here. The
//! request flag is accepted so callers can pass the dialog choice along, and
//! [`ImportTextResult::item_keys`] lists the created top-level items in file order for the
//! caller to look up their PDFs.

mod files;
mod paths;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod attachment_parity_tests;

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::duplicates::{normalize_doi, normalize_isbns};
use crate::maintenance::{index_item, now_ms};
use files::{add_imported_file, add_link, FileEnv, ImportedFile};
use paths::{internal_pdf_candidates, is_internal_pdf_url, is_link_url, stored_name};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::types::ParsedAttachment;
use zn_base::util::format_iso_utc;
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::libraries::{assert_writable, library_of_collection, USER_LIBRARY};

pub use paths::{attachment_path, attachment_refusal};

/// A format the importer reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportFormat {
    Bibtex,
    Ris,
    Csljson,
    PubmedNbib,
    EndnoteXml,
    Rdf,
    Mods,
    Enw,
    Csv,
}

impl ImportFormat {
    /// Names of the formats, for messages.
    pub const EXPECTED: &'static str = "BibTeX, BibLaTeX, RIS, CSL JSON, Better CSL JSON, PubMed MEDLINE (.nbib), EndNote XML, Refer / EndNote Tagged (.enw), CSV, Zotero RDF or MODS";

    /// The wire name (`"bibtex"`, `"ris"`, `"csljson"`, `"pubmed-nbib"`, `"endnote-xml"`, `"rdf"`, `"mods"`, `"enw"`, `"csv"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bibtex => "bibtex",
            Self::Ris => "ris",
            Self::Csljson => "csljson",
            Self::PubmedNbib => "pubmed-nbib",
            Self::EndnoteXml => "endnote-xml",
            Self::Rdf => "rdf",
            Self::Mods => "mods",
            Self::Enw => "enw",
            Self::Csv => "csv",
        }
    }

    /// The format a name selects. Names are case-insensitive and ignore `-`, `_` and spaces
    /// (`"Better CSL JSON"`, `"better-csl-json"`). `biblatex` reads as BibTeX, `better-csl-json`
    /// as CSL JSON, `medline` and `nbib` as PubMed MEDLINE, `refer` / `endnote` / `enw` as
    /// Refer / EndNote Tagged, and `csv` as CSV.
    ///
    /// A format the dialogs list but `zn-io` cannot read yet gives a 400 that says so.
    pub fn from_name(name: &str) -> CoreResult<Self> {
        let squashed: String = name
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | ' ' | '/' | '.'))
            .flat_map(char::to_lowercase)
            .collect();
        Ok(match squashed.as_str() {
            "bibtex" | "biblatex" | "bibtexbiblatex" => Self::Bibtex,
            "ris" => Self::Ris,
            "csljson" | "bettercsljson" => Self::Csljson,
            "pubmednbib" | "nbib" | "medline" | "pubmedmedline" => Self::PubmedNbib,
            "endnotexml" => Self::EndnoteXml,
            "rdf" | "zoterordf" => Self::Rdf,
            "mods" => Self::Mods,
            "enw" | "refer" | "referendnote" | "endnote" | "endnotetagged" | "bibix" => Self::Enw,
            "csv" | "zoterocsv" => Self::Csv,
            "pubmedxml" => return Err(unsupported_format("PubMed XML")),
            "cslyaml" | "yaml" => return Err(unsupported_format("CSL YAML")),
            _ => {
                return Err(CoreError::http(
                    400,
                    format!("unknown format: {name}; expected {}", Self::EXPECTED),
                ));
            }
        })
    }

    /// Guess the format from the text itself.
    pub fn detect(text: &str) -> Option<Self> {
        zn_io::detect::detect_format(text).and_then(|name| Self::from_name(name).ok())
    }
}

fn unsupported_format(label: &str) -> CoreError {
    CoreError::http(
        400,
        format!(
            "{label} files cannot be imported yet. Save or convert the file as {} and import that instead.",
            ImportFormat::EXPECTED
        ),
    )
}

/// What to do with an item whose DOI or ISBN is already in the library (or earlier in the same file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportDuplicatePolicy {
    /// Leave the item out and report it.
    #[default]
    Skip,
    /// Import it anyway (the duplicate is still reported).
    Import,
}

/// An import request. [`ImportTextRequest::new`] fills in the usual choices.
#[derive(Debug, Clone)]
pub struct ImportTextRequest {
    pub text: String,
    /// The format name (see [`ImportFormat::from_name`]). `None`, an empty name or `"auto"`
    /// detects the format from the text.
    pub format: Option<String>,
    /// Folder the import file came from. Attachment files are only read from inside it.
    pub base_path: Option<PathBuf>,
    /// File everything into this existing collection (a subtree for formats that carry
    /// collections). Its library is the one imported into; otherwise [`Self::library`] or the user library.
    pub collection_key: Option<String>,
    /// Target library id when `collection_key` is not set. Defaults to `USER_LIBRARY`.
    /// When both are set, the collection must belong to this library.
    pub library: Option<i64>,
    /// Name of the collection created when `collection_key` is not set. `None` uses
    /// `Imported <date>`. A blank name creates none: items without a collection of their own
    /// stay unfiled.
    pub collection_name: Option<String>,
    /// `false` drops the tags (keywords) the file carries.
    pub auto_tag: bool,
    /// Whether the caller wants the PDFs of the new items looked up afterwards. Not acted on
    /// here: see [`ImportTextResult::item_keys`].
    pub auto_attach_pdfs: bool,
    pub duplicate_policy: ImportDuplicatePolicy,
}

impl ImportTextRequest {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            format: None,
            base_path: None,
            collection_key: None,
            library: None,
            collection_name: None,
            auto_tag: true,
            auto_attach_pdfs: false,
            duplicate_policy: ImportDuplicatePolicy::Skip,
        }
    }
}

/// An item of the import that matches an item already in the library or earlier in the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateMatch {
    /// Position of the item in the file (0-based).
    pub index: usize,
    pub title: String,
    /// `"DOI"` or `"ISBN"`.
    pub matched_on: &'static str,
    /// The normalised DOI or ISBN.
    pub value: String,
    /// The library item it matches. `None` when it matches an earlier item of the same import.
    pub existing_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportTextResult {
    /// Top-level items created.
    pub created: usize,
    /// Items left out as duplicates.
    pub skipped: usize,
    /// Plain-language problems: unreadable entries, refused or missing attachment files, failed items.
    pub errors: Vec<String>,
    /// The chosen collection, else the first one the import created or filed items into.
    pub collection_key: Option<String>,
    pub format: ImportFormat,
    /// Keys of the top-level items created, in file order. A caller that was asked to attach
    /// PDFs (`auto_attach_pdfs`) looks them up for these.
    pub item_keys: Vec<String>,
    /// Collections created (formats that carry a tree, or the dated import collection).
    pub collections: usize,
    /// Child attachments created (files and links).
    pub attachments: usize,
    /// Child notes created.
    pub notes: usize,
    pub duplicates: Vec<DuplicateMatch>,
}

/// What an import would do, without writing anything.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportTextPreview {
    pub format: ImportFormat,
    pub total: usize,
    pub notes: usize,
    pub attachments: usize,
    pub errors: Vec<String>,
    pub duplicates: Vec<DuplicateMatch>,
    /// Titles of the first 20 items in file order.
    pub titles: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct ParsedItem {
    data: Map<String, Value>,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    attachments: Vec<ParsedAttachment>,
    #[serde(default)]
    collections: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct ParsedOut {
    #[serde(default)]
    items: Vec<ParsedItem>,
    #[serde(default)]
    errors: Vec<String>,
}

fn parse_text(text: &str, format: ImportFormat) -> ParsedOut {
    let json = match format {
        ImportFormat::Bibtex => zn_io::bibtex::parse_bibtex_json(text),
        ImportFormat::Ris => zn_io::ris::parse_ris_json(text),
        ImportFormat::Csljson => zn_io::csljson::parse_csl_json(text),
        ImportFormat::PubmedNbib => zn_io::pubmed::parse_nbib_json(text),
        ImportFormat::EndnoteXml => zn_io::endnote::parse_endnote_xml_json(text),
        ImportFormat::Rdf => zn_io::rdf::parse_zotero_rdf_json(text),
        ImportFormat::Mods => zn_io::mods::parse_mods_json(text),
        ImportFormat::Enw => zn_io::enw::parse_enw_json(text),
        ImportFormat::Csv => zn_io::csv::parse_csv_json(text),
    };
    serde_json::from_str(&json).unwrap_or_else(|e| ParsedOut {
        items: Vec::new(),
        errors: vec![format!("the file could not be read: {e}")],
    })
}

/// PubMed XML (`<PubmedArticleSet>`) is not one of the detected formats, so say what it is.
fn looks_like_pubmed_xml(text: &str) -> bool {
    let head: String = text.chars().take(2000).collect();
    head.contains("<PubmedArticle") || head.contains("<PubmedBookArticle")
}

fn resolve_format(name: Option<&str>, text: &str) -> CoreResult<ImportFormat> {
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("auto"));
    if let Some(name) = name {
        return ImportFormat::from_name(name);
    }
    ImportFormat::detect(text).ok_or_else(|| {
        if looks_like_pubmed_xml(text) {
            return unsupported_format("PubMed XML");
        }
        CoreError::http(
            400,
            format!(
                "could not recognise the format; expected {}",
                ImportFormat::EXPECTED
            ),
        )
    })
}

struct Prepared {
    format: ImportFormat,
    items: Vec<ParsedItem>,
    errors: Vec<String>,
    library: i64,
    root_collection: Option<String>,
}

fn prepare(db: &dyn SqlBackend, req: &ImportTextRequest) -> CoreResult<Prepared> {
    if req.text.trim().is_empty() {
        return Err(CoreError::http(400, "text is required"));
    }
    let format = resolve_format(req.format.as_deref(), &req.text)?;
    let root_collection = req.collection_key.as_deref().filter(|k| !k.is_empty());
    let library = match root_collection {
        Some(key) => {
            let actual = library_of_collection(db, key)?
                .ok_or_else(|| CoreError::http(404, "collection not found"))?;
            if let Some(requested) = req.library
                && requested != actual
            {
                return Err(CoreError::http(
                    400,
                    format!("collection {key} does not belong to library {requested}"),
                ));
            }
            actual
        }
        None => req.library.unwrap_or(USER_LIBRARY),
    };
    assert_writable(db, library)?;

    let ParsedOut { mut items, errors } = parse_text(&req.text, format);
    if !req.auto_tag {
        for it in &mut items {
            it.data.remove("tags");
        }
    }
    Ok(Prepared {
        format,
        items,
        errors,
        library,
        root_collection: root_collection.map(str::to_owned),
    })
}

fn err_text(e: &CoreError) -> String {
    match e {
        CoreError::Http { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn title_of(data: &Map<String, Value>) -> String {
    data.get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// `item 3 (Title)`, the prefix of per-item error messages.
fn item_label(index: usize, data: &Map<String, Value>) -> String {
    let title = title_of(data);
    if title.is_empty() {
        format!("item {}", index + 1)
    } else {
        let short: String = title.chars().take(60).collect();
        format!("item {} ({short})", index + 1)
    }
}

// ---------------------------------------------------------------------------------------------
// Duplicates
// ---------------------------------------------------------------------------------------------

/// The normalised identifiers that decide whether an item is already in the library.
struct Identifiers {
    doi: Option<String>,
    /// Only books: chapters of one book share its ISBN and are not duplicates of each other.
    isbns: Vec<String>,
}

impl Identifiers {
    fn of(data: &Map<String, Value>) -> Self {
        let doi = normalize_doi(
            data.get("DOI").and_then(Value::as_str),
            data.get("extra").and_then(Value::as_str),
        );
        let isbns = if data.get("itemType").and_then(Value::as_str) == Some("book") {
            normalize_isbns(data.get("ISBN").and_then(Value::as_str))
        } else {
            Vec::new()
        };
        Self { doi, isbns }
    }
}

struct Hit {
    kind: &'static str,
    value: String,
    existing: Option<String>,
}

impl Hit {
    fn into_match(self, index: usize, title: String) -> DuplicateMatch {
        DuplicateMatch {
            index,
            title,
            matched_on: self.kind,
            value: self.value,
            existing_key: self.existing,
        }
    }
}

/// Identifiers of the library's top-level items plus those of items added by this import so far.
/// The value is the library item's key, or `None` for an item of this import.
#[derive(Default)]
struct KnownIds {
    doi: HashMap<String, Option<String>>,
    isbn: HashMap<String, Option<String>>,
}

impl KnownIds {
    fn load(db: &dyn SqlBackend, library: i64) -> CoreResult<Self> {
        let rows = db.query_rows(
            "SELECT key, item_type, json_extract(data, '$.DOI') AS doi, json_extract(data, '$.ISBN') AS isbn,
                    json_extract(data, '$.extra') AS extra
             FROM items
             WHERE deleted = 0 AND parent_key IS NULL AND library_id = ?
               AND (json_extract(data, '$.DOI') <> '' OR json_extract(data, '$.ISBN') <> ''
                    OR json_extract(data, '$.extra') LIKE '%DOI%')",
            &[SqlValue::Integer(library)],
        )?;
        let mut known = Self::default();
        for r in &rows {
            let Some(key) = r.get_str("key") else {
                continue;
            };
            if let Some(doi) = normalize_doi(r.get_str("doi"), r.get_str("extra")) {
                known.doi.entry(doi).or_insert_with(|| Some(key.to_owned()));
            }
            if r.get_str("item_type") == Some("book") {
                for isbn in normalize_isbns(r.get_str("isbn")) {
                    known
                        .isbn
                        .entry(isbn)
                        .or_insert_with(|| Some(key.to_owned()));
                }
            }
        }
        Ok(known)
    }

    fn lookup(&self, ids: &Identifiers) -> Option<Hit> {
        if let Some(doi) = &ids.doi
            && let Some(existing) = self.doi.get(doi)
        {
            return Some(Hit {
                kind: "DOI",
                value: doi.clone(),
                existing: existing.clone(),
            });
        }
        for isbn in &ids.isbns {
            if let Some(existing) = self.isbn.get(isbn) {
                return Some(Hit {
                    kind: "ISBN",
                    value: isbn.clone(),
                    existing: existing.clone(),
                });
            }
        }
        None
    }

    /// Records an item of this import, so a later item with the same identifier is a duplicate.
    fn register(&mut self, ids: &Identifiers) {
        if let Some(doi) = &ids.doi {
            self.doi.entry(doi.clone()).or_insert(None);
        }
        for isbn in &ids.isbns {
            self.isbn.entry(isbn.clone()).or_insert(None);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The import itself
// ---------------------------------------------------------------------------------------------

struct Run<'a> {
    db: &'a dyn SqlBackend,
    fs: &'a dyn FsBackend,
    env: &'a FileEnv,
    base_path: Option<String>,
    library: i64,
    /// The collection chosen by the caller; paths from the file are created below it.
    root_collection: Option<String>,
    /// Where items without a collection path of their own go: the chosen or the new import
    /// collection.
    collection_key: Option<String>,
    reported_key: Option<String>,
    want_new_collection: bool,
    new_collection_name: String,
    path_keys: HashMap<(Option<String>, String), String>,
    collections: usize,
    attachments: usize,
    notes: usize,
    errors: Vec<String>,
}

impl<'a> Run<'a> {
    fn new(
        db: &'a dyn SqlBackend,
        fs: &'a dyn FsBackend,
        env: &'a FileEnv,
        req: &ImportTextRequest,
        library: i64,
        root_collection: Option<String>,
    ) -> Self {
        let named = req.collection_name.as_deref().map(str::trim);
        let new_collection_name = named
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Imported {}", &format_iso_utc(now_ms())[..10]));
        // a blank name asks for no new collection
        let wants_collection = !named.is_some_and(str::is_empty);
        Self {
            db,
            fs,
            env,
            base_path: req
                .base_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            library,
            collection_key: root_collection.clone(),
            reported_key: root_collection.clone(),
            want_new_collection: root_collection.is_none() && wants_collection,
            root_collection,
            new_collection_name,
            path_keys: HashMap::new(),
            collections: 0,
            attachments: 0,
            notes: 0,
            errors: Vec::new(),
        }
    }

    fn find_collection(&self, name: &str, parent: Option<&str>) -> CoreResult<Option<String>> {
        let rows = self.db.query_rows(
            "SELECT key FROM collections WHERE name = ? AND parent_key IS ? AND library_id = ?",
            &[
                SqlValue::Text(name.to_owned()),
                parent
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Integer(self.library),
            ],
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get_str("key"))
            .map(str::to_owned))
    }

    /// The deepest collection of a path (`["Parent", "Child"]`), created once and reused.
    fn collection_for(&mut self, segments: &[String]) -> CoreResult<Option<String>> {
        let mut parent = self.root_collection.clone();
        for raw in segments {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            let cache_key = (parent.clone(), name.to_owned());
            if let Some(known) = self.path_keys.get(&cache_key) {
                parent = Some(known.clone());
                continue;
            }
            let key = match self.find_collection(name, parent.as_deref())? {
                Some(k) => k,
                None => {
                    let c = create_collection(
                        self.db,
                        name,
                        parent.as_deref(),
                        Some(self.library),
                        CreateCollectionOptions::default(),
                    )?;
                    self.collections += 1;
                    c.key
                }
            };
            self.path_keys.insert(cache_key, key.clone());
            parent = Some(key);
        }
        Ok(parent)
    }

    /// Create one parsed item with its collections, notes and attachments. Returns the new item key.
    fn add_item(
        &mut self,
        label: &str,
        mut data: Map<String, Value>,
        notes: &[String],
        attachments: &[ParsedAttachment],
        collections: &[Vec<String>],
    ) -> CoreResult<String> {
        let mut keys: Vec<String> = Vec::new();
        for path in collections {
            if let Some(key) = self.collection_for(path)? {
                if self.reported_key.is_none() {
                    self.reported_key = Some(key.clone());
                }
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        if keys.is_empty() {
            if self.collection_key.is_none() && self.want_new_collection {
                let c = create_collection(
                    self.db,
                    &self.new_collection_name,
                    None,
                    Some(self.library),
                    CreateCollectionOptions::default(),
                )?;
                self.collections += 1;
                if self.reported_key.is_none() {
                    self.reported_key = Some(c.key.clone());
                }
                self.collection_key = Some(c.key.clone());
                keys.push(c.key);
            } else if let Some(ck) = &self.collection_key {
                keys.push(ck.clone());
            }
        }
        data.insert(
            "collections".into(),
            Value::Array(keys.into_iter().map(Value::String).collect()),
        );

        let detail = create_item(
            self.db,
            &data,
            Some(self.library),
            CreateItemOptions::default(),
        )?;
        let key = detail
            .data
            .get("key")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| CoreError::Sql("the created item has no key".into()))?;

        for html in notes {
            let mut note = Map::new();
            note.insert("itemType".into(), Value::String("note".into()));
            note.insert("note".into(), Value::String(html.clone()));
            note.insert("parentItem".into(), Value::String(key.clone()));
            match create_item(self.db, &note, None, CreateItemOptions::default()) {
                Ok(_) => self.notes += 1,
                Err(e) => self
                    .errors
                    .push(format!("{label}: a note was not saved: {}", err_text(&e))),
            }
        }
        self.add_attachments(&key, label, attachments);
        if let Err(e) = index_item(self.db, &key) {
            self.errors.push(format!(
                "{label}: the search index was not updated: {}",
                err_text(&e)
            ));
        }
        Ok(key)
    }

    fn add_attachments(&mut self, parent_key: &str, label: &str, attachments: &[ParsedAttachment]) {
        for att in attachments {
            if let Err(msg) = self.add_attachment(parent_key, att) {
                self.errors.push(format!("{label}: {msg}"));
            }
        }
    }

    fn add_attachment(&mut self, parent_key: &str, att: &ParsedAttachment) -> Result<(), String> {
        let url = att.url.as_deref().map(str::trim).unwrap_or("");
        if is_link_url(url) {
            add_link(self.db, parent_key, url, att.title.as_deref())
                .map_err(|e| format!("link {url} skipped: {}", err_text(&e)))?;
            self.attachments += 1;
            return Ok(());
        }

        let raw = att
            .path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(url);
        if raw.is_empty() {
            let shown = att.title.as_deref().unwrap_or("attachment");
            return Err(format!("attachment {shown} skipped: it names no file or link"));
        }
        let base = self.base_path.as_deref();
        let file = if is_internal_pdf_url(raw) {
            let Some(base_dir) = base.map(str::trim).filter(|b| !b.is_empty()) else {
                return Err(format!(
                    "attachment {raw} skipped: give the import folder so relative paths can be found"
                ));
            };
            let candidates = internal_pdf_candidates(raw, base_dir, self.fs);
            if candidates.is_empty() {
                return Err(format!("attachment {raw} skipped: it names no file or link"));
            }
            for cand in &candidates {
                if let Some(reason) = attachment_refusal(cand, Some(base_dir)) {
                    return Err(format!("attachment {raw} skipped: {reason}"));
                }
            }
            candidates
                .iter()
                .find(|c| self.fs.exists(c))
                .cloned()
                .unwrap_or_else(|| candidates[0].clone())
        } else {
            let Some(file) = attachment_path(Some(raw), base) else {
                return Err(format!(
                    "attachment {raw} skipped: give the import folder so relative paths can be found"
                ));
            };
            if let Some(reason) = attachment_refusal(&file, base) {
                return Err(format!("attachment {raw} skipped: {reason}"));
            }
            file
        };
        if !self.fs.exists(&file) {
            return Err(format!("attachment not found: {file}"));
        }
        add_imported_file(
            self.db,
            self.fs,
            self.env,
            self.library,
            parent_key,
            ImportedFile {
                source: &file,
                name: stored_name(att.title.as_deref(), &file),
                content_type: att.content_type.as_deref(),
            },
        )
        .map_err(|e| format!("attachment {raw} was not saved: {}", err_text(&e)))?;
        self.attachments += 1;
        Ok(())
    }
}

/// Parse the text and report what an import would do (format, number of items, duplicates)
/// without writing anything. Duplicates are found as [`import_text_into_library`] with
/// [`ImportDuplicatePolicy::Skip`] finds them.
pub fn preview_import_text(
    db: &dyn SqlBackend,
    request: &ImportTextRequest,
) -> CoreResult<ImportTextPreview> {
    let prepared = prepare(db, request)?;
    let mut known = KnownIds::load(db, prepared.library)?;
    let mut duplicates = Vec::new();
    let mut titles = Vec::new();
    let mut notes = 0;
    let mut attachments = 0;
    for (i, item) in prepared.items.iter().enumerate() {
        notes += item.notes.len();
        attachments += item.attachments.len();
        if titles.len() < 20 {
            titles.push(title_of(&item.data));
        }
        let ids = Identifiers::of(&item.data);
        match known.lookup(&ids) {
            Some(hit) => duplicates.push(hit.into_match(i, title_of(&item.data))),
            None => known.register(&ids),
        }
    }
    Ok(ImportTextPreview {
        format: prepared.format,
        total: prepared.items.len(),
        notes,
        attachments,
        errors: prepared.errors,
        duplicates,
        titles,
    })
}

/// Import the text. `fs` and `env` decide where attachment files are read from and stored.
pub(crate) fn import_text_with(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    env: &FileEnv,
    request: &ImportTextRequest,
) -> CoreResult<ImportTextResult> {
    let Prepared {
        format,
        items,
        errors,
        library,
        root_collection,
    } = prepare(db, request)?;
    let mut known = KnownIds::load(db, library)?;
    let mut run = Run::new(db, fs, env, request, library, root_collection);
    run.errors = errors;

    let mut item_keys = Vec::new();
    let mut skipped = 0;
    let mut duplicates = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let ParsedItem {
            data,
            notes,
            attachments,
            collections,
        } = item;
        let ids = Identifiers::of(&data);
        if let Some(hit) = known.lookup(&ids) {
            duplicates.push(hit.into_match(i, title_of(&data)));
            if request.duplicate_policy == ImportDuplicatePolicy::Skip {
                skipped += 1;
                continue;
            }
        }
        let label = item_label(i, &data);
        match run.add_item(&label, data, &notes, &attachments, &collections) {
            Ok(key) => {
                known.register(&ids);
                item_keys.push(key);
            }
            Err(e) => run.errors.push(format!("{label}: {}", err_text(&e))),
        }
    }

    Ok(ImportTextResult {
        created: item_keys.len(),
        skipped,
        errors: run.errors,
        collection_key: run.reported_key,
        format,
        item_keys,
        collections: run.collections,
        attachments: run.attachments,
        notes: run.notes,
        duplicates,
    })
}

/// The path of the library database the connection has open, `None` for an in-memory one.
pub fn main_db_file(db: &dyn SqlBackend) -> Option<String> {
    db.query_rows("PRAGMA database_list", &[])
        .ok()?
        .into_iter()
        .find(|r| r.get_str("name") == Some("main"))
        .and_then(|r| r.get_str("file").map(str::to_owned))
        .filter(|s| !s.is_empty())
}

/// Files cannot be read or stored in the browser edition.
#[cfg(target_arch = "wasm32")]
struct NoFs;

#[cfg(target_arch = "wasm32")]
impl FsBackend for NoFs {
    fn read_bytes(&self, _path: &str) -> CoreResult<Vec<u8>> {
        Err(no_files())
    }
    fn write_bytes(&self, _path: &str, _data: &[u8]) -> CoreResult<()> {
        Err(no_files())
    }
    fn exists(&self, _path: &str) -> bool {
        false
    }
    fn remove_file(&self, _path: &str) -> CoreResult<()> {
        Err(no_files())
    }
    fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
        Err(no_files())
    }
    fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
        Err(no_files())
    }
    fn file_size(&self, _path: &str) -> CoreResult<u64> {
        Err(no_files())
    }
}

#[cfg(target_arch = "wasm32")]
fn no_files() -> CoreError {
    CoreError::Io("files cannot be imported in the browser".to_owned())
}

/// Import bibliographic text (BibTeX, RIS, CSL JSON, ...) into the library behind `db`.
///
/// One item that cannot be saved does not stop the import: it is listed in
/// [`ImportTextResult::errors`] and the rest goes on. A request that cannot be carried out at all
/// (empty text, unknown or unreadable format, unknown or read-only collection) is an `Err`.
/// Attachment files are copied the way the library's own settings store them (the folder next to
/// the database for a library file, a temporary folder for an in-memory one).
pub fn import_text_into_library(
    db: &dyn SqlBackend,
    request: ImportTextRequest,
) -> CoreResult<ImportTextResult> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let env = FileEnv::native(main_db_file(db).as_deref());
        import_text_with(db, &zn_db::files::storage::NativeFs, &env, &request)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let env = FileEnv::new(
            main_db_file(db).as_deref(),
            zn_db::files::storage::FilesConfig::default(),
            None,
        );
        import_text_with(db, &NoFs, &env, &request)
    }
}
