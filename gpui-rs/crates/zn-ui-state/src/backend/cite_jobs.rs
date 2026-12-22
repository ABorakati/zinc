//! Citation formatting that runs off the UI thread: the Settings citation preview and Copy
//! Citation / Copy Bibliography.
//!
//! citeproc-js runs on one worker shared with Word and the local HTTP API, and a cold start can
//! take seconds, so the UI thread only gathers the input, hands the formatting to
//! `background_spawn`, and applies the result when it arrives. In the browser build there are no
//! threads: GPUI web runs the same task later on the page's own thread, so the click still returns
//! at once.

use super::universal_cite::write_clipboard;
use super::*;
use gpui::AppContext as _;
use zn_cite_runtime::{UniversalCiteItem, wrap_citation_html_with_anchor};

/// Which reference type (or library item) the Settings > Citations live preview formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CitePreviewSample {
    /// Preview the item currently selected in the library (falls back to JournalArticle if none selected).
    #[default]
    Selected,
    JournalArticle,
    Book,
    BookSection,
    Webpage,
    ConferencePaper,
    Thesis,
    /// Format a curated multi-type set (Journal article + Book + Book chapter + Webpage) together,
    /// just like Zotero's Reference Test Pane / Style Editor.
    AllTypes,
}

impl CitePreviewSample {
    /// Fixed sample choices shown in the Reference Type selector (in display order).
    pub const ALL_FIXED: &'static [Self] = &[
        Self::JournalArticle,
        Self::Book,
        Self::BookSection,
        Self::Webpage,
        Self::ConferencePaper,
        Self::Thesis,
        Self::AllTypes,
    ];

    /// Short UI label for the Reference Type selector chip.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Selected => "Selected",
            Self::JournalArticle => "Article",
            Self::Book => "Book",
            Self::BookSection => "Chapter",
            Self::Webpage => "Webpage",
            Self::ConferencePaper => "Conference",
            Self::Thesis => "Thesis",
            Self::AllTypes => "All types",
        }
    }

    /// Stable lowercase slug used in deterministic GPUI element IDs.
    pub fn id_slug(&self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::JournalArticle => "article",
            Self::Book => "book",
            Self::BookSection => "chapter",
            Self::Webpage => "webpage",
            Self::ConferencePaper => "conference",
            Self::Thesis => "thesis",
            Self::AllTypes => "all",
        }
    }

    /// The sample actually formatted given whether a library item is selected
    /// (`Selected` falls back to `JournalArticle` when nothing is selected).
    pub fn effective(self, has_selected_item: bool) -> Self {
        if self == Self::Selected && !has_selected_item {
            Self::JournalArticle
        } else {
            self
        }
    }

    /// Number of reference items formatted for this sample (`4` for `AllTypes`, `1` otherwise).
    pub fn item_count(self) -> usize {
        match self {
            Self::AllTypes => 4,
            _ => 1,
        }
    }
}

/// What a citation preview is made for. Two requests with the same fields give the same preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitePreviewRequest {
    pub style: String,
    pub engine: CiteEngine,
    pub compare_all: bool,
    pub sample: CitePreviewSample,
    /// Selected item key plus its last-modified stamp; `None` when not previewing a selected item.
    pub item: Option<String>,
}

impl CitePreviewRequest {
    /// Whether a preview made for `self` also answers `wanted` (a three-engine run answers a
    /// single-engine request for the same style, engine, sample and item).
    fn covers(&self, wanted: &Self) -> bool {
        self.style == wanted.style
            && self.engine == wanted.engine
            && self.sample == wanted.sample
            && self.item == wanted.item
            && (self.compare_all || !wanted.compare_all)
    }
}

/// A finished citation preview.
#[derive(Debug, Clone)]
pub struct CitePreviewResult {
    /// Output of the engine chosen in Settings.
    pub active: EnginePreviewOutput,
    /// All three engines side by side; only made when "compare all" is on.
    pub comparison: Option<ThreeEnginePreview>,
}

/// A Copy Citation / Copy Bibliography request for one or more items.
#[derive(Debug, Clone)]
pub struct CitationCopy {
    pub keys: Vec<String>,
    pub bibliography: bool,
    /// Title of the toast shown once the text is on the clipboard.
    pub toast_title: String,
    /// Show the copied text in the toast.
    pub show_text: bool,
    /// Also hand the formatted text (plain and HTML) to the quick-copy drag.
    pub start_drag: bool,
}

/// The runtime engine for a Settings > Citations choice.
pub fn runtime_engine(engine: CiteEngine) -> CiteRuntimeEngine {
    match engine {
        CiteEngine::Citeproc => CiteRuntimeEngine::CiteprocJs,
        CiteEngine::Hayagriva => CiteRuntimeEngine::Hayagriva,
        CiteEngine::CiteprocRs => CiteRuntimeEngine::CiteprocRs,
    }
}

fn engine_label(engine: CiteRuntimeEngine) -> &'static str {
    match engine {
        CiteRuntimeEngine::CiteprocJs => "citeproc-js",
        CiteRuntimeEngine::Hayagriva => "Hayagriva",
        CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
    }
}

