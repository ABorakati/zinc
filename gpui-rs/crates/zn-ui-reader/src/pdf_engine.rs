use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use gpui::{Hsla, RenderImage, rgb};
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context as InterpretContext, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, SoftMask, TransformExt, interpret_page,
};
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf, PdfData};
use hayro::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, ObjRef, Object, ObjectIdentifier, String as PdfString,
};
use hayro::kurbo::{Affine, BezPath, Point, Rect, Shape};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use zn_pdf_annot::PdfAnnotation;

use crate::annotation_model::{self, PageSpace};
use crate::hidden_text::{Canvas, Ink, Placed, hidden_words};
use crate::rtl;

/// Largest rendered side in device pixels (`hayro`'s `RenderContext` uses `u16`).
const MAX_SIDE: f32 = 8192.0;
/// Cap rendered bitmap pixel count (16 Mpx = 64 MiB BGRA) to keep zoom snappy and memory bounded.
const MAX_PIXELS: f64 = 16.0 * 1024.0 * 1024.0;
const UNITS_PER_EM: f64 = 1000.0;
const MAX_OUTLINE_ITEMS: usize = 2_000;
const MAX_OUTLINE_DEPTH: usize = 16;
const MAX_NAMED_DESTS: usize = 50_000;
const MAX_PAGE_LABEL_RANGES: usize = 10_000;
const MAX_PAGE_LABEL_NODES: usize = 256;
const MAX_PAGE_LABEL_SCANNED: usize = 20_000;
const MAX_PAGE_LABEL_PREFIX_CHARS: usize = 64;

/// Page appearance mode (recoloring applied directly during RGBA -> BGRA rasterization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PageAppearance {
    #[default]
    Normal,
    Dark,
    Sepia,
}

impl PageAppearance {
    pub fn from_pref(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "sepia" => Self::Sepia,
            _ => Self::Normal,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Normal => Self::Dark,
            Self::Dark => Self::Sepia,
            Self::Sepia => Self::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Dark => "Dark",
            Self::Sepia => "Sepia",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Normal => "sun",
            Self::Dark => "moon",
            Self::Sepia => "book-open",
        }
    }

    pub fn paper_color(self) -> Hsla {
        match self {
            Self::Normal => rgb(0xFFFFFF).into(),
            Self::Dark => rgb(0x18181A).into(),
            Self::Sepia => rgb(0xF4ECD8).into(),
        }
    }

    pub fn reading_text_color(self) -> Hsla {
        match self {
            Self::Normal => rgb(0x23221F).into(),
            Self::Dark => rgb(0xE8E6E0).into(),
            Self::Sepia => rgb(0x3B3022).into(),
        }
    }

    pub fn reading_muted_color(self) -> Hsla {
        match self {
            Self::Normal => rgb(0x6B675F).into(),
            Self::Dark => rgb(0x9E9A90).into(),
            Self::Sepia => rgb(0x74634C).into(),
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub fn to_render_theme(self) -> crate::hayro_render::RenderTheme {
        match self {
            Self::Normal => crate::hayro_render::RenderTheme::Normal,
            Self::Dark => crate::hayro_render::RenderTheme::Dark,
            Self::Sepia => crate::hayro_render::RenderTheme::Sepia,
        }
    }

    pub fn to_tile_tag(self) -> crate::tile_cache::TileAppearanceTag {
        crate::tile_cache::TileAppearanceTag(match self {
            Self::Normal => 0,
            Self::Dark => 1,
            Self::Sepia => 2,
        })
    }

    pub fn from_tile_tag(tag: crate::tile_cache::TileAppearanceTag) -> Self {
        match tag.0 {
            1 => Self::Dark,
            2 => Self::Sepia,
            _ => Self::Normal,
        }
    }
}

/// Top-left normalized rectangle in `[0.0, 1.0]` page coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormalizedRect {
    /// Rotate an unrotated top-left normalized rect by clockwise degrees (`0`/`90`/`180`/`270`).
    pub fn rotate(self, rot_deg: u16) -> Self {
        match rot_deg % 360 {
            90 => Self {
                x: (1.0 - self.y - self.h).clamp(0.0, 1.0),
                y: self.x.clamp(0.0, 1.0),
                w: self.h.clamp(0.0, 1.0),
                h: self.w.clamp(0.0, 1.0),
            },
            180 => Self {
                x: (1.0 - self.x - self.w).clamp(0.0, 1.0),
                y: (1.0 - self.y - self.h).clamp(0.0, 1.0),
                w: self.w.clamp(0.0, 1.0),
                h: self.h.clamp(0.0, 1.0),
            },
            270 => Self {
                x: self.y.clamp(0.0, 1.0),
                y: (1.0 - self.x - self.w).clamp(0.0, 1.0),
                w: self.h.clamp(0.0, 1.0),
                h: self.w.clamp(0.0, 1.0),
            },
            _ => self,
        }
    }
}

/// Extracted word on a PDF page with normalized top-left bounding box.
#[derive(Debug, Clone)]
pub struct TextWord {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub line: u32,
    /// True when extracted from 90°/270°-rotated vertical glyphs (e.g. margin stamps).
    pub vertical: bool,
    pub style: WordStyle,
}

/// How a word is set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WordStyle {
    pub bold: bool,
    pub italic: bool,
    /// Tells fonts apart; zero when it is not known or the word has several.
    pub font: u32,
    /// Nobody sees the word: white on white, too small, covered or outside the page.
    pub hidden: bool,
}

/// Document outline (table of contents) entry.
#[derive(Debug, Clone)]
pub struct OutlineEntry {
    pub title: String,
    pub level: usize,
    pub page: usize,
    pub y_frac: Option<f32>,
}

/// In-document search match with merged line highlight boxes and snippet.
#[derive(Debug, Clone)]
pub struct SearchMatch {
    pub page: usize,
    pub rects: Vec<NormalizedRect>,
    /// The match's sentence (or the words around it), in the document's own spelling.
    pub snippet: String,
    /// Byte range of the matched text inside [`Self::snippet`].
    pub snippet_match: std::ops::Range<usize>,
    /// Inclusive-start, exclusive-end range of PDF `word_index`es on [`Self::page`] covered by
    /// this match (`None` for plain-text-only pages without extracted word boxes).
    pub word_range: Option<std::ops::Range<u32>>,
}

/// Reader annotation displayed both in the Annotations sidebar and as page overlays.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderAnnotation {
    pub id: String,
    pub annotation_type: String,
    pub text: Option<String>,
    pub comment: String,
    pub color: String,
    pub page_index: usize,
    pub rects: Vec<NormalizedRect>,
    pub author_name: String,
    pub tags: Vec<String>,
    /// Normalized `[0.0, 1.0]` top-left polylines for freehand `"ink"` annotations.
    pub ink_paths: Vec<Vec<(f32, f32)>>,
}

/// Structured page section for reflowed Reading View.
#[derive(Debug, Clone)]
pub struct PageSection {
    pub page_index: usize,
    pub heading: Option<String>,
    pub paragraphs: Vec<String>,
}

/// Target of a native PDF `/Link` annotation.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfLinkTarget {
    Uri(String),
    Page { page: usize, y_frac: Option<f32> },
}

/// Native PDF `/Link` annotation extracted from a page's `/Annots` dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct NativePdfLink {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub target: PdfLinkTarget,
}

/// Typed error returned when loading or unlocking a PDF document fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfLoadError {
    /// The PDF is encrypted and requires a password (failed with no password or an empty password).
    PasswordRequired,
    /// A non-empty password was supplied, but decryption still failed.
    WrongPassword,
    /// Another error occurred (I/O failure, corrupt or unsupported PDF, or parser error).
    Other(String),
    /// The file is of a type an installed extension opens (DjVu, ...), but it could not be read.
    Unreadable(String),
}

impl fmt::Display for PdfLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PasswordRequired => {
                f.write_str(zn_i18n::t(zn_i18n::MsgId::ReaderPdfPasswordRequired).as_str())
            }
            Self::WrongPassword => {
                f.write_str(zn_i18n::t(zn_i18n::MsgId::ReaderPdfWrongPassword).as_str())
            }
            Self::Other(msg) | Self::Unreadable(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PdfLoadError {}

/// The parser's handle on a document's bytes. The parser copies this handle, not the `Arc`
/// inside it, so each parsed document holds exactly one reference to the bytes. That is how
/// the cache can tell when nothing else uses them.
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// Parse PDF bytes via `hayro-syntax`, passing `password` (or `""` when `None`).
fn parse_pdf(bytes: Arc<Vec<u8>>, password: Option<&str>) -> Result<Pdf, LoadPdfError> {
    Pdf::new_with_password(Arc::new(SharedBytes(bytes)), password.unwrap_or(""))
}

fn map_load_pdf_error(err: LoadPdfError, password: Option<&str>) -> PdfLoadError {
    let has_non_empty_password = password.is_some_and(|p| !p.is_empty());
    match err {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => {
            if has_non_empty_password {
                PdfLoadError::WrongPassword
            } else {
                PdfLoadError::PasswordRequired
            }
        }
        LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm) => PdfLoadError::Other(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderUnsupportedEncryption).to_string(),
        ),
        LoadPdfError::Decryption(DecryptionError::InvalidEncryption) => PdfLoadError::Other(
            zn_i18n::t(zn_i18n::MsgId::ReaderPdfInvalidEncryption).to_string(),
        ),
        LoadPdfError::Invalid => PdfLoadError::Other(
            zn_i18n::t(zn_i18n::MsgId::ReaderPdfDamagedUnsupported).to_string(),
        ),
    }
}

static MEMORY_PDF_REGISTRY: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
static PDF_PASSWORD_REGISTRY: OnceLock<Mutex<HashMap<usize, (Weak<Vec<u8>>, String)>>> =
    OnceLock::new();

fn memory_pdf_registry() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    MEMORY_PDF_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pdf_password_registry() -> &'static Mutex<HashMap<usize, (Weak<Vec<u8>>, String)>> {
    PDF_PASSWORD_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Associate an unlocked password with the owning `Arc<Vec<u8>>` allocation so re-parsing
/// helpers (`rasterize_page`, `rasterize_page_bgra`, `crop_figure_thumbnails_batch`,
/// `pdf_page_sizes`, etc.) automatically unlock the same document bytes. Entries are
/// automatically reclaimed once all strong references to `bytes` are dropped.
fn register_pdf_password(bytes: &Arc<Vec<u8>>, password: Option<&str>) {
    let Some(pw) = password.filter(|p| !p.is_empty()) else {
        return;
    };
    if let Ok(mut guard) = pdf_password_registry().lock() {
        guard.retain(|_, (weak, _)| weak.strong_count() > 0);
        guard.insert(
            Arc::as_ptr(bytes) as usize,
            (Arc::downgrade(bytes), pw.to_owned()),
        );
    }
}

fn lookup_pdf_password(bytes: &Arc<Vec<u8>>) -> Option<String> {
    let guard = pdf_password_registry().lock().ok()?;
    let key = Arc::as_ptr(bytes) as usize;
    let (weak, pw) = guard.get(&key)?;
    if weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(bytes)) {
        Some(pw.clone())
    } else {
        None
    }
}

fn resolve_password<'a>(bytes: &Arc<Vec<u8>>, explicit: Option<&'a str>) -> Option<Cow<'a, str>> {
    match explicit {
        Some(pw) if !pw.is_empty() => Some(Cow::Borrowed(pw)),
        _ => lookup_pdf_password(bytes).map(Cow::Owned),
    }
}

const MAX_PARSED_PDF_CACHE: usize = 12;

struct ParsedPdfEntry {
    ptr: usize,
    weak: Weak<Vec<u8>>,
    password: Option<String>,
    pdf: Arc<Pdf>,
}

impl ParsedPdfEntry {
    fn matches(&self, bytes: &Arc<Vec<u8>>, password: Option<&str>) -> bool {
        self.ptr == Arc::as_ptr(bytes) as usize
            && self.password.as_deref() == password
            && self.weak.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes))
    }
}

/// Run `f` on the parsed-document cache; `None` when it cannot be reached.
#[cfg(not(target_arch = "wasm32"))]
fn with_parsed_cache<R>(f: impl FnOnce(&mut Vec<ParsedPdfEntry>) -> R) -> Option<R> {
    static CACHE: LazyLock<Mutex<Vec<ParsedPdfEntry>>> =
        LazyLock::new(|| Mutex::new(Vec::with_capacity(MAX_PARSED_PDF_CACHE)));
    CACHE.lock().ok().map(|mut entries| f(&mut entries))
}

#[cfg(target_arch = "wasm32")]
fn with_parsed_cache<R>(f: impl FnOnce(&mut Vec<ParsedPdfEntry>) -> R) -> Option<R> {
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<ParsedPdfEntry>> =
            std::cell::RefCell::new(Vec::with_capacity(MAX_PARSED_PDF_CACHE));
    }
    // `try_with`: a document may be dropped while the thread is shutting down.
    CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut entries| f(&mut entries)))
        .ok()
        .flatten()
}

/// Drop the entries whose bytes only the cache still refers to. `leaving` is a holder about to
/// let go. A parsed document keeps its bytes alive, so nothing else would ever free them.
fn evict_unused(cache: &mut Vec<ParsedPdfEntry>, leaving: Option<&Arc<Vec<u8>>>) {
    let leaving = leaving.map(|bytes| Arc::as_ptr(bytes) as usize);
    let unused: Vec<usize> = cache
        .iter()
        .filter(|entry| {
            let cached = cache.iter().filter(|e| e.ptr == entry.ptr).count();
            entry.weak.strong_count() <= cached + usize::from(leaving == Some(entry.ptr))
        })
        .map(|entry| entry.ptr)
        .collect();
    cache.retain(|entry| !unused.contains(&entry.ptr));
}

fn normalize_pw(password: Option<&str>) -> Option<&str> {
    password.filter(|p| !p.is_empty())
}

fn store_parsed_pdf(bytes: &Arc<Vec<u8>>, password: Option<&str>, pdf: Arc<Pdf>) {
    let pw = normalize_pw(password);
    let entry = ParsedPdfEntry {
        ptr: Arc::as_ptr(bytes) as usize,
        weak: Arc::downgrade(bytes),
        password: pw.map(str::to_owned),
        pdf,
    };
    with_parsed_cache(|cache| {
        evict_unused(cache, None);
        cache.retain(|e| !e.matches(bytes, pw));
        cache.push(entry);
        while cache.len() > MAX_PARSED_PDF_CACHE {
            cache.remove(0);
        }
    });
}

fn lookup_parsed_pdf(bytes: &Arc<Vec<u8>>, password: Option<&str>) -> Option<Arc<Pdf>> {
    let pw = normalize_pw(password);
    with_parsed_cache(|cache| {
        let pos = cache.iter().position(|e| e.matches(bytes, pw))?;
        let entry = cache.remove(pos);
        let pdf = Arc::clone(&entry.pdf);
        cache.push(entry);
        Some(pdf)
    })
    .flatten()
}

fn get_or_parse_pdf(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
) -> Result<Arc<Pdf>, LoadPdfError> {
    if let Some(cached) = lookup_parsed_pdf(bytes, password) {
        return Ok(cached);
    }
    let parsed = Arc::new(parse_pdf(Arc::clone(bytes), password)?);
    store_parsed_pdf(bytes, password, Arc::clone(&parsed));
    Ok(parsed)
}

/// Register raw PDF bytes under `key_or_path` (for example `"mem://demo-article.pdf"`) so
/// [`PdfDocumentData::load`] can open the document directly from memory without filesystem access.
pub fn register_memory_pdf(key_or_path: impl Into<String>, bytes: Vec<u8>) {
    let key = key_or_path.into();
    if let Ok(mut guard) = memory_pdf_registry().lock() {
        guard.insert(key, bytes);
    }
}

/// Look up raw PDF bytes previously registered with [`register_memory_pdf`].
pub fn lookup_memory_pdf(path: &str) -> Option<Vec<u8>> {
    let guard = memory_pdf_registry().lock().ok()?;
    guard.get(path).cloned()
}

/// Remove a previously registered in-memory PDF entry, returning its bytes if present.
pub fn unregister_memory_pdf(path: &str) -> Option<Vec<u8>> {
    let mut guard = memory_pdf_registry().lock().ok()?;
    guard.remove(path)
}

/// Words are pulled out of this many pages when a PDF opens, so huge books open quickly.
/// Later pages have none until something asks for them with
/// [`PdfDocumentData::words_of_pages`] or [`PdfDocumentData::read_later_pages`].
pub const OPEN_WORD_PAGES: usize = 120;

/// The text of whole documents (Reading View, the assistant) is read up to this page. A
/// 2,000-page book takes about 4 s and 300 MB; [`PdfDocumentData::unread_pages`] says what is
/// missing past it.
pub const TEXT_PAGE_LIMIT: usize = 2000;

/// Parsed, thread-safe PDF document metadata, text layers, outline, and annotations.
pub struct PdfDocumentData {
    pub bytes: Arc<Vec<u8>>,
    pub is_demo: bool,
    pub page_dims: Vec<(f32, f32)>,
    /// Printed page labels from the PDF's `/PageLabels` number tree, indexed by raw page.
    /// Empty when the document defines no `/PageLabels`.
    pub page_labels: Vec<Option<String>>,
    pub page_words: Vec<Vec<TextWord>>,
    pub page_texts: Vec<String>,
    pub outline: Vec<OutlineEntry>,
    pub annotations: Vec<ReaderAnnotation>,
    /// The words of the pages from [`OPEN_WORD_PAGES`] on, once
    /// [`Self::read_later_pages`] has read them.
    pub later_words: OnceLock<Vec<Vec<TextWord>>>,
    /// The level lines of the pages read so far.
    pub rules: PageRules,
}

/// The lines drawn on a page, in points from the top left corner.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    /// Left end, right end and height on the page.
    pub level: Vec<[f32; 3]>,
    /// Top, bottom and distance from the left edge.
    pub upright: Vec<[f32; 3]>,
}

/// The lines drawn on the pages of a document.
#[derive(Debug, Default)]
pub struct PageRules(Mutex<HashMap<usize, Rules>>);

impl PageRules {
    fn set(&self, page: usize, rules: Rules) {
        // Upright lines alone make no table.
        if !rules.level.is_empty()
            && let Ok(mut pages) = self.0.lock()
        {
            pages.insert(page, rules);
        }
    }

    pub(crate) fn of_page(&self, page: usize) -> Rules {
        (self.0.lock().ok())
            .and_then(|pages| pages.get(&page).cloned())
            .unwrap_or_default()
    }
}

impl Clone for PageRules {
    fn clone(&self) -> Self {
        Self(Mutex::new(self.0.lock().map(|pages| pages.clone()).unwrap_or_default()))
    }
}

impl Drop for PdfDocumentData {
    fn drop(&mut self) {
        with_parsed_cache(|cache| evict_unused(cache, Some(&self.bytes)));
        crate::plugin_pages::release(&self.bytes);
    }
}

impl PdfDocumentData {
    /// The words of a page, as far as they have been read.
    pub fn words(&self, page: usize) -> &[TextWord] {
        match self.page_words.get(page) {
            Some(words) if !words.is_empty() => words,
            _ => page
                .checked_sub(OPEN_WORD_PAGES)
                .and_then(|later| self.later_words.get()?.get(later))
                .map_or(&[], Vec::as_slice),
        }
    }

    /// Read the pages that opening the document left out, up to [`TEXT_PAGE_LIMIT`]. Slow for
    /// a long document: call it off the UI thread.
    pub fn read_later_pages(&self) {
        let end = self.page_count().min(TEXT_PAGE_LIMIT);
        if end > OPEN_WORD_PAGES {
            self.later_words.get_or_init(|| {
                let pages: Vec<usize> = (OPEN_WORD_PAGES..end).collect();
                let mut later = vec![Vec::new(); pages.len()];
                for (page, words) in self.words_of_pages(&pages) {
                    later[page - OPEN_WORD_PAGES] = words;
                }
                later
            });
        }
    }

    /// The pages (indexes) whose text [`Self::read_later_pages`] leaves out.
    pub fn unread_pages(&self) -> Option<Range<usize>> {
        (self.page_count() > TEXT_PAGE_LIMIT).then(|| TEXT_PAGE_LIMIT..self.page_count())
    }

    /// The words of `pages` (page indexes), pulled out of the PDF now: for pages past
    /// [`OPEN_WORD_PAGES`], which have none in [`Self::page_words`]. Pages that cannot be read
    /// come back empty; indexes past the end are left out. Slow for many pages: call it off
    /// the UI thread.
    pub fn words_of_pages(&self, pages: &[usize]) -> Vec<(usize, Vec<TextWord>)> {
        // Words a page already has here count: recognised text may not be in the file.
        if pages.is_empty() || self.bytes.is_empty() {
            return Vec::new();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(session) = crate::plugin_pages::session_for(&self.bytes) {
            return crate::plugin_pages::words_of_pages(&session, pages);
        }
        let password = resolve_password(&self.bytes, None).map(Cow::into_owned);
        let parsed = match catch_unwind(AssertUnwindSafe(|| {
            get_or_parse_pdf(&self.bytes, password.as_deref())
        })) {
            Ok(Ok(pdf)) => pdf,
            _ => return Vec::new(),
        };
        let all = parsed.pages();
        let mut out = Vec::with_capacity(pages.len());
        let mut cache = InterpreterCache::new();
        for &idx in pages {
            let Some(page) = all.get(idx) else {
                continue;
            };
            let words = match self.words(idx) {
                known if !known.is_empty() => known.to_vec(),
                _ => match catch_unwind(AssertUnwindSafe(|| extract_page_words(page, &cache))) {
                    Ok((w, rules)) => {
                        self.rules.set(idx, rules);
                        w
                    }
                    Err(_) => {
                        cache = InterpreterCache::new();
                        Vec::new()
                    }
                },
            };
            out.push((idx, words));
        }
        out
    }

    /// Fill in the words of `pages` past [`OPEN_WORD_PAGES`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load_words(&mut self, pages: &[usize]) {
        for (page, words) in self.words_of_pages(pages) {
            if let (Some(slot), Some(text)) = (self.page_words.get_mut(page), self.page_texts.get_mut(page)) {
                *text = words_to_plain_text(&words);
                *slot = words;
            }
        }
    }

