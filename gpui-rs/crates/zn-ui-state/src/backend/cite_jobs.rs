//! Citation formatting that runs off the UI thread: the Settings citation preview and Copy
//! Citation / Copy Bibliography.
//!
//! citeproc-js runs on one worker shared with Word and the local HTTP API, and a cold start can
//! take seconds, so the UI thread only gathers the input, hands the formatting to
//! `background_spawn`, and applies the result when it arrives. In the browser build there are no
//! threads: GPUI web runs the same task later on the page's own thread, so the click still returns
//! at once.

use super::*;
use gpui::AppContext as _;

/// What a citation preview is made for. Two requests with the same fields give the same preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitePreviewRequest {
    pub style: String,
    pub engine: CiteEngine,
    pub compare_all: bool,
    /// Selected item key plus its last-modified stamp; `None` previews the built-in sample item.
    pub item: Option<String>,
}

impl CitePreviewRequest {
    /// Whether a preview made for `self` also answers `wanted` (a three-engine run answers a
    /// single-engine request for the same style, engine and item).
    fn covers(&self, wanted: &Self) -> bool {
        self.style == wanted.style
            && self.engine == wanted.engine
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

/// Item previewed when nothing is selected.
pub(super) fn sample_preview_item() -> Value {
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
        "date": "2026-02-15"
    })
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

/// Format `item` with one engine for the preview, never panicking.
pub(super) fn preview_one_engine(
    runtime: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style: &str,
    item: &Value,
) -> EnginePreviewOutput {
    let started = Stopwatch::start();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.format_items(
            engine,
            style,
            std::slice::from_ref(item),
            CiteOutputFormat::Text,
        )
    }));
    let elapsed_ms = started.elapsed_ms();
    let (citation, bibliography, error) = match outcome {
        Ok(Ok(f)) if engine == CiteRuntimeEngine::CiteprocJs && f.engine_used != engine => (
            String::new(),
            String::new(),
            Some(
                "citeproc-js could not start, so citations are being formatted with Hayagriva instead."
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

/// Make a citation preview of `item`: only `engine` unless `compare_all`, when all three engines
/// run side by side. Blocking; call it off the UI thread.
pub fn compute_cite_preview(
    runtime: &CiteRuntime,
    style: &str,
    engine: CiteRuntimeEngine,
    compare_all: bool,
    item: &Value,
) -> CitePreviewResult {
    if !compare_all {
        return CitePreviewResult {
            active: preview_one_engine(runtime, engine, style, item),
            comparison: None,
        };
    }
    let cmp = runtime.preview_all_engines(style, std::slice::from_ref(item));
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

/// Format `details` for the clipboard (plain text, plus HTML when `want_html`), falling back to a
/// simple built-in format when the engine fails or returns nothing. Blocking; call it off the UI
/// thread.
pub(super) fn format_copy_payload(
    runtime: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style: &str,
    details: &[ItemDetail],
    bibliography: bool,
    want_html: bool,
) -> (String, String) {
    if details.is_empty() {
        return (String::new(), String::new());
    }
    let items: Vec<Value> = details
        .iter()
        .map(|d| Value::Object(d.data.clone()))
        .collect();
    let pick = |f: zn_cite_runtime::FormattedCitation| {
        if bibliography {
            f.bibliography
        } else {
            f.citation
        }
    };
    if let Ok(txt) = runtime.format_items(engine, style, &items, CiteOutputFormat::Text) {
        let plain = pick(txt);
        if !plain.trim().is_empty() {
            if !want_html {
                return (plain, String::new());
            }
            if let Ok(htm) = runtime.format_items(engine, style, &items, CiteOutputFormat::Html) {
                return (plain, pick(htm));
            }
        }
    }
    let mut plain_parts = Vec::new();
    let mut html_parts = Vec::new();
    for det in details {
        let s = format_quick_citation(det, bibliography);
        if want_html {
            html_parts.push(format!(
                "<div class=\"csl-entry\">{}</div>",
                html_escape(&s)
            ));
        }
        plain_parts.push(s);
    }
    (plain_parts.join("\n"), html_parts.join("\n"))
}

pub(super) fn is_cite_section(section: &str) -> bool {
    matches!(section, "cite" | "citations")
}

impl AppState {
    /// The preview the current settings and selection call for.
    pub fn wanted_cite_preview(&self) -> CitePreviewRequest {
        let item = self.selected_detail.as_ref().map(|d| {
            let key = d.data.get("key").and_then(Value::as_str).unwrap_or("");
            let stamp = d
                .data
                .get("dateModified")
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("{key}@{stamp}")
        });
        CitePreviewRequest {
            style: self.cite_style.clone(),
            engine: self.cite_engine,
            compare_all: self.cite_preview_compare_all,
            item,
        }
    }

    /// Generation of the newest preview request; results of older requests are dropped.
    pub fn cite_preview_generation(&self) -> u64 {
        self.cite_preview_generation
    }

    /// Start a new citation preview in the background (even if one for the same settings exists,
    /// e.g. after a style file was reinstalled). `cite_preview_pending` stays `true` until it
    /// finishes; a newer request makes this one's result be dropped.
    pub fn refresh_cite_preview(&mut self, cx: &mut Context<Self>) {
        self.cite_preview_generation += 1;
        let generation = self.cite_preview_generation;
        let request = self.wanted_cite_preview();
        let item = self
            .selected_detail
            .as_ref()
            .map(|d| Value::Object(d.data.clone()))
            .unwrap_or_else(sample_preview_item);
        let runtime = Arc::clone(&self.cite_runtime);
        let style = request.style.clone();
        let engine = runtime_engine(request.engine);
        let compare_all = request.compare_all;
        self.cite_preview_request = Some(request);
        self.cite_preview_pending = true;

        let job = cx.background_spawn(async move {
            compute_cite_preview(&runtime, &style, engine, compare_all, &item)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |st, cx| st.apply_cite_preview(generation, result, cx));
        })
        .detach();
        // A style being previewed from the list follows the engine and item too.
        self.rerun_style_preview(cx);
        cx.notify();
    }

    /// Start a preview only if the last one (finished or still running) does not match the
    /// current style, engine, "compare all" setting and selected item.
    pub fn ensure_cite_preview(&mut self, cx: &mut Context<Self>) {
        let wanted = self.wanted_cite_preview();
        if self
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
        if generation != self.cite_preview_generation {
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

    /// Format the requested items in the background, then put the text on the clipboard and show
    /// a toast. Nothing is copied if no item could be loaded.
    pub fn copy_citations(&mut self, request: CitationCopy, cx: &mut Context<Self>) {
        let details: Vec<ItemDetail> = request
            .keys
            .iter()
            .filter_map(|k| get_item_detail(&*self.db, k).ok().flatten())
            .collect();
        if details.is_empty() {
            return;
        }
        let runtime = Arc::clone(&self.cite_runtime);
        let engine = runtime_engine(self.cite_engine);
        let style = self.cite_style.clone();
        let bibliography = request.bibliography;
        let want_html = request.start_drag;
        let job = cx.background_spawn(async move {
            format_copy_payload(&runtime, engine, &style, &details, bibliography, want_html)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (plain, html) = job.await;
            let _ = this.update(cx, |st, cx| {
                st.finish_citation_copy(request, plain, html, cx)
            });
        })
        .detach();
    }

    fn finish_citation_copy(
        &mut self,
        request: CitationCopy,
        plain: String,
        html: String,
        cx: &mut Context<Self>,
    ) {
        if plain.trim().is_empty() {
            return;
        }
        if request.start_drag {
            self.pending_drag_out = Some((plain.clone(), html));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(plain.clone()));
        self.toast(
            request.toast_title,
            request.show_text.then_some(plain),
            ToastKind::Success,
            cx,
        );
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
        let req = |compare_all, item: Option<&str>| CitePreviewRequest {
            style: "apa".into(),
            engine: CiteEngine::Hayagriva,
            compare_all,
            item: item.map(str::to_owned),
        };
        assert!(req(true, None).covers(&req(false, None)));
        assert!(!req(false, None).covers(&req(true, None)));
        assert!(!req(true, Some("A@1")).covers(&req(true, Some("B@1"))));
        assert!(!req(true, Some("A@1")).covers(&req(true, Some("A@2"))));
    }
}