fn sample_journal_article() -> Value {
    json!({
        "key": "PREVIEW1",
        "itemType": "journalArticle",
        "title": "Enhanced recovery after surgery protocols in hepatobiliary and liver transplantation",
        "creators": [
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
        ],
        "publicationTitle": "New England Journal of Medicine",
        "volume": "394",
        "issue": "9",
        "pages": "812-826",
        "date": "2026-02-15",
        "DOI": "10.1056/NEJMoa2601234"
    })
}

fn sample_book() -> Value {
    json!({
        "key": "PREVIEW_BOOK",
        "itemType": "book",
        "title": "Foundations of Clinical Trial Design",
        "creators": [
            { "creatorType": "author", "firstName": "Clara E.", "lastName": "Henderson" }
        ],
        "publisher": "Oxford University Press",
        "place": "Oxford",
        "edition": "3rd",
        "date": "2024",
        "ISBN": "978-0-19-884210-1"
    })
}

fn sample_book_section() -> Value {
    json!({
        "key": "PREVIEW_CHAPTER",
        "itemType": "bookSection",
        "title": "Adaptive Randomization in Surgical Outcomes Research",
        "creators": [
            { "creatorType": "author", "firstName": "David K.", "lastName": "Patel" },
            { "creatorType": "author", "firstName": "Mei-Ling", "lastName": "Zhou" },
            { "creatorType": "editor", "firstName": "Robert S.", "lastName": "Grant" }
        ],
        "bookTitle": "Handbook of Evidence-Based Surgery",
        "publisher": "Springer",
        "place": "Cham",
        "pages": "145-178",
        "date": "2025"
    })
}

fn sample_webpage() -> Value {
    json!({
        "key": "PREVIEW_WEBPAGE",
        "itemType": "webpage",
        "title": "Global Guidelines for Safe Surgery and Perioperative Care",
        "creators": [
            { "creatorType": "author", "name": "World Health Organization" }
        ],
        "websiteTitle": "WHO Health Topics",
        "url": "https://www.who.int/publications/guidelines/safe-surgery",
        "date": "2025-11-04",
        "accessDate": "2026-03-18"
    })
}

fn sample_conference_paper() -> Value {
    json!({
        "key": "PREVIEW_CONF",
        "itemType": "conferencePaper",
        "title": "Zero-Overhead Citation Formatting in Native Desktop Reference Managers",
        "creators": [
            { "creatorType": "author", "firstName": "Sofia", "lastName": "Alvarez" },
            { "creatorType": "author", "firstName": "Marcus", "lastName": "Lindqvist" }
        ],
        "proceedingsTitle": "Proceedings of the International Conference on Digital Libraries",
        "place": "Zurich",
        "pages": "42-55",
        "date": "2025-09-12"
    })
}

fn sample_thesis() -> Value {
    json!({
        "key": "PREVIEW_THESIS",
        "itemType": "thesis",
        "title": "Machine Learning Risk Stratification After Hepatic Resection",
        "creators": [
            { "creatorType": "author", "firstName": "Priya", "lastName": "Nair" }
        ],
        "thesisType": "PhD thesis",
        "university": "University of Cambridge",
        "place": "Cambridge",
        "date": "2025"
    })
}

/// Build the Zotero-schema item(s) formatted by the citation preview for `sample`.
pub fn sample_preview_items(
    sample: CitePreviewSample,
    selected: Option<&ItemDetail>,
) -> Vec<Value> {
    match sample {
        CitePreviewSample::Selected => selected
            .map(|d| vec![Value::Object(d.data.clone())])
            .unwrap_or_else(|| vec![sample_journal_article()]),
        CitePreviewSample::JournalArticle => vec![sample_journal_article()],
        CitePreviewSample::Book => vec![sample_book()],
        CitePreviewSample::BookSection => vec![sample_book_section()],
        CitePreviewSample::Webpage => vec![sample_webpage()],
        CitePreviewSample::ConferencePaper => vec![sample_conference_paper()],
        CitePreviewSample::Thesis => vec![sample_thesis()],
        CitePreviewSample::AllTypes => vec![
            sample_journal_article(),
            sample_book(),
            sample_book_section(),
            sample_webpage(),
        ],
    }
}

/// Item previewed when nothing is selected.
pub fn sample_preview_item() -> Value {
    sample_journal_article()
}

#[cfg(not(target_arch = "wasm32"))]
struct Stopwatch(std::time::Instant);
#[cfg(target_arch = "wasm32")]
struct Stopwatch;