    /// This document with `added` words after each page's own: recognised text that is not in
    /// the file.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_words(&self, added: Vec<(usize, Vec<TextWord>)>) -> Self {
        let pages: Vec<usize> = added.iter().map(|(page, _)| *page).collect();
        let mut own: HashMap<usize, Vec<TextWord>> = self.words_of_pages(&pages).into_iter().collect();
        let mut page_words = self.page_words.clone();
        let mut page_texts = self.page_texts.clone();
        for (page, mut words) in added {
            let mut all = own.remove(&page).unwrap_or_default();
            let after = all.iter().map(|word| word.line + 1).max().unwrap_or(0);
            for word in &mut words {
                word.line += after;
            }
            all.append(&mut words);
            if let (Some(slot), Some(text)) = (page_words.get_mut(page), page_texts.get_mut(page)) {
                *text = words_to_plain_text(&all);
                *slot = all;
            }
        }
        Self {
            bytes: Arc::clone(&self.bytes),
            is_demo: self.is_demo,
            page_dims: self.page_dims.clone(),
            page_labels: self.page_labels.clone(),
            page_words,
            page_texts,
            outline: self.outline.clone(),
            annotations: self.annotations.clone(),
            later_words: OnceLock::new(),
            rules: self.rules.clone(),
        }
    }

    /// Load a PDF from the in-memory PDF registry or disk bytes, falling back cleanly to a
    /// synthetic multi-page scholarly demo PDF.
    pub fn load(file_path: Option<&str>, title: &str) -> Self {
        if let Some(path) = file_path {
            if let Some(raw) = lookup_memory_pdf(path) {
                if let Some(doc) = Self::from_pdf_bytes(raw, false, title) {
                    return doc;
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Ok(raw) = std::fs::read(path) {
                if let Some(doc) = Self::from_pdf_bytes(raw, false, title) {
                    return doc;
                }
            }
        }
        Self::build_demo(title)
    }

    /// Attempt to load a PDF from the in-memory PDF registry or disk using an optional `password`,
    /// returning a typed [`PdfLoadError`] instead of silently falling back to the demo PDF.
    ///
    /// When `file_path` is `None`, builds and returns the synthetic demo document.
    pub fn try_load(
        file_path: Option<&str>,
        title: &str,
        password: Option<&str>,
    ) -> Result<Self, PdfLoadError> {
        if let Some(path) = file_path {
            if let Some(raw) = lookup_memory_pdf(path) {
                return Self::from_pdf_bytes_with_password(raw, false, title, password);
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let raw = std::fs::read(path).map_err(|e| {
                    let err_s = e.to_string();
                    PdfLoadError::Other(zn_i18n::tf(
                        zn_i18n::MsgId::ReaderPdfReadErr,
                        &[("err", zn_i18n::Arg::Text(&err_s))],
                    ))
                })?;
                return Self::from_pdf_bytes_with_password(raw, false, title, password);
            }
            #[cfg(target_arch = "wasm32")]
            {
                return Err(PdfLoadError::Other(
                    "PDF file is not available in browser memory.".to_owned(),
                ));
            }
        }
        Ok(Self::build_demo(title))
    }

    /// Parse a PDF from raw bytes without a password.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        Self::from_bytes_with_password(bytes, None).map_err(|e| e.to_string())
    }

    /// Parse a PDF from raw bytes using an optional `password`, returning a typed [`PdfLoadError`].
    pub fn from_bytes_with_password(
        bytes: Vec<u8>,
        password: Option<&str>,
    ) -> Result<Self, PdfLoadError> {
        Self::from_pdf_bytes_with_password(bytes, false, "", password)
    }

    /// Read and parse a PDF from `path` without a password.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        Self::from_path_with_password(path, None).map_err(|e| e.to_string())
    }

    /// Read and parse a PDF from `path` using an optional `password`, returning a typed [`PdfLoadError`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_path_with_password(
        path: &std::path::Path,
        password: Option<&str>,
    ) -> Result<Self, PdfLoadError> {
        let raw = std::fs::read(path)
            .map_err(|e| PdfLoadError::Other(format!("Could not read PDF file: {e}")))?;
        let title = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        Self::from_pdf_bytes_with_password(raw, false, title, password)
    }

    /// Return the password used to unlock this PDF document, if a non-empty password was supplied.
    pub fn password(&self) -> Option<String> {
        lookup_pdf_password(&self.bytes)
    }

    pub fn page_count(&self) -> usize {
        self.page_dims.len()
    }

    /// Printed page label from the PDF's `/PageLabels` number tree for `raw_page`, if present.
    pub fn printed_page_label(&self, raw_page: usize) -> Option<&str> {
        self.page_labels
            .get(raw_page)
            .and_then(Option::as_deref)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Display label for `raw_page`: the PDF's `/PageLabels` value when present, otherwise the
    /// 1-based page number of the PDF file.
    pub fn page_label_or_number(&self, raw_page: usize) -> String {
        self.printed_page_label(raw_page)
            .map(str::to_owned)
            .unwrap_or_else(|| (raw_page + 1).to_string())
    }

    pub fn rotated_dims(&self, page_index: usize, rotation: u16) -> (f32, f32) {
        let (w, h) = self
            .page_dims
            .get(page_index)
            .copied()
            .unwrap_or((612.0, 792.0));
        if (rotation % 360) % 180 == 0 {
            (w.max(1.0), h.max(1.0))
        } else {
            (h.max(1.0), w.max(1.0))
        }
    }

    fn from_pdf_bytes(raw: Vec<u8>, is_demo: bool, title: &str) -> Option<Self> {
        Self::from_pdf_bytes_with_password(raw, is_demo, title, None).ok()
    }

    fn from_pdf_bytes_with_password(
        raw: Vec<u8>,
        is_demo: bool,
        title: &str,
        password: Option<&str>,
    ) -> Result<Self, PdfLoadError> {
        let bytes = Arc::new(raw);
        // A file type an installed extension opens (DjVu, ...): its pages come from the plugin.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(opened) = crate::plugin_pages::claim_for_reader(&bytes) {
            return match opened {
                Ok(session) => Ok(Self::from_plugin_session(bytes, session, is_demo, title)),
                Err(err) => Err(PdfLoadError::Unreadable(err.to_string())),
            };
        }
        let parsed = match catch_unwind(AssertUnwindSafe(|| {
            parse_pdf(Arc::clone(&bytes), password)
        })) {
            Ok(Ok(pdf)) => pdf,
            Ok(Err(err)) => return Err(map_load_pdf_error(err, password)),
            Err(_) => {
                return Err(PdfLoadError::Other(
                    zn_i18n::t(zn_i18n::MsgId::ReaderPdfParserErr).to_string(),
                ));
            }
        };
        let pages = parsed.pages();
        if pages.is_empty() {
            return Err(PdfLoadError::Other(
                zn_i18n::t(zn_i18n::MsgId::ReaderPdfNoReadablePages).to_string(),
            ));
        }

        register_pdf_password(&bytes, password);
        let has_password = password.is_some_and(|p| !p.is_empty());

        let page_dims: Vec<(f32, f32)> = pages
            .iter()
            .map(|p| {
                let (w, h) = p.render_dimensions();
                (
                    if w.is_finite() && w > 1.0 { w } else { 612.0 },
                    if h.is_finite() && h > 1.0 { h } else { 792.0 },
                )
            })
            .collect();

        // Extract word layers (for exact in-document Find highlight rects & Reading View).
        let mut page_words = Vec::with_capacity(pages.len());
        let mut page_texts = Vec::with_capacity(pages.len());
        let mut interp_cache = InterpreterCache::new();
        let rules = PageRules::default();
        for (idx, page) in pages.iter().enumerate() {
            // Limit deep text extraction on massive books to keep open latency instant.
            if idx < OPEN_WORD_PAGES {
                let words = match catch_unwind(AssertUnwindSafe(|| {
                    extract_page_words(page, &interp_cache)
                })) {
                    Ok((w, lines)) => {
                        rules.set(idx, lines);
                        w
                    }
                    Err(_) => {
                        interp_cache = InterpreterCache::new();
                        Vec::new()
                    }
                };
                let plain = words_to_plain_text(&words);
                page_words.push(words);
                page_texts.push(plain);
            } else {
                page_words.push(Vec::new());
                page_texts.push(String::new());
            }
        }

        // Fallback if per-page word extraction yielded no text at all.
        // `zn-pdf` does not accept a decryption password, so encrypted PDFs fall back directly
        // to our own hayro text extractor running on the already-unlocked `parsed` document.
        if page_texts.iter().all(|t| t.trim().is_empty()) && !page_texts.is_empty() {
            let mut fallback_text = None;
            if !has_password {
                if let Ok(extracted) =
                    zn_pdf::pdf_hayro::extract_pdf_text(&bytes, Some(64), Some(200_000))
                {
                    if !extracted.text.trim().is_empty() {
                        fallback_text = Some(extracted.text);
                    }
                }
            }
            if fallback_text.is_none() {
                let unlocked = extract_fallback_text_from_pdf(&parsed, 64, 200_000);
                if !unlocked.trim().is_empty() {
                    fallback_text = Some(unlocked);
                }
            }
            if let Some(text) = fallback_text {
                page_texts[0] = text;
            }
        }

        // Extract PDF outline (bookmarks), falling back to page entries when absent.
        let mut outline = catch_unwind(AssertUnwindSafe(|| extract_outline(&parsed)))
            .unwrap_or_default();
        if outline.is_empty() {
            outline = fallback_outline(page_dims.len(), title);
        }

        // Import embedded PDF annotations via `zn-pdf-annot` (unencrypted PDFs only).
        let annotations = if has_password {
            Vec::new()
        } else {
            let spaces = page_spaces_of(&parsed);
            embedded_annotation_rows(&bytes, &spaces, &page_words)
                .unwrap_or_default()
                .iter()
                .filter_map(|row| annotation_model::from_storage(row, &spaces))
                .collect()
        };

        let page_labels = catch_unwind(AssertUnwindSafe(|| {
            extract_page_labels(&parsed, page_dims.len())
        }))
        .unwrap_or_default();

        Ok(Self {
            bytes,
            is_demo,
            page_dims,
            page_labels,
            page_words,
            page_texts,
            outline,
            annotations,
            later_words: OnceLock::new(),
            rules,
        })
    }

    /// Fast Phase-1 PDF open: reads bytes, parses the xref/page tree once (caching `Arc<Pdf>`
    /// for immediate page rasterization), and returns page dimensions and a lightweight page
    /// outline without extracting text layers, embedded annotations, or document intelligence.
    pub(crate) fn try_load_header(
        file_path: Option<&str>,
        title: &str,
        password: Option<&str>,
    ) -> Result<Self, PdfLoadError> {
        if let Some(path) = file_path {
            let raw = if let Some(mem) = lookup_memory_pdf(path) {
                mem
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    std::fs::read(path).map_err(|e| {
                        let err_s = e.to_string();
                        PdfLoadError::Other(zn_i18n::tf(
                            zn_i18n::MsgId::ReaderPdfReadErr,
                            &[("err", zn_i18n::Arg::Text(&err_s))],
                        ))
                    })?
                }
                #[cfg(target_arch = "wasm32")]
                {
                    return Err(PdfLoadError::Other(
                        "PDF file is not available in browser memory.".to_owned(),
                    ));
                }
            };
            let bytes = Arc::new(raw);
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(opened) = crate::plugin_pages::claim_for_reader(&bytes) {
                return match opened {
                    Ok(session) => Ok(Self::from_plugin_session(bytes, session, false, title)),
                    Err(err) => Err(PdfLoadError::Unreadable(err.to_string())),
                };
            }
            let parsed = match catch_unwind(AssertUnwindSafe(|| {
                get_or_parse_pdf(&bytes, password)
            })) {
                Ok(Ok(pdf)) => pdf,
                Ok(Err(err)) => return Err(map_load_pdf_error(err, password)),
                Err(_) => {
                    return Err(PdfLoadError::Other(
                        zn_i18n::t(zn_i18n::MsgId::ReaderPdfParserErr).to_string(),
                    ));
                }
            };
            let pages = parsed.pages();
            if pages.is_empty() {
                return Err(PdfLoadError::Other(
                    zn_i18n::t(zn_i18n::MsgId::ReaderPdfNoReadablePages).to_string(),
                ));
            }
            register_pdf_password(&bytes, password);
            let page_dims: Vec<(f32, f32)> = pages
                .iter()
                .map(|p| {
                    let (w, h) = p.render_dimensions();
                    (
                        if w.is_finite() && w > 1.0 { w } else { 612.0 },
                        if h.is_finite() && h > 1.0 { h } else { 792.0 },
                    )
                })
                .collect();
            let page_count = page_dims.len();
            let page_labels = catch_unwind(AssertUnwindSafe(|| {
                extract_page_labels(&parsed, page_count)
            }))
            .unwrap_or_default();
            let outline = fallback_outline(page_count, title);
            return Ok(Self {
                bytes,
                is_demo: false,
                page_dims,
                page_labels,
                page_words: vec![Vec::new(); page_count],
                page_texts: vec![String::new(); page_count],
                outline,
                annotations: Vec::new(),
                later_words: OnceLock::new(),
            rules: PageRules::default(),
            });
        }
        Ok(Self::build_demo(title))
    }

    /// How each page's PDF coordinates map to the page as shown.
    pub(crate) fn page_spaces(&self) -> Vec<PageSpace> {
        if !self.bytes.is_empty() && !self.is_plugin_document() {
            let password = resolve_password(&self.bytes, None).map(Cow::into_owned);
            if let Ok(Ok(pdf)) = catch_unwind(AssertUnwindSafe(|| {
                get_or_parse_pdf(&self.bytes, password.as_deref())
            })) {
                let spaces = page_spaces_of(&pdf);
                if spaces.len() == self.page_dims.len() {
                    return spaces;
                }
            }
        }
        // No PDF behind the pages (an extension draws them): nothing is cropped or rotated.
        self.page_dims
            .iter()
            .map(|&(width, height)| PageSpace::upright(width, height))
            .collect()
    }

    /// Phase-2 enrichment over an already-opened [`Self::try_load_header`] document: reuses the
    /// same `Arc<Vec<u8>>` and cached `Arc<Pdf>` to extract word layers (up to
    /// [`OPEN_WORD_PAGES`]), real bookmarks/outline, and embedded PDF annotations. The second
    /// value holds all of those annotations as library rows, `None` when they could not be read.
    pub(crate) fn enrich_from_header(
        &self,
        title: &str,
        password: Option<&str>,
    ) -> (Self, Option<Vec<serde_json::Value>>) {
        let bytes = Arc::clone(&self.bytes);
        let page_dims = self.page_dims.clone();
        let page_count = page_dims.len();
        let resolved_pw = resolve_password(&bytes, password).map(Cow::into_owned);
        let has_password = resolved_pw.is_some();

        let parsed = match catch_unwind(AssertUnwindSafe(|| {
            get_or_parse_pdf(&bytes, resolved_pw.as_deref())
        })) {
            Ok(Ok(pdf)) => pdf,
            _ => {
                let unchanged = Self {
                    bytes,
                    is_demo: self.is_demo,
                    page_dims,
                    page_labels: self.page_labels.clone(),
                    page_words: self.page_words.clone(),
                    page_texts: self.page_texts.clone(),
                    outline: self.outline.clone(),
                    annotations: self.annotations.clone(),
                    later_words: OnceLock::new(),
                    rules: self.rules.clone(),
                };
                return (unchanged, None);
            }
        };
        let pages = parsed.pages();

        let mut page_words = Vec::with_capacity(page_count);
        let mut page_texts = Vec::with_capacity(page_count);
        let mut interp_cache = InterpreterCache::new();
        let rules = PageRules::default();
        for (idx, page) in pages.iter().enumerate() {
            if idx < OPEN_WORD_PAGES {
                let words = match catch_unwind(AssertUnwindSafe(|| {
                    extract_page_words(page, &interp_cache)
                })) {
                    Ok((w, lines)) => {
                        rules.set(idx, lines);
                        w
                    }
                    Err(_) => {
                        interp_cache = InterpreterCache::new();
                        Vec::new()
                    }
                };
                let plain = words_to_plain_text(&words);
                page_words.push(words);
                page_texts.push(plain);
            } else {
                page_words.push(Vec::new());
                page_texts.push(String::new());
            }
        }
        page_words.resize(page_count, Vec::new());
        page_texts.resize(page_count, String::new());

        if page_texts.iter().all(|t| t.trim().is_empty()) && !page_texts.is_empty() {
            let mut fallback_text = None;
            if !has_password {
                if let Ok(extracted) =
                    zn_pdf::pdf_hayro::extract_pdf_text(&bytes, Some(64), Some(200_000))
                {
                    if !extracted.text.trim().is_empty() {
                        fallback_text = Some(extracted.text);
                    }
                }
            }
            if fallback_text.is_none() {
                let unlocked = extract_fallback_text_from_pdf(&parsed, 64, 200_000);
                if !unlocked.trim().is_empty() {
                    fallback_text = Some(unlocked);
                }
            }
            if let Some(text) = fallback_text {
                page_texts[0] = text;
            }
        }

        let mut outline = catch_unwind(AssertUnwindSafe(|| extract_outline(&parsed)))
            .unwrap_or_default();
        if outline.is_empty() {
            outline = fallback_outline(page_dims.len(), title);
        }

        let spaces = page_spaces_of(&parsed);
        let rows = if has_password {
            None
        } else {
            embedded_annotation_rows(&bytes, &spaces, &page_words)
        };
        let annotations = rows
            .iter()
            .flatten()
            .filter_map(|row| annotation_model::from_storage(row, &spaces))
            .collect();

        let enriched = Self {
            bytes,
            is_demo: self.is_demo,
            page_dims,
            page_labels: self.page_labels.clone(),
            page_words,
            page_texts,
            outline,
            annotations,
            later_words: OnceLock::new(),
            rules,
        };
        (enriched, rows)
    }

    /// A document whose pages a plugin draws ([`crate::plugin_pages`]): page sizes, the words of
    /// the first [`OPEN_WORD_PAGES`] pages and the outline come from the plugin. Such files carry
    /// no PDF annotations; highlights and notes live in Zinc's database as for any attachment.
    #[cfg(not(target_arch = "wasm32"))]
    fn from_plugin_session(
        bytes: Arc<Vec<u8>>,
        session: zn_wasm_runtime::document_format::DocumentSession,
        is_demo: bool,
        title: &str,
    ) -> Self {
        let page_dims = crate::plugin_pages::page_sizes(&session);
        let count = page_dims.len();
        let first: Vec<usize> = (0..count.min(OPEN_WORD_PAGES)).collect();
        let mut page_words = vec![Vec::new(); count];
        let mut page_texts = vec![String::new(); count];
        for (idx, words) in crate::plugin_pages::words_of_pages(&session, &first) {
            if idx < count {
                page_texts[idx] = words_to_plain_text(&words);
                page_words[idx] = words;
            }
        }
        let mut outline = crate::plugin_pages::outline(&session);
        if outline.is_empty() {
            let doc_title = session.info().title.clone().unwrap_or_else(|| title.to_owned());
            outline = fallback_outline(count, &doc_title);
        }
        Self {
            bytes,
            is_demo,
            page_dims,
            page_labels: Vec::new(),
            page_words,
            page_texts,
            outline,
            annotations: Vec::new(),
            later_words: OnceLock::new(),
            rules: PageRules::default(),
        }
    }

    /// True when an installed extension draws this document's pages (DjVu, ...) rather than the
    /// PDF engine. Actions that rewrite or export the PDF file itself do not apply to it.
    pub fn is_plugin_document(&self) -> bool {
        self.plugin_format_label().is_some()
    }

    /// The name of the file type when an extension draws this document ("DjVu").
    pub fn plugin_format_label(&self) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::plugin_pages::opened_session(&self.bytes)
                .map(|s| s.registration().config.label.clone())
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    fn build_demo(title: &str) -> Self {
        let clean_title = if title.trim().is_empty() {
            "Enhanced recovery after surgery protocols in hepatobiliary and liver transplantation: updated consensus guidelines"
        } else {
            title.trim()
        };
        let pdf_bytes = build_synthetic_demo_pdf(clean_title);
        let mut doc = Self::from_pdf_bytes(pdf_bytes, true, clean_title).unwrap_or_else(|| {
            Self {
                bytes: Arc::new(Vec::new()),
                is_demo: true,
                page_dims: vec![(612.0, 792.0), (612.0, 792.0), (612.0, 792.0)],
                page_labels: Vec::new(),
                page_words: vec![Vec::new(), Vec::new(), Vec::new()],
                page_texts: vec![
                    format!("{clean_title}\n\nAbstract\nStandardised perioperative pathways reduce hospital length of stay and postoperative complications following major hepatic resection and liver transplantation."),
                    "Perioperative Care Pathway\nMultidisciplinary enhanced recovery protocols coordinate prehabilitation, goal-directed fluid management, and early mobilization.".into(),
                    "Postoperative Recovery & References\nEarly drain removal, multimodal analgesia, and structured audit monitoring improve clinical outcomes.".into(),
                ],
                outline: Vec::new(),
                annotations: Vec::new(),
                later_words: OnceLock::new(),
                rules: PageRules::default(),
            }
        });

        doc.outline = vec![
            OutlineEntry {
                title: "1. Abstract & Clinical Rationale".into(),
                level: 0,
                page: 0,
                y_frac: Some(0.16),
            },
            OutlineEntry {
                title: "1.1 Preoperative Optimization & Stratification".into(),
                level: 1,
                page: 0,
                y_frac: Some(0.45),
            },
            OutlineEntry {
                title: "2. Perioperative Care Pathway & Outcomes".into(),
                level: 0,
                page: 1,
                y_frac: Some(0.12),
            },
            OutlineEntry {
                title: "2.1 Hemodynamic & Analgesic Management".into(),
                level: 1,
                page: 1,
                y_frac: Some(0.48),
            },
            OutlineEntry {
                title: "3. Postoperative Recovery & Implementation".into(),
                level: 0,
                page: 2,
                y_frac: Some(0.10),
            },
            OutlineEntry {
                title: "References".into(),
                level: 0,
                page: 2,
                y_frac: Some(0.36),
            },
        ];

        if doc.annotations.is_empty() {
            let hl1_rects = doc
                .search_document("Standardised enhanced recovery after surgery protocols reduce postoperative morbidity")
                .into_iter()
                .find(|m| m.page == 0 && !m.rects.is_empty())
                .map(|m| m.rects)
                .unwrap_or_else(|| {
                    vec![NormalizedRect {
                        x: 0.118,
                        y: 0.258,
                        w: 0.57,
                        h: 0.017,
                    }]
                });
            let note2_rects = doc
                .search_document("Figure 1.")
                .into_iter()
                .find(|m| m.page == 1 && !m.rects.is_empty())
                .map(|m| {
                    let first = m.rects[0];
                    vec![NormalizedRect {
                        x: (first.x - 0.036).max(0.04),
                        y: first.y,
                        w: 0.028,
                        h: 0.022,
                    }]
                })
                .unwrap_or_else(|| {
                    vec![NormalizedRect {
                        x: 0.08,
                        y: 0.42,
                        w: 0.028,
                        h: 0.022,
                    }]
                });
            let ul3_rects = doc
                .search_document("Early removal of nasogastric tubes")
                .into_iter()
                .find(|m| m.page == 2 && !m.rects.is_empty())
                .map(|m| m.rects)
                .unwrap_or_else(|| {
                    vec![NormalizedRect {
                        x: 0.118,
                        y: 0.275,
                        w: 0.56,
                        h: 0.017,
                    }]
                });

            doc.annotations = vec![
                ReaderAnnotation {
                    id: "DEMO_HL_1".into(),
                    annotation_type: "highlight".into(),
                    text: Some(
                        "Standardised enhanced recovery after surgery protocols reduce postoperative morbidity and shorten hospital length of stay."
                            .into(),
                    ),
                    comment: "Key consensus finding supporting standardized perioperative pathways.".into(),
                    color: "#ffd400".into(),
                    page_index: 0,
                    rects: hl1_rects,
                    author_name: "Demo Reviewer".into(),
                    tags: vec!["clinical-guideline".into(), "key-finding".into()],
                    ink_paths: Vec::new(),
                },
                ReaderAnnotation {
                    id: "DEMO_NOTE_2".into(),
                    annotation_type: "note".into(),
                    text: None,
                    comment: "Compare four-stage pathway adherence targets with local surgical audit metrics."
                        .into(),
                    color: "#2ea8e5".into(),
                    page_index: 1,
                    rects: note2_rects,
                    author_name: "Demo Reviewer".into(),
                    tags: vec!["protocol-audit".into(), "follow-up".into()],
                    ink_paths: Vec::new(),
                },
                ReaderAnnotation {
                    id: "DEMO_UL_3".into(),
                    annotation_type: "underline".into(),
                    text: Some(
                        "Early removal of nasogastric tubes, urinary catheters, and prophylactic abdominal drains accelerates independent ambulation."
                            .into(),
                    ),
                    comment: "Strong recommendation backed by randomized hepatobiliary trials.".into(),
                    color: "#5fb236".into(),
                    page_index: 2,
                    rects: ul3_rects,
                    author_name: "Demo Reviewer".into(),
                    tags: vec!["methods".into(), "postoperative".into()],
                    ink_paths: Vec::new(),
                },
            ];
        }

        doc
    }

    /// Case-insensitive in-document phrase search across extracted page words (with plain-text
    /// fallback). Covers the pages whose words are already extracted: the first
    /// [`OPEN_WORD_PAGES`]; the reader's Find fetches the rest in the background.
    pub fn search_document(&self, raw_query: &str) -> Vec<SearchMatch> {
        let needle = crate::find_text::normalize_query(raw_query);
        if needle.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for page_idx in 0..self.page_count() {
            if let Some(text) = self.page_find_text(page_idx) {
                text.search(
                    page_idx,
                    &needle,
                    &mut results,
                    crate::find_text::MAX_FIND_MATCHES,
                );
            }
            if results.len() >= crate::find_text::MAX_FIND_MATCHES {
                break;
            }
        }
        results
    }

    /// The searchable text of `page_idx` from the words (or plain text) extracted so far;
    /// `None` when the page has none yet.
    pub(crate) fn page_find_text(&self, page_idx: usize) -> Option<crate::find_text::PageFindText> {
        let words = self.page_words.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);
        crate::find_text::PageFindText::from_words(words).or_else(|| {
            self.page_texts
                .get(page_idx)
                .and_then(|text| crate::find_text::PageFindText::from_plain(text))
        })
    }

    /// Build clean reflowed scholarly sections for Reading View.
    pub fn extract_reading_sections(&self, title: &str) -> Vec<PageSection> {
        let mut sections = Vec::with_capacity(self.page_count());
        for page_idx in 0..self.page_count() {
            let words = self.page_words.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);
            let (heading, paragraphs) = if !words.is_empty() {
                build_paragraphs_from_words(words)
            } else {
                let raw = self.page_texts.get(page_idx).map(String::as_str).unwrap_or("");
                let paras: Vec<String> = raw
                    .split("\n\n")
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty())
                    .collect();
                (None, paras)
            };

            let section_heading = heading.or_else(|| {
                self.outline
                    .iter()
                    .find(|o| o.page == page_idx)
                    .map(|o| o.title.clone())
            });

            let paragraphs = if paragraphs.is_empty() {
                vec![format!(
                    "Page {} of \"{}\" contains graphical or non-extractable content.",
                    page_idx + 1,
                    title
                )]
            } else {
                paragraphs
            };

            sections.push(PageSection {
                page_index: page_idx,
                heading: section_heading,
                paragraphs,
            });
        }
        sections
    }

    /// Render `page_index` at `scale` and crop `rect` (normalized top-left `[0, 1]` coordinates)
    /// with 2% padding clamped to page image bounds, returning a GPUI `RenderImage` (BGRA8).
    pub fn crop_region_image(
        &self,
        page_index: usize,
        rect: NormalizedRect,
        scale: f32,
    ) -> Option<Arc<RenderImage>> {
        let password = self.password();
        let (w, h, bgra) = rasterize_page_bgra_with_password(
            &self.bytes,
            page_index,
            scale,
            0,
            PageAppearance::Normal,
            password.as_deref(),
        )?;
        crop_region_from_bgra(w, h, &bgra, rect)
    }

    /// Extract native PDF `/Link` annotations (URI links and internal page GoTo destinations)
    /// from page `/Annots` dictionaries using `hayro-syntax`.
    pub fn extract_pdf_links(&self) -> Vec<Vec<NativePdfLink>> {
        let page_count = self.page_count();
        if self.bytes.is_empty() || page_count == 0 {
            return vec![Vec::new(); page_count];
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(session) = crate::plugin_pages::session_for(&self.bytes) {
            let mut links = crate::plugin_pages::links_by_page(&session);
            links.resize(page_count, Vec::new());
            return links;
        }
        let bytes = Arc::clone(&self.bytes);
        let password = self.password();
        catch_unwind(AssertUnwindSafe(move || {
            let Ok(pdf) = get_or_parse_pdf(&bytes, password.as_deref()) else {
                return vec![Vec::new(); page_count];
            };
            extract_native_pdf_links(&pdf, page_count)
        }))
        .unwrap_or_else(|_| vec![Vec::new(); page_count])
    }
}

/// Rasterize one PDF page at `scale` (device px / pt) with `rotation` and `appearance`
/// into raw BGRA8 pixels `(width, height, bgra_bytes)`.
pub fn rasterize_page_bgra(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
) -> Option<(u32, u32, Vec<u8>)> {
    rasterize_page_bgra_with_password(bytes, page_index, scale, rotation, appearance, None)
}

fn with_vello_resources<R>(f: impl FnOnce(&mut Resources) -> R) -> R {
    thread_local! {
        static VELLO_RESOURCES: std::cell::RefCell<Resources> =
            std::cell::RefCell::new(Resources::default());
    }
    VELLO_RESOURCES.with(|cell| {
        if let Ok(mut resources) = cell.try_borrow_mut() {
            f(&mut resources)
        } else {
            let mut fallback = Resources::default();
            f(&mut fallback)
        }
    })
}

/// Render one page from an already-parsed [`Pdf`] directly on CPU (`vello_cpu` SIMD) without
/// recording or probing a GPU display list. Used by the tile fallback path when the caller
/// already holds a [`crate::hayro_render::DisplayList`] with `gpu_fallback_reason().is_some()`.
fn rasterize_parsed_pdf_page_bgra_cpu(
    pdf: &Pdf,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
) -> Option<(u32, u32, Vec<u8>)> {
    let pages = pdf.pages();
    let page = pages.get(page_index)?;
    let (pw, ph) = page.render_dimensions();
    let rot = rotation % 360;
    let (bw, bh) = if rot % 180 == 0 { (pw, ph) } else { (ph, pw) };
    let eff_scale = clamp_scale(bw, bh, scale);
    let fw = ((bw * eff_scale) as u16).max(1) as u32;
    let fh = ((bh * eff_scale) as u16).max(1) as u32;

    let rotm = match rot {
        90 => Affine::new([0.0, 1.0, -1.0, 0.0, ph as f64, 0.0]),
        180 => Affine::new([-1.0, 0.0, 0.0, -1.0, pw as f64, ph as f64]),
        270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, pw as f64]),
        _ => Affine::IDENTITY,
    };
    let transform =
        Affine::scale(eff_scale as f64) * rotm * page.initial_transform(true).to_kurbo();

    let render_theme = appearance.to_render_theme();
    let hr_cache = crate::hayro_render::RenderCache::new();
    let interp_settings = InterpreterSettings::default();
    let hr_settings = crate::hayro_render::RenderSettings::default();
    let buf = crate::hayro_render::render_page_into_bgra(
        page,
        &hr_cache,
        &interp_settings,
        &hr_settings,
        fw as u16,
        fh as u16,
        transform,
        render_theme,
    );
    if buf.len() == (fw as usize) * (fh as usize) * 4 {
        Some((fw, fh, buf))
    } else {
        None
    }
}

/// CPU-only single-page BGRA8 rasterizer that skips the GPU DisplayList probe entirely.
fn rasterize_page_bgra_cpu_only_with_password(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
    password: Option<&str>,
) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() {
        let mut buf = vec![255u8; 612 * 792 * 4];
        recolor_rgba_to_bgra(&mut buf, appearance);
        return Some((612, 792, buf));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(session) = crate::plugin_pages::session_for(bytes) {
        return crate::plugin_pages::rasterize(&session, page_index, scale, rotation, appearance);
    }

    let resolved_pw = resolve_password(bytes, password).map(Cow::into_owned);
    let bytes = Arc::clone(bytes);
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = get_or_parse_pdf(&bytes, resolved_pw.as_deref()).ok()?;
        rasterize_parsed_pdf_page_bgra_cpu(&pdf, page_index, scale, rotation, appearance)
    }))
    .ok()
    .flatten()
}

/// Render one page from an already-parsed [`Pdf`] into BGRA8 pixels, using GPU `vello`
/// compute shaders when initialized and enabled, or falling straight back to `hayro_render`
/// (`vello_cpu` SIMD) without stalling or recording an unused GPU display list.
fn rasterize_parsed_pdf_page_bgra(
    pdf: &Pdf,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
) -> Option<(u32, u32, Vec<u8>)> {
    let pages = pdf.pages();
    let page = pages.get(page_index)?;
    let (pw, ph) = page.render_dimensions();
    let rot = rotation % 360;
    let (bw, bh) = if rot % 180 == 0 { (pw, ph) } else { (ph, pw) };
    let eff_scale = clamp_scale(bw, bh, scale);
    let fw = ((bw * eff_scale) as u16).max(1) as u32;
    let fh = ((bh * eff_scale) as u16).max(1) as u32;

    let rotm = match rot {
        90 => Affine::new([0.0, 1.0, -1.0, 0.0, ph as f64, 0.0]),
        180 => Affine::new([-1.0, 0.0, 0.0, -1.0, pw as f64, ph as f64]),
        270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, pw as f64]),
        _ => Affine::IDENTITY,
    };
    let transform =
        Affine::scale(eff_scale as f64) * rotm * page.initial_transform(true).to_kurbo();

    let render_theme = appearance.to_render_theme();
    let hr_cache = crate::hayro_render::RenderCache::new();
    let interp_settings = InterpreterSettings::default();
    let hr_settings = crate::hayro_render::RenderSettings::default();

    // 1. Default GPU path (`vello 0.11` + `wgpu 30`) when enabled AND already initialized off
    //    the critical path. While the GPU pipeline cache is still warming (or on wasm32 /
    //    CPU-only devices), trigger background prewarm and go straight to `vello_cpu` SIMD
    //    without blocking or wasting time recording an unused GPU display list.
    if crate::gpu_render::is_pdf_gpu_enabled() && fw <= 4096 && fh <= 4096 {
        if crate::gpu_render::is_pdf_gpu_ready() {
            let dl = crate::hayro_render::record_page_display_list(
                page,
                &hr_cache,
                &interp_settings,
                &hr_settings,
                fw as u16,
                fh as u16,
                transform,
                render_theme,
            );
            if dl.gpu_fallback_reason().is_none() {
                let bg_bgra = render_theme.bg_bgra8();
                let paper_rgba = [bg_bgra[2], bg_bgra[1], bg_bgra[0], bg_bgra[3]];
                let default_ink = render_theme.ink([0, 0, 0, 255], false);
                let scene = crate::gpu_render::GpuPageScene::build(
                    fw as f32,
                    fh as f32,
                    1.0,
                    paper_rgba,
                    default_ink,
                    |sink| dl.replay_to_gpu_sink(sink),
                );
                if let Some((bgra, solid)) =
                    crate::gpu_render::render_scene_region_bgra(&scene, 1.0, 0, 0, fw, fh)
                {
                    let buf = expand_or_take_bgra(fw, fh, bgra, solid);
                    return Some((fw, fh, buf));
                }
                let (bgra, solid) =
                    dl.render_tile_bgra(1.0, 1.0, 0, 0, fw as u16, fh as u16, render_theme);
                let buf = expand_or_take_bgra(fw, fh, bgra, solid);
                return Some((fw, fh, buf));
            }
        } else {
            crate::gpu_render::prewarm_pdf_gpu_renderer();
        }
    }

    // 2. Automatic CPU fallback (`vello_cpu` SIMD with full /SMask & stencil support and
    //    identical Oklab photo-preserving Dark Mode / Sepia).
    let buf = crate::hayro_render::render_page_into_bgra(
        page,
        &hr_cache,
        &interp_settings,
        &hr_settings,
        fw as u16,
        fh as u16,
        transform,
        render_theme,
    );
    if buf.len() == (fw as usize) * (fh as usize) * 4 {
        Some((fw, fh, buf))
    } else {
        None
    }
}

/// Shared single-page BGRA8 rasterizer over any zero-copy [`PdfData`] backing
/// (`Arc<Vec<u8>>` or `Arc<memmap2::Mmap>`), using GPU `vello` compute shaders by default
/// with automatic seamless fallback to `hayro_render` (`vello_cpu` SIMD), and applying
/// perceptual Oklab photo-preserving Dark Mode / Sepia at paint & whole-image classification time.
#[cfg(not(target_arch = "wasm32"))]
fn rasterize_pdf_data_page_bgra(
    data: PdfData,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
    password: Option<&str>,
) -> Option<(u32, u32, Vec<u8>)> {
    let password_owned = password.map(str::to_owned);
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new_with_password(data, password_owned.as_deref().unwrap_or("")).ok()?;
        rasterize_parsed_pdf_page_bgra(&pdf, page_index, scale, rotation, appearance)
    }))
    .ok()
    .flatten()
}

fn expand_or_take_bgra(w: u32, h: u32, bgra: Vec<u8>, solid: Option<[u8; 4]>) -> Vec<u8> {
    if let Some(px) = solid {
        let count = (w as usize).saturating_mul(h as usize);
        let mut out = Vec::with_capacity(count * 4);
        for _ in 0..count {
            out.extend_from_slice(&px);
        }
        out
    } else {
        bgra
    }
}

// ------------------------------------------------------------------------------------------------
// GPU + DisplayList 512x512 Tile Backend (`TileBackend` for `TileCache`)
// ------------------------------------------------------------------------------------------------

struct RegisteredTileDoc {
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
}

struct CachedPageDisplayList {
    doc_id: u64,
    page_index: u32,
    rotation: u16,
    appearance: crate::tile_cache::TileAppearanceTag,
    recorded_scale: f32,
    page_w_px: u32,
    page_h_px: u32,
    list: Arc<crate::hayro_render::DisplayList>,
    gpu_scene: Option<Arc<crate::gpu_render::GpuPageScene>>,
}

const MAX_FALLBACK_PAGE_CACHE_ENTRIES: usize = 2;
/// Cap cached full-page CPU fallback bitmaps (2 × 64 MiB `MAX_PIXELS` pages).
const MAX_FALLBACK_PAGE_CACHE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FallbackPageKey {
    doc_id: u64,
    page_index: u32,
    rotation: u16,
    appearance: crate::tile_cache::TileAppearanceTag,
    scale_x1000: u32,
    page_w_px: u32,
    page_h_px: u32,
    password: Option<String>,
}

struct CachedFallbackPage {
    key: FallbackPageKey,
    width: u32,
    height: u32,
    bgra: Arc<Vec<u8>>,
}

/// Shared [`crate::tile_cache::TileBackend`] driving `512×512` viewport tiles via recorded
/// [`crate::hayro_render::DisplayList`]s, preferring GPU `vello` compute shaders by default and
/// falling back automatically per-page or per-device to `vello_cpu` SIMD.
pub struct PdfTileBackend {
    docs: Mutex<HashMap<u64, RegisteredTileDoc>>,
    lists: Mutex<std::collections::VecDeque<CachedPageDisplayList>>,
    fallback_pages: Mutex<std::collections::VecDeque<CachedFallbackPage>>,
}

static NEXT_TILE_DOC_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static GLOBAL_PDF_TILE_BACKEND: OnceLock<Arc<PdfTileBackend>> = OnceLock::new();

pub fn global_pdf_tile_backend() -> Arc<PdfTileBackend> {
    Arc::clone(GLOBAL_PDF_TILE_BACKEND.get_or_init(|| {
        Arc::new(PdfTileBackend {
            docs: Mutex::new(HashMap::new()),
            lists: Mutex::new(std::collections::VecDeque::with_capacity(16)),
            fallback_pages: Mutex::new(std::collections::VecDeque::with_capacity(
                MAX_FALLBACK_PAGE_CACHE_ENTRIES,
            )),
        })
    }))
}

pub fn register_tile_doc(bytes: Arc<Vec<u8>>, password: Option<String>) -> u64 {
    let id = NEXT_TILE_DOC_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut docs) = global_pdf_tile_backend().docs.lock() {
        docs.insert(id, RegisteredTileDoc { bytes, password });
    }
    id
}

pub fn unregister_tile_doc(doc_id: u64) {
    let backend = global_pdf_tile_backend();
    if let Ok(mut docs) = backend.docs.lock() {
        docs.remove(&doc_id);
    }
    if let Ok(mut lists) = backend.lists.lock() {
        lists.retain(|entry| entry.doc_id != doc_id);
    }
    if let Ok(mut pages) = backend.fallback_pages.lock() {
        pages.retain(|entry| entry.key.doc_id != doc_id);
    }
}

impl PdfTileBackend {
    fn get_or_record_list(
        &self,
        key: crate::tile_cache::TileKey,
        target_scale: f32,
    ) -> Option<(
        u32,
        u32,
        f32,
        Arc<crate::hayro_render::DisplayList>,
        Option<Arc<crate::gpu_render::GpuPageScene>>,
    )> {
        if let Ok(lists) = self.lists.lock() {
            if let Some(hit) = lists.iter().find(|e| {
                e.doc_id == key.doc_id
                    && e.page_index == key.page_index
                    && e.rotation == key.rotation
                    && e.appearance == key.appearance
                    && e.list.serves(e.recorded_scale, target_scale)
            }) {
                let ratio = target_scale / hit.recorded_scale.max(1e-4);
                let w_px = ((hit.page_w_px as f32 * ratio).round() as u32)
                    .clamp(1, crate::pdf_virtualize_tiles::MAX_PAGE_SIDE_PX);
                let h_px = ((hit.page_h_px as f32 * ratio).round() as u32)
                    .clamp(1, crate::pdf_virtualize_tiles::MAX_PAGE_SIDE_PX);
                return Some((
                    w_px,
                    h_px,
                    hit.recorded_scale,
                    Arc::clone(&hit.list),
                    hit.gpu_scene.clone(),
                ));
            }
        }

        let (bytes, password) = {
            let docs = self.docs.lock().ok()?;
            let d = docs.get(&key.doc_id)?;
            (Arc::clone(&d.bytes), d.password.clone())
        };
        if bytes.is_empty() {
            return None;
        }

        let render_theme = PageAppearance::from_tile_tag(key.appearance).to_render_theme();
        let recorded = catch_unwind(AssertUnwindSafe(|| {
            let pdf = get_or_parse_pdf(&bytes, password.as_deref()).ok()?;
            let page = pdf.pages().get(key.page_index as usize)?;
            let (pw, ph) = page.render_dimensions();
            let rot = key.rotation % 360;
            let (bw, bh) = if rot % 180 == 0 { (pw, ph) } else { (ph, pw) };
            let max_s = (u16::MAX as f32 / bw.max(bh).max(1.0)).max(0.05);
            let rec_scale = target_scale.clamp(0.05, max_s);
            let fw = ((bw * rec_scale).round() as u32).clamp(1, u16::MAX as u32) as u16;
            let fh = ((bh * rec_scale).round() as u32).clamp(1, u16::MAX as u32) as u16;
            let rotm = match rot {
                90 => Affine::new([0.0, 1.0, -1.0, 0.0, ph as f64, 0.0]),
                180 => Affine::new([-1.0, 0.0, 0.0, -1.0, pw as f64, ph as f64]),
                270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, pw as f64]),
                _ => Affine::IDENTITY,
            };
            let transform =
                Affine::scale(rec_scale as f64) * rotm * page.initial_transform(true).to_kurbo();
            let hr_cache = crate::hayro_render::RenderCache::new();
            let interp = InterpreterSettings::default();
            let hr_settings = crate::hayro_render::RenderSettings::default();
            let dl = crate::hayro_render::record_page_display_list(
                page,
                &hr_cache,
                &interp,
                &hr_settings,
                fw,
                fh,
                transform,
                render_theme,
            );
            let gpu_scene = if crate::gpu_render::is_pdf_gpu_ready()
                && dl.gpu_fallback_reason().is_none()
            {
                let bg_bgra = render_theme.bg_bgra8();
                let paper_rgba = [bg_bgra[2], bg_bgra[1], bg_bgra[0], bg_bgra[3]];
                let default_ink = render_theme.ink([0, 0, 0, 255], false);
                let scene = crate::gpu_render::GpuPageScene::build(
                    fw as f32,
                    fh as f32,
                    rec_scale,
                    paper_rgba,
                    default_ink,
                    |sink| dl.replay_to_gpu_sink(sink),
                );
                (scene.fallback_reason().is_none()).then(|| Arc::new(scene))
            } else {
                None
            };
            Some((fw as u32, fh as u32, rec_scale, dl, gpu_scene))
        }))
        .ok()
        .flatten()?;

        let (fw, fh, rec_scale, dl, gpu_scene) = recorded;
        if let Ok(mut lists) = self.lists.lock() {
            if lists.len() >= 16 {
                lists.pop_front();
            }
            lists.push_back(CachedPageDisplayList {
                doc_id: key.doc_id,
                page_index: key.page_index,
                rotation: key.rotation,
                appearance: key.appearance,
                recorded_scale: rec_scale,
                page_w_px: fw,
                page_h_px: fh,
                list: Arc::clone(&dl),
                gpu_scene: gpu_scene.clone(),
            });
        }
        Some((fw, fh, rec_scale, dl, gpu_scene))
    }

    fn get_or_render_fallback_page(
        &self,
        key: FallbackPageKey,
        bytes: &Arc<Vec<u8>>,
        target_scale: f32,
        appearance: PageAppearance,
        password: Option<&str>,
    ) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        if let Ok(mut pages) = self.fallback_pages.lock()
            && let Some(pos) = pages.iter().position(|e| e.key == key)
            && let Some(entry) = pages.remove(pos)
        {
            let out = (entry.width, entry.height, Arc::clone(&entry.bgra));
            pages.push_back(entry);
            return Some(out);
        }

        let (fw, fh, full_bgra) = rasterize_page_bgra_cpu_only_with_password(
            bytes,
            key.page_index as usize,
            target_scale,
            key.rotation,
            appearance,
            password,
        )?;
        let expected_len = (fw as usize).checked_mul(fh as usize)?.checked_mul(4)?;
        if full_bgra.len() < expected_len {
            return None;
        }
        let bgra = Arc::new(full_bgra);
        let new_bytes = bgra.len();

        let still_registered = self
            .docs
            .lock()
            .ok()
            .is_some_and(|docs| docs.contains_key(&key.doc_id));
        if still_registered
            && new_bytes <= MAX_FALLBACK_PAGE_CACHE_BYTES
            && let Ok(mut pages) = self.fallback_pages.lock()
        {
            // Invalidate any stale zoom/appearance/rotation entry for this doc + page.
            pages.retain(|e| {
                !(e.key.doc_id == key.doc_id && e.key.page_index == key.page_index)
            });
            let mut total_bytes: usize = pages.iter().map(|e| e.bgra.len()).sum();
            while pages.len() >= MAX_FALLBACK_PAGE_CACHE_ENTRIES
                || total_bytes.saturating_add(new_bytes) > MAX_FALLBACK_PAGE_CACHE_BYTES
            {
                let Some(evicted) = pages.pop_front() else {
                    break;
                };
                total_bytes = total_bytes.saturating_sub(evicted.bgra.len());
            }
            pages.push_back(CachedFallbackPage {
                key,
                width: fw,
                height: fh,
                bgra: Arc::clone(&bgra),
            });
        }

        Some((fw, fh, bgra))
    }
}

impl crate::tile_cache::TileBackend for PdfTileBackend {
    fn render_tile(
        &self,
        key: crate::tile_cache::TileKey,
    ) -> Option<crate::tile_cache::RenderedTileOutput> {
        let target_scale = key.scale();
        let render_theme = PageAppearance::from_tile_tag(key.appearance).to_render_theme();
        let (page_w_px, page_h_px, rec_scale, dl, gpu_scene) =
            self.get_or_record_list(key, target_scale)?;

        let (tx, ty, tw, th) = match key.kind {
            crate::tile_cache::TileKind::Preview => {
                (0u32, 0u32, page_w_px.min(2048), page_h_px.min(2048))
            }
            crate::tile_cache::TileKind::Tile { col, row } => {
                let x = u32::from(col).checked_mul(crate::tile_cache::TILE_SIZE)?;
                let y = u32::from(row).checked_mul(crate::tile_cache::TILE_SIZE)?;
                if x >= page_w_px || y >= page_h_px {
                    return None;
                }
                let w = crate::tile_cache::TILE_SIZE.min(page_w_px - x);
                let h = crate::tile_cache::TILE_SIZE.min(page_h_px - y);
                (x, y, w, h)
            }
        };
        if tw == 0 || th == 0 {
            return None;
        }

        // 1. Try GPU `vello` compute shaders first when enabled and scene is compatible.
        if crate::gpu_render::is_pdf_gpu_enabled()
            && let Some(scene) = gpu_scene.as_ref()
            && let Some((bgra, solid_bgra)) = crate::gpu_render::render_scene_region_bgra(
                scene,
                target_scale,
                tx,
                ty,
                tw,
                th,
            )
        {
            return Some(crate::tile_cache::RenderedTileOutput {
                width: tw,
                height: th,
                bgra,
                solid_bgra,
                provisional: false,
            });
        }

        // 2. If DisplayList had soft masks/filters (`gpu_fallback_reason().is_some()`) and fit
        //    within direct rasterization bounds, render directly on CPU once (skipping any
        //    redundant GPU DisplayList probe) and slice tiles from the bounded fallback LRU.
        if dl.gpu_fallback_reason().is_some() && page_w_px <= 8192 && page_h_px <= 8192 {
            let (bytes, password) = {
                let docs = self.docs.lock().ok()?;
                let d = docs.get(&key.doc_id)?;
                (Arc::clone(&d.bytes), d.password.clone())
            };
            let appearance = PageAppearance::from_tile_tag(key.appearance);
            let fb_key = FallbackPageKey {
                doc_id: key.doc_id,
                page_index: key.page_index,
                rotation: key.rotation,
                appearance: key.appearance,
                scale_x1000: (target_scale.max(0.0) * 1000.0).round() as u32,
                page_w_px,
                page_h_px,
                password: password.clone(),
            };
            if let Some((fw, fh, full_bgra)) = self.get_or_render_fallback_page(
                fb_key,
                &bytes,
                target_scale,
                appearance,
                password.as_deref(),
            ) && tx < fw
                && ty < fh
            {
                let cw = tw.min(fw - tx);
                let ch = th.min(fh - ty);
                let mut sub = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
                for row in 0..ch {
                    let s0 = (((ty + row) as usize) * (fw as usize) + (tx as usize)) * 4;
                    sub.extend_from_slice(&full_bgra[s0..s0 + (cw as usize) * 4]);
                }
                let solid = crate::tile_cache::detect_solid_bgra(&sub);
                if solid.is_some() {
                    sub.clear();
                }
                return Some(crate::tile_cache::RenderedTileOutput {
                    width: cw,
                    height: ch,
                    bgra: sub,
                    solid_bgra: solid,
                    provisional: false,
                });
            }
        }

        // 3. Fast CPU `DisplayList` tile replay (`vello_cpu` SIMD).
        let (bgra, solid_bgra) = dl.render_tile_bgra(
            rec_scale,
            target_scale,
            tx,
            ty,
            tw as u16,
            th as u16,
            render_theme,
        );
        Some(crate::tile_cache::RenderedTileOutput {
            width: tw,
            height: th,
            bgra,
            solid_bgra,
            provisional: false,
        })
    }
}

/// The parsed document behind `bytes`, with the password it was unlocked with; `None` when it
/// cannot be read.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parsed_pdf(bytes: &Arc<Vec<u8>>) -> Option<Arc<Pdf>> {
    let password = resolve_password(bytes, None).map(Cow::into_owned);
    catch_unwind(AssertUnwindSafe(|| get_or_parse_pdf(bytes, password.as_deref())))
        .ok()?
        .ok()
}

/// Rasterize one PDF page at `scale` (device px / pt) with `rotation`, `appearance`, and an
/// optional decryption `password` into raw BGRA8 pixels `(width, height, bgra_bytes)`.
pub fn rasterize_page_bgra_with_password(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
    password: Option<&str>,
) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() {
        let mut buf = vec![255u8; 612 * 792 * 4];
        recolor_rgba_to_bgra(&mut buf, appearance);
        return Some((612, 792, buf));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(session) = crate::plugin_pages::session_for(bytes) {
        return crate::plugin_pages::rasterize(&session, page_index, scale, rotation, appearance);
    }

    let resolved_pw = resolve_password(bytes, password).map(Cow::into_owned);
    let bytes = Arc::clone(bytes);
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = get_or_parse_pdf(&bytes, resolved_pw.as_deref()).ok()?;
        rasterize_parsed_pdf_page_bgra(&pdf, page_index, scale, rotation, appearance)
    }))
    .ok()
    .flatten()
}

/// Crop `rect` (top-left normalized `[0, 1]`) with 2% padding from a rendered BGRA8 page bitmap
/// into a GPUI `RenderImage`.
pub fn crop_region_from_bgra(
    w: u32,
    h: u32,
    bgra: &[u8],
    rect: NormalizedRect,
) -> Option<Arc<RenderImage>> {
    if w == 0 || h == 0 {
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bgra.len() < expected {
        return None;
    }

    const PAD: f32 = 0.02;
    let nx0 = (rect.x - PAD).clamp(0.0, 1.0);
    let ny0 = (rect.y - PAD).clamp(0.0, 1.0);
    let nx1 = (rect.x + rect.w.max(0.01) + PAD).clamp(nx0, 1.0);
    let ny1 = (rect.y + rect.h.max(0.01) + PAD).clamp(ny0, 1.0);

    let px0 = ((nx0 * w as f32).floor() as u32).min(w.saturating_sub(1));
    let py0 = ((ny0 * h as f32).floor() as u32).min(h.saturating_sub(1));
    let px1 = ((nx1 * w as f32).ceil() as u32).clamp(px0 + 1, w);
    let py1 = ((ny1 * h as f32).ceil() as u32).clamp(py0 + 1, h);

    let cw = px1 - px0;
    let ch = py1 - py0;
    if cw == 0 || ch == 0 {
        return None;
    }

    let row_bytes = (cw as usize) * 4;
    let mut cropped = Vec::with_capacity((ch as usize) * row_bytes);
    for row in 0..ch {
        let src_off = (((py0 + row) as usize) * (w as usize) + (px0 as usize)) * 4;
        cropped.extend_from_slice(&bgra[src_off..src_off + row_bytes]);
    }

    let rgba_img = RgbaImage::from_raw(cw, ch, cropped)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

// ------------------------------------------------------------------------------------------------
// Internal-link cards
// ------------------------------------------------------------------------------------------------

/// Page-height fraction a link preview shows above its destination point. TeX (hyperref) puts
/// anchors a line or so above the theorem, equation or heading they name, so a little context
/// above keeps the label in view.
const LINK_PREVIEW_ABOVE: f32 = 0.05;
/// Page-height fraction a link card's window shows before any scrolling (Evince caps its popup at
/// about a third of the view for the same reason: enough context, without hiding the page).
const LINK_PREVIEW_BAND: f32 = 0.24;

/// Choose the part of a page that an internal-link card shows first.
///
/// Horizontally the band spans the page's text block, so both columns of a two-column paper stay
/// visible (a link gives only one point, and equation numbers sit at the right while headings sit
/// at the left). Robust percentiles keep a rotated arXiv stamp or line numbers in the margin from
/// widening it. Vertically the band starts a little above `dest_y`; with no `dest_y` (a `/Fit`
/// destination) it starts at the top of the text. `words` are the target page's words.
pub fn link_preview_region(words: &[TextWord], dest_y: Option<f32>) -> NormalizedRect {
    let finite: Vec<&TextWord> = words
        .iter()
        .filter(|w| w.x.is_finite() && w.y.is_finite() && w.w.is_finite() && w.h.is_finite())
        .collect();
    let (mut x0, mut x1, text_top) = if finite.is_empty() {
        (0.06, 0.94, None)
    } else {
        let mut lefts: Vec<f32> = finite.iter().map(|w| w.x).collect();
        let mut rights: Vec<f32> = finite.iter().map(|w| w.x + w.w).collect();
        lefts.sort_by(f32::total_cmp);
        rights.sort_by(f32::total_cmp);
        let top = finite.iter().map(|w| w.y).fold(f32::MAX, f32::min);
        let n = finite.len();
        // Below ~50 words every word counts; above, ignore the outer 2%.
        let k = if n >= 50 { n / 50 } else { 0 };
        (
            (lefts[k] - 0.015).clamp(0.0, 1.0),
            (rights[n - 1 - k] + 0.015).clamp(0.0, 1.0),
            Some(top),
        )
    };
    if x1 - x0 < 0.3 {
        let centre = ((x0 + x1) * 0.5).clamp(0.15, 0.85);
        x0 = centre - 0.15;
        x1 = centre + 0.15;
    }
    let start = match dest_y {
        Some(y) if y.is_finite() => y.clamp(0.0, 1.0) - LINK_PREVIEW_ABOVE,
        _ => text_top.map_or(0.04, |t| t - 0.01),
    };
    let y0 = start.clamp(0.0, 1.0 - LINK_PREVIEW_BAND);
    NormalizedRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: LINK_PREVIEW_BAND,
    }
}

/// Estimate the page paper color `(b, g, r)` from the rendered page's four corners.
fn estimate_page_bg_bgr(w: u32, h: u32, bgra: &[u8]) -> (u8, u8, u8) {
    if w == 0 || h == 0 {
        return (255, 255, 255);
    }
    let corners = [
        (0u32, 0u32),
        (w.saturating_sub(1), 0u32),
        (0u32, h.saturating_sub(1)),
        (w.saturating_sub(1), h.saturating_sub(1)),
    ];
    let mut best = (255u8, 255u8, 255u8);
    let mut best_luma = 0u32;
    let mut found = false;
    for (cx, cy) in corners {
        let off = ((cy as usize) * (w as usize) + (cx as usize)) * 4;
        if off + 3 < bgra.len() && bgra[off + 3] > 200 {
            let (b, g, r) = (bgra[off], bgra[off + 1], bgra[off + 2]);
            let luma = (b as u32) + (g as u32) + (r as u32);
            if !found || luma > best_luma {
                best = (b, g, r);
                best_luma = luma;
                found = true;
            }
        }
    }
    best
}

/// Crop a figure/table region from a rendered BGRA8 page bitmap, trimming blank page margins
/// inside `rect` tightly around all non-background content pixels plus symmetric padding.
pub fn crop_figure_from_bgra(
    w: u32,
    h: u32,
    bgra: &[u8],
    rect: NormalizedRect,
) -> Option<Arc<RenderImage>> {
    if w == 0 || h == 0 {
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bgra.len() < expected {
        return None;
    }

    let nx0 = rect.x.clamp(0.0, 1.0);
    let ny0 = rect.y.clamp(0.0, 1.0);
    let nx1 = (rect.x + rect.w.max(0.01)).clamp(nx0, 1.0);
    let ny1 = (rect.y + rect.h.max(0.01)).clamp(ny0, 1.0);

    let rx0 = ((nx0 * w as f32).floor() as u32).min(w.saturating_sub(1));
    let ry0 = ((ny0 * h as f32).floor() as u32).min(h.saturating_sub(1));
    let rx1 = ((nx1 * w as f32).ceil() as u32).clamp(rx0 + 1, w);
    let ry1 = ((ny1 * h as f32).ceil() as u32).clamp(ry0 + 1, h);

    let (bg_b, bg_g, bg_r) = estimate_page_bg_bgr(w, h, bgra);
    const DIFF_THR: u8 = 12;

    let is_content = |px: &[u8]| -> bool {
        px[3] > 10
            && (px[0].abs_diff(bg_b) > DIFF_THR
                || px[1].abs_diff(bg_g) > DIFF_THR
                || px[2].abs_diff(bg_r) > DIFF_THR)
    };

    let stride = (w as usize) * 4;
    let rx0_u = rx0 as usize;
    let rx1_u = rx1 as usize;
    let rw = rx1_u - rx0_u;
    let row_slice = |y: u32| -> &[u8] {
        let start = (y as usize) * stride + rx0_u * 4;
        &bgra[start..start + rw * 4]
    };

    // Scan inward from top and bottom edges to skip blank margins without visiting interior pixels.
    let (px0, py0, px1, py1) = if let Some(min_y) =
        (ry0..ry1).find(|&y| row_slice(y).chunks_exact(4).any(is_content))
    {
        let max_y = (min_y..ry1)
            .rev()
            .find(|&y| row_slice(y).chunks_exact(4).any(is_content))
            .unwrap_or(min_y);

        let first_row = row_slice(min_y);
        let mut min_lx = first_row
            .chunks_exact(4)
            .position(is_content)
            .unwrap_or(0);
        let mut max_lx = first_row[min_lx * 4..]
            .chunks_exact(4)
            .rposition(is_content)
            .map_or(min_lx, |off| min_lx + off);

        for y in (min_y + 1)..=max_y {
            if min_lx == 0 && max_lx + 1 == rw {
                break;
            }
            let row = row_slice(y);
            if min_lx > 0
                && let Some(lx) = row[..min_lx * 4].chunks_exact(4).position(is_content)
            {
                min_lx = lx;
            }
            if max_lx + 1 < rw
                && let Some(off) = row[(max_lx + 1) * 4..]
                    .chunks_exact(4)
                    .rposition(is_content)
            {
                max_lx = max_lx + 1 + off;
            }
        }

        let min_x = rx0 + (min_lx as u32);
        let max_x = rx0 + (max_lx as u32);
        let pad = ((w.min(h) as f32) * 0.014).round().clamp(6.0, 24.0) as u32;
        let x0 = min_x.saturating_sub(pad).max(rx0);
        let y0 = min_y.saturating_sub(pad).max(ry0);
        let x1 = max_x.saturating_add(1).saturating_add(pad).min(rx1);
        let y1 = max_y.saturating_add(1).saturating_add(pad).min(ry1);
        (x0, y0, x1.max(x0 + 1), y1.max(y0 + 1))
    } else {
        (rx0, ry0, rx1, ry1)
    };

    let cw = px1 - px0;
    let ch = py1 - py0;
    if cw == 0 || ch == 0 {
        return None;
    }

    let row_bytes = (cw as usize) * 4;
    let mut cropped = Vec::with_capacity((ch as usize) * row_bytes);
    for row in 0..ch {
        let src_off = (((py0 + row) as usize) * (w as usize) + (px0 as usize)) * 4;
        cropped.extend_from_slice(&bgra[src_off..src_off + row_bytes]);
    }

    let rgba_img = RgbaImage::from_raw(cw, ch, cropped)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

/// Batch-crop figure/table thumbnails from `bytes`, rasterizing each unique page only once.
pub fn crop_figure_thumbnails_batch(
    bytes: &Arc<Vec<u8>>,
    targets: &[(String, usize, NormalizedRect)],
    scale: f32,
) -> HashMap<String, Arc<RenderImage>> {
    crop_figure_thumbnails_batch_with_password(bytes, targets, scale, None)
}

/// Batch-crop figure/table thumbnails from `bytes` using an optional decryption `password`,
/// rasterizing each unique page only once.
pub fn crop_figure_thumbnails_batch_with_password(
    bytes: &Arc<Vec<u8>>,
    targets: &[(String, usize, NormalizedRect)],
    scale: f32,
    password: Option<&str>,
) -> HashMap<String, Arc<RenderImage>> {
    let mut out = HashMap::new();
    if bytes.is_empty() || targets.is_empty() {
        return out;
    }
    let mut page_cache: HashMap<usize, Option<(u32, u32, Vec<u8>)>> = HashMap::new();
    for (key, page_index, rect) in targets {
        let rendered = page_cache.entry(*page_index).or_insert_with(|| {
            rasterize_page_bgra_with_password(
                bytes,
                *page_index,
                scale,
                0,
                PageAppearance::Normal,
                password,
            )
        });
        if let Some((w, h, bgra)) = rendered.as_ref() {
            if let Some(img) = crop_figure_from_bgra(*w, *h, bgra, *rect) {
                out.insert(key.clone(), img);
            }
        }
    }
    out
}

/// Rasterize one PDF page at `scale` (device px / pt) with `rotation` and `appearance` directly into a GPUI `RenderImage` (BGRA8).
pub fn rasterize_page(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
) -> Option<Arc<RenderImage>> {
    rasterize_page_with_password(bytes, page_index, scale, rotation, appearance, None)
}

/// Rasterize one PDF page at `scale` (device px / pt) with `rotation`, `appearance`, and an
/// optional decryption `password` directly into a GPUI `RenderImage` (BGRA8).
pub fn rasterize_page_with_password(
    bytes: &Arc<Vec<u8>>,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
    password: Option<&str>,
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() {
        return render_placeholder_sheet(612, 792, appearance);
    }
    let (w, h, bgra_bytes) =
        rasterize_page_bgra_with_password(bytes, page_index, scale, rotation, appearance, password)?;
    let rgba_img = RgbaImage::from_raw(w, h, bgra_bytes)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

fn thumb_scale_for_dims(pt_w: f32, pt_h: f32, target_w: u32, target_h: u32) -> f32 {
    let w = target_w.max(1) as f32;
    let h = target_h.max(1) as f32;
    let pw = if pt_w.is_finite() { pt_w.max(1.0) } else { 612.0 };
    let ph = if pt_h.is_finite() { pt_h.max(1.0) } else { 792.0 };
    let min_scale = (w / pw).max(h / ph);
    let max_side_scale = 512.0 / pw.max(ph);
    min_scale.min(max_side_scale).clamp(0.05, 4.0)
}

/// Maximum PDF file size mapped for page-1 thumbnail rasterization (256 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_THUMB_MMAP_PDF_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum plugin-rendered document size read into memory for page-1 thumbnail rasterization (64 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_THUMB_PLUGIN_DOC_BYTES: u64 = 64 * 1024 * 1024;

/// Shared page-0 cover-fit thumbnail rasterizer over any zero-copy [`PdfData`] backing
/// (`Arc<Vec<u8>>` or `Arc<memmap2::Mmap>`), reusing per-thread `vello_cpu::Resources` scratch
/// allocations across calls.
fn rasterize_pdf_data_first_page_thumb(
    data: PdfData,
    password: Option<&str>,
    target_w: u32,
    target_h: u32,
) -> Option<Arc<RenderImage>> {
    let password_owned = password.map(str::to_owned);
    let (w, h, bgra) = catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new_with_password(data, password_owned.as_deref().unwrap_or("")).ok()?;
        let pages = pdf.pages();
        let page = pages.first()?;
        let (pw, ph) = page.render_dimensions();
        let scale = thumb_scale_for_dims(pw, ph, target_w, target_h);
        let eff_scale = clamp_scale(pw, ph, scale);
        let fw = ((pw * eff_scale) as u16).max(1) as u32;
        let fh = ((ph * eff_scale) as u16).max(1) as u32;

        let transform =
            Affine::scale(eff_scale as f64) * page.initial_transform(true).to_kurbo();

        let cache = RenderCache::new();
        let interp_settings = InterpreterSettings::default();
        let render_settings = RenderSettings::default();
        let mut ctx = RenderContext::new(fw as u16, fh as u16);
        render_into(
            page,
            &cache,
            &interp_settings,
            &render_settings,
            &mut ctx,
            transform,
        );
        ctx.flush();

        let mut pm = Pixmap::new(ctx.width(), ctx.height());
        let raster_settings = RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        };
        with_vello_resources(|resources| {
            ctx.render_with(&mut pm, resources, raster_settings);
        });
        drop(ctx);

        let w = pm.width() as u32;
        let h = pm.height() as u32;
        let mut buf = pm.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied);
        recolor_rgba_to_bgra(&mut buf, PageAppearance::Normal);
        Some((w, h, buf))
    }))
    .ok()
    .flatten()?;

    let rgba_img = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