impl Stopwatch {
    fn start() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self(std::time::Instant::now())
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self
        }
    }

    fn elapsed_ms(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

/// Format `items` with one engine for the preview, never panicking.
pub(super) fn preview_one_engine(
    runtime: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style: &str,
    items: &[Value],
) -> EnginePreviewOutput {
    let started = Stopwatch::start();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.format_items(engine, style, items, CiteOutputFormat::Text)
    }));
    let elapsed_ms = started.elapsed_ms();
    let (citation, bibliography, error) = match outcome {
        Ok(Ok(f)) if engine == CiteRuntimeEngine::CiteprocJs && f.engine_used != engine => (
            String::new(),
            String::new(),
            Some(
                "citeproc-js could not start, so citations are being formatted with citeproc-rs instead."
                    .to_owned(),
            ),
        ),
        Ok(Ok(f)) => (f.citation.trim().to_owned(), f.bibliography.trim().to_owned(), None),
        Ok(Err(err)) => (String::new(), String::new(), Some(err.to_string())),
        Err(_) => (
            String::new(),
            String::new(),
            Some("The citation engine stopped unexpectedly while formatting this style.".to_owned()),
        ),
    };
    EnginePreviewOutput {
        engine,
        label: engine_label(engine).to_owned(),
        citation,
        bibliography,
        elapsed_ms,
        error,
        matches_js: None,
    }
}

/// Make a citation preview of `items`: only `engine` unless `compare_all`, when all three engines
/// run side by side. Blocking; call it off the UI thread.
pub fn compute_cite_preview_items(
    runtime: &CiteRuntime,
    style: &str,
    engine: CiteRuntimeEngine,
    compare_all: bool,
    items: &[Value],
) -> CitePreviewResult {
    if !compare_all {
        return CitePreviewResult {
            active: preview_one_engine(runtime, engine, style, items),
            comparison: None,
        };
    }
    let cmp = runtime.preview_all_engines(style, items);
    let active = match engine {
        CiteRuntimeEngine::CiteprocJs => cmp.citeproc_js.clone(),
        CiteRuntimeEngine::Hayagriva => cmp.hayagriva.clone(),
        CiteRuntimeEngine::CiteprocRs => cmp.citeproc_rs.clone(),
    };
    CitePreviewResult {
        active,
        comparison: Some(cmp),
    }
}

/// Make a citation preview of `item`: only `engine` unless `compare_all`, when all three engines
/// run side by side. Blocking; call it off the UI thread.
pub fn compute_cite_preview(
    runtime: &CiteRuntime,
    style: &str,
    engine: CiteRuntimeEngine,
    compare_all: bool,
    item: &Value,
) -> CitePreviewResult {
    compute_cite_preview_items(
        runtime,
        style,
        engine,
        compare_all,
        std::slice::from_ref(item),
    )
}

/// Text formatted for the clipboard.
#[derive(Debug)]
struct CopiedText {
    plain: String,
    /// Empty unless HTML was asked for.
    html: String,
    /// The chosen formatter could not run and another one made the text.
    fallback: bool,
}

/// Said with a copy when [`CopiedText::fallback`] is set (only citeproc-js has a stand-in).
const FALLBACK_NOTE: &str = "Zotero's formatter (citeproc-js) could not run, so Zinc's built-in \
                             formatter (citeproc-rs) was used.";

/// Title of the toast when a citation cannot be made.
const COPY_FAILED: &str = "Could not format the citation";

/// Format `details` for the clipboard (plain text, plus HTML when `want_html`). When the style
/// cannot produce the text, the error says why: nothing is made up in its place. Blocking; call it
/// off the UI thread.
fn format_copy_payload(
    runtime: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style: &str,
    details: &[ItemDetail],
    bibliography: bool,
    want_html: bool,
) -> Result<CopiedText, String> {
    let items: Vec<Value> = details
        .iter()
        .map(|d| Value::Object(d.data.clone()))
        .collect();
    let run = |engine, output| {
        runtime
            .format_items(engine, style, &items, output)
            .map_err(|e| format!("{e:#}"))
    };
    let pick = |f: zn_cite_runtime::FormattedCitation| {
        if bibliography {
            f.bibliography
        } else {
            f.citation
        }
    };
    let mut text = run(engine, CiteOutputFormat::Text)?;
    let mut html = String::new();
    if want_html {
        let rich = run(text.engine_used, CiteOutputFormat::Html)?;
        // The formatter may have stopped between the two calls: both must come from one.
        if rich.engine_used != text.engine_used {
            text = run(rich.engine_used, CiteOutputFormat::Text)?;
        }
        html = pick(rich);
    }
    let fallback = text.engine_used != engine;
    let plain = pick(text);
    if plain.trim().is_empty() {
        let no_reference_list = bibliography
            && runtime
                .style_summary(style, None)
                .is_ok_and(|s| !s.has_bibliography);
        return Err(if no_reference_list {
            "This citation style has no reference list, only in-text citations."
        } else {
            "The citation style produced no text."
        }
        .to_owned());
    }
    Ok(CopiedText {
        plain,
        html,
        fallback,
    })
}