/// Parse `bytes` once, inspect page 0 dimensions, compute a cover-fit thumbnail scale for
/// `(target_w, target_h)` (capped to at most 512 px on the longer side), and rasterize page 0
/// directly into a GPUI [`RenderImage`] (BGRA8, [`PageAppearance::Normal`]).
///
/// Works for both PDF files and plugin-rendered document formats (e.g. DjVu) without parsing the
/// document a second time.
pub fn rasterize_first_page_thumb(
    bytes: &Arc<Vec<u8>>,
    target_w: u32,
    target_h: u32,
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(session) = crate::plugin_pages::session_for(bytes) {
        let sizes = crate::plugin_pages::page_sizes(&session);
        let (pt_w, pt_h) = sizes.first().copied()?;
        let scale = thumb_scale_for_dims(pt_w, pt_h, target_w, target_h);
        let (w, h, bgra) =
            crate::plugin_pages::rasterize(&session, 0, scale, 0, PageAppearance::Normal)?;
        let rgba_img = RgbaImage::from_raw(w, h, bgra)?;
        return Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])));
    }

    let resolved_pw = resolve_password(bytes, None).map(Cow::into_owned);
    let data = PdfData::from(Arc::clone(bytes));
    rasterize_pdf_data_first_page_thumb(data, resolved_pw.as_deref(), target_w, target_h)
}

/// Memory-map `path` read-only and rasterize page 0 into a cover-fit GPUI [`RenderImage`]
/// (BGRA8, [`PageAppearance::Normal`]) without copying the entire PDF into a heap `Vec<u8>`.
///
/// Both the memory mapping and OS file handle are strictly dropped before returning so Windows
/// callers can rename or delete the file immediately afterwards. Plugin-rendered document formats
/// (such as DjVu) fall back to bounded byte loading and release their temporary plugin session
/// before returning.
#[cfg(not(target_arch = "wasm32"))]
pub fn rasterize_first_page_thumb_from_path(
    path: &std::path::Path,
    target_w: u32,
    target_h: u32,
) -> Option<Arc<RenderImage>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_THUMB_MMAP_PDF_BYTES {
        return None;
    }

    if zn_ui_state::plugin_document_format("", path.file_name().and_then(|n| n.to_str())).is_some()
    {
        if meta.len() > MAX_THUMB_PLUGIN_DOC_BYTES {
            return None;
        }
        let raw = std::fs::read(path).ok()?;
        let bytes = Arc::new(raw);
        let result = rasterize_first_page_thumb(&bytes, target_w, target_h);
        crate::plugin_pages::release(&bytes);
        return result;
    }

    let file = std::fs::File::open(path).ok()?;
    // SAFETY: `file` is a live read-only regular file handle; `Arc<Mmap>` (inside `PdfData`) and
    // `file` are both dropped before returning so the read-only mapping is strictly call-scoped.
    let mmap = unsafe { memmap2::MmapOptions::new().map(&file) }.ok()?;
    let data = PdfData::from(Arc::new(mmap));
    let image = rasterize_pdf_data_first_page_thumb(data, None, target_w, target_h);
    drop(file);
    image
}

/// Shared page-dimension extractor over any zero-copy [`PdfData`] backing.
fn pdf_data_page_sizes(data: PdfData, password: Option<&str>) -> Option<Vec<(f32, f32)>> {
    let password_owned = password.map(str::to_owned);
    catch_unwind(AssertUnwindSafe(move || {
        let pdf = Pdf::new_with_password(data, password_owned.as_deref().unwrap_or("")).ok()?;
        let sizes: Vec<(f32, f32)> = pdf
            .pages()
            .iter()
            .map(|p| {
                let (w, h) = p.render_dimensions();
                (w.max(1.0), h.max(1.0))
            })
            .collect();
        (!sizes.is_empty()).then_some(sizes)
    }))
    .ok()
    .flatten()
}

/// Memory-map `path` read-only and read the width and height (in points) of every page without
/// copying the entire PDF into a heap `Vec<u8>`.
///
/// Both the memory mapping and OS file handle are strictly dropped before returning so Windows
/// callers can rename or delete the file immediately afterwards.
#[cfg(not(target_arch = "wasm32"))]
pub fn pdf_page_sizes_from_path(path: &std::path::Path) -> Option<Vec<(f32, f32)>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_THUMB_MMAP_PDF_BYTES {
        return None;
    }

    if zn_ui_state::plugin_document_format("", path.file_name().and_then(|n| n.to_str())).is_some()
    {
        if meta.len() > MAX_THUMB_PLUGIN_DOC_BYTES {
            return None;
        }
        let raw = std::fs::read(path).ok()?;
        let bytes = Arc::new(raw);
        let result = pdf_page_sizes(&bytes);
        crate::plugin_pages::release(&bytes);
        return result;
    }

    let file = std::fs::File::open(path).ok()?;
    // SAFETY: `file` is a live read-only regular file handle; `Arc<Mmap>` (inside `PdfData`) and
    // `file` are both dropped before returning so the read-only mapping is strictly call-scoped.
    let mmap = unsafe { memmap2::MmapOptions::new().map(&file) }.ok()?;
    let data = PdfData::from(Arc::new(mmap));
    let sizes = pdf_data_page_sizes(data, None);
    drop(file);
    sizes
}

/// Memory-map `path` read-only and rasterize `page_index` at `scale` (device px / pt) with
/// `rotation` and `appearance` directly into a GPUI [`RenderImage`] (BGRA8) without copying the
/// entire PDF into a heap `Vec<u8>`.
///
/// Both the memory mapping and OS file handle are strictly dropped before returning so Windows
/// callers can rename or delete the file immediately afterwards.
#[cfg(not(target_arch = "wasm32"))]
pub fn rasterize_page_from_path(
    path: &std::path::Path,
    page_index: usize,
    scale: f32,
    rotation: u16,
    appearance: PageAppearance,
) -> Option<Arc<RenderImage>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_THUMB_MMAP_PDF_BYTES {
        return None;
    }

    if zn_ui_state::plugin_document_format("", path.file_name().and_then(|n| n.to_str())).is_some()
    {
        if meta.len() > MAX_THUMB_PLUGIN_DOC_BYTES {
            return None;
        }
        let raw = std::fs::read(path).ok()?;
        let bytes = Arc::new(raw);
        let result = rasterize_page(&bytes, page_index, scale, rotation, appearance);
        crate::plugin_pages::release(&bytes);
        return result;
    }

    let file = std::fs::File::open(path).ok()?;
    // SAFETY: `file` is a live read-only regular file handle; `Arc<Mmap>` (inside `PdfData`) and
    // `file` are both dropped before returning so the read-only mapping is strictly call-scoped.
    let mmap = unsafe { memmap2::MmapOptions::new().map(&file) }.ok()?;
    let data = PdfData::from(Arc::new(mmap));
    let rendered =
        rasterize_pdf_data_page_bgra(data, page_index, scale, rotation, appearance, None);
    drop(file);
    let (w, h, bgra) = rendered?;
    let rgba_img = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

/// A drawn page as PNG, to keep it in less memory. The colours stay in GPUI's order (BGRA), so other programs would
/// show them wrongly. [`page_from_png`] reads it.
#[cfg(not(target_arch = "wasm32"))]
pub fn page_to_png(page: &RenderImage) -> Option<Vec<u8>> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let size = page.size(0);
    let (w, h) = (u32::try_from(size.width.0).ok()?, u32::try_from(size.height.0).ok()?);
    let mut png = Vec::new();
    // For pages of text this is a fifth of what `CompressionType::Fast` makes, and quicker to read. It takes some
    // milliseconds longer to write.
    PngEncoder::new_with_quality(&mut png, CompressionType::Level(1), FilterType::NoFilter)
        .write_image(page.as_bytes(0)?, w, h, image::ColorType::Rgba8.into())
        .ok()?;
    png.shrink_to_fit();
    Some(png)
}

/// The page that [`page_to_png`] packed.
#[cfg(not(target_arch = "wasm32"))]
pub fn page_from_png(png: &[u8]) -> Option<Arc<RenderImage>> {
    let page = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.into_rgba8();
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(page)])))
}

/// Width and height (in points) of every page, read without extracting text or notes, so a
/// preview can lay out all of a long PDF cheaply. `None` when the file cannot be read.
pub fn pdf_page_sizes(bytes: &Arc<Vec<u8>>) -> Option<Vec<(f32, f32)>> {
    pdf_page_sizes_with_password(bytes, None)
}

/// Width and height (in points) of every page, using an optional decryption `password`.
/// `None` when the file cannot be read or decrypted.
pub fn pdf_page_sizes_with_password(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
) -> Option<Vec<(f32, f32)>> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(session) = crate::plugin_pages::session_for(bytes) {
        return Some(crate::plugin_pages::page_sizes(&session));
    }
    let resolved_pw = resolve_password(bytes, password).map(Cow::into_owned);
    let data = PdfData::from(Arc::clone(bytes));
    pdf_data_page_sizes(data, resolved_pw.as_deref())
}

fn render_placeholder_sheet(w: u32, h: u32, appearance: PageAppearance) -> Option<Arc<RenderImage>> {
    let mut buf = vec![255u8; (w as usize) * (h as usize) * 4];
    recolor_rgba_to_bgra(&mut buf, appearance);
    let rgba_img = RgbaImage::from_raw(w, h, buf)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)])))
}

pub(crate) fn clamp_scale(pw: f32, ph: f32, scale: f32) -> f32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let side = pw.max(ph).max(1.0) * scale;
    let scale = if side > MAX_SIDE {
        scale * MAX_SIDE / side
    } else {
        scale
    };
    let area = f64::from(pw.max(1.0)) * f64::from(ph.max(1.0)) * f64::from(scale) * f64::from(scale);
    if area > MAX_PIXELS {
        (f64::from(scale) * (MAX_PIXELS / area).sqrt() * 0.999) as f32
    } else {
        scale
    }
}

const fn build_sepia_lut(num: u32) -> [u8; 256] {
    let mut lut = [0u8; 256];
    let mut i = 0u32;
    while i < 256 {
        // Exact match for `(i as f32 * (num as f32 / 255.0) + 0.5) as u8` since 255 is odd.
        lut[i as usize] = ((i * num + 127) / 255) as u8;
        i += 1;
    }
    lut
}

static SEPIA_LUT_R: [u8; 256] = build_sepia_lut(244);
static SEPIA_LUT_G: [u8; 256] = build_sepia_lut(236);
static SEPIA_LUT_B: [u8; 256] = build_sepia_lut(216);

// Collapsed affine matrix for CSS `invert(0.92) hue-rotate(180deg)` directly on [0..=255] channels:
// `c_inv = 0.92 - 0.84 * (c / 255)`, then `out_255 = bias + M * [R, G, B]`.
const DARK_BIAS: f32 = 0.92 * 255.0;
const DARK_RR: f32 = 0.84 * 0.574;
const DARK_RG: f32 = -0.84 * 1.430;
const DARK_RB: f32 = -0.84 * 0.144;
const DARK_GR: f32 = -0.84 * 0.426;
const DARK_GG: f32 = -0.84 * 0.430;
const DARK_GB: f32 = -0.84 * 0.144;
const DARK_BR: f32 = -0.84 * 0.426;
const DARK_BG: f32 = -0.84 * 1.430;
const DARK_BB: f32 = 0.84 * 0.856;

#[inline]
fn recolor_dark_scalar(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let r = px[0] as f32;
        let g = px[1] as f32;
        let b = px[2] as f32;
        let or = (DARK_BIAS + DARK_RR * r + DARK_RG * g + DARK_RB * b).clamp(0.0, 255.0);
        let og = (DARK_BIAS + DARK_GR * r + DARK_GG * g + DARK_GB * b).clamp(0.0, 255.0);
        let ob = (DARK_BIAS + DARK_BR * r + DARK_BG * g + DARK_BB * b).clamp(0.0, 255.0);
        px[0] = (ob + 0.5) as u8;
        px[1] = (og + 0.5) as u8;
        px[2] = (or + 0.5) as u8;
        px[3] = 255;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn recolor_normal_avx2(buf: &mut [u8]) {
    use std::arch::x86_64::*;

    let mut chunks = buf.chunks_exact_mut(32);
    // SAFETY: AVX2 is verified by the caller via `is_x86_feature_detected!("avx2")`.
    // Each `chunk` is an exclusively borrowed 32-byte slice, and unaligned 256-bit loads/stores
    // access exactly those 32 bytes in bounds.
    unsafe {
        let shuf = _mm256_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        );
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000u32 as i32);

        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr() as *mut __m256i;
            let px = _mm256_loadu_si256(ptr);
            let bgra = _mm256_or_si256(_mm256_shuffle_epi8(px, shuf), alpha_ff);
            _mm256_storeu_si256(ptr, bgra);
        }
    }
    for px in chunks.into_remainder().chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn recolor_dark_avx2_fma(buf: &mut [u8]) {
    use std::arch::x86_64::*;

    let mut chunks = buf.chunks_exact_mut(32);
    // SAFETY: AVX2 and FMA are verified by the caller via `is_x86_feature_detected!`.
    // Each `chunk` is an exclusively borrowed 32-byte slice; unaligned 256-bit loads and stores
    // touch exactly those 32 bytes in bounds.
    unsafe {
        let mask_ff = _mm256_set1_epi32(0xFF);
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000u32 as i32);
        let v_zero = _mm256_setzero_ps();
        let v_half = _mm256_set1_ps(0.5);
        let v_255 = _mm256_set1_ps(255.0);
        let v_bias = _mm256_set1_ps(DARK_BIAS);

        let v_rr = _mm256_set1_ps(DARK_RR);
        let v_rg = _mm256_set1_ps(DARK_RG);
        let v_rb = _mm256_set1_ps(DARK_RB);
        let v_gr = _mm256_set1_ps(DARK_GR);
        let v_gg = _mm256_set1_ps(DARK_GG);
        let v_gb = _mm256_set1_ps(DARK_GB);
        let v_br = _mm256_set1_ps(DARK_BR);
        let v_bg = _mm256_set1_ps(DARK_BG);
        let v_bb = _mm256_set1_ps(DARK_BB);

        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr() as *mut __m256i;
            let px = _mm256_loadu_si256(ptr);

            let r = _mm256_cvtepi32_ps(_mm256_and_si256(px, mask_ff));
            let g = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<8>(px), mask_ff));
            let b = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<16>(px), mask_ff));

            let or = _mm256_fmadd_ps(v_rb, b, _mm256_fmadd_ps(v_rg, g, _mm256_fmadd_ps(v_rr, r, v_bias)));
            let og = _mm256_fmadd_ps(v_gb, b, _mm256_fmadd_ps(v_gg, g, _mm256_fmadd_ps(v_gr, r, v_bias)));
            let ob = _mm256_fmadd_ps(v_bb, b, _mm256_fmadd_ps(v_bg, g, _mm256_fmadd_ps(v_br, r, v_bias)));

            let or_u = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_min_ps(_mm256_max_ps(or, v_zero), v_255), v_half));
            let og_u = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_min_ps(_mm256_max_ps(og, v_zero), v_255), v_half));
            let ob_u = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_min_ps(_mm256_max_ps(ob, v_zero), v_255), v_half));

            let bg = _mm256_or_si256(ob_u, _mm256_slli_epi32::<8>(og_u));
            let ra = _mm256_or_si256(_mm256_slli_epi32::<16>(or_u), alpha_ff);
            _mm256_storeu_si256(ptr, _mm256_or_si256(bg, ra));
        }
    }
    recolor_dark_scalar(chunks.into_remainder());
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn recolor_normal_neon(buf: &mut [u8]) {
    use std::arch::aarch64::*;

    let mut chunks = buf.chunks_exact_mut(64);
    // SAFETY: NEON is mandatory on aarch64. Each `chunk` is an exclusively borrowed 64-byte slice,
    // and `vld4q_u8`/`vst4q_u8` read/write exactly 64 bytes (16 RGBA pixels).
    unsafe {
        let alpha_ff = vdupq_n_u8(255);
        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr();
            let px = vld4q_u8(ptr);
            let bgra = uint8x16x4_t(px.2, px.1, px.0, alpha_ff);
            vst4q_u8(ptr, bgra);
        }
    }
    for px in chunks.into_remainder().chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn recolor_dark_neon(buf: &mut [u8]) {
    use std::arch::aarch64::*;

    let mut chunks = buf.chunks_exact_mut(32);
    // SAFETY: NEON is mandatory on aarch64. Each `chunk` is an exclusively borrowed 32-byte slice,
    // and `vld4_u8`/`vst4_u8` read/write exactly 32 bytes (8 RGBA pixels).
    unsafe {
        let alpha_ff = vdup_n_u8(255);
        let v_zero = vdupq_n_f32(0.0);
        let v_half = vdupq_n_f32(0.5);
        let v_255 = vdupq_n_f32(255.0);
        let v_bias = vdupq_n_f32(DARK_BIAS);

        let v_rr = vdupq_n_f32(DARK_RR);
        let v_rg = vdupq_n_f32(DARK_RG);
        let v_rb = vdupq_n_f32(DARK_RB);
        let v_gr = vdupq_n_f32(DARK_GR);
        let v_gg = vdupq_n_f32(DARK_GG);
        let v_gb = vdupq_n_f32(DARK_GB);
        let v_br = vdupq_n_f32(DARK_BR);
        let v_bg = vdupq_n_f32(DARK_BG);
        let v_bb = vdupq_n_f32(DARK_BB);

        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr();
            let px = vld4_u8(ptr);

            let r16 = vmovl_u8(px.0);
            let g16 = vmovl_u8(px.1);
            let b16 = vmovl_u8(px.2);

            let r_lo = vcvtq_f32_u32(vmovl_u16(vget_low_u16(r16)));
            let g_lo = vcvtq_f32_u32(vmovl_u16(vget_low_u16(g16)));
            let b_lo = vcvtq_f32_u32(vmovl_u16(vget_low_u16(b16)));

            let r_hi = vcvtq_f32_u32(vmovl_high_u16(r16));
            let g_hi = vcvtq_f32_u32(vmovl_high_u16(g16));
            let b_hi = vcvtq_f32_u32(vmovl_high_u16(b16));

            let or_lo = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_rr, r_lo), v_rg, g_lo), v_rb, b_lo);
            let og_lo = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_gr, r_lo), v_gg, g_lo), v_gb, b_lo);
            let ob_lo = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_br, r_lo), v_bg, g_lo), v_bb, b_lo);

            let or_hi = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_rr, r_hi), v_rg, g_hi), v_rb, b_hi);
            let og_hi = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_gr, r_hi), v_gg, g_hi), v_gb, b_hi);
            let ob_hi = vfmaq_f32(vfmaq_f32(vfmaq_f32(v_bias, v_br, r_hi), v_bg, g_hi), v_bb, b_hi);

            let or_lo_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(or_lo, v_zero), v_255), v_half));
            let og_lo_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(og_lo, v_zero), v_255), v_half));
            let ob_lo_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(ob_lo, v_zero), v_255), v_half));

            let or_hi_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(or_hi, v_zero), v_255), v_half));
            let og_hi_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(og_hi, v_zero), v_255), v_half));
            let ob_hi_u = vcvtq_u32_f32(vaddq_f32(vminq_f32(vmaxq_f32(ob_hi, v_zero), v_255), v_half));

            let out_r = vmovn_u16(vcombine_u16(vmovn_u32(or_lo_u), vmovn_u32(or_hi_u)));
            let out_g = vmovn_u16(vcombine_u16(vmovn_u32(og_lo_u), vmovn_u32(og_hi_u)));
            let out_b = vmovn_u16(vcombine_u16(vmovn_u32(ob_lo_u), vmovn_u32(ob_hi_u)));

            vst4_u8(ptr, uint8x8x4_t(out_b, out_g, out_r, alpha_ff));
        }
    }
    recolor_dark_scalar(chunks.into_remainder());
}

#[inline]
fn recolor_sepia_scalar(buf: &mut [u8]) {
    // Multiply onto warm parchment `#F4ECD8` via exact 256-entry LUTs.
    for px in buf.chunks_exact_mut(4) {
        let r = SEPIA_LUT_R[px[0] as usize];
        let g = SEPIA_LUT_G[px[1] as usize];
        let b = SEPIA_LUT_B[px[2] as usize];
        px[0] = b;
        px[1] = g;
        px[2] = r;
        px[3] = 255;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn recolor_sepia_avx2(buf: &mut [u8]) {
    use std::arch::x86_64::*;

    let mut chunks = buf.chunks_exact_mut(32);
    // SAFETY: AVX2 is verified by the caller via `is_x86_feature_detected!("avx2")`.
    // Each `chunk` is an exclusively borrowed 32-byte slice; unaligned 256-bit loads/stores stay in bounds.
    unsafe {
        let shuf = _mm256_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        );
        let mask_00ff = _mm256_set1_epi16(0x00FF);
        let mul_br = _mm256_setr_epi16(
            216, 244, 216, 244, 216, 244, 216, 244,
            216, 244, 216, 244, 216, 244, 216, 244,
        );
        let mul_ga = _mm256_setr_epi16(
            236, 0, 236, 0, 236, 0, 236, 0,
            236, 0, 236, 0, 236, 0, 236, 0,
        );
        let v_127 = _mm256_set1_epi16(127);
        let v_one = _mm256_set1_epi16(1);
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000u32 as i32);

        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr() as *mut __m256i;
            let px = _mm256_loadu_si256(ptr);
            let bgra = _mm256_shuffle_epi8(px, shuf);

            // Exact 0-ULP integer division by 255: for `x = c * num + 127 <= 62347`,
            // `((x + 1 + (x >> 8)) >> 8) == (x / 255)` with max intermediate `62591 <= 65535`.
            let even = _mm256_and_si256(bgra, mask_00ff);
            let odd = _mm256_srli_epi16::<8>(bgra);

            let x_br = _mm256_add_epi16(_mm256_mullo_epi16(even, mul_br), v_127);
            let y_br = _mm256_srli_epi16::<8>(_mm256_add_epi16(
                _mm256_add_epi16(x_br, v_one),
                _mm256_srli_epi16::<8>(x_br),
            ));

            let x_ga = _mm256_add_epi16(_mm256_mullo_epi16(odd, mul_ga), v_127);
            let y_ga = _mm256_srli_epi16::<8>(_mm256_add_epi16(
                _mm256_add_epi16(x_ga, v_one),
                _mm256_srli_epi16::<8>(x_ga),
            ));

            let out = _mm256_or_si256(
                _mm256_or_si256(y_br, _mm256_slli_epi16::<8>(y_ga)),
                alpha_ff,
            );
            _mm256_storeu_si256(ptr, out);
        }
    }
    recolor_sepia_scalar(chunks.into_remainder());
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn recolor_sepia_neon(buf: &mut [u8]) {
    use std::arch::aarch64::*;

    let mut chunks = buf.chunks_exact_mut(32);
    // SAFETY: NEON is mandatory on aarch64. Each `chunk` is an exclusively borrowed 32-byte slice,
    // and `vld4_u8`/`vst4_u8` read/write exactly 32 bytes (8 RGBA pixels).
    unsafe {
        let k_r = vdup_n_u8(244);
        let k_g = vdup_n_u8(236);
        let k_b = vdup_n_u8(216);
        let v_127 = vdupq_n_u16(127);
        let v_one = vdupq_n_u16(1);
        let alpha_ff = vdup_n_u8(255);

        for chunk in &mut chunks {
            let ptr = chunk.as_mut_ptr();
            let px = vld4_u8(ptr);

            let xr = vaddq_u16(vmull_u8(px.0, k_r), v_127);
            let xg = vaddq_u16(vmull_u8(px.1, k_g), v_127);
            let xb = vaddq_u16(vmull_u8(px.2, k_b), v_127);

            let out_r = vshrn_n_u16::<8>(vaddq_u16(vaddq_u16(xr, v_one), vshrq_n_u16::<8>(xr)));
            let out_g = vshrn_n_u16::<8>(vaddq_u16(vaddq_u16(xg, v_one), vshrq_n_u16::<8>(xg)));
            let out_b = vshrn_n_u16::<8>(vaddq_u16(vaddq_u16(xb, v_one), vshrq_n_u16::<8>(xb)));

            vst4_u8(ptr, uint8x8x4_t(out_b, out_g, out_r, alpha_ff));
        }
    }
    recolor_sepia_scalar(chunks.into_remainder());
}

/// Convert opaque RGBA8 bytes into GPUI's native BGRA8 order in place, applying `PageAppearance` recoloring.
///
/// Uses runtime-dispatched AVX2/AVX2+FMA (`x86_64`) or NEON (`aarch64`) kernels for Normal, Sepia,
/// and Dark appearances, with a portable scalar fallback (`wasm32` and older CPUs).
pub fn recolor_rgba_to_bgra(buf: &mut [u8], appearance: PageAppearance) {
    match appearance {
        PageAppearance::Normal => {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: `is_x86_feature_detected!("avx2")` guarantees AVX2 is supported on this CPU.
                unsafe { recolor_normal_avx2(buf) };
                return;
            }
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: NEON is always available on `aarch64`.
                unsafe { recolor_normal_neon(buf) };
            }
            #[cfg(not(target_arch = "aarch64"))]
            for px in buf.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
        }
        PageAppearance::Dark => {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                // SAFETY: `is_x86_feature_detected!` guarantees both AVX2 and FMA are supported.
                unsafe { recolor_dark_avx2_fma(buf) };
                return;
            }
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: NEON is always available on `aarch64`.
                unsafe { recolor_dark_neon(buf) };
            }
            #[cfg(not(target_arch = "aarch64"))]
            recolor_dark_scalar(buf);
        }
        PageAppearance::Sepia => {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: `is_x86_feature_detected!("avx2")` guarantees AVX2 is supported on this CPU.
                unsafe { recolor_sepia_avx2(buf) };
                return;
            }
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: NEON is always available on `aarch64`.
                unsafe { recolor_sepia_neon(buf) };
            }
            #[cfg(not(target_arch = "aarch64"))]
            recolor_sepia_scalar(buf);
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Text extraction (custom hayro Device)
// ------------------------------------------------------------------------------------------------

struct GlyphBox {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    space: bool,
    font: u128,
    adv: f32,
    run: u32,
    vertical: bool,
    style: WordStyle,
    ink: Ink,
}

#[derive(Default)]
struct TextCollector {
    glyphs: Vec<GlyphBox>,
    run: u32,
    /// The style of every font seen.
    styles: HashMap<u128, WordStyle>,
    canvas: Canvas,
}

impl<'a> Device<'a> for TextCollector {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        let see_through =
            props.soft_mask.is_some() || !matches!(props.blend_mode, BlendMode::Normal);
        self.canvas.path(path, props.transform, &props.paint, see_through, mode);
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        self.canvas.push_clip(&clip.path);
    }
    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend: BlendMode,
        _isolated: bool,
        _knockout: bool,
    ) {
        self.canvas.push_group(opacity, mask.is_some(), blend);
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.canvas.picture(props.transform, (image.width(), image.height()));
    }
    fn pop_clip(&mut self) {
        self.canvas.pop_clip();
    }
    fn pop_transparency_group(&mut self) {
        self.canvas.pop_group();
    }

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        self.run += 1;
        let first = self.glyphs.len();
        for glyph in run.glyphs() {
            self.push_glyph(glyph, props.transform * glyph.transform());
        }
        if let Some(at) = self.glyphs.get(first) {
            let middle = Point::new(f64::from(at.x0 + at.x1) / 2.0, f64::from(at.y0 + at.y1) / 2.0);
            let ink = self.canvas.ink(middle, &props.paint, mode);
            for glyph in &mut self.glyphs[first..] {
                glyph.ink = ink;
            }
        }
    }
}

impl TextCollector {
    fn push_glyph(&mut self, glyph: &Glyph<'_>, m: Affine) {
        let mut text = match glyph.as_unicode() {
            Some(BfString::Char(c)) => c.to_string(),
            Some(BfString::String(s)) => s,
            None => return,
        };
        if text.contains('\0') {
            text.retain(|c| c != '\0');
            if text.is_empty() {
                return;
            }
        }

        let (font, raw_adv, style) = match glyph {
            Glyph::Outline(o) => {
                let font = o.identifier().font_key();
                let style = *self.styles.entry(font).or_insert_with(|| {
                    let (bold, italic) = o.style();
                    WordStyle {
                        bold,
                        italic,
                        font: font as u32 | 1,
                        hidden: false,
                    }
                });
                (font, o.advance_width(), style)
            }
            Glyph::Type3(_) => (0, None, WordStyle::default()),
        };
        let adv = raw_adv.filter(|a| *a > 0.0).map(f64::from);
        let adv_em = adv.map_or(0.0, |a| (a / UNITS_PER_EM) as f32);

        let origin = m * Point::new(0.0, 0.0);
        let axis_x = m * Point::new(1.0, 0.0);
        let vertical = (axis_x.y - origin.y).abs() > (axis_x.x - origin.x).abs() * 1.5;

        if text.chars().all(char::is_whitespace) {
            let p = m.translation();
            if p.x.is_finite() && p.y.is_finite() {
                self.glyphs.push(GlyphBox {
                    text: " ".into(),
                    x0: p.x as f32,
                    y0: p.y as f32,
                    x1: p.x as f32,
                    y1: p.y as f32,
                    space: true,
                    font,
                    adv: adv_em,
                    run: self.run,
                    vertical,
                    style,
                    ink: Ink::default(),
                });
            }
            return;
        }

        let (gx0, gx1) = match (adv, glyph) {
            (Some(a), _) => (0.0, a),
            (None, Glyph::Outline(o)) => {
                let b = o.outline().bounding_box();
                (b.x0, b.x1)
            }
            _ => (0.0, UNITS_PER_EM * 0.5),
        };
        let corners = [
            m * Point::new(gx0, -0.2 * UNITS_PER_EM),
            m * Point::new(gx1, -0.2 * UNITS_PER_EM),
            m * Point::new(gx1, 0.8 * UNITS_PER_EM),
            m * Point::new(gx0, 0.8 * UNITS_PER_EM),
        ];
        let r = corners.iter().fold(
            Rect::new(f64::MAX, f64::MAX, f64::MIN, f64::MIN),
            |acc, c| Rect::new(acc.x0.min(c.x), acc.y0.min(c.y), acc.x1.max(c.x), acc.y1.max(c.y)),
        );
        let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return;
        }
        self.glyphs.push(GlyphBox {
            text,
            x0,
            y0,
            x1,
            y1,
            space: false,
            font,
            adv: adv_em,
            run: self.run,
            vertical,
            style,
            ink: Ink::default(),
        });
    }
}

fn median(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

fn font_thresholds(glyphs: &[GlyphBox]) -> HashMap<u128, f32> {
    let mut letters: HashMap<u128, Vec<f32>> = HashMap::new();
    let mut spaces: HashMap<u128, Vec<f32>> = HashMap::new();
    for g in glyphs.iter().filter(|g| g.font != 0 && g.adv > 0.0) {
        (if g.space { &mut spaces } else { &mut letters })
            .entry(g.font)
            .or_default()
            .push(g.adv);
    }
    let mut out = HashMap::new();
    for (font, mut l) in letters {
        let space = spaces
            .get_mut(&font)
            .and_then(|s| median(s))
            .or_else(|| median(&mut l).map(|m| m * 0.55));
        if let Some(sp) = space {
            out.insert(font, (sp * 0.33).clamp(0.05, 0.25));
        }
    }
    out
}

fn unit(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// Where the lines of a page with right-to-left text start among its glyphs.
struct RtlLines {
    starts: Vec<usize>,
    page_rtl: bool,
}

impl rtl::Letter for GlyphBox {
    fn text(&self) -> &str {
        &self.text
    }

    fn x(&self) -> (f32, f32) {
        (self.x0, self.x1)
    }
}

/// Put the glyphs of every line with right-to-left letters from left to right, whichever way they
/// were painted. `None`, with nothing changed, for a page without such letters.
fn put_rtl_lines_from_left(glyphs: &mut Vec<GlyphBox>) -> Option<RtlLines> {
    let (mut rtl, mut ltr) = (0usize, 0usize);
    for g in glyphs.iter_mut() {
        rtl::plain_letters(&mut g.text);
        if rtl::has_rtl(&g.text) {
            rtl += 1;
        } else if g.text.chars().any(char::is_alphabetic) {
            ltr += 1;
        }
    }
    if rtl == 0 {
        return None;
    }
    let mut lines: Vec<Vec<GlyphBox>> = Vec::new();
    let mut prev: Option<(f32, f32)> = None;
    for g in glyphs.drain(..) {
        if !g.space {
            let (cy, h) = ((g.y0 + g.y1) / 2.0, (g.y1 - g.y0).max(0.5));
            let new_line = prev.is_none_or(|(p_cy, p_h)| (cy - p_cy).abs() > h.max(p_h) * 0.6);
            if new_line {
                // Spaces painted before the first letter of a line belong to it.
                let spaces = lines.last_mut().map_or_else(Vec::new, |line| {
                    let letters = line.iter().rposition(|s| !s.space).map_or(0, |i| i + 1);
                    let own = line[letters..].iter().position(|s| (g.y0..=g.y1).contains(&s.y0));
                    own.map_or_else(Vec::new, |own| line.split_off(letters + own))
                });
                lines.push(spaces);
            }
            prev = Some((cy, h));
        }
        match lines.last_mut() {
            Some(line) => line.push(g),
            None => lines.push(vec![g]),
        }
    }
    let mut starts = Vec::with_capacity(lines.len());
    for mut line in lines {
        if line.iter().any(|g| !g.vertical && rtl::has_rtl(&g.text)) {
            rtl::letters_from_left(&mut line);
        }
        let first = line.iter().position(|g| !g.space).unwrap_or(0);
        starts.push(glyphs.len() + first);
        glyphs.append(&mut line);
    }
    Some(RtlLines {
        starts,
        page_rtl: rtl > ltr,
    })
}

fn extract_page_words<'a>(
    page: &hayro::hayro_syntax::page::Page<'a>,
    cache: &InterpreterCache<'a>,
) -> (Vec<TextWord>, Rules) {
    let (pw, ph) = page.render_dimensions();
    if pw <= 0.0 || ph <= 0.0 {
        return Default::default();
    }
    let initial = page.initial_transform(true).to_kurbo();
    let mut ctx = InterpretContext::new(
        initial,
        Rect::new(0.0, 0.0, pw as f64, ph as f64),
        cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut col = TextCollector::default();
    interpret_page(page, &mut ctx, &mut col);

    let rtl_lines = put_rtl_lines_from_left(&mut col.glyphs);

    const DEFAULT_THR: f32 = 0.12;
    let thr = font_thresholds(&col.glyphs);
    let mut run_gaps: HashMap<u32, Vec<f32>> = HashMap::new();
    {
        let mut prev: Option<&GlyphBox> = None;
        for g in &col.glyphs {
            if g.space {
                prev = None;
                continue;
            }
            if let Some(p) = prev.filter(|p| p.run == g.run) {
                let lh = (g.y1 - g.y0).max(p.y1 - p.y0).max(0.5);
                if ((g.y0 + g.y1) / 2.0 - (p.y0 + p.y1) / 2.0).abs() <= lh * 0.6 && g.x0 >= p.x0 {
                    run_gaps.entry(g.run).or_default().push((g.x0 - p.x1) / lh);
                }
            }
            prev = Some(g);
        }
    }
    let tracking: HashMap<u32, f32> = run_gaps
        .into_iter()
        .filter_map(|(r, mut v)| (v.len() >= 4).then(|| median(&mut v).map(|m| (r, m))).flatten())
        .collect();

    struct RawWord {
        text: String,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        line: u32,
        vertical: bool,
        style: WordStyle,
        /// Its letters in `col.glyphs`.
        glyphs: Range<usize>,
    }

    let mut raw_words: Vec<RawWord> = Vec::new();
    let mut cur: Option<RawWord> = None;
    let mut prev: Option<(f32, f32, f32, f32, bool)> = None;
    let mut line = 0u32;

    for (i, g) in col.glyphs.iter().enumerate() {
        if g.space {
            if let Some(w) = cur.take() {
                raw_words.push(w);
            }
            continue;
        }
        let h = (g.y1 - g.y0).max(0.5);
        let mut brk = false;
        if let Some((px0, py0, px1, py1, p_vert)) = prev {
            let ph_ = (py1 - py0).max(0.5);
            let lh = h.max(ph_);
            let cy_diff = ((g.y0 + g.y1) / 2.0 - (py0 + py1) / 2.0).abs();
            let new_line = match &rtl_lines {
                Some(lines) => lines.starts.binary_search(&i).is_ok(),
                None => cy_diff > lh * 0.6,
            };
            let gap = g.x0 - px1;
            let base = thr.get(&g.font).copied().unwrap_or(DEFAULT_THR);
            let track = tracking
                .get(&g.run)
                .copied()
                .filter(|t| *t > base * 0.6)
                .unwrap_or(0.0);
            let size_jump = h < ph_ * 0.78 || ph_ < h * 0.78;
            let script_shift = size_jump && (cy_diff >= lh * 0.18 || (py1 - g.y1).abs() >= lh * 0.22);
            if new_line {
                line += 1;
                brk = true;
            } else if g.vertical != p_vert
                || script_shift
                || gap > lh * (base + track)
                || g.x0 < px0 - lh * 0.1
            {
                brk = true;
            }
        }
        if brk {
            if let Some(w) = cur.take() {
                raw_words.push(w);
            }
        }
        match cur.as_mut() {
            Some(w) => {
                w.text.push_str(&g.text);
                w.x0 = w.x0.min(g.x0);
                w.y0 = w.y0.min(g.y0);
                w.x1 = w.x1.max(g.x1);
                w.y1 = w.y1.max(g.y1);
                w.style.bold &= g.style.bold;
                w.style.italic &= g.style.italic;
                if w.style.font != g.style.font {
                    w.style.font = 0;
                }
                w.glyphs.end = i + 1;
            }
            None => {
                cur = Some(RawWord {
                    text: g.text.clone(),
                    x0: g.x0,
                    y0: g.y0,
                    x1: g.x1,
                    y1: g.y1,
                    line,
                    vertical: g.vertical,
                    style: g.style,
                    glyphs: i..i + 1,
                })
            }
        }
        prev = Some((g.x0, g.y0, g.x1, g.y1, g.vertical));
    }
    if let Some(w) = cur.take() {
        raw_words.push(w);
    }

    let placed: Vec<Placed> = (raw_words.iter())
        .map(|w| {
            let first = &col.glyphs[w.glyphs.start];
            Placed {
                rect: Rect::new(w.x0.into(), w.y0.into(), w.x1.into(), w.y1.into()),
                text: &w.text,
                height: match (first.font, w.vertical) {
                    (0, _) => None,
                    (_, true) => Some(first.x1 - first.x0),
                    (_, false) => Some(first.y1 - first.y0),
                },
                ink: first.ink,
            }
        })
        .collect();
    let hidden = hidden_words(&col.canvas, &placed, (pw.into(), ph.into()));
    for (w, hidden) in raw_words.iter_mut().zip(hidden) {
        w.style.hidden = hidden;
    }

    if let Some(RtlLines { page_rtl, .. }) = rtl_lines {
        let letters = |w: &RawWord| -> Vec<&str> {
            col.glyphs[w.glyphs.clone()].iter().map(|g| g.text.as_str()).collect()
        };
        let lines = || raw_words.chunk_by(|a, b| a.line == b.line);
        let is_rtl_line = |words: &[RawWord]| {
            !words[0].vertical
                && words.iter().any(|w| rtl::has_rtl(&w.text))
                && (page_rtl || rtl::mostly_rtl(words.iter().map(|w| w.text.as_str())))
        };
        let vote: i32 = lines()
            .filter(|words| is_rtl_line(words))
            .flatten()
            .map(|w| rtl::bracket_vote(&letters(w)))
            .sum();
        let texts: Vec<Option<String>> = lines()
            .flat_map(|words| {
                let rtl_line = is_rtl_line(words);
                words.iter().map(move |w| (rtl_line, w))
            })
            .map(|(rtl_line, w)| {
                (rtl_line || rtl::has_rtl(&w.text))
                    .then(|| rtl::word_in_rtl_line(&letters(w), vote >= 0))
            })
            .collect();
        for (w, text) in raw_words.iter_mut().zip(texts) {
            if let Some(text) = text {
                w.text = text;
            }
        }
        for words in raw_words.chunk_by_mut(|a, b| a.line == b.line) {
            if !words[0].vertical {
                rtl::logical_order(words, page_rtl, |w| rtl::Piece {
                    text: &w.text,
                    x0: w.x0,
                    x1: w.x1,
                    h: w.y1 - w.y0,
                });
            }
        }
    }

    let words = raw_words
        .into_iter()
        .map(|w| TextWord {
            text: w.text,
            x: unit(w.x0 / pw),
            y: unit(w.y0 / ph),
            w: unit((w.x1 - w.x0) / pw),
            h: unit((w.y1 - w.y0) / ph),
            line: w.line,
            vertical: w.vertical,
            style: w.style,
        })
        .collect();
    (words, col.canvas.rules())
}

fn words_to_plain_text(words: &[TextWord]) -> String {
    let mut out = String::new();
    let mut last_line: Option<u32> = None;
    for w in words {
        if let Some(prev) = last_line {
            if prev != w.line {
                out.push('\n');
            } else if crate::spacing::has_space_between(&out, &w.text) {
                out.push(' ');
            }
        }
        out.push_str(&w.text);
        last_line = Some(w.line);
    }
    out
}

/// Fallback plain-text extraction directly from an already-unlocked `hayro_syntax::Pdf` when
/// per-page word extraction produced no text (used for password-protected PDFs where `zn-pdf`
/// cannot decrypt raw bytes, or when text begins after the initial 120-page scan window).
fn extract_fallback_text_from_pdf(pdf: &Pdf, max_pages: usize, max_chars: usize) -> String {
    if max_pages == 0 || max_chars == 0 {
        return String::new();
    }
    let pages = pdf.pages();
    let start_page = if pages.len() > 120 { 120 } else { 0 };
    let mut out = String::new();
    let mut char_count = 0usize;

    for page in pages.iter().skip(start_page).take(max_pages) {
        let page_text = catch_unwind(AssertUnwindSafe(|| {
            let cache = InterpreterCache::new();
            let (words, _) = extract_page_words(page, &cache);
            let text = words_to_plain_text(&words);
            if !text.trim().is_empty() {
                return text;
            }
            let (pw, ph) = page.render_dimensions();
            if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
                return String::new();
            }
            let initial = page.initial_transform(true).to_kurbo();
            let mut ctx = InterpretContext::new(
                initial,
                Rect::new(0.0, 0.0, pw as f64, ph as f64),
                &cache,
                page.xref(),
                InterpreterSettings::default(),
            );
            let mut col = TextCollector::default();
            interpret_page(page, &mut ctx, &mut col);
            col.glyphs.into_iter().map(|g| g.text).collect::<String>()
        }))
        .unwrap_or_default();

        let trimmed = page_text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            char_count += 1;
        }
        for ch in trimmed.chars() {
            if char_count >= max_chars {
                return out;
            }
            out.push(ch);
            char_count += 1;
        }
    }
    out
}

fn build_paragraphs_from_words(words: &[TextWord]) -> (Option<String>, Vec<String>) {
    struct LineRow {
        text: String,
        y: f32,
        h: f32,
    }

    let mut lines: Vec<LineRow> = Vec::new();
    for w in words {
        if let Some(last) = lines.last_mut() {
            if (w.y - last.y).abs() <= last.h.max(w.h) * 0.65 {
                last.text.push(' ');
                last.text.push_str(&w.text);
                last.h = last.h.max(w.h);
                continue;
            }
        }
        lines.push(LineRow {
            text: w.text.clone(),
            y: w.y,
            h: w.h.max(0.01),
        });
    }

    if lines.is_empty() {
        return (None, Vec::new());
    }

    let mut heights: Vec<f32> = lines.iter().map(|l| l.h).collect();
    let body_h = median(&mut heights).unwrap_or(0.015).max(0.008);

    let mut heading: Option<String> = None;
    let mut start_idx = 0usize;
    if let Some(first) = lines.first() {
        if first.h > body_h * 1.18 && first.text.len() <= 120 {
            heading = Some(first.text.clone());
            start_idx = 1;
        }
    }

    let mut paragraphs = Vec::new();
    let mut cur = String::new();
    let mut prev_bottom = 0.0f32;

    for (idx, line) in lines.iter().enumerate().skip(start_idx) {
        let gap = if idx > start_idx {
            line.y - prev_bottom
        } else {
            0.0
        };
        let is_new_para = !cur.is_empty() && (gap > body_h * 1.15 || line.h > body_h * 1.18);
        if is_new_para {
            paragraphs.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            if cur.ends_with('-') && !cur.ends_with("--") {
                cur.pop();
            } else {
                cur.push(' ');
            }
        }
        cur.push_str(line.text.trim());
        prev_bottom = line.y + line.h;
    }
    if !cur.trim().is_empty() {
        paragraphs.push(cur);
    }

    (heading, paragraphs)
}

// ------------------------------------------------------------------------------------------------
// PDF outline extraction (hayro_syntax)
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct PdfDest {
    page: usize,
    y: Option<f32>,
}

struct OutlineWalker<'a> {
    pdf: &'a Pdf,
    page_ids: HashMap<ObjectIdentifier, usize>,
    named: Option<HashMap<Vec<u8>, PdfDest>>,
}

impl<'a> OutlineWalker<'a> {
    fn new(pdf: &'a Pdf) -> Self {
        let mut page_ids = HashMap::new();
        for (i, p) in pdf.pages().iter().enumerate() {
            if let Some(id) = p.raw().obj_id() {
                page_ids.insert(id, i);
            }
        }
        Self {
            pdf,
            page_ids,
            named: None,
        }
    }

    fn resolve(&self, m: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
        match m {
            MaybeRef::Ref(r) => self.pdf.xref().get::<Object>(r.into()),
            MaybeRef::NotRef(o) => Some(o),
        }
    }

    fn norm_y(&self, page: usize, x: f32, y: f32) -> Option<f32> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let pages = self.pdf.pages();
        let p = pages.get(page)?;
        let (_, ph) = p.render_dimensions();
        if ph <= 0.0 {
            return None;
        }
        let pt = p.initial_transform(true).to_kurbo() * Point::new(x as f64, y as f64);
        Some(((pt.y as f32) / ph).clamp(0.0, 1.0))
    }

    fn dest_from_array(&self, arr: &Array<'a>) -> Option<PdfDest> {
        let mut it = arr.raw_iter();
        let page = match it.next()? {
            MaybeRef::Ref(r) => {
                let id: ObjectIdentifier = r.into();
                *self.page_ids.get(&id)?
            }
            MaybeRef::NotRef(Object::Number(n)) => {
                let f = n.as_f32();
                if !f.is_finite() || f < 0.0 || f.fract() != 0.0 {
                    return None;
                }
                let idx = f as usize;
                if idx >= self.pdf.pages().len() {
                    return None;
                }
                idx
            }
            _ => return None,
        };
        let kind = match it.next().and_then(|m| self.resolve(m)) {
            Some(Object::Name(n)) => n.as_str().to_owned(),
            _ => String::new(),
        };
        let num = |m: Option<MaybeRef<Object<'a>>>| match m.and_then(|o| self.resolve(o)) {
            Some(Object::Number(n)) => Some(n.as_f32()),
            _ => None,
        };
        let (left, top) = match kind.as_str() {
            "XYZ" => {
                let l = num(it.next());
                (l, num(it.next()))
            }
            "FitH" | "FitBH" => (None, num(it.next())),
            "FitR" => {
                let l = num(it.next());
                let _b = it.next();
                let _r = it.next();
                (l, num(it.next()))
            }
            _ => (None, None),
        };
        let y = top.and_then(|t| self.norm_y(page, left.unwrap_or(0.0), t));
        Some(PdfDest { page, y })
    }

    fn dest_from_obj(&self, o: Object<'a>) -> Option<PdfDest> {
        match o {
            Object::Array(a) => self.dest_from_array(&a),
            Object::Dict(d) => d.get::<Array>("D").and_then(|a| self.dest_from_array(&a)),
            _ => None,
        }
    }

    fn named(&mut self) -> &HashMap<Vec<u8>, PdfDest> {
        if self.named.is_none() {
            let mut map = HashMap::new();
            let xref = self.pdf.xref();
            if let Some(cat) = xref.get::<Dict>(xref.root_id()) {
                if let Some(d) = cat.get::<Dict>("Dests") {
                    for (k, v) in d.entries() {
                        if map.len() >= MAX_NAMED_DESTS {
                            break;
                        }
                        if let Some(dest) = self.resolve(v).and_then(|o| self.dest_from_obj(o)) {
                            map.insert(k.as_str().as_bytes().to_vec(), dest);
                        }
                    }
                }
                if let Some(root) = cat.get::<Dict>("Names").and_then(|n| n.get::<Dict>("Dests")) {
                    let mut seen = HashSet::new();
                    self.walk_name_tree(&root, 0, &mut map, &mut seen);
                }
            }
            self.named = Some(map);
        }
        self.named.as_ref().unwrap()
    }

    fn walk_name_tree(
        &self,
        node: &Dict<'a>,
        depth: usize,
        map: &mut HashMap<Vec<u8>, PdfDest>,
        seen: &mut HashSet<usize>,
    ) {
        if depth > 16 || map.len() >= MAX_NAMED_DESTS || !seen.insert(node.data().as_ptr() as usize)
        {
            return;
        }
        if let Some(arr) = node.get::<Array>("Names") {
            let mut it = arr.raw_iter();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                let key = match self.resolve(k) {
                    Some(Object::String(s)) => s.as_bytes().to_vec(),
                    Some(Object::Name(n)) => n.as_str().as_bytes().to_vec(),
                    _ => continue,
                };
                if let Some(dest) = self.resolve(v).and_then(|o| self.dest_from_obj(o)) {
                    map.insert(key, dest);
                }
            }
        }
        if let Some(kids) = node.get::<Array>("Kids") {
            for kid in kids.iter::<Dict>() {
                self.walk_name_tree(&kid, depth + 1, map, seen);
            }
        }
    }

    fn dest_of(&mut self, holder: &Dict<'a>) -> Option<PdfDest> {
        if let Some(a) = holder.get::<Array>("Dest") {
            return self.dest_from_array(&a);
        }
        if let Some(d) = holder.get::<Dict>("Dest") {
            return self.dest_from_obj(Object::Dict(d));
        }
        if let Some(n) = holder.get::<Name>("Dest") {
            return self.named().get(n.as_str().as_bytes()).copied();
        }
        if let Some(s) = holder.get::<PdfString>("Dest") {
            return self.named().get(s.as_bytes()).copied();
        }
        let action = holder.get::<Dict>("A")?;
        if action.get::<Name>("S")?.as_str() != "GoTo" {
            return None;
        }
        if let Some(a) = action.get::<Array>("D") {
            return self.dest_from_array(&a);
        }
        if let Some(d) = action.get::<Dict>("D") {
            return self.dest_from_obj(Object::Dict(d));
        }
        if let Some(n) = action.get::<Name>("D") {
            return self.named().get(n.as_str().as_bytes()).copied();
        }
        let s = action.get::<PdfString>("D")?;
        self.named().get(s.as_bytes()).copied()
    }

    fn walk(
        &mut self,
        start: ObjRef,
        level: usize,
        visited: &mut HashSet<ObjRef>,
        out: &mut Vec<OutlineEntry>,
    ) {
        if level > MAX_OUTLINE_DEPTH {
            return;
        }
        let xref = self.pdf.xref();
        let mut cur = Some(start);
        while let Some(r) = cur {
            if out.len() >= MAX_OUTLINE_ITEMS || !visited.insert(r) {
                return;
            }
            let Some(item) = xref.get::<Dict>(r.into()) else {
                return;
            };
            if let Some(title) = item.get::<PdfString>("Title") {
                let decoded = decode_pdf_string(title.as_bytes());
                if !decoded.is_empty() {
                    if let Some(dest) = self.dest_of(&item) {
                        out.push(OutlineEntry {
                            title: decoded,
                            level,
                            page: dest.page,
                            y_frac: dest.y,
                        });
                    }
                }
            }
            if let Some(child) = item.get_ref("First") {
                self.walk(child, level + 1, visited, out);
            }
            cur = item.get_ref("Next");
        }
    }
}

fn decode_pdf_text_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    decode_pdf_text_bytes(bytes).trim().to_owned()
}

fn extract_outline(pdf: &Pdf) -> Vec<OutlineEntry> {
    let mut out = Vec::new();
    let xref = pdf.xref();
    let first = xref
        .get::<Dict>(xref.root_id())
        .and_then(|c| c.get::<Dict>("Outlines"))
        .and_then(|o| o.get_ref("First"));
    if let Some(first) = first {
        let mut walker = OutlineWalker::new(pdf);
        let mut visited = HashSet::new();
        walker.walk(first, 0, &mut visited, &mut out);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageLabelStyle {
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
    None,
}

#[derive(Clone, Debug)]
struct PageLabelRange {
    start_page: usize,
    style: PageLabelStyle,
    prefix: String,
    start: u32,
}

fn decode_pdf_label_prefix(bytes: &[u8]) -> String {
    decode_pdf_text_bytes(bytes)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PAGE_LABEL_PREFIX_CHARS)
        .collect()
}

fn format_roman(mut n: u32, uppercase: bool) -> String {
    if n == 0 || n > 3999 {
        return n.to_string();
    }
    const NUMERALS: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in NUMERALS {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if uppercase {
        out
    } else {
        out.to_ascii_lowercase()
    }
}

fn format_alpha(n: u32, uppercase: bool) -> String {
    if n == 0 {
        return String::new();
    }
    // ISO 32000-1 §12.4.2: A..Z for 1..26, AA..ZZ for 27..52, AAA..ZZZ for 53..78, etc.
    let letter_idx = ((n - 1) % 26) as u8;
    let repeat = (((n - 1) / 26) + 1) as usize;
    if repeat > 16 {
        return n.to_string();
    }
    let ch = (if uppercase { b'A' } else { b'a' } + letter_idx) as char;
    std::iter::repeat_n(ch, repeat).collect()
}

fn format_page_label(range: &PageLabelRange, num: u32) -> String {
    let mut out = range.prefix.clone();
    match range.style {
        PageLabelStyle::Decimal => out.push_str(&num.to_string()),
        PageLabelStyle::UpperRoman => out.push_str(&format_roman(num, true)),
        PageLabelStyle::LowerRoman => out.push_str(&format_roman(num, false)),
        PageLabelStyle::UpperAlpha => out.push_str(&format_alpha(num, true)),
        PageLabelStyle::LowerAlpha => out.push_str(&format_alpha(num, false)),
        PageLabelStyle::None => {}
    }
    out.trim().to_owned()
}

fn walk_page_label_tree<'a>(
    pdf: &'a Pdf,
    node: &Dict<'a>,
    depth: usize,
    out: &mut Vec<PageLabelRange>,
    seen: &mut HashSet<usize>,
    scanned: &mut usize,
) {
    if depth > 16
        || out.len() >= MAX_PAGE_LABEL_RANGES
        || seen.len() >= MAX_PAGE_LABEL_NODES
        || *scanned >= MAX_PAGE_LABEL_SCANNED
        || !seen.insert(node.data().as_ptr() as usize)
    {
        return;
    }
    let xref = pdf.xref();
    if let Some(nums) = node.get::<Array>("Nums") {
        let mut it = nums.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            *scanned += 1;
            if *scanned > MAX_PAGE_LABEL_SCANNED || out.len() >= MAX_PAGE_LABEL_RANGES {
                break;
            }
            let key_obj = match k {
                MaybeRef::Ref(r) => xref.get::<Object>(r.into()),
                MaybeRef::NotRef(o) => Some(o),
            };
            let Some(Object::Number(n)) = key_obj else {
                continue;
            };
            let start_i64 = n.as_i64();
            if start_i64 < 0 {
                continue;
            }
            let Ok(start_page) = usize::try_from(start_i64) else {
                continue;
            };
            let dict = match v {
                MaybeRef::Ref(r) => xref.get::<Dict>(r.into()),
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                MaybeRef::NotRef(_) => None,
            };
            let Some(dict) = dict else {
                continue;
            };
            let style_name = dict.get::<Name>("S");
            let style = match style_name.as_ref().map(|n| n.as_str()) {
                Some("D") => PageLabelStyle::Decimal,
                Some("R") => PageLabelStyle::UpperRoman,
                Some("r") => PageLabelStyle::LowerRoman,
                Some("A") => PageLabelStyle::UpperAlpha,
                Some("a") => PageLabelStyle::LowerAlpha,
                _ => PageLabelStyle::None,
            };
            let prefix = dict
                .get::<PdfString>("P")
                .map(|s| decode_pdf_label_prefix(s.as_bytes()))
                .unwrap_or_default();
            let start = dict
                .get::<i64>("St")
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v >= 1)
                .unwrap_or(1);
            out.push(PageLabelRange {
                start_page,
                style,
                prefix,
                start,
            });
        }
    }
    if let Some(kids) = node.get::<Array>("Kids") {
        for raw_kid in kids.raw_iter() {
            *scanned += 1;
            if *scanned > MAX_PAGE_LABEL_SCANNED
                || out.len() >= MAX_PAGE_LABEL_RANGES
                || seen.len() >= MAX_PAGE_LABEL_NODES
            {
                break;
            }
            let kid = match raw_kid {
                MaybeRef::Ref(r) => xref.get::<Dict>(r.into()),
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                MaybeRef::NotRef(_) => None,
            };
            if let Some(kid) = kid {
                walk_page_label_tree(pdf, &kid, depth + 1, out, seen, scanned);
            }
        }
    }
}