/// Combine a highlighted PDF quote and its formatted in-text citation (plus optional page locator).
///
/// Collapses internal whitespace and newlines in `quote` into single spaces, inserts `p.` or `pp.`
/// before the closing `)` or `]` of `in_text_citation` (or appends ` (p. X)` otherwise) when
/// `page_label` is non-empty and not already present, and wraps non-empty quotes in typographic
/// double quotes (`“…”`).
pub fn format_quote_with_citation(
    quote: &str,
    in_text_citation: &str,
    page_label: Option<&str>,
) -> String {
    let clean_quote = quote.split_whitespace().collect::<Vec<_>>().join(" ");
    let cit = in_text_citation.trim();
    let page = page_label.map(str::trim).filter(|p| !p.is_empty());

    let cit_with_page = match page {
        Some(p) if !cit.is_empty() && !cit.contains(p) => {
            let prefix = if p.contains('-') || p.contains('–') || p.contains(',') {
                "pp."
            } else {
                "p."
            };
            if let Some(inner) = cit.strip_suffix(')') {
                format!("{inner}, {prefix} {p})")
            } else if let Some(inner) = cit.strip_suffix(']') {
                format!("{inner}, {prefix} {p}]")
            } else {
                format!("{cit} ({prefix} {p})")
            }
        }
        _ => cit.to_owned(),
    };

    match (clean_quote.is_empty(), cit_with_page.is_empty()) {
        (true, true) => String::new(),
        (true, false) => cit_with_page,
        (false, true) => format!("\u{201C}{clean_quote}\u{201D}"),
        (false, false) => format!("\u{201C}{clean_quote}\u{201D} {cit_with_page}"),
    }
}

pub(super) fn is_cite_section(section: &str) -> bool {
    matches!(section, "cite" | "citations")
}

impl AppState {
    /// The preview the current settings and selection call for.
    pub fn wanted_cite_preview(&self) -> CitePreviewRequest {
        let item = if self.cite_preview_sample == CitePreviewSample::Selected {
            self.selected_detail.as_ref().map(|d| {
                let key = d.data.get("key").and_then(Value::as_str).unwrap_or("");
                let stamp = d
                    .data
                    .get("dateModified")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!("{key}@{stamp}")
            })
        } else {
            None
        };
        CitePreviewRequest {
            style: self.cite_style.clone(),
            engine: self.cite_engine,
            compare_all: self.cite_preview_compare_all,
            sample: self.cite_preview_sample,
            item,
        }
    }

    /// Change which reference type (or selected library item) the Settings > Citations preview
    /// formats, refreshing both the active style preview and any open side preview.
    pub fn set_cite_preview_sample(&mut self, sample: CitePreviewSample, cx: &mut Context<Self>) {
        let changed = self.cite_preview_sample != sample;
        self.cite_preview_sample = sample;
        self.ensure_cite_preview(cx);
        if changed {
            cx.notify();
        }
    }

    /// Generation of the newest preview request; results of older requests are dropped.
    pub fn cite_preview_generation(&self) -> u64 {
        self.cite_rt.cite_preview_generation
    }