/// Extract per-page printed labels from the PDF catalog's `/PageLabels` number tree
/// (ISO 32000-1 §12.4.2). Returns an empty `Vec` when the PDF defines no `/PageLabels`.
fn extract_page_labels(pdf: &Pdf, page_count: usize) -> Vec<Option<String>> {
    if page_count == 0 {
        return Vec::new();
    }
    let xref = pdf.xref();
    let Some(tree) = xref
        .get::<Dict>(xref.root_id())
        .and_then(|cat| cat.get::<Dict>("PageLabels"))
    else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    let mut seen = HashSet::new();
    let mut scanned = 0usize;
    walk_page_label_tree(pdf, &tree, 0, &mut ranges, &mut seen, &mut scanned);
    if ranges.is_empty() {
        return Vec::new();
    }
    ranges.sort_by_key(|r| r.start_page);
    // Keep the last dictionary when a malformed PDF repeats a starting page key.
    let mut deduped: Vec<PageLabelRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = deduped.last_mut()
            && last.start_page == range.start_page
        {
            *last = range;
        } else {
            deduped.push(range);
        }
    }

    let mut labels = vec![None; page_count];
    let mut r_idx = 0usize;
    let mut any_label = false;
    for (page, slot) in labels.iter_mut().enumerate() {
        while r_idx + 1 < deduped.len() && deduped[r_idx + 1].start_page <= page {
            r_idx += 1;
        }
        let range = &deduped[r_idx];
        if range.start_page <= page {
            let offset = (page - range.start_page).min(u32::MAX as usize) as u32;
            let num = range.start.saturating_add(offset);
            let formatted = format_page_label(range, num);
            if !formatted.is_empty() {
                *slot = Some(formatted);
                any_label = true;
            }
        }
    }
    if any_label { labels } else { Vec::new() }
}

fn fallback_outline(page_count: usize, title: &str) -> Vec<OutlineEntry> {
    let mut out = Vec::with_capacity(page_count.min(40));
    for i in 0..page_count.min(40) {
        let label = if i == 0 && !title.trim().is_empty() {
            title.trim().to_owned()
        } else {
            format!("Page {}", i + 1)
        };
        out.push(OutlineEntry {
            title: label,
            level: 0,
            page: i,
            y_frac: Some(0.0),
        });
    }
    out
}

/// Compute the vertical scroll offset (px, >= 0) that places a PDF page destination at the
/// top of the viewport (respecting the canvas's top padding `canvas_pad_y`).
pub fn pdf_scroll_offset_for_destination(
    row_top: f32,
    page_disp_h: f32,
    y_frac: Option<f32>,
    canvas_pad_y: f32,
) -> f32 {
    let frac = y_frac
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let extra_y = page_disp_h.max(0.0) * frac;
    (row_top - canvas_pad_y + extra_y).max(0.0)
}

// ------------------------------------------------------------------------------------------------
// Page coordinates and the annotations embedded in the PDF
// ------------------------------------------------------------------------------------------------

/// A page's size as shown, in points.
fn shown_dims(page: &hayro::hayro_syntax::page::Page<'_>) -> (f32, f32) {
    let (w, h) = page.render_dimensions();
    (
        if w.is_finite() && w > 1.0 { w } else { 612.0 },
        if h.is_finite() && h > 1.0 { h } else { 792.0 },
    )
}

fn page_spaces_of(pdf: &Pdf) -> Vec<PageSpace> {
    pdf.pages()
        .iter()
        .map(|page| {
            let (width, height) = shown_dims(page);
            PageSpace::new(page.initial_transform(true).to_kurbo(), width, height)
        })
        .collect()
}

/// The page mapping of a PDF that is not open in the reader, `None` when it cannot be parsed.
pub(crate) fn page_spaces_from_bytes(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
) -> Option<Vec<PageSpace>> {
    catch_unwind(AssertUnwindSafe(|| {
        parse_pdf(Arc::clone(bytes), password)
            .ok()
            .map(|pdf| page_spaces_of(&pdf))
    }))
    .ok()
    .flatten()
}

/// The annotations the PDF file carries, as rows in the library's format; `None` when the file
/// cannot be read for them.
fn embedded_annotation_rows(
    bytes: &[u8],
    spaces: &[PageSpace],
    page_words: &[Vec<TextWord>],
) -> Option<Vec<serde_json::Value>> {
    let annotations = catch_unwind(AssertUnwindSafe(|| zn_pdf_annot::read_pdf_annotations(bytes)))
        .ok()?
        .ok()?;
    Some(
        annotations
            .into_iter()
            .filter_map(|ann| embedded_annotation_row(ann, spaces, page_words))
            .collect(),
    )
}

fn embedded_annotation_row(
    ann: PdfAnnotation,
    spaces: &[PageSpace],
    page_words: &[Vec<TextWord>],
) -> Option<serde_json::Value> {
    let has_text = ann.text.as_deref().is_some_and(|t| !t.trim().is_empty());
    let page_index = ann.position.page_index;
    let mut row = serde_json::to_value(ann).ok()?;
    let object = row.as_object_mut()?;
    object.remove("transferable");
    // A change made in the reader is stamped with its own time.
    object.remove("dateModified");
    if !has_text {
        object.remove("text");
        // Quote the words under the annotation.
        let shown = annotation_model::from_storage(&row, spaces)?;
        let words: Vec<&str> = page_words
            .get(page_index)
            .into_iter()
            .flatten()
            .filter(|w| {
                let cx = w.x + w.w * 0.5;
                let cy = w.y + w.h * 0.5;
                shown
                    .rects
                    .iter()
                    .any(|r| cx >= r.x && cx <= r.x + r.w && cy >= r.y && cy <= r.y + r.h)
            })
            .map(|w| w.text.as_str())
            .collect();
        if !words.is_empty() {
            row["text"] = serde_json::Value::String(words.join(" "));
        }
    }
    Some(row)
}

// ------------------------------------------------------------------------------------------------
// Synthetic multi-page demo PDF generator (spec-valid PDF-1.4 with standard-14 fonts)
// ------------------------------------------------------------------------------------------------

fn pdf_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() && (c as u32) >= 32 => out.push(c),
            '—' | '–' => out.push('-'),
            '’' | '‘' => out.push('\''),
            '“' | '”' => out.push('"'),
            '…' => out.push_str("..."),
            _ => out.push(' '),
        }
    }
    out
}

fn wrap_demo_lines(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + word.len() > max_chars {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn build_synthetic_demo_pdf(title: &str) -> Vec<u8> {
    let title_lines = wrap_demo_lines(title, 44);
    let mut page1 = String::new();
    page1.push_str("0.15 0.14 0.12 rg\n");
    page1.push_str("BT /F2 9 Tf 72 742 Td (CONSENSUS GUIDELINES  |  HEPATOBILIARY & TRANSPLANT SURGERY) Tj ET\n");
    page1.push_str("0.85 0.84 0.80 RG 0.7 w 72 732 m 540 732 l S\n");
    let mut y = 696.0f32;
    for line in title_lines.iter().take(3) {
        page1.push_str(&format!(
            "BT /F2 18 Tf 72 {y:.1} Td ({}) Tj ET\n",
            pdf_escape(line)
        ));
        y -= 24.0;
    }
    y -= 6.0;
    page1.push_str(&format!(
        "0.42 0.40 0.37 rg BT /F1 10.5 Tf 72 {y:.1} Td (Jane Smith, MD; Alan B. Jones, PhD; Hannah Lindqvist, MD  -  ERAS Working Group) Tj ET\n"
    ));
    y -= 28.0;
    page1.push_str(&format!(
        "0.15 0.14 0.12 rg BT /F2 12 Tf 72 {y:.1} Td (1. Abstract & Clinical Rationale) Tj ET\n"
    ));
    y -= 19.0;
    let p1_paras = [
        "Standardised enhanced recovery after surgery protocols reduce postoperative morbidity and shorten hospital length of stay across major hepatic resection and orthotopic liver transplantation.",
        "As shown in Figure 1, multidisciplinary perioperative care coordinates prehabilitation, goal-directed fluid management, and early mobilization across four sequential stages [1, 2]. This updated consensus statement synthesizes randomized trial evidence and prospective multicentre registry data to establish practical recommendations for hepatobiliary surgical units.",
        "Structured clinical pathways pair standardized preoperative risk assessment with opioid-sparing analgesia, early enteral nutrition, and audit-driven adherence monitoring across participating transplant centres [1].",
    ];
    for para in p1_paras {
        for line in wrap_demo_lines(para, 76) {
            page1.push_str(&format!(
                "BT /F3 11 Tf 72 {y:.1} Td ({}) Tj ET\n",
                pdf_escape(&line)
            ));
            y -= 16.0;
        }
        y -= 9.5;
    }
    y -= 8.0;
    page1.push_str(&format!(
        "BT /F2 12 Tf 72 {y:.1} Td (1.1 Preoperative Optimization & Stratification) Tj ET\n"
    ));
    y -= 19.0;
    let p1_sub = "Preoperative imaging, nutritional screening, and cardiopulmonary functional assessment identify high-risk surgical candidates before admission [2]. Automated cross-sectional volumetry and standardized frailty scoring help teams calibrate perioperative support, while Table 1 compares clinical outcomes under enhanced recovery protocols versus conventional care.";
    for line in wrap_demo_lines(p1_sub, 76) {
        page1.push_str(&format!(
            "BT /F3 11 Tf 72 {y:.1} Td ({}) Tj ET\n",
            pdf_escape(&line)
        ));
        y -= 16.0;
    }
    page1.push_str("0.50 0.48 0.45 rg BT /F1 9 Tf 294 36 Td (1) Tj ET\n");

    let mut page2 = String::new();
    page2.push_str("0.15 0.14 0.12 rg\n");
    page2.push_str("BT /F2 13 Tf 72 728 Td (2. Perioperative Care Pathway & Outcomes) Tj ET\n");
    let mut y2 = 704.0f32;
    let p2_paras = [
        "Intraoperative management prioritizes low central venous pressure during parenchymal transection, active normothermia, and balanced crystalloid replacement to limit blood loss and protect hepatic graft perfusion [2]. Short-acting anesthetic agents support early extubation in selected recipients.",
        "Hierarchical Bayesian synthesis of multicentre cohort data confirms consistent reductions in pulmonary and infectious complications across open and minimally invasive resections [3]. Compliance above seventy percent with core pathway elements correlates closely with earlier functional recovery.",
    ];
    for para in p2_paras {
        for line in wrap_demo_lines(para, 78) {
            page2.push_str(&format!(
                "BT /F3 10.5 Tf 72 {y2:.1} Td ({}) Tj ET\n",
                pdf_escape(&line)
            ));
            y2 -= 15.0;
        }
        y2 -= 10.0;
    }
    // Vector Figure 1: Multidisciplinary Enhanced Recovery Perioperative Pathway diagram.
    page2.push_str("0.95 0.97 0.99 rg 72 476 468 92 re f\n");
    page2.push_str("0.17 0.37 0.66 RG 1.0 w 72 476 468 92 re S\n");
    // Pathway stage boxes (4 boxes connected by arrows).
    page2.push_str("0.99 0.97 0.92 rg 84 508 94 44 re f 0.72 0.42 0.08 RG 0.8 w 84 508 94 44 re S\n");
    page2.push_str("0.20 0.18 0.15 rg BT /F2 9 Tf 93 533 Td (Prehabilitation) Tj ET\n");
    page2.push_str("0.42 0.40 0.37 rg BT /F1 8 Tf 97 518 Td (Nutrition & Risk) Tj ET\n");
    page2.push_str("0.17 0.37 0.66 RG 1.1 w 178 530 m 192 530 l S 188 533 m 192 530 l 188 527 l S\n");

    page2.push_str("0.91 0.95 1.00 rg 194 508 106 44 re f 0.17 0.37 0.66 RG 0.8 w 194 508 106 44 re S\n");
    page2.push_str("0.12 0.25 0.48 rg BT /F2 9 Tf 208 533 Td (Intraoperative) Tj ET\n");
    page2.push_str("0.28 0.36 0.48 rg BT /F1 8 Tf 211 518 Td (Fluid & Warmth) Tj ET\n");
    page2.push_str("0.17 0.37 0.66 RG 1.1 w 300 530 m 314 530 l S 310 533 m 314 530 l 310 527 l S\n");

    page2.push_str("0.91 0.98 0.95 rg 316 508 104 44 re f 0.12 0.48 0.38 RG 0.8 w 316 508 104 44 re S\n");
    page2.push_str("0.10 0.38 0.30 rg BT /F2 9 Tf 327 533 Td (Early Recovery) Tj ET\n");
    page2.push_str("0.24 0.44 0.38 rg BT /F1 8 Tf 332 518 Td (Mobility & Diet) Tj ET\n");
    page2.push_str("0.17 0.37 0.66 RG 1.1 w 420 530 m 434 530 l S 430 533 m 434 530 l 430 527 l S\n");

    page2.push_str("0.94 0.93 0.99 rg 436 508 92 44 re f 0.42 0.31 0.78 RG 0.8 w 436 508 92 44 re S\n");
    page2.push_str("0.28 0.20 0.56 rg BT /F2 9 Tf 446 533 Td (Audit & Review) Tj ET\n");
    page2.push_str("0.38 0.34 0.54 rg BT /F1 8 Tf 448 518 Td (30-Day Outcomes) Tj ET\n");

    page2.push_str("0.12 0.48 0.38 rg BT /F1 8.5 Tf 86 488 Td (Coordinated multidisciplinary care reduces complications and supports safe early discharge.) Tj ET\n");
    page2.push_str("0.15 0.14 0.12 rg BT /F2 10 Tf 72 458 Td (Figure 1. Multidisciplinary Enhanced Recovery Perioperative Pathway) Tj ET\n");

    let mut y2b = 426.0f32;
    page2.push_str(&format!(
        "0.15 0.14 0.12 rg BT /F2 12 Tf 72 {y2b:.1} Td (2.1 Hemodynamic & Analgesic Management) Tj ET\n"
    ));
    y2b -= 19.0;
    let p2_sub = "Multimodal opioid-sparing analgesia combining regional nerve blocks with scheduled acetaminophen minimizes postoperative ileus and delirium. Goal-directed fluid therapy guided by dynamic stroke-volume indices avoids splanchnic edema while preserving renal perfusion throughout early recovery.";
    for line in wrap_demo_lines(p2_sub, 78) {
        page2.push_str(&format!(
            "BT /F3 10.5 Tf 72 {y2b:.1} Td ({}) Tj ET\n",
            pdf_escape(&line)
        ));
        y2b -= 15.0;
    }

    // Vector Table 1: Clinical Outcomes under Enhanced Recovery vs. Conventional Care.
    page2.push_str("0.15 0.14 0.12 rg BT /F2 10 Tf 72 326 Td (Table 1. Clinical Outcomes: Enhanced Recovery vs. Conventional Care) Tj ET\n");
    // Header background & rules
    page2.push_str("0.93 0.93 0.91 rg 72 294 468 22 re f\n");
    page2.push_str("0.25 0.24 0.22 RG 1.0 w 72 316 m 540 316 l S\n");
    page2.push_str("0.35 0.34 0.32 RG 0.7 w 72 294 m 540 294 l S\n");
    page2.push_str("0.15 0.14 0.12 rg\n");
    page2.push_str("BT /F2 9 Tf 80 302 Td (Clinical Endpoint) Tj ET\n");
    page2.push_str("BT /F2 9 Tf 236 302 Td (ERAS Protocol) Tj ET\n");
    page2.push_str("BT /F2 9 Tf 364 302 Td (Conventional Care) Tj ET\n");
    page2.push_str("BT /F2 9 Tf 478 302 Td (Difference) Tj ET\n");

    let table_rows = [
        ("Hospital Length of Stay", "5.2 days", "8.4 days", "-3.2 days"),
        ("Overall Complication Rate", "24.6%", "38.1%", "-13.5% abs."),
        ("Early Oral Intake (Day 1)", "82%", "41%", "+41% uptake"),
        ("30-Day Readmission Rate", "7.8%", "9.2%", "Non-inferior"),
    ];
    let mut ty = 272.0f32;
    for (idx, (metric, eras_val, conv_val, delta)) in table_rows.iter().enumerate() {
        if idx % 2 == 1 {
            page2.push_str(&format!("0.97 0.97 0.96 rg 72 {ty:.1} 468 22 re f\n"));
        }
        let text_y = ty + 7.5;
        page2.push_str(&format!(
            "0.18 0.17 0.15 rg BT /F1 9 Tf 80 {text_y:.1} Td ({}) Tj ET\n",
            pdf_escape(metric)
        ));
        page2.push_str(&format!(
            "0.12 0.45 0.32 rg BT /F2 9 Tf 236 {text_y:.1} Td ({}) Tj ET\n",
            pdf_escape(eras_val)
        ));
        page2.push_str(&format!(
            "0.42 0.40 0.37 rg BT /F1 9 Tf 364 {text_y:.1} Td ({}) Tj ET\n",
            pdf_escape(conv_val)
        ));
        page2.push_str(&format!(
            "0.17 0.37 0.66 rg BT /F2 9 Tf 478 {text_y:.1} Td ({}) Tj ET\n",
            pdf_escape(delta)
        ));
        page2.push_str(&format!(
            "0.84 0.83 0.80 RG 0.4 w 72 {ty:.1} m 540 {ty:.1} l S\n"
        ));
        ty -= 22.0;
    }
    page2.push_str("0.25 0.24 0.22 RG 1.0 w 72 206 m 540 206 l S\n");
    page2.push_str("0.50 0.48 0.45 rg BT /F1 9 Tf 294 36 Td (2) Tj ET\n");

    let mut page3 = String::new();
    page3.push_str("0.15 0.14 0.12 rg\n");
    page3.push_str("BT /F2 13 Tf 72 728 Td (3. Postoperative Recovery & Implementation) Tj ET\n");
    let mut y3 = 704.0f32;
    let p3_paras = [
        "Early removal of nasogastric tubes, urinary catheters, and prophylactic abdominal drains accelerates independent ambulation without raising bile leak or reoperation rates [4]. Standardized discharge criteria help patients transition safely to outpatient hepatology follow-up.",
        "Successful institutional adoption depends on dedicated nursing coordinators, regular multidisciplinary morbidity reviews, and continuous electronic pathway auditing [5]. Harmonized reporting across international transplant registries enables longitudinal benchmarking of recovery quality and graft survival.",
        "Ongoing prospective trials are evaluating personalized prehabilitation regimens, wearable recovery telemetry, and tailored immunosuppression protocols to extend enhanced recovery after surgery benefits to complex living-donor and redo hepatobiliary procedures.",
    ];
    for para in p3_paras {
        for line in wrap_demo_lines(para, 78) {
            page3.push_str(&format!(
                "BT /F3 10.5 Tf 72 {y3:.1} Td ({}) Tj ET\n",
                pdf_escape(&line)
            ));
            y3 -= 15.0;
        }
        y3 -= 10.0;
    }

    // References section with 5 numbered scholarly references ([2] and [3] match seeded demo library items).
    y3 -= 4.0;
    page3.push_str(&format!(
        "0.84 0.83 0.80 RG 0.6 w 72 {y3:.1} m 540 {y3:.1} l S\n"
    ));
    y3 -= 22.0;
    page3.push_str(&format!(
        "0.15 0.14 0.12 rg BT /F2 12 Tf 72 {y3:.1} Td (References) Tj ET\n"
    ));
    y3 -= 18.0;

    let demo_refs = [
        "[1] Melloul, E., Lassen, K., Roulin, D., Grass, F., Perinel, J., Adham, M., & Demartines, N. (2022). Guidelines for Perioperative Care for Liver Surgery: Enhanced Recovery After Surgery (ERAS) Society Recommendations. World Journal of Surgery, 46(8), 1849-1870. doi:10.1007/s00268-022-06584-3",
        "[2] Patel, D., Vance, E., Chen, M., & Nair, P. (2026). Diagnostic accuracy of foundation models in multi-centre radiology workflows: a systematic review and meta-analysis. The Lancet Digital Health, 8(4), e214-e228. doi:10.1016/S2589-7500(26)00042-1",
        "[3] McElreath, R. (2024). Statistical Rethinking: A Bayesian Course with Examples in R and Stan. CRC Press, 3rd Edition, Boca Raton, FL.",
        "[4] Brustia, R., Monsel, A., Skurzak, S., Schiffer, E., Carrier, F. M., & Scatton, O. (2022). Guidelines for Perioperative Care for Liver Transplantation: Enhanced Recovery After Surgery (ERAS) Recommendations. Transplantation, 106(3), 552-561. doi:10.1097/TP.0000000000003808",
        "[5] Pollok, J. M., Tinguely, P., Berenguer, M., Niemann, C. U., Raptis, D. A., & Spiro, M. (2023). Enhanced recovery for liver transplantation: recommendations from the 2022 International Liver Transplantation Society consensus conference. The Lancet Gastroenterology & Hepatology, 8(1), 81-94. doi:10.1016/S2468-1253(22)00268-0",
    ];
    for entry in demo_refs {
        for line in wrap_demo_lines(entry, 86) {
            page3.push_str(&format!(
                "0.18 0.17 0.15 rg BT /F3 9.5 Tf 72 {y3:.1} Td ({}) Tj ET\n",
                pdf_escape(&line)
            ));
            y3 -= 13.0;
        }
        y3 -= 7.0;
    }
    page3.push_str("0.50 0.48 0.45 rg BT /F1 9 Tf 294 36 Td (3) Tj ET\n");

    let streams = [page1, page2, page3];
    // Objects:
    // 1: Catalog, 2: Pages, 3: Font F1 (Helvetica), 4: Font F2 (Helvetica-Bold), 5: Font F3 (Times-Roman)
    // 6,7: Page 1 + Stream 1; 8,9: Page 2 + Stream 2; 10,11: Page 3 + Stream 3
    let total_objs = 5 + streams.len() * 2;
    let mut offsets = vec![0usize; total_objs + 1];
    let mut out = Vec::with_capacity(8192);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets[2] = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 6 0 R 8 0 R 10 0 R ] /Count 3 >>\nendobj\n");

    offsets[3] = out.len();
    out.extend_from_slice(b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n");

    offsets[4] = out.len();
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>\nendobj\n",
    );

    offsets[5] = out.len();
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>\nendobj\n",
    );

    for (i, content) in streams.iter().enumerate() {
        let page_obj = 6 + i * 2;
        let stream_obj = page_obj + 1;
        offsets[page_obj] = out.len();
        out.extend_from_slice(
            format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents {stream_obj} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );
        offsets[stream_obj] = out.len();
        out.extend_from_slice(
            format!(
                "{stream_obj} 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                content.len(),
                content
            )
            .as_bytes(),
        );
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", total_objs + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets[1..] {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            total_objs + 1
        )
        .as_bytes(),
    );
    out
}

// ------------------------------------------------------------------------------------------------
// Native PDF `/Link` Annotation Extraction (hayro-syntax)
// ------------------------------------------------------------------------------------------------

fn extract_native_pdf_links(pdf: &Pdf, page_count: usize) -> Vec<Vec<NativePdfLink>> {
    let mut by_page = vec![Vec::new(); page_count];
    let mut walker = OutlineWalker::new(pdf);
    let pages = pdf.pages();

    for (page_idx, page) in pages.iter().enumerate() {
        if page_idx >= page_count {
            break;
        }
        let (pw, ph) = page.render_dimensions();
        if pw <= 0.0 || ph <= 0.0 {
            continue;
        }
        let init_xform = page.initial_transform(true).to_kurbo();
        let Some(annots) = page.raw().get::<Array>("Annots") else {
            continue;
        };

        for annot in annots.iter::<Dict>() {
            let is_link = annot
                .get::<Name>("Subtype")
                .is_some_and(|n| n.as_str() == "Link");
            if !is_link {
                continue;
            }
            let Some(rect_arr) = annot.get::<Array>("Rect") else {
                continue;
            };
            let coords: Vec<f32> = rect_arr.iter::<f32>().collect();
            if coords.len() < 4 {
                continue;
            }
            let (rx0, ry0, rx1, ry1) = (coords[0], coords[1], coords[2], coords[3]);
            let corners = [
                init_xform * Point::new(rx0 as f64, ry0 as f64),
                init_xform * Point::new(rx1 as f64, ry0 as f64),
                init_xform * Point::new(rx1 as f64, ry1 as f64),
                init_xform * Point::new(rx0 as f64, ry1 as f64),
            ];
            let min_x = corners.iter().map(|p| p.x as f32).fold(f32::MAX, f32::min);
            let max_x = corners.iter().map(|p| p.x as f32).fold(f32::MIN, f32::max);
            let min_y = corners.iter().map(|p| p.y as f32).fold(f32::MAX, f32::min);
            let max_y = corners.iter().map(|p| p.y as f32).fold(f32::MIN, f32::max);

            let nx = unit(min_x / pw);
            let ny = unit(min_y / ph);
            let nw = unit((max_x - min_x) / pw).max(0.006).min(1.0 - nx);
            let nh = unit((max_y - min_y) / ph).max(0.008).min(1.0 - ny);
            let rect = NormalizedRect {
                x: nx,
                y: ny,
                w: nw,
                h: nh,
            };

            let target = if let Some(action) = annot.get::<Dict>("A") {
                if action.get::<Name>("S").is_some_and(|n| n.as_str() == "URI") {
                    action
                        .get::<PdfString>("URI")
                        .map(|s| decode_pdf_string(s.as_bytes()))
                        .filter(|u| {
                            let low = u.to_ascii_lowercase();
                            low.starts_with("http://")
                                || low.starts_with("https://")
                                || low.starts_with("mailto:")
                        })
                        .map(PdfLinkTarget::Uri)
                } else {
                    walker
                        .dest_of(&annot)
                        .map(|d| PdfLinkTarget::Page {
                            page: d.page,
                            y_frac: d.y,
                        })
                }
            } else {
                walker.dest_of(&annot).map(|d| PdfLinkTarget::Page {
                    page: d.page,
                    y_frac: d.y,
                })
            };

            if let Some(target) = target {
                by_page[page_idx].push(NativePdfLink {
                    page_index: page_idx,
                    rect,
                    target,
                });
            }
        }
    }
    by_page
}

// ------------------------------------------------------------------------------------------------
// Single-page PDF extraction (lossless incremental subset + PNG fallback)
// ------------------------------------------------------------------------------------------------

fn find_last_startxref(bytes: &[u8]) -> Option<usize> {
    let needle = b"startxref";
    let pos = bytes
        .windows(needle.len())
        .rposition(|w| w == needle)?;
    let tail = std::str::from_utf8(&bytes[pos + needle.len()..]).ok()?;
    let offset_str = tail.split_whitespace().next()?;
    offset_str.parse::<usize>().ok()
}

/// Build a lossless, object-pruned 1-page PDF (works on both classic xref and PDF 1.5+ xref
/// streams), falling back to an incremental catalog wrapper if pruning is declined.
pub fn extract_single_page_pdf_bytes(orig_bytes: &[u8], page_index: usize) -> Option<Vec<u8>> {
    extract_single_page_pdf_bytes_with_password(orig_bytes, page_index, None)
}

/// Password-aware object-pruned 1-page PDF extractor.
pub fn extract_single_page_pdf_bytes_with_password(
    orig_bytes: &[u8],
    page_index: usize,
    password: Option<&str>,
) -> Option<Vec<u8>> {
    if orig_bytes.is_empty() {
        return None;
    }
    if let Ok(pruned) = zn_pdf_annot::extract_pages(orig_bytes, &[page_index], password)
        && parse_pdf(Arc::new(pruned.clone()), None)
            .ok()
            .is_some_and(|v| v.pages().len() == 1)
    {
        return Some(pruned);
    }
    if password.is_some() {
        return None;
    }
    let prev_xref = find_last_startxref(orig_bytes)?;
    let parsed = parse_pdf(Arc::new(orig_bytes.to_vec()), None).ok()?;
    let pages = parsed.pages();
    let page = pages.get(page_index)?;
    let page_id = page.raw().obj_id()?;
    let max_id = pages
        .iter()
        .filter_map(|p| p.raw().obj_id().map(|id| id.obj_number as u32))
        .max()
        .unwrap_or(1)
        .max(parsed.xref().root_id().obj_number as u32)
        .max(256);

    let new_pages_num = max_id + 100;
    let new_cat_num = new_pages_num + 1;

    let mut out = orig_bytes.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }

    let pages_off = out.len();
    out.extend_from_slice(
        format!(
            "{new_pages_num} 0 obj\n<< /Type /Pages /Kids [ {} {} R ] /Count 1 >>\nendobj\n",
            page_id.obj_number, page_id.gen_number
        )
        .as_bytes(),
    );

    let cat_off = out.len();
    out.extend_from_slice(
        format!(
            "{new_cat_num} 0 obj\n<< /Type /Catalog /Pages {new_pages_num} 0 R >>\nendobj\n"
        )
        .as_bytes(),
    );

    let xref_off = out.len();
    out.extend_from_slice(
        format!(
            "xref\n{new_pages_num} 2\n{pages_off:010} 00000 n \n{cat_off:010} 00000 n \ntrailer\n<< /Size {} /Root {new_cat_num} 0 R /Prev {prev_xref} >>\nstartxref\n{xref_off}\n%%EOF\n",
            new_cat_num + 1
        )
        .as_bytes(),
    );

    // Verify hayro parses it cleanly with exactly 1 page before returning.
    let verify = parse_pdf(Arc::new(out.clone()), None).ok()?;
    if verify.pages().len() == 1 {
        Some(out)
    } else {
        None
    }
}

/// Extract `page_index` to disk: prefers a lossless 1-page `.pdf` next to the source file
/// (or in the system temp dir for demo documents), falling back to a crisp 2x `.png`.
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_page_to_file(
    doc: &PdfDocumentData,
    file_path: Option<&str>,
    title: &str,
    page_index: usize,
    rotation: u16,
) -> anyhow::Result<std::path::PathBuf> {
    let (dir, stem) = if let Some(p) = file_path.filter(|_| !doc.is_demo) {
        let path = std::path::Path::new(p);
        let parent = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let st = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("document")
            .to_owned();
        (parent, st)
    } else {
        let safe: String = title
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(36)
            .collect();
        let st = if safe.trim_matches('_').is_empty() {
            "zinc_document".to_owned()
        } else {
            safe.trim_matches('_').to_owned()
        };
        (std::env::temp_dir(), st)
    };

    let page_num = page_index + 1;
    let password = doc.password();
    if let Some(mut pdf_bytes) =
        extract_single_page_pdf_bytes_with_password(&doc.bytes, page_index, password.as_deref())
    {
        if rotation % 360 != 0
            && let Ok(rotated) =
                zn_pdf_annot::rotate_pages(&pdf_bytes, &[0], i32::from(rotation % 360), None)
        {
            pdf_bytes = rotated;
        }
        let out_path = dir.join(format!("{stem}_page_{page_num}.pdf"));
        zn_pdf_annot::atomic_write_verified_pdf(&out_path, &pdf_bytes)
            .map_err(|e| anyhow::anyhow!("saving extracted page PDF failed: {e}"))?;
        return Ok(out_path);
    }

    let (w, h, mut bgra) = rasterize_page_bgra_with_password(
        &doc.bytes,
        page_index,
        2.0,
        rotation,
        PageAppearance::Normal,
        password.as_deref(),
    )
    .ok_or_else(|| anyhow::anyhow!("failed to rasterize page {page_num}"))?;
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let img = RgbaImage::from_raw(w, h, bgra)
        .ok_or_else(|| anyhow::anyhow!("failed to encode extracted page {page_num}"))?;
    let out_path = dir.join(format!("{stem}_page_{page_num}.png"));
    img.save_with_format(&out_path, image::ImageFormat::Png)?;
    Ok(out_path)
}

/// Browser/WASM stub for page extraction (no local filesystem writes).
#[cfg(target_arch = "wasm32")]
pub fn extract_page_to_file(
    doc: &PdfDocumentData,
    _file_path: Option<&str>,
    _title: &str,
    page_index: usize,
    _rotation: u16,
) -> anyhow::Result<std::path::PathBuf> {
    let _ = extract_single_page_pdf_bytes(&doc.bytes, page_index);
    anyhow::bail!("Extracting a PDF page to a local file is not supported in the browser")
}