    /// Start a new citation preview in the background (even if one for the same settings exists,
    /// e.g. after a style file was reinstalled). `cite_preview_pending` stays `true` until it
    /// finishes; a newer request makes this one's result be dropped.
    pub fn refresh_cite_preview(&mut self, cx: &mut Context<Self>) {
        self.cite_rt.cite_preview_generation += 1;
        let generation = self.cite_rt.cite_preview_generation;
        let request = self.wanted_cite_preview();
        let items = sample_preview_items(self.cite_preview_sample, self.selected_detail.as_ref());
        let runtime = Arc::clone(&self.cite_runtime);
        let style = request.style.clone();
        let engine = runtime_engine(request.engine);
        let compare_all = request.compare_all;
        self.cite_rt.cite_preview_request = Some(request);
        self.cite_preview_pending = true;

        let job = cx.background_spawn(async move {
            compute_cite_preview_items(&runtime, &style, engine, compare_all, &items)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |st, cx| st.apply_cite_preview(generation, result, cx));
        })
        .detach();
        // A style being previewed from the list follows the engine and sample too.
        self.rerun_style_preview(cx);
        cx.notify();
    }

    /// Start a preview only if the last one (finished or still running) does not match the
    /// current style, engine, "compare all" setting and selected item.
    pub fn ensure_cite_preview(&mut self, cx: &mut Context<Self>) {
        let wanted = self.wanted_cite_preview();
        if self
            .cite_rt
            .cite_preview_request
            .as_ref()
            .is_some_and(|have| have.covers(&wanted))
        {
            return;
        }
        self.refresh_cite_preview(cx);
    }

    /// Store a finished preview. Returns `false` (and changes nothing) when `generation` is not
    /// the newest request, so a slow, outdated result never replaces a newer one.
    pub fn apply_cite_preview(
        &mut self,
        generation: u64,
        result: CitePreviewResult,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.cite_rt.cite_preview_generation {
            return false;
        }
        self.cite_preview_pending = false;
        if result.active.error.is_none() {
            self.cite_preview_citation = result.active.citation.clone();
            self.cite_preview_text = result.active.bibliography.clone();
        } else {
            self.cite_preview_citation.clear();
            self.cite_preview_text.clear();
        }
        self.cite_preview_active = Some(result.active);
        self.cite_preview_comparison = result.comparison;
        cx.notify();
        true
    }

    /// Copy the citation or bibliography entry of one item to the clipboard.
    pub fn copy_citation(&mut self, key: &str, bibliography: bool, cx: &mut Context<Self>) {
        self.copy_citations(
            CitationCopy {
                keys: vec![key.to_owned()],
                bibliography,
                toast_title: if bibliography {
                    "Copied bibliography"
                } else {
                    "Copied citation"
                }
                .to_owned(),
                show_text: true,
                start_drag: false,
            },
            cx,
        );
    }

    fn citation_details(&self, keys: &[String]) -> Vec<ItemDetail> {
        keys.iter()
            .filter_map(|k| get_item_detail(&*self.db, k).ok().flatten())
            .collect()
    }

    /// Start dragging the reference-list entries of `keys` out of the app. A drag has to begin
    /// straight away, so this formats on the calling thread; clipboard copies go through
    /// [`Self::copy_citations`], which formats in the background.
    pub fn trigger_quick_copy_drag(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let details = self.citation_details(keys);
        if details.is_empty() {
            return;
        }
        match format_copy_payload(
            &self.cite_runtime,
            self.cite_runtime_engine(),
            &self.cite_style,
            &details,
            true,
            true,
        ) {
            Ok(copied) => {
                if copied.fallback {
                    self.toast_copied("Bibliography ready to drag", None, true, cx);
                }
                self.pending_drag_out = Some((copied.plain, copied.html));
                cx.notify();
            }
            Err(err) => self.toast(COPY_FAILED, Some(err), ToastKind::Error, cx),
        }
    }

    /// Format the requested items in the background, then put them on the clipboard as formatted
    /// and plain text and show a toast. An in-text citation carries the link that Refresh
    /// Clipboard updates it by, like one from the citation picker. Nothing is copied if no item
    /// could be loaded or the style cannot format them.
    pub fn copy_citations(&mut self, request: CitationCopy, cx: &mut Context<Self>) {
        let (keys, details): (Vec<&String>, Vec<ItemDetail>) = request
            .keys
            .iter()
            .filter_map(|k| Some((k, get_item_detail(&*self.db, k).ok().flatten()?)))
            .unzip();
        if details.is_empty() {
            return;
        }
        let want_html = request.start_drag || self.cite_rt.rich_clipboard_writer.is_some();
        let linked: Vec<UniversalCiteItem> = if want_html && !request.bibliography {
            keys.into_iter()
                .map(|key| UniversalCiteItem {
                    id: key.clone(),
                    citekey: self.citation_key_or_make(key).unwrap_or_default(),
                    ..Default::default()
                })
                .collect()
        } else {
            Vec::new()
        };
        let runtime = Arc::clone(&self.cite_runtime);
        let engine = runtime_engine(self.cite_engine);
        let style = self.cite_style.clone();
        let bibliography = request.bibliography;
        let job = cx.background_spawn(async move {
            let mut copied =
                format_copy_payload(&runtime, engine, &style, &details, bibliography, want_html)?;
            // Without items, as for a reference list, this leaves the HTML as it is.
            copied.html = wrap_citation_html_with_anchor(copied.html.trim(), &linked);
            Ok(copied)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |st, cx| st.finish_citation_copy(request, result, cx));
        })
        .detach();
    }

    /// Copy a highlighted quote together with its CSL-formatted in-text citation (and optional
    /// page locator) to the clipboard.
    pub fn copy_quote_with_citation(
        &mut self,
        item_key: &str,
        quote: &str,
        page_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Ok(Some(detail)) = get_item_detail(&*self.db, item_key) else {
            return;
        };
        self.spawn_quote_citation_copy(detail, quote, page_label, "Copied quote + citation", cx);
    }

    /// Copy a highlighted quote + CSL citation for Word, record the active reader page label for
    /// `item_key`, and open the Universal Citation Picker pre-populated with that item if no other
    /// integration dialog is already open.
    pub fn cite_quote_in_word(
        &mut self,
        item_key: &str,
        quote: &str,
        page_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Ok(Some(detail)) = get_item_detail(&*self.db, item_key) else {
            return;
        };
        let cleaned_page = page_label
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        if let Some(ref p) = cleaned_page {
            self.set_reader_item_page_label(item_key, p);
        }

        self.spawn_quote_citation_copy(
            detail.clone(),
            quote,
            cleaned_page.clone(),
            "Quote + citation ready for Word",
            cx,
        );

        if !matches!(self.open_dialog, Some(ActiveDialog::IntegrationDialog(_))) {
            self.cite_rt.universal_picker_seq = self.cite_rt.universal_picker_seq.saturating_add(1);
            let id = format!(
                "{}{}",
                crate::UNIVERSAL_CITE_DIALOG_PREFIX,
                self.cite_rt.universal_picker_seq
            );
            let format = self.effective_universal_picker_format();
            let cols = zn_db::db::keys::derive_columns(&detail.data);
            let year = cols.year.map(|y| y.to_string()).unwrap_or_default();
            let payload = json!({
                "style": self.cite_style,
                "format": format.id(),
                "latexCommand": self.universal_picker_latex_command,
                "items": [{
                    "key": item_key,
                    "title": cols.title,
                    "creators": cols.creators_summary,
                    "year": year,
                    "locator": cleaned_page.unwrap_or_default(),
                    "label": "page",
                }],
            });
            let dlg = zn_engine_ctl::PendingIntegrationDialog {
                id,
                secret: String::new(),
                kind: crate::UNIVERSAL_CITE_DIALOG_KIND.to_owned(),
                payload,
            };
            self.open_dialog = Some(ActiveDialog::IntegrationDialog(dlg));
            cx.notify();
        }
    }

    fn spawn_quote_citation_copy(
        &mut self,
        detail: ItemDetail,
        quote: &str,
        page_label: Option<String>,
        toast_title: &'static str,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.cite_runtime);
        let engine = runtime_engine(self.cite_engine);
        let style = self.cite_style.clone();
        let quote = quote.to_owned();
        let job = cx.background_spawn(async move {
            format_copy_payload(
                &runtime,
                engine,
                &style,
                std::slice::from_ref(&detail),
                false,
                false,
            )
            .map(|copied| {
                let combined =
                    format_quote_with_citation(&quote, &copied.plain, page_label.as_deref());
                (combined, copied.fallback)
            })
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |st, cx| match result {
                Ok((combined, fallback)) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(combined.clone()));
                    st.toast_copied(toast_title, Some(combined), fallback, cx);
                }
                Err(err) => st.toast(COPY_FAILED, Some(err), ToastKind::Error, cx),
            });
        })
        .detach();
    }

    fn finish_citation_copy(
        &mut self,
        request: CitationCopy,
        result: Result<CopiedText, String>,
        cx: &mut Context<Self>,
    ) {
        let copied = match result {
            Ok(copied) => copied,
            Err(err) => {
                self.toast(COPY_FAILED, Some(err), ToastKind::Error, cx);
                return;
            }
        };
        write_clipboard(
            self.cite_rt.rich_clipboard_writer.as_ref(),
            &copied.plain,
            Some(copied.html.as_str()).filter(|html| !html.is_empty()),
            cx,
        );
        if request.start_drag {
            self.pending_drag_out = Some((copied.plain.clone(), copied.html));
        }
        let text = request.show_text.then_some(copied.plain);
        self.toast_copied(request.toast_title, text, copied.fallback, cx);
    }

    /// The toast after a copy or drag; it also says when another formatter than the chosen one
    /// made the text.
    fn toast_copied(
        &mut self,
        title: impl Into<String>,
        text: Option<String>,
        fallback: bool,
        cx: &mut Context<Self>,
    ) {
        if !fallback {
            self.toast(title, text, ToastKind::Success, cx);
            return;
        }
        let detail = match text {
            Some(text) => format!("{FALLBACK_NOTE}\n{text}"),
            None => FALLBACK_NOTE.to_owned(),
        };
        self.toast(title, Some(detail), ToastKind::Info, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Value {
        sample_preview_item()
    }

    #[test]
    fn single_engine_preview_runs_only_the_chosen_engine() {
        let runtime = CiteRuntime::new();
        let out = compute_cite_preview(
            &runtime,
            "apa",
            CiteRuntimeEngine::Hayagriva,
            false,
            &item(),
        );
        assert!(
            out.comparison.is_none(),
            "compare off must not run the other engines"
        );
        assert_eq!(out.active.engine, CiteRuntimeEngine::Hayagriva);
        assert!(out.active.error.is_none(), "{:?}", out.active.error);
        assert!(
            out.active.citation.contains("Smith"),
            "{}",
            out.active.citation
        );
    }

    #[test]
    fn compare_all_preview_runs_all_three_engines() {
        let runtime = CiteRuntime::new();
        let out =
            compute_cite_preview(&runtime, "apa", CiteRuntimeEngine::Hayagriva, true, &item());
        let cmp = out.comparison.expect("comparison");
        assert_eq!(out.active, cmp.hayagriva);
        assert_eq!(cmp.citeproc_rs.engine, CiteRuntimeEngine::CiteprocRs);
    }

    #[test]
    fn unknown_style_is_reported_not_replaced_by_sample_text() {
        let runtime = CiteRuntime::new();
        let out = compute_cite_preview(
            &runtime,
            "no-such-style-anywhere",
            CiteRuntimeEngine::Hayagriva,
            false,
            &item(),
        );
        assert!(out.active.error.is_some());
        assert!(out.active.citation.is_empty() && out.active.bibliography.is_empty());
    }

    #[test]
    fn three_engine_request_covers_single_engine_request_but_not_the_reverse() {
        let req = |compare_all, sample, item: Option<&str>| CitePreviewRequest {
            style: "apa".into(),
            engine: CiteEngine::Hayagriva,
            compare_all,
            sample,
            item: item.map(str::to_owned),
        };
        assert!(req(true, CitePreviewSample::Selected, None).covers(&req(
            false,
            CitePreviewSample::Selected,
            None
        )));
        assert!(!req(false, CitePreviewSample::Selected, None).covers(&req(
            true,
            CitePreviewSample::Selected,
            None
        )));
        assert!(
            !req(true, CitePreviewSample::Selected, Some("A@1")).covers(&req(
                true,
                CitePreviewSample::Selected,
                Some("B@1")
            ))
        );
        assert!(
            !req(true, CitePreviewSample::Selected, Some("A@1")).covers(&req(
                true,
                CitePreviewSample::Selected,
                Some("A@2")
            ))
        );
        assert!(!req(true, CitePreviewSample::Book, None).covers(&req(
            false,
            CitePreviewSample::Webpage,
            None
        )));
        assert!(req(true, CitePreviewSample::AllTypes, None).covers(&req(
            false,
            CitePreviewSample::AllTypes,
            None
        )));
    }

    #[test]
    fn preview_samples_format_distinct_reference_types_in_apa_and_vancouver() {
        let runtime = CiteRuntime::new();
        let samples = [
            CitePreviewSample::JournalArticle,
            CitePreviewSample::Book,
            CitePreviewSample::BookSection,
            CitePreviewSample::Webpage,
            CitePreviewSample::ConferencePaper,
            CitePreviewSample::Thesis,
            CitePreviewSample::AllTypes,
        ];

        let mut apa_bibs = Vec::new();
        for sample in samples {
            let items = sample_preview_items(sample, None);
            assert_eq!(items.len(), sample.item_count(), "{sample:?}");
            for style in ["apa", "vancouver"] {
                let out = compute_cite_preview_items(
                    &runtime,
                    style,
                    CiteRuntimeEngine::Hayagriva,
                    false,
                    &items,
                );
                assert!(
                    out.active.error.is_none(),
                    "{sample:?} in {style}: {:?}",
                    out.active.error
                );
                assert!(
                    !out.active.citation.is_empty(),
                    "{sample:?} in {style}: empty citation"
                );
                assert!(
                    !out.active.bibliography.is_empty(),
                    "{sample:?} in {style}: empty bibliography"
                );
                if style == "apa" {
                    apa_bibs.push((sample, out.active.bibliography));
                }
            }
        }

        let bib_for = |target: CitePreviewSample| -> &str {
            apa_bibs
                .iter()
                .find(|(s, _)| *s == target)
                .map(|(_, b)| b.as_str())
                .expect("sample formatted")
        };

        let book_bib = bib_for(CitePreviewSample::Book);
        assert!(
            book_bib.contains("Henderson") && book_bib.contains("Oxford University Press"),
            "Book bibliography: {book_bib}"
        );

        let chapter_bib = bib_for(CitePreviewSample::BookSection);
        assert!(
            chapter_bib.contains("Patel")
                && chapter_bib.contains("Handbook of Evidence-Based Surgery"),
            "BookSection bibliography: {chapter_bib}"
        );

        let webpage_bib = bib_for(CitePreviewSample::Webpage);
        assert!(
            webpage_bib.contains("World Health Organization") && webpage_bib.contains("who.int"),
            "Webpage bibliography: {webpage_bib}"
        );

        let conf_bib = bib_for(CitePreviewSample::ConferencePaper);
        assert!(
            conf_bib.contains("Alvarez") && conf_bib.contains("Digital Libraries"),
            "ConferencePaper bibliography: {conf_bib}"
        );

        let thesis_bib = bib_for(CitePreviewSample::Thesis);
        assert!(
            thesis_bib.contains("Nair") && thesis_bib.contains("University of Cambridge"),
            "Thesis bibliography: {thesis_bib}"
        );

        let all_bib = bib_for(CitePreviewSample::AllTypes);
        let non_empty_lines: Vec<&str> = all_bib
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(
            non_empty_lines.len(),
            4,
            "AllTypes should format 4 bibliography entries, got:\n{all_bib}"
        );
        assert!(
            all_bib.contains("Smith")
                && all_bib.contains("Henderson")
                && all_bib.contains("Patel")
                && all_bib.contains("World Health Organization"),
            "AllTypes bibliography missing an entry:\n{all_bib}"
        );

        // Vancouver AllTypes also formats all 4 items.
        let van_all = compute_cite_preview_items(
            &runtime,
            "vancouver",
            CiteRuntimeEngine::Hayagriva,
            false,
            &sample_preview_items(CitePreviewSample::AllTypes, None),
        );
        assert!(van_all.active.error.is_none(), "{:?}", van_all.active.error);
        let van_lines: Vec<&str> = van_all
            .active
            .bibliography
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(
            van_lines.len(),
            4,
            "Vancouver AllTypes should format 4 entries:\n{}",
            van_all.active.bibliography
        );

        // Each sample produces a distinct bibliography in APA.
        let unique: std::collections::HashSet<&str> =
            apa_bibs.iter().map(|(_, b)| b.as_str()).collect();
        assert_eq!(unique.len(), apa_bibs.len());
    }

    #[test]
    fn sample_metadata_and_selected_fallback_behave_consistently() {
        assert_eq!(CitePreviewSample::ALL_FIXED.len(), 7);
        assert_eq!(
            CitePreviewSample::Selected.effective(false),
            CitePreviewSample::JournalArticle
        );
        assert_eq!(
            CitePreviewSample::Selected.effective(true),
            CitePreviewSample::Selected
        );
        assert_eq!(CitePreviewSample::Selected.label(), "Selected");
        assert_eq!(CitePreviewSample::AllTypes.id_slug(), "all");
        assert_eq!(CitePreviewSample::AllTypes.item_count(), 4);
        assert_eq!(CitePreviewSample::Book.item_count(), 1);

        let fallback = sample_preview_items(CitePreviewSample::Selected, None);
        assert_eq!(fallback, vec![sample_preview_item()]);
    }

    fn sample_detail() -> ItemDetail {
        let Value::Object(data) = sample_preview_item() else {
            unreachable!("the sample item is a JSON object")
        };
        ItemDetail {
            data,
            children: Vec::new(),
            collections: Vec::new(),
            tags: Vec::new(),
            related: None,
        }
    }

    #[test]
    fn copy_reports_a_failure_instead_of_inventing_a_citation() {
        const NOTE_ONLY: &str = r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0">
  <info><title>Note only</title><id>http://example.org/note-only</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout><text variable="title"/></layout></citation>
</style>"#;
        let runtime = CiteRuntime::new();
        let details = [sample_detail()];
        let copy = |style, bibliography| {
            format_copy_payload(
                &runtime,
                CiteRuntimeEngine::CiteprocRs,
                style,
                &details,
                bibliography,
                false,
            )
        };
        assert!(copy("no-such-style-anywhere", false).is_err());
        let err = copy(NOTE_ONLY, true).expect_err("the style has no reference list");
        assert!(err.contains("no reference list"), "{err}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn copy_says_when_another_formatter_than_the_chosen_one_was_used() {
        let runtime = CiteRuntime::new();
        runtime.set_citeproc_path(Some(
            std::env::temp_dir().join("zn-no-such-citeproc-worker"),
        ));
        let details = [sample_detail()];
        let copy = |engine| {
            format_copy_payload(&runtime, engine, "apa", &details, false, true)
                .expect("APA formats the sample item")
        };
        let chosen_js = copy(CiteRuntimeEngine::CiteprocJs);
        let built_in = copy(CiteRuntimeEngine::CiteprocRs);
        assert!(chosen_js.fallback && !built_in.fallback);
        assert_eq!(
            (chosen_js.plain, chosen_js.html),
            (built_in.plain, built_in.html)
        );
    }

    #[test]
    fn format_quote_with_citation_handles_styles_pages_and_whitespace() {
        // Parenthetical APA with single page.
        assert_eq!(
            format_quote_with_citation("A key finding.", "(Smith et al., 2026)", Some("14")),
            "\u{201C}A key finding.\u{201D} (Smith et al., 2026, p. 14)"
        );

        // Numeric Vancouver bracketed style.
        assert_eq!(
            format_quote_with_citation("Evidence shows benefit.", "[1]", Some("14")),
            "\u{201C}Evidence shows benefit.\u{201D} [1, p. 14]"
        );

        // Page ranges and comma lists use "pp.".
        assert_eq!(
            format_quote_with_citation("Long excerpt.", "(Smith, 2026)", Some("12-15")),
            "\u{201C}Long excerpt.\u{201D} (Smith, 2026, pp. 12-15)"
        );
        assert_eq!(
            format_quote_with_citation("En-dash range.", "(Smith, 2026)", Some("12\u{2013}15")),
            "\u{201C}En-dash range.\u{201D} (Smith, 2026, pp. 12\u{2013}15)"
        );
        assert_eq!(
            format_quote_with_citation("Multiple pages.", "(Smith, 2026)", Some("12, 14")),
            "\u{201C}Multiple pages.\u{201D} (Smith, 2026, pp. 12, 14)"
        );

        // Plain non-bracketed citation appends parenthetical locator.
        assert_eq!(
            format_quote_with_citation("Inline quote.", "Smith 2026", Some("14")),
            "\u{201C}Inline quote.\u{201D} Smith 2026 (p. 14)"
        );

        // Whitespace and newlines collapse into single spaces.
        assert_eq!(
            format_quote_with_citation("  Line\none\n\n  two\tthree  ", "(Smith, 2026)", Some("14")),
            "\u{201C}Line one two three\u{201D} (Smith, 2026, p. 14)"
        );

        // Empty or missing page leaves citation unchanged; duplicate page is not repeated.
        assert_eq!(
            format_quote_with_citation("Quote.", "(Smith, 2026)", None),
            "\u{201C}Quote.\u{201D} (Smith, 2026)"
        );
        assert_eq!(
            format_quote_with_citation("Quote.", "(Smith, 2026)", Some("   ")),
            "\u{201C}Quote.\u{201D} (Smith, 2026)"
        );
        assert_eq!(
            format_quote_with_citation("Quote.", "(Smith, 2026, p. 14)", Some("14")),
            "\u{201C}Quote.\u{201D} (Smith, 2026, p. 14)"
        );

        // Empty quote returns only formatted citation; empty citation returns quoted text.
        assert_eq!(
            format_quote_with_citation("  \n\t ", "(Smith, 2026)", Some("14")),
            "(Smith, 2026, p. 14)"
        );
        assert_eq!(
            format_quote_with_citation("Only quote.", "", Some("14")),
            "\u{201C}Only quote.\u{201D}"
        );
        assert_eq!(format_quote_with_citation("", "", None), "");
    }
}