// ------------------------------------------------------------------------------------------------
// Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_document_finds_single_partial_punctuation_and_multiword_phrases() {
        let doc = PdfDocumentData::load(None, "Enhanced Recovery Clinical Consensus");
        assert!(doc.page_count() >= 3);

        // 1. Single word, case-insensitive
        let clinical_hits = doc.search_document("HEPATOBILIARY");
        assert!(
            !clinical_hits.is_empty(),
            "expected case-insensitive matches for 'HEPATOBILIARY'"
        );
        for m in &clinical_hits {
            assert!(!m.rects.is_empty(), "every search match must have highlight rects");
            for r in &m.rects {
                assert!(r.x >= 0.0 && r.x <= 1.0 && r.w > 0.0);
                assert!(r.y >= 0.0 && r.y <= 1.0 && r.h > 0.0);
            }
        }

        // 2. Partial word / substring (e.g. "perioper" matches "perioperative")
        let partial_hits = doc.search_document("perioper");
        assert!(
            !partial_hits.is_empty(),
            "expected substring matches for 'perioper'"
        );
        assert!(!partial_hits[0].rects.is_empty());

        // 3. Punctuation-adjacent word ("Figure 1" appears as "Figure 1," and "Figure 1.")
        let punct_hits = doc.search_document("Figure 1");
        assert!(
            punct_hits.len() >= 2,
            "expected 'Figure 1' to match both 'Figure 1,' and 'Figure 1.', got {}",
            punct_hits.len()
        );

        // 4. Multi-word phrase spanning adjacent words
        let phrase_hits = doc.search_document("enhanced recovery after surgery");
        assert!(
            !phrase_hits.is_empty(),
            "expected multi-word phrase match for 'enhanced recovery after surgery'"
        );
        assert!(
            !phrase_hits[0].rects.is_empty(),
            "multi-word phrase match must produce bounding rects"
        );
    }

    #[test]
    fn crop_region_image_returns_valid_render_image_on_demo_pdf() {
        let doc = PdfDocumentData::load(None, "Crop Region Test");
        let rect = NormalizedRect {
            x: 0.10,
            y: 0.25,
            w: 0.78,
            h: 0.20,
        };
        let img = doc
            .crop_region_image(1, rect, 2.0)
            .expect("crop_region_image must return a valid RenderImage for demo PDF page 2");
        let sz = img.size(0);
        assert!(
            sz.width.0 > 40 && sz.height.0 > 20,
            "cropped RenderImage should have non-empty pixel dimensions, got {sz:?}"
        );
    }

    #[test]
    fn crop_figure_from_bgra_trims_margins_and_preserves_multi_panel_content() {
        let (w, h) = (400u32, 600u32);
        let mut bgra = vec![255u8; (w * h * 4) as usize];
        // Paint two separated panels inside the search region: top panel (80..320, 100..220)
        // and bottom panel (80..320, 280..420).
        for y in (100u32..220).chain(280u32..420) {
            for x in 80u32..320 {
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = 40;
                bgra[off + 1] = 80;
                bgra[off + 2] = 160;
                bgra[off + 3] = 255;
            }
        }

        let search = NormalizedRect {
            x: 0.02,
            y: 0.05,
            w: 0.96,
            h: 0.85,
        };
        let cropped = crop_figure_from_bgra(w, h, &bgra, search)
            .expect("crop_figure_from_bgra should crop painted panels");
        let sz = cropped.size(0);
        // Content span is 240x320 plus 2*6px padding -> ~252x332, trimmed well below 384x510.
        assert!(
            (248..=270).contains(&sz.width.0) && (328..=350).contains(&sz.height.0),
            "expected tightly trimmed multi-panel figure (~252x332), got {sz:?}"
        );
    }

    #[test]
    fn annotations_on_a_cropped_rotated_page_sit_where_the_page_shows_them() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /CropBox [100 100 500 700] \
             /Rotate 90 /Annots [ 4 0 R ] >>",
            "<< /Type /Annot /Subtype /Highlight /NM (Zotero-CROPHL01) /Rect [150 600 250 620] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut xref = "xref\n0 5\n0000000000 65535 f \n".to_owned();
        for (index, body) in objects.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", out.len()));
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(xref.as_bytes());
        out.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );

        let doc = PdfDocumentData::from_bytes(out).expect("the page loads");
        // The 400 x 600 crop box, turned a quarter clockwise.
        assert_eq!(doc.page_dims, vec![(600.0, 400.0)]);
        let rect = doc.annotations[0].rects[0];
        let expected = [500.0 / 600.0, 50.0 / 400.0, 20.0 / 600.0, 100.0 / 400.0];
        for (got, want) in [rect.x, rect.y, rect.w, rect.h].into_iter().zip(expected) {
            assert!((got - want).abs() < 1e-5, "{rect:?}");
        }
        // And back to the PDF's own coordinates, as Zotero stores them.
        assert_eq!(
            doc.page_spaces()[0].user_rect(rect),
            [150.0, 600.0, 250.0, 620.0]
        );
    }

    #[test]
    fn closing_a_document_frees_its_bytes() {
        let doc = PdfDocumentData::from_bytes(build_synthetic_demo_pdf("Cache"))
            .expect("the demo PDF loads");
        // Puts the parsed document into the cache.
        doc.extract_pdf_links();
        let bytes = Arc::downgrade(&doc.bytes);
        drop(doc);
        assert!(
            bytes.upgrade().is_none(),
            "the parsed-document cache still holds the file"
        );
    }

    #[test]
    fn extract_pdf_links_parses_uri_and_goto_annotations() {
        // Minimal 2-page PDF with one URI Link and one GoTo Page Link on page 1.
        let mut out = Vec::new();
        let mut offsets = vec![0usize; 8];
        out.extend_from_slice(b"%PDF-1.4\n");

        offsets[1] = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets[2] = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R 4 0 R ] /Count 2 >>\nendobj\n");
        offsets[3] = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [ 5 0 R 6 0 R ] >>\nendobj\n",
        );
        offsets[4] = out.len();
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
        );
        offsets[5] = out.len();
        out.extend_from_slice(
            b"5 0 obj\n<< /Type /Annot /Subtype /Link /Rect [72 680 240 700] /A << /S /URI /URI (https://example.org/zinc) >> >>\nendobj\n",
        );
        offsets[6] = out.len();
        out.extend_from_slice(
            b"6 0 obj\n<< /Type /Annot /Subtype /Link /Rect [72 640 160 660] /A << /S /GoTo /D [ 4 0 R /XYZ 0 700 null ] >> >>\nendobj\n",
        );

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
        for off in &offsets[1..7] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        let doc = PdfDocumentData::from_pdf_bytes(out, false, "Links Test")
            .expect("synthetic linked PDF should load");
        let links = doc.extract_pdf_links();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].len(), 2);
        assert_eq!(
            links[0][0].target,
            PdfLinkTarget::Uri("https://example.org/zinc".to_owned())
        );
        assert!(matches!(
            links[0][1].target,
            PdfLinkTarget::Page { page: 1, .. }
        ));
    }

    fn word(x: f32, y: f32, w: f32) -> TextWord {
        TextWord {
            text: "word".to_owned(),
            x,
            y,
            w,
            h: 0.012,
            line: 0,
            vertical: false,
            style: Default::default(),
        }
    }

    #[test]
    fn link_preview_region_spans_text_block_and_starts_above_destination() {
        // A text block from x = 0.12 to 0.88, lines from y = 0.1 to 0.9.
        let mut words = Vec::new();
        for line in 0..60 {
            let y = 0.1 + line as f32 * 0.0135;
            words.push(word(0.12, y, 0.2));
            words.push(word(0.68, y, 0.2));
        }
        let r = link_preview_region(&words, Some(0.5));
        assert!((r.x - 0.105).abs() < 1e-4, "left edge {}", r.x);
        assert!((r.x + r.w - 0.895).abs() < 1e-4, "right edge {}", r.x + r.w);
        assert!((r.y - (0.5 - LINK_PREVIEW_ABOVE)).abs() < 1e-4);
        assert!((r.h - LINK_PREVIEW_BAND).abs() < 1e-6);

        // Near the bottom the band slides up to stay on the page.
        let bottom = link_preview_region(&words, Some(0.97));
        assert!((bottom.y + bottom.h - 1.0).abs() < 1e-4);
        // A `/Fit` destination (no y) shows the top of the text.
        let fit = link_preview_region(&words, None);
        assert!((fit.y - 0.09).abs() < 1e-4);
        // A page with no text falls back to fixed margins.
        let empty = link_preview_region(&[], Some(0.3));
        assert!((empty.x - 0.06).abs() < 1e-6 && (empty.w - 0.88).abs() < 1e-6);
    }

    #[test]
    fn link_preview_region_ignores_a_margin_stamp() {
        let mut words: Vec<TextWord> = (0..200)
            .map(|i| word(0.15 + (i % 4) as f32 * 0.18, 0.1 + (i / 4) as f32 * 0.016, 0.15))
            .collect();
        // A rotated arXiv identifier down the left margin.
        words.push(word(0.02, 0.3, 0.01));
        words.push(word(0.02, 0.5, 0.01));
        let r = link_preview_region(&words, Some(0.4));
        assert!(r.x > 0.13, "margin stamp widened the band to x = {}", r.x);
    }

    #[test]
    fn memory_pdf_registry_loads_before_disk_and_marks_non_demo() {
        let key = "mem://test-memory-article.pdf";
        let demo = PdfDocumentData::load(None, "In-Memory Registry Article");
        assert!(demo.is_demo);
        register_memory_pdf(key, (*demo.bytes).clone());

        let found = lookup_memory_pdf(key).expect("registered PDF bytes should be found");
        assert_eq!(found, *demo.bytes);

        let loaded = PdfDocumentData::load(Some(key), "In-Memory Registry Article");
        assert!(!loaded.is_demo, "in-memory registered PDF must load as non-demo");
        assert_eq!(loaded.page_count(), demo.page_count());

        assert!(unregister_memory_pdf(key).is_some());
        assert!(lookup_memory_pdf(key).is_none());
    }

    #[test]
    fn outline_extraction_resolves_explicit_named_and_integer_destinations() {
        let mut out = Vec::new();
        let mut offsets = vec![0usize; 14];
        out.extend_from_slice(b"%PDF-1.4\n");

        offsets[1] = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R /Dests 11 0 R /Names << /Dests 12 0 R >> >>\nendobj\n",
        );
        offsets[2] = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R 4 0 R ] /Count 2 >>\nendobj\n");
        offsets[3] = out.len();
        out.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n");
        offsets[4] = out.len();
        out.extend_from_slice(b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n");
        offsets[5] = out.len();
        out.extend_from_slice(b"5 0 obj\n<< /Type /Outlines /First 6 0 R /Last 10 0 R /Count 5 >>\nendobj\n");
        // 1) Explicit /XYZ with indirect top number (712.8 -> top-left y_frac = 0.10)
        offsets[6] = out.len();
        out.extend_from_slice(
            b"6 0 obj\n<< /Title (1. Intro) /Parent 5 0 R /Next 7 0 R /Dest [ 3 0 R /XYZ 0 13 0 R null ] >>\nendobj\n",
        );
        // 2) Explicit /Fit -> page 0, y_frac = None (page top)
        offsets[7] = out.len();
        out.extend_from_slice(
            b"7 0 obj\n<< /Title (2. Methods) /Parent 5 0 R /Prev 6 0 R /Next 8 0 R /Dest [ 3 0 R /Fit ] >>\nendobj\n",
        );
        // 3) Named destination in catalog /Dests dict (/FitH 594 -> y_frac = 0.25 on page 1)
        offsets[8] = out.len();
        out.extend_from_slice(
            b"8 0 obj\n<< /Title (3. Results) /Parent 5 0 R /Prev 7 0 R /Next 9 0 R /Dest /CatNamed >>\nendobj\n",
        );
        // 4) Named destination in /Names /Dests tree via /GoTo action (/XYZ 72 396 -> y_frac = 0.50 on page 1)
        offsets[9] = out.len();
        out.extend_from_slice(
            b"9 0 obj\n<< /Title (4. Discussion) /Parent 5 0 R /Prev 8 0 R /Next 10 0 R /A << /S /GoTo /D (tree_sec) >> >>\nendobj\n",
        );
        // 5) Integer 0-based page index with /FitR (top = 198 -> y_frac = 0.75 on page 1)
        offsets[10] = out.len();
        out.extend_from_slice(
            b"10 0 obj\n<< /Title (5. Appendix) /Parent 5 0 R /Prev 9 0 R /Dest [ 1 /FitR 0 100 612 198 ] >>\nendobj\n",
        );
        offsets[11] = out.len();
        out.extend_from_slice(b"11 0 obj\n<< /CatNamed [ 4 0 R /FitH 594 ] >>\nendobj\n");
        offsets[12] = out.len();
        out.extend_from_slice(
            b"12 0 obj\n<< /Names [ (tree_sec) [ 4 0 R /XYZ 72 396 null ] ] >>\nendobj\n",
        );
        offsets[13] = out.len();
        out.extend_from_slice(b"13 0 obj\n712.8\nendobj\n");

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 14\n0000000000 65535 f \n");
        for off in &offsets[1..14] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 14 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        let doc = PdfDocumentData::from_pdf_bytes(out, false, "Outline Test")
            .expect("synthetic outlined PDF should load");
        assert_eq!(doc.outline.len(), 5, "all 5 outline entries should resolve: {:?}", doc.outline);

        assert_eq!(doc.outline[0].title, "1. Intro");
        assert_eq!(doc.outline[0].page, 0);
        assert!((doc.outline[0].y_frac.unwrap() - 0.10).abs() < 1e-3);

        assert_eq!(doc.outline[1].title, "2. Methods");
        assert_eq!(doc.outline[1].page, 0);
        assert_eq!(doc.outline[1].y_frac, None);

        assert_eq!(doc.outline[2].title, "3. Results");
        assert_eq!(doc.outline[2].page, 1);
        assert!((doc.outline[2].y_frac.unwrap() - 0.25).abs() < 1e-3);

        assert_eq!(doc.outline[3].title, "4. Discussion");
        assert_eq!(doc.outline[3].page, 1);
        assert!((doc.outline[3].y_frac.unwrap() - 0.50).abs() < 1e-3);

        assert_eq!(doc.outline[4].title, "5. Appendix");
        assert_eq!(doc.outline[4].page, 1);
        assert!((doc.outline[4].y_frac.unwrap() - 0.75).abs() < 1e-3);
    }

    #[test]
    fn extracts_pdf_page_labels_roman_offset_prefix_alpha_and_kids() {
        // 8-page synthetic PDF with a two-level /PageLabels number tree (/Kids).
        let mut out = Vec::<u8>::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize; 14];

        // 1: Catalog with /PageLabels -> 11 0 R
        offsets[1] = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /PageLabels 11 0 R >>\nendobj\n",
        );
        // 2: Pages (8 pages: 3..=10)
        offsets[2] = out.len();
        out.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R ] /Count 8 >>\nendobj\n",
        );
        for obj_id in 3..=10 {
            offsets[obj_id] = out.len();
            out.extend_from_slice(
                format!(
                    "{obj_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [ 0 0 612 792 ] >>\nendobj\n"
                )
                .as_bytes(),
            );
        }
        // 11: /PageLabels root with two /Kids leaves (12 and 13)
        offsets[11] = out.len();
        out.extend_from_slice(b"11 0 obj\n<< /Kids [ 12 0 R 13 0 R ] >>\nendobj\n");
        // 12: page 0 = prefix-only "Cover", pages 1..=3 = lowercase roman i..iii
        offsets[12] = out.len();
        out.extend_from_slice(
            b"12 0 obj\n<< /Nums [ 0 << /P (Cover) >> 1 << /S /r >> ] >>\nendobj\n",
        );
        // 13: pages 4..=5 = decimal starting at 327, pages 6..=7 = uppercase alpha "A-Z", "A-AA"
        offsets[13] = out.len();
        out.extend_from_slice(
            b"13 0 obj\n<< /Nums [ 4 << /S /D /St 327 >> 6 << /S /A /P (A-) /St 26 >> ] >>\nendobj\n",
        );

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 14\n0000000000 65535 f \n");
        for off in &offsets[1..14] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 14 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        let doc = PdfDocumentData::from_pdf_bytes(out, false, "PageLabels Test")
            .expect("synthetic page-labels PDF should load");
        let expected = ["Cover", "i", "ii", "iii", "327", "328", "A-Z", "A-AA"];
        for (idx, exp) in expected.iter().enumerate() {
            assert_eq!(doc.printed_page_label(idx), Some(*exp), "raw page {idx}");
            assert_eq!(doc.page_label_or_number(idx), *exp, "raw page {idx}");
        }
    }

    #[test]
    fn pdf_without_page_labels_distinguishes_absent_printed_label_from_file_page() {
        let doc = PdfDocumentData::from_bytes(build_synthetic_demo_pdf("No PageLabels"))
            .expect("synthetic demo PDF should load");
        assert_eq!(doc.printed_page_label(0), None);
        assert_eq!(doc.page_label_or_number(0), "1");
    }

    #[test]
    fn handles_hostile_and_damaged_page_labels_safely() {
        // 3-page PDF with:
        // - cyclic /Kids self-reference + null + dangling ref BEFORE valid leaves,
        // - negative /Nums key and /St <= 0 (falls back to 1),
        // - oversized /P containing control characters.
        let mut out = Vec::<u8>::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize; 9];

        offsets[1] = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /PageLabels 6 0 R >>\nendobj\n",
        );
        offsets[2] = out.len();
        out.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R 4 0 R 5 0 R ] /Count 3 >>\nendobj\n",
        );
        for obj_id in 3..=5 {
            offsets[obj_id] = out.len();
            out.extend_from_slice(
                format!(
                    "{obj_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [ 0 0 612 792 ] >>\nendobj\n"
                )
                .as_bytes(),
            );
        }
        // 6: /PageLabels root with a cycle (6 0 R), a null entry, a dangling ref (99 0 R), then valid leaves 7 and 8.
        offsets[6] = out.len();
        out.extend_from_slice(
            b"6 0 obj\n<< /Kids [ 6 0 R null 99 0 R 7 0 R 8 0 R ] >>\nendobj\n",
        );
        // 7: negative key ignored, bad /St 0 falls back to 1, oversized /P with control chars.
        let huge_prefix = format!("A\\000\\n\\r{}", "X".repeat(200));
        offsets[7] = out.len();
        out.extend_from_slice(
            format!(
                "7 0 obj\n<< /Nums [ -5 << /S /D >> 0 << /P ({huge_prefix}) /S /D /St 0 >> ] >>\nendobj\n"
            )
            .as_bytes(),
        );
        // 8: valid leaf after broken /Kids entries.
        offsets[8] = out.len();
        out.extend_from_slice(b"8 0 obj\n<< /Nums [ 2 << /S /r /St 4 >> ] >>\nendobj\n");

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 9\n0000000000 65535 f \n");
        for off in &offsets[1..9] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        let doc = PdfDocumentData::from_pdf_bytes(out, false, "Hostile PageLabels")
            .expect("hostile page-labels PDF should still load");
        let p0 = doc
            .printed_page_label(0)
            .expect("page 0 label should be extracted");
        assert!(
            !p0.chars().any(char::is_control),
            "control chars must be stripped: {p0:?}"
        );
        assert!(
            p0.chars().count() <= MAX_PAGE_LABEL_PREFIX_CHARS + 2,
            "prefix must be length-capped: len={}",
            p0.chars().count()
        );
        assert!(p0.ends_with('1'), "/St <= 0 must fall back to 1: {p0:?}");
        assert_eq!(
            doc.printed_page_label(2),
            Some("iv"),
            "valid leaf after broken /Kids entries must not be dropped"
        );
    }

    #[test]
    fn pdf_scroll_offset_maps_page_and_y_frac_at_any_zoom() {
        let pad = 16.0;
        let gap = 12.0;

        for zoom in [0.75_f32, 1.0, 1.5, 2.0] {
            let page_h = (792.0 * (96.0 / 72.0) * zoom).round();
            let row0_top = pad;
            let row1_top = pad + page_h + gap;

            // Page 0 top (None -> 0.0)
            assert_eq!(pdf_scroll_offset_for_destination(row0_top, page_h, None, pad), 0.0);

            // Page 0 mid-page (y_frac = 0.45): destination sits at pad below viewport top.
            let scroll_p0_mid =
                pdf_scroll_offset_for_destination(row0_top, page_h, Some(0.45), pad);
            let dest_y_p0_mid = row0_top + page_h * 0.45;
            assert!((dest_y_p0_mid - scroll_p0_mid - pad).abs() < 1e-3);

            // Page 1 top (None -> top of page 1 sits at pad below viewport top).
            let scroll_p1_top = pdf_scroll_offset_for_destination(row1_top, page_h, None, pad);
            assert!((row1_top - scroll_p1_top - pad).abs() < 1e-3);

            // Page 1 lower section (y_frac = 0.80): destination sits at pad below viewport top.
            let scroll_p1_low =
                pdf_scroll_offset_for_destination(row1_top, page_h, Some(0.80), pad);
            let dest_y_p1_low = row1_top + page_h * 0.80;
            assert!((dest_y_p1_low - scroll_p1_low - pad).abs() < 1e-3);
            assert!(scroll_p1_low > scroll_p1_top);
        }

        // Clamping & non-finite safety
        assert_eq!(pdf_scroll_offset_for_destination(16.0, 1000.0, Some(-0.5), 16.0), 0.0);
        assert_eq!(pdf_scroll_offset_for_destination(16.0, 1000.0, Some(f32::NAN), 16.0), 0.0);
        assert_eq!(pdf_scroll_offset_for_destination(16.0, 1000.0, Some(1.5), 16.0), 1000.0);
    }

    // Minimal RFC 1321 MD5 for constructing synthetic RC4-40 encrypted PDF test fixtures offline.
    fn test_md5(data: &[u8]) -> [u8; 16] {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
            5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
            4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
            0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
            0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
            0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
            0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
            0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
            0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
            0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let bit_len = (data.len() as u64).wrapping_mul(8);
        let mut msg = data.to_vec();
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_le_bytes());

        let (mut a0, mut b0, mut c0, mut d0) = (
            0x6745_2301_u32,
            0xefcd_ab89_u32,
            0x98ba_dcfe_u32,
            0x1032_5476_u32,
        );
        for chunk in msg.chunks_exact(64) {
            let mut m = [0u32; 16];
            for (i, word) in m.iter_mut().enumerate() {
                *word = u32::from_le_bytes([
                    chunk[4 * i],
                    chunk[4 * i + 1],
                    chunk[4 * i + 2],
                    chunk[4 * i + 3],
                ]);
            }
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i {
                    0..=15 => ((b & c) | (!b & d), i),
                    16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let temp = d;
                d = c;
                c = b;
                let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
                b = b.wrapping_add(sum.rotate_left(S[i]));
                a = temp;
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&a0.to_le_bytes());
        out[4..8].copy_from_slice(&b0.to_le_bytes());
        out[8..12].copy_from_slice(&c0.to_le_bytes());
        out[12..16].copy_from_slice(&d0.to_le_bytes());
        out
    }

    fn test_rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
        let mut s = [0u8; 256];
        for (i, slot) in s.iter_mut().enumerate() {
            *slot = i as u8;
        }
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        let mut i = 0u8;
        j = 0;
        let mut out = Vec::with_capacity(data.len());
        for &byte in data {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            let k = s[s[i as usize].wrapping_add(s[j as usize]) as usize];
            out.push(byte ^ k);
        }
        out
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    /// Build a spec-valid PDF 1.4 document encrypted with Standard Security Handler (V=1, R=2,
    /// RC4-40) using `user_password`, containing decrypted text, an outline entry, and a URI link.
    fn build_rc4_encrypted_test_pdf(user_password: &str) -> Vec<u8> {
        const PDF_PADDING: [u8; 32] = [
            0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41,
            0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
            0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80,
            0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
        ];
        let owner_entry = [0x11u8; 32];
        let permissions_i32: i32 = -4;
        let file_id: [u8; 16] = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08,
            0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10,
        ];

        // Algorithm 2 (revision 2, 40-bit key = 5 bytes).
        let pw_bytes = user_password.as_bytes();
        let mut padded_pw = [0u8; 32];
        let copy_len = pw_bytes.len().min(32);
        padded_pw[..copy_len].copy_from_slice(&pw_bytes[..copy_len]);
        if copy_len < 32 {
            padded_pw[copy_len..].copy_from_slice(&PDF_PADDING[..(32 - copy_len)]);
        }
        let mut key_input = Vec::with_capacity(84);
        key_input.extend_from_slice(&padded_pw);
        key_input.extend_from_slice(&owner_entry);
        key_input.extend_from_slice(&permissions_i32.to_le_bytes());
        key_input.extend_from_slice(&file_id);
        let file_key_hash = test_md5(&key_input);
        let file_key = &file_key_hash[..5];

        // Algorithm 4 (revision 2 U entry).
        let user_entry = test_rc4(file_key, &PDF_PADDING);

        let encrypt_obj = |obj_num: u32, gen_num: u16, plaintext: &[u8]| -> Vec<u8> {
            let mut obj_key_in = Vec::with_capacity(file_key.len() + 5);
            obj_key_in.extend_from_slice(file_key);
            obj_key_in.extend_from_slice(&obj_num.to_le_bytes()[..3]);
            obj_key_in.extend_from_slice(&gen_num.to_le_bytes()[..2]);
            let obj_key_len = (file_key.len() + 5).min(16);
            let obj_key_hash = test_md5(&obj_key_in);
            let obj_key = &obj_key_hash[..obj_key_len];
            test_rc4(obj_key, plaintext)
        };

        let plain_stream =
            b"BT /F1 12 Tf 72 720 Td (Confidential Research Manuscript) Tj ET\n";
        let enc_stream = encrypt_obj(5, 0, plain_stream);
        let enc_uri = encrypt_obj(6, 0, b"https://example.org/protected");
        let enc_outline_title = encrypt_obj(9, 0, b"Encrypted Section");

        let mut out = Vec::new();
        let mut offsets = vec![0usize; 10];
        out.extend_from_slice(b"%PDF-1.4\n");

        offsets[1] = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>\nendobj\n",
        );
        offsets[2] = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 4 0 R ] /Count 1 >>\nendobj\n");
        offsets[3] = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );
        offsets[4] = out.len();
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R /Annots [ 6 0 R ] >>\nendobj\n",
        );
        offsets[5] = out.len();
        out.extend_from_slice(
            format!("5 0 obj\n<< /Length {} >>\nstream\n", enc_stream.len()).as_bytes(),
        );
        out.extend_from_slice(&enc_stream);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        offsets[6] = out.len();
        out.extend_from_slice(
            format!(
                "6 0 obj\n<< /Type /Annot /Subtype /Link /Rect [72 680 240 700] /A << /S /URI /URI <{}> >> >>\nendobj\n",
                hex_encode(&enc_uri)
            )
            .as_bytes(),
        );
        offsets[7] = out.len();
        out.extend_from_slice(
            format!(
                "7 0 obj\n<< /Filter /Standard /V 1 /R 2 /P {permissions_i32} /O <{}> /U <{}> >>\nendobj\n",
                hex_encode(&owner_entry),
                hex_encode(&user_entry)
            )
            .as_bytes(),
        );
        offsets[8] = out.len();
        out.extend_from_slice(
            b"8 0 obj\n<< /Type /Outlines /First 9 0 R /Last 9 0 R /Count 1 >>\nendobj\n",
        );
        offsets[9] = out.len();
        out.extend_from_slice(
            format!(
                "9 0 obj\n<< /Title <{}> /Parent 8 0 R /Dest [ 4 0 R /Fit ] >>\nendobj\n",
                hex_encode(&enc_outline_title)
            )
            .as_bytes(),
        );

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 10\n0000000000 65535 f \n");
        for off in &offsets[1..10] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let id_hex = hex_encode(&file_id);
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size 10 /Root 1 0 R /Encrypt 7 0 R /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn pdf_load_error_classification_and_display() {
        assert_eq!(
            map_load_pdf_error(LoadPdfError::Decryption(DecryptionError::PasswordProtected), None),
            PdfLoadError::PasswordRequired
        );
        assert_eq!(
            map_load_pdf_error(
                LoadPdfError::Decryption(DecryptionError::PasswordProtected),
                Some("")
            ),
            PdfLoadError::PasswordRequired
        );
        assert_eq!(
            map_load_pdf_error(
                LoadPdfError::Decryption(DecryptionError::PasswordProtected),
                Some("wrong")
            ),
            PdfLoadError::WrongPassword
        );
        assert!(matches!(
            map_load_pdf_error(
                LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm),
                Some("pw")
            ),
            PdfLoadError::Other(_)
        ));
        assert!(matches!(
            map_load_pdf_error(
                LoadPdfError::Decryption(DecryptionError::InvalidEncryption),
                None
            ),
            PdfLoadError::Other(_)
        ));
        assert!(matches!(
            map_load_pdf_error(LoadPdfError::Invalid, Some("pw")),
            PdfLoadError::Other(_)
        ));

        assert!(
            PdfLoadError::PasswordRequired
                .to_string()
                .to_ascii_lowercase()
                .contains("password")
        );
        assert!(
            PdfLoadError::WrongPassword
                .to_string()
                .to_ascii_lowercase()
                .contains("incorrect password")
        );
        assert_eq!(
            PdfLoadError::Other("Custom error".to_owned()).to_string(),
            "Custom error"
        );
    }

    #[test]
    fn invalid_pdf_bytes_return_other_error() {
        assert!(matches!(
            PdfDocumentData::from_bytes_with_password(b"not a valid pdf".to_vec(), None),
            Err(PdfLoadError::Other(_))
        ));
        assert!(matches!(
            PdfDocumentData::from_bytes_with_password(b"not a valid pdf".to_vec(), Some("secret")),
            Err(PdfLoadError::Other(_))
        ));
        assert!(PdfDocumentData::from_bytes(b"not a valid pdf".to_vec()).is_err());
    }

    #[test]
    fn recognised_text_goes_into_a_password_protected_pdf() {
        let password = Some("zinc-secret");
        let encrypted = Arc::new(build_rc4_encrypted_test_pdf("zinc-secret"));
        let source = zn_ocr::page::open_for_recognition(&encrypted, password).unwrap();
        // A recogniser that finds one word near the foot of the page, clear of its text.
        let page = zn_ocr::page::recognise_page(
            &source.pdf,
            0,
            100.0,
            &zn_ocr::OcrOptions::default(),
            |image, _| {
                let (w, h) = (f64::from(image.width), f64::from(image.height));
                let [left, top, right, bottom] = [0.2 * w, 0.8 * h, 0.5 * w, 0.83 * h];
                Ok(zn_ocr::OcrPageResult {
                    backend_used: "fake".to_owned(),
                    width: image.width,
                    height: image.height,
                    text: "Zanzibar".to_owned(),
                    words: vec![zn_ocr::OcrWord {
                        text: "Zanzibar".to_owned(),
                        pixel_quad: [[left, top], [right, top], [right, bottom], [left, bottom]],
                        norm_rect: [0.2, 0.8, 0.3, 0.03],
                        confidence: 1.0,
                        line_index: 0,
                    }],
                    skew_degrees: 0.0,
                })
            },
        )
        .unwrap();
        let layer = page.layer.expect("a layer for the word");
        let updated =
            zn_pdf_annot::embed_ocr_text_layers(&encrypted, &[layer], password).unwrap();
        let doc = PdfDocumentData::from_bytes_with_password(updated, password)
            .expect("the saved PDF still opens with its password");
        assert!(doc.page_words[0].iter().any(|w| w.text == "Zanzibar"), "{:?}", doc.page_texts);
        assert!(!doc.search_document("Confidential Research").is_empty());
    }

    #[test]
    fn encrypted_pdf_unlock_render_text_outline_and_links() {
        // Sanity-check RFC 1321 MD5 test vectors used by the synthetic fixture builder.
        assert_eq!(
            hex_encode(&test_md5(b"")),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        assert_eq!(
            hex_encode(&test_md5(b"abc")),
            "900150983cd24fb0d6963f7d28e17f72"
        );

        let encrypted = build_rc4_encrypted_test_pdf("zinc-secret");

        // 1. Missing or empty password -> PasswordRequired.
        assert_eq!(
            PdfDocumentData::from_bytes_with_password(encrypted.clone(), None).err(),
            Some(PdfLoadError::PasswordRequired)
        );
        assert_eq!(
            PdfDocumentData::from_bytes_with_password(encrypted.clone(), Some("")).err(),
            Some(PdfLoadError::PasswordRequired)
        );

        // 2. Non-empty wrong password -> WrongPassword.
        assert_eq!(
            PdfDocumentData::from_bytes_with_password(encrypted.clone(), Some("wrong-pw")).err(),
            Some(PdfLoadError::WrongPassword)
        );

        // 3. Backwards-compatible `from_bytes` reports a readable error string.
        let legacy_err = PdfDocumentData::from_bytes(encrypted.clone())
            .err()
            .expect("from_bytes without password must fail on encrypted PDF");
        assert!(legacy_err.to_ascii_lowercase().contains("password"));

        // 4. Correct password unlocks full document pipeline.
        let doc = PdfDocumentData::from_bytes_with_password(encrypted.clone(), Some("zinc-secret"))
            .expect("correct password must unlock encrypted PDF");
        assert_eq!(doc.password().as_deref(), Some("zinc-secret"));
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.page_dims, vec![(612.0, 792.0)]);

        // Text extraction & in-document search work on the decrypted content stream.
        let hits = doc.search_document("Confidential Research");
        assert!(
            !hits.is_empty(),
            "expected decrypted text search match, got page_texts={:?}",
            doc.page_texts
        );
        assert!(!hits[0].rects.is_empty());

        // Outline extraction decodes encrypted outline titles.
        assert_eq!(doc.outline.len(), 1);
        assert_eq!(doc.outline[0].title, "Encrypted Section");
        assert_eq!(doc.outline[0].page, 0);

        // Link extraction decodes encrypted URI annotation strings.
        let links = doc.extract_pdf_links();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].len(), 1);
        assert_eq!(
            links[0][0].target,
            PdfLinkTarget::Uri("https://example.org/protected".to_owned())
        );

        // Page rasterization, cropping, and page-size inspection automatically use the stored password.
        assert!(
            rasterize_page(&doc.bytes, 0, 1.0, 0, PageAppearance::Normal).is_some(),
            "rasterize_page(&doc.bytes, ...) should use the unlocked password"
        );
        assert!(
            doc.crop_region_image(
                0,
                NormalizedRect {
                    x: 0.05,
                    y: 0.05,
                    w: 0.80,
                    h: 0.25,
                },
                1.0,
            )
            .is_some(),
            "crop_region_image should work on unlocked encrypted PDF"
        );
        assert_eq!(pdf_page_sizes(&doc.bytes), Some(vec![(612.0, 792.0)]));

        // Standalone raw bytes (not registered via `doc`) require explicit password.
        let raw_arc = Arc::new(encrypted.clone());
        assert!(pdf_page_sizes(&raw_arc).is_none());
        assert_eq!(
            pdf_page_sizes_with_password(&raw_arc, Some("zinc-secret")),
            Some(vec![(612.0, 792.0)])
        );
        assert!(rasterize_page(&raw_arc, 0, 1.0, 0, PageAppearance::Normal).is_none());
        assert!(
            rasterize_page_with_password(
                &raw_arc,
                0,
                1.0,
                0,
                PageAppearance::Normal,
                Some("zinc-secret"),
            )
            .is_some()
        );

        // `try_load` via in-memory PDF registry propagates typed errors and unlocks cleanly.
        let mem_key = "mem://test-encrypted-pdf-engine.pdf";
        register_memory_pdf(mem_key, encrypted);
        assert_eq!(
            PdfDocumentData::try_load(Some(mem_key), "Secret", None).err(),
            Some(PdfLoadError::PasswordRequired)
        );
        assert_eq!(
            PdfDocumentData::try_load(Some(mem_key), "Secret", Some("bad")).err(),
            Some(PdfLoadError::WrongPassword)
        );
        let unlocked = PdfDocumentData::try_load(Some(mem_key), "Secret", Some("zinc-secret"))
            .expect("try_load with correct password must succeed");
        assert_eq!(unlocked.page_count(), 1);
        assert_eq!(unlocked.password().as_deref(), Some("zinc-secret"));
        unregister_memory_pdf(mem_key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn from_path_with_password_handles_missing_and_encrypted_files() {
        let missing = std::env::temp_dir().join("zinc_nonexistent_encrypted_pdf_test.pdf");
        assert!(matches!(
            PdfDocumentData::from_path_with_password(&missing, None),
            Err(PdfLoadError::Other(_))
        ));

        let encrypted = build_rc4_encrypted_test_pdf("disk-pass");
        let tmp = std::env::temp_dir().join(format!(
            "zinc_encrypted_pdf_test_{}.pdf",
            std::process::id()
        ));
        std::fs::write(&tmp, &encrypted).expect("write temp encrypted pdf");

        assert!(PdfDocumentData::from_path(&tmp).is_err());
        assert_eq!(
            PdfDocumentData::from_path_with_password(&tmp, None).err(),
            Some(PdfLoadError::PasswordRequired)
        );
        assert_eq!(
            PdfDocumentData::from_path_with_password(&tmp, Some("nope")).err(),
            Some(PdfLoadError::WrongPassword)
        );
        let doc = PdfDocumentData::from_path_with_password(&tmp, Some("disk-pass"))
            .expect("from_path_with_password should unlock encrypted PDF");
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.password().as_deref(), Some("disk-pass"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn recolor_rgba_to_bgra_matches_scalar_reference_for_all_appearances() {
        fn ref_recolor(buf: &mut [u8], appearance: PageAppearance) {
            match appearance {
                PageAppearance::Normal => {
                    for px in buf.chunks_exact_mut(4) {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                }
                PageAppearance::Dark => {
                    const INV_AMOUNT: f32 = 0.92;
                    for px in buf.chunks_exact_mut(4) {
                        let r0 = px[0] as f32 / 255.0;
                        let g0 = px[1] as f32 / 255.0;
                        let b0 = px[2] as f32 / 255.0;
                        let r = INV_AMOUNT * (1.0 - r0) + (1.0 - INV_AMOUNT) * r0;
                        let g = INV_AMOUNT * (1.0 - g0) + (1.0 - INV_AMOUNT) * g0;
                        let b = INV_AMOUNT * (1.0 - b0) + (1.0 - INV_AMOUNT) * b0;
                        let or = (-0.574 * r + 1.430 * g + 0.144 * b).clamp(0.0, 1.0);
                        let og = (0.426 * r + 0.430 * g + 0.144 * b).clamp(0.0, 1.0);
                        let ob = (0.426 * r + 1.430 * g - 0.856 * b).clamp(0.0, 1.0);
                        px[0] = (ob * 255.0 + 0.5) as u8;
                        px[1] = (og * 255.0 + 0.5) as u8;
                        px[2] = (or * 255.0 + 0.5) as u8;
                        px[3] = 255;
                    }
                }
                PageAppearance::Sepia => {
                    const SR: f32 = 244.0 / 255.0;
                    const SG: f32 = 236.0 / 255.0;
                    const SB: f32 = 216.0 / 255.0;
                    for px in buf.chunks_exact_mut(4) {
                        let r = (px[0] as f32 * SR + 0.5) as u8;
                        let g = (px[1] as f32 * SG + 0.5) as u8;
                        let b = (px[2] as f32 * SB + 0.5) as u8;
                        px[0] = b;
                        px[1] = g;
                        px[2] = r;
                        px[3] = 255;
                    }
                }
            }
        }

        // Build a test buffer containing all 256 gray levels plus a 17x17x17 RGB grid and non-multiple-of-8 tail.
        let mut src = Vec::new();
        for v in 0u8..=255 {
            src.extend_from_slice(&[v, v, v, v.wrapping_mul(3)]);
        }
        for r in (0u16..=255).step_by(15) {
            for g in (0u16..=255).step_by(15) {
                for b in (0u16..=255).step_by(15) {
                    src.extend_from_slice(&[r as u8, g as u8, b as u8, 128]);
                }
            }
        }
        // Extra 3 pixels to exercise the SIMD tail remainder (< 8 pixels).
        src.extend_from_slice(&[12, 34, 56, 78, 255, 0, 128, 0, 1, 254, 127, 42]);

        // Normal & Sepia must match bit-for-bit.
        for appearance in [PageAppearance::Normal, PageAppearance::Sepia] {
            let mut got = src.clone();
            let mut expected = src.clone();
            recolor_rgba_to_bgra(&mut got, appearance);
            ref_recolor(&mut expected, appearance);
            assert_eq!(got, expected, "exact mismatch for {appearance:?}");
        }

        // Dark mode (collapsed matrix + FMA) must stay within <= 1 LSB (exact on virtually all pixels).
        let mut got_dark = src.clone();
        let mut expected_dark = src.clone();
        recolor_rgba_to_bgra(&mut got_dark, PageAppearance::Dark);
        ref_recolor(&mut expected_dark, PageAppearance::Dark);
        let mut max_diff = 0u8;
        for (idx, (&a, &b)) in got_dark.iter().zip(expected_dark.iter()).enumerate() {
            let d = a.abs_diff(b);
            max_diff = max_diff.max(d);
            assert!(
                d <= 1,
                "Dark mismatch > 1 LSB at byte {idx} (px {}): got {a}, expected {b}",
                idx / 4
            );
        }
        assert!(max_diff <= 1);
    }

    #[test]
    fn crop_figure_from_bgra_trims_margins_and_preserves_blank() {
        let (w, h) = (100u32, 80u32);
        let mut bgra = vec![255u8; (w as usize) * (h as usize) * 4];
        // Place dark ink inside [30..=50, 20..=40].
        for y in 20..=40 {
            for x in 30..=50 {
                let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                bgra[off] = 20;
                bgra[off + 1] = 30;
                bgra[off + 2] = 40;
                bgra[off + 3] = 255;
            }
        }
        let img = crop_figure_from_bgra(
            w,
            h,
            &bgra,
            NormalizedRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
        )
        .expect("cropped figure");
        let sz = img.size(0);
        // pad = clamp(round(80 * 0.014), 6, 24) = 6 => width = (50+1+6) - (30-6) = 33, height = (40+1+6) - (20-6) = 33
        assert_eq!(sz.width.0, 33);
        assert_eq!(sz.height.0, 33);

        // Blank region keeps its original crop dimensions.
        let blank = vec![255u8; (w as usize) * (h as usize) * 4];
        let img_blank = crop_figure_from_bgra(
            w,
            h,
            &blank,
            NormalizedRect {
                x: 0.25,
                y: 0.25,
                w: 0.5,
                h: 0.5,
            },
        )
        .expect("blank crop");
        assert_eq!(img_blank.size(0).width.0, 50);
        assert_eq!(img_blank.size(0).height.0, 40);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn build_vector_text_test_pdf() -> Vec<u8> {
        let stream = b"0.15 0.35 0.65 rg 48 620 516 110 re f\n\
0.85 0.25 0.20 rg 72 480 200 80 re f\n\
0 0 0 rg BT /F1 18 Tf 72 670 Td (Mmap Thumbnail Bit-Exact Proof) Tj ET\n";

        let mut out = Vec::new();
        let mut offsets = vec![0usize; 6];
        out.extend_from_slice(b"%PDF-1.4\n");

        offsets[1] = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets[2] = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 4 0 R ] /Count 1 >>\nendobj\n");
        offsets[3] = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );
        offsets[4] = out.len();
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        offsets[5] = out.len();
        out.extend_from_slice(
            format!("5 0 obj\n<< /Length {} >>\nstream\n", stream.len()).as_bytes(),
        );
        out.extend_from_slice(stream);
        out.extend_from_slice(b"endstream\nendobj\n");

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in &offsets[1..6] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn mmap_first_page_thumb_is_bit_exact_and_releases_file_handle() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zinc_mmap_thumb_proof_{}_{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let pdf_bytes = build_vector_text_test_pdf();
        let pdf_path = dir.join("sample.pdf");
        let renamed_path = dir.join("sample_renamed.pdf");
        std::fs::write(&pdf_path, &pdf_bytes).expect("write temp pdf");

        let (w, h) = (240, 320);
        let mem_img = rasterize_first_page_thumb(&Arc::new(pdf_bytes.clone()), w, h)
            .expect("in-memory page-0 thumb should render");
        let mmap_img = rasterize_first_page_thumb_from_path(&pdf_path, w, h)
            .expect("mmap page-0 thumb should render");

        assert_eq!(mmap_img.size(0), mem_img.size(0));
        let mem_px = mem_img.as_bytes(0).expect("in-memory BGRA bytes");
        let mmap_px = mmap_img.as_bytes(0).expect("mmap BGRA bytes");
        assert_eq!(
            mmap_px, mem_px,
            "mmap and in-memory page-0 thumbnails must be bit-identical"
        );
        assert!(
            mmap_px.chunks_exact(4).any(|px| px != [255, 255, 255, 255]),
            "test PDF must render non-blank colored content"
        );

        // Repeat at a different size and back to verify thread-local `vello_cpu::Resources` reuse
        // never leaks state across rasterizations.
        let small_mmap = rasterize_first_page_thumb_from_path(&pdf_path, 128, 170)
            .expect("second mmap thumb at smaller size");
        let small_mem = rasterize_first_page_thumb(&Arc::new(pdf_bytes), 128, 170)
            .expect("second in-memory thumb at smaller size");
        assert_eq!(small_mmap.size(0), small_mem.size(0));
        assert_eq!(small_mmap.as_bytes(0), small_mem.as_bytes(0));
        let repeat_mmap = rasterize_first_page_thumb_from_path(&pdf_path, w, h)
            .expect("repeat mmap thumb at original size");
        assert_eq!(repeat_mmap.as_bytes(0), Some(mem_px));

        // Prove both `Mmap` and `File` handles were dropped before returning (critical on Windows).
        std::fs::rename(&pdf_path, &renamed_path)
            .expect("rename must succeed immediately after mmap thumbnail returns");
        std::fs::remove_file(&renamed_path)
            .expect("remove_file must succeed immediately after rename");

        // Empty, missing, directory, and corrupt files must return `None` without panicking or
        // leaking handles.
        let empty_path = dir.join("empty.pdf");
        std::fs::write(&empty_path, b"").expect("write empty file");
        assert!(rasterize_first_page_thumb_from_path(&empty_path, w, h).is_none());
        std::fs::remove_file(&empty_path).expect("remove empty file");

        let missing_path = dir.join("does_not_exist.pdf");
        assert!(rasterize_first_page_thumb_from_path(&missing_path, w, h).is_none());
        assert!(rasterize_first_page_thumb_from_path(&dir, w, h).is_none());

        let corrupt_path = dir.join("corrupt.pdf");
        let corrupt_renamed = dir.join("corrupt_renamed.pdf");
        std::fs::write(&corrupt_path, b"not a valid pdf payload").expect("write corrupt file");
        assert!(rasterize_first_page_thumb_from_path(&corrupt_path, w, h).is_none());
        std::fs::rename(&corrupt_path, &corrupt_renamed)
            .expect("corrupt file handle must also be released before returning");
        std::fs::remove_file(&corrupt_renamed).expect("remove corrupt file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proof_sepia_simd_is_zero_ulp_bit_exact_with_lut() {
        fn sepia_lut_reference(buf: &mut [u8]) {
            for px in buf.chunks_exact_mut(4) {
                let r = SEPIA_LUT_R[px[0] as usize];
                let g = SEPIA_LUT_G[px[1] as usize];
                let b = SEPIA_LUT_B[px[2] as usize];
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = 255;
            }
        }

        // Exhaustively verify the integer divide-by-255 identity across all 256 inputs and
        // all three sepia channel multipliers (`244`, `236`, `216`).
        for c in 0u16..=255 {
            for (num, lut) in [
                (244u16, &SEPIA_LUT_R),
                (236u16, &SEPIA_LUT_G),
                (216u16, &SEPIA_LUT_B),
            ] {
                let x = c * num + 127;
                assert!(x <= 62_347);
                let approx = ((x + 1 + (x >> 8)) >> 8) as u8;
                assert_eq!(
                    approx, lut[c as usize],
                    "0-ULP identity mismatch for c={c}, num={num}"
                );
            }
        }

        let alphas = [0u8, 1, 128, 255];

        // Cover all 256 byte values independently in R, G, and B channels plus mixed tuples
        // with non-255 alpha inputs.
        let mut full = Vec::with_capacity(256 * 4 * 4);
        for v in 0u8..=255 {
            let a = alphas[(v as usize) % alphas.len()];
            full.extend_from_slice(&[v, 0, 0, a]);
            full.extend_from_slice(&[0, v, 0, alphas[((v as usize) + 1) % alphas.len()]]);
            full.extend_from_slice(&[0, 0, v, alphas[((v as usize) + 2) % alphas.len()]]);
            full.extend_from_slice(&[
                v,
                v.wrapping_mul(5).wrapping_add(13),
                255 - v,
                alphas[((v as usize) + 3) % alphas.len()],
            ]);
        }

        let mut simd_full = full.clone();
        let mut lut_full = full.clone();
        recolor_rgba_to_bgra(&mut simd_full, PageAppearance::Sepia);
        sepia_lut_reference(&mut lut_full);
        assert_eq!(
            simd_full, lut_full,
            "full 0..=255 channel sweep must be 0-ULP bit-exact"
        );

        // Exercise boundary lengths (`0..=132`) and unaligned RGBA sub-slices (`offset in 0..32`
        // stepped by 4) across all non-255 alpha values, verifying adjacent sentinel bytes stay intact.
        for &len in &[0usize, 4, 28, 32, 36, 60, 64, 68, 132] {
            for offset in (0usize..32).step_by(4) {
                for &alpha in &alphas {
                    let total = offset + len + 8;
                    let mut simd_backing = vec![0xA5u8; total];
                    for (idx, px) in simd_backing[offset..offset + len]
                        .chunks_exact_mut(4)
                        .enumerate()
                    {
                        let r = ((idx * 37 + offset) & 0xFF) as u8;
                        let g = ((idx * 73 + len) & 0xFF) as u8;
                        let b = ((idx * 149 + alpha as usize) & 0xFF) as u8;
                        px.copy_from_slice(&[r, g, b, alpha]);
                    }
                    let mut lut_backing = simd_backing.clone();

                    recolor_rgba_to_bgra(
                        &mut simd_backing[offset..offset + len],
                        PageAppearance::Sepia,
                    );
                    sepia_lut_reference(&mut lut_backing[offset..offset + len]);

                    assert_eq!(
                        simd_backing, lut_backing,
                        "0-ULP mismatch for len={len}, offset={offset}, alpha={alpha}"
                    );
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn build_multipage_vector_test_pdf() -> Vec<u8> {
        let stream_0 = b"0.15 0.35 0.65 rg 48 620 516 110 re f\n\
0 0 0 rg BT /F1 18 Tf 72 670 Td (Page 1 Portrait Mmap Proof) Tj ET\n";
        let stream_1 = b"0.80 0.20 0.30 rg 60 400 640 120 re f\n\
0.10 0.55 0.25 rg 100 180 420 90 re f\n\
0 0 0 rg BT /F1 18 Tf 80 450 Td (Page 2 Landscape Mmap Proof) Tj ET\n";

        let mut out = Vec::new();
        let mut offsets = vec![0usize; 8];
        out.extend_from_slice(b"%PDF-1.4\n");

        offsets[1] = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets[2] = out.len();
        out.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [ 4 0 R 6 0 R ] /Count 2 >>\nendobj\n",
        );
        offsets[3] = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );
        offsets[4] = out.len();
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        offsets[5] = out.len();
        out.extend_from_slice(
            format!("5 0 obj\n<< /Length {} >>\nstream\n", stream_0.len()).as_bytes(),
        );
        out.extend_from_slice(stream_0);
        out.extend_from_slice(b"endstream\nendobj\n");

        offsets[6] = out.len();
        out.extend_from_slice(
            b"6 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 792 612] /Resources << /Font << /F1 3 0 R >> >> /Contents 7 0 R >>\nendobj\n",
        );
        offsets[7] = out.len();
        out.extend_from_slice(
            format!("7 0 obj\n<< /Length {} >>\nstream\n", stream_1.len()).as_bytes(),
        );
        out.extend_from_slice(stream_1);
        out.extend_from_slice(b"endstream\nendobj\n");

        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 8\n0000000000 65535 f \n");
        for off in &offsets[1..8] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn proof_mmap_page_sizes_and_rasterize_page_from_path_bit_exact_and_drop_handle() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zinc_mmap_preview_proof_{}_{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let pdf_bytes = build_multipage_vector_test_pdf();
        let pdf_arc = Arc::new(pdf_bytes.clone());
        let pdf_path = dir.join("multipage.pdf");
        let renamed_path = dir.join("multipage_renamed.pdf");
        std::fs::write(&pdf_path, &pdf_bytes).expect("write multipage temp pdf");

        let expected_sizes = pdf_page_sizes(&pdf_arc).expect("in-memory page sizes");
        let mmap_sizes = pdf_page_sizes_from_path(&pdf_path).expect("mmap page sizes");
        assert_eq!(mmap_sizes, expected_sizes);
        assert_eq!(mmap_sizes, vec![(612.0, 792.0), (792.0, 612.0)]);

        for page_idx in 0..2 {
            for rot in [0u16, 90] {
                for appearance in [
                    PageAppearance::Normal,
                    PageAppearance::Sepia,
                    PageAppearance::Dark,
                ] {
                    let mem_img = rasterize_page(&pdf_arc, page_idx, 0.5, rot, appearance)
                        .expect("in-memory page raster");
                    let mmap_img =
                        rasterize_page_from_path(&pdf_path, page_idx, 0.5, rot, appearance)
                            .expect("mmap page raster");
                    assert_eq!(
                        mmap_img.size(0),
                        mem_img.size(0),
                        "size mismatch for page={page_idx} rot={rot} appearance={appearance:?}"
                    );
                    assert_eq!(
                        mmap_img.as_bytes(0),
                        mem_img.as_bytes(0),
                        "pixel mismatch for page={page_idx} rot={rot} appearance={appearance:?}"
                    );
                }
            }
        }

        // Out-of-bounds page index returns None without leaking handles.
        assert!(
            rasterize_page_from_path(&pdf_path, 2, 0.5, 0, PageAppearance::Normal).is_none()
        );

        // Prove both `Mmap` and `File` handles were dropped before returning (critical on Windows).
        std::fs::rename(&pdf_path, &renamed_path)
            .expect("rename must succeed immediately after mmap helpers return");
        std::fs::remove_file(&renamed_path)
            .expect("remove_file must succeed immediately after rename");

        // Missing, directory, empty, and corrupt paths must return `None` cleanly.
        let missing_path = dir.join("does_not_exist.pdf");
        assert!(pdf_page_sizes_from_path(&missing_path).is_none());
        assert!(
            rasterize_page_from_path(&missing_path, 0, 0.5, 0, PageAppearance::Normal).is_none()
        );
        assert!(pdf_page_sizes_from_path(&dir).is_none());
        assert!(rasterize_page_from_path(&dir, 0, 0.5, 0, PageAppearance::Normal).is_none());

        let empty_path = dir.join("empty.pdf");
        std::fs::write(&empty_path, b"").expect("write empty file");
        assert!(pdf_page_sizes_from_path(&empty_path).is_none());
        assert!(
            rasterize_page_from_path(&empty_path, 0, 0.5, 0, PageAppearance::Normal).is_none()
        );
        std::fs::remove_file(&empty_path).expect("remove empty file");

        let corrupt_path = dir.join("corrupt.pdf");
        let corrupt_renamed = dir.join("corrupt_renamed.pdf");
        std::fs::write(&corrupt_path, b"not a valid pdf payload").expect("write corrupt file");
        assert!(pdf_page_sizes_from_path(&corrupt_path).is_none());
        assert!(
            rasterize_page_from_path(&corrupt_path, 0, 0.5, 0, PageAppearance::Normal).is_none()
        );
        std::fs::rename(&corrupt_path, &corrupt_renamed)
            .expect("corrupt file handle must be released before returning");
        std::fs::remove_file(&corrupt_renamed).expect("remove corrupt file");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
