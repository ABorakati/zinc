//! Settings > Citations: previewing a style before it is installed, plus the small pure helpers
//! the preview panel uses (timing sentences, speed ratios and the two-column breakpoint).
//!
//! Clicking an online style does not install it. After a short pause (so fast clicking or the
//! arrow keys do not start many downloads) its CSL file is fetched in the background, kept in
//! memory (Install & Use right after reuses it) and formatted with the sample item of the live
//! preview. Only the newest selection's result is shown. The fetch is injectable
//! (`AppState::set_style_fetcher`), so tests run without a network.

use std::time::Duration;

use super::cite_jobs::{preview_one_engine, sample_preview_items};
use super::*;

/// How long a selection must stay put before its style is downloaded.
pub const STYLE_PREVIEW_DEBOUNCE: Duration = Duration::from_millis(250);

/// Gets the CSL XML (ready to format) of a repository style by id, without installing it.
/// Blocking: runs on a background thread.
pub type StyleFetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// The real fetcher: downloads from the Zotero Style Repository (kept in memory for a while).
pub fn default_style_fetcher() -> StyleFetcher {
    Arc::new(|id: &str| zn_cite_runtime::fetch_repo_style_for_preview(id))
}

/// Where the preview of the selected style stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineStylePreviewStatus {
    /// Waiting out the pause, downloading, or formatting.
    Loading,
    Ready(EnginePreviewOutput),
    /// A plain sentence saying what went wrong.
    Failed(String),
}

/// The style selected in the style list for previewing instead of the one in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineStylePreview {
    pub id: String,
    pub title: String,
    /// Already installed (or bundled): formatted from disk, nothing is downloaded.
    pub installed: bool,
    pub status: OnlineStylePreviewStatus,
}

/// State of the side preview. `selected` is `None` while the style in use is previewed.
pub struct StylePreviewState {
    pub selected: Option<OnlineStylePreview>,
    generation: u64,
    fetcher: StyleFetcher,
}

impl Default for StylePreviewState {
    fn default() -> Self {
        Self {
            selected: None,
            generation: 0,
            fetcher: default_style_fetcher(),
        }
    }
}

/// Fetch (unless `installed`) and format `id` for `items` in the preview. Blocking; call it off
/// the UI thread.
pub fn compute_style_preview_items(
    runtime: &CiteRuntime,
    fetcher: &StyleFetcher,
    id: &str,
    installed: bool,
    engine: CiteRuntimeEngine,
    items: &[Value],
) -> OnlineStylePreviewStatus {
    let downloaded;
    let style: &str = if installed {
        id
    } else {
        match fetcher(id) {
            Ok(xml) => {
                downloaded = xml;
                &downloaded
            }
            Err(err) => return OnlineStylePreviewStatus::Failed(err),
        }
    };
    let out = preview_one_engine(runtime, engine, style, items);
    match &out.error {
        Some(err) => OnlineStylePreviewStatus::Failed(zn_i18n::tf(
            zn_i18n::MsgId::StateCitePreviewFailed,
            &[("err", zn_i18n::Arg::Text(err))],
        )),
        None => OnlineStylePreviewStatus::Ready(out),
    }
}

/// Fetch (unless `installed`) and format `id` for the preview. Blocking; call it off the UI
/// thread.
pub fn compute_style_preview(
    runtime: &CiteRuntime,
    fetcher: &StyleFetcher,
    id: &str,
    installed: bool,
    engine: CiteRuntimeEngine,
    item: &Value,
) -> OnlineStylePreviewStatus {
    compute_style_preview_items(
        runtime,
        fetcher,
        id,
        installed,
        engine,
        std::slice::from_ref(item),
    )
}

impl AppState {
    /// The style picked in the list for previewing, if any (`None`: the style in use).
    pub fn selected_style_preview(&self) -> Option<&OnlineStylePreview> {
        self.style_preview.selected.as_ref()
    }

    /// Generation of the newest style-preview request; older results are dropped.
    pub fn style_preview_generation(&self) -> u64 {
        self.style_preview.generation
    }

    /// Replace how style files are fetched (tests; the app uses [`default_style_fetcher`]).
    pub fn set_style_fetcher(&mut self, fetcher: StyleFetcher) {
        self.style_preview.fetcher = fetcher;
    }

    /// Preview style `id` beside the list without installing or activating it. Does nothing if
    /// it is already the selection (unless its last try failed, which this retries).
    pub fn select_style_preview(
        &mut self,
        id: String,
        title: String,
        installed: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(cur) = &self.style_preview.selected {
            let failed = matches!(cur.status, OnlineStylePreviewStatus::Failed(_));
            if cur.id == id && cur.installed == installed && !failed {
                return;
            }
        }
        self.start_style_preview(id, title, installed, false, cx);
    }

    /// Go back to previewing the style in use. Cancels a pending request.
    pub fn clear_style_preview(&mut self, cx: &mut Context<Self>) {
        if self.style_preview.selected.take().is_none() {
            return;
        }
        self.style_preview.generation += 1;
        cx.notify();
    }

    /// Format the selected style again (the engine or the sample item changed). The old result
    /// stays on screen until the new one arrives.
    pub(super) fn rerun_style_preview(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.style_preview.selected.clone() else {
            return;
        };
        self.start_style_preview(cur.id, cur.title, cur.installed, true, cx);
    }

    fn start_style_preview(
        &mut self,
        id: String,
        title: String,
        installed: bool,
        keep_status: bool,
        cx: &mut Context<Self>,
    ) {
        self.style_preview.generation += 1;
        let generation = self.style_preview.generation;
        let status = match (keep_status, self.style_preview.selected.take()) {
            (true, Some(old)) if !matches!(old.status, OnlineStylePreviewStatus::Failed(_)) => {
                old.status
            }
            _ => OnlineStylePreviewStatus::Loading,
        };
        self.style_preview.selected = Some(OnlineStylePreview {
            id: id.clone(),
            title,
            installed,
            status,
        });

        let runtime = Arc::clone(&self.cite_runtime);
        let fetcher = Arc::clone(&self.style_preview.fetcher);
        let engine = runtime_engine(self.cite_engine);
        let items = sample_preview_items(self.cite_preview_sample, self.selected_detail.as_ref());

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(STYLE_PREVIEW_DEBOUNCE).await;
            let still_wanted = this
                .update(cx, |st, _| st.style_preview.generation == generation)
                .unwrap_or(false);
            if !still_wanted {
                return;
            }
            let status = cx
                .background_executor()
                .spawn(async move {
                    compute_style_preview_items(&runtime, &fetcher, &id, installed, engine, &items)
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.apply_style_preview(generation, status, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Store a finished style preview. Returns `false` (and changes nothing) when `generation`
    /// is not the newest request, so a slow, outdated result never replaces a newer one.
    pub fn apply_style_preview(
        &mut self,
        generation: u64,
        status: OnlineStylePreviewStatus,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.style_preview.generation {
            return false;
        }
        let Some(sel) = self.style_preview.selected.as_mut() else {
            return false;
        };
        sel.status = status;
        cx.notify();
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Pure helpers for the preview panel

/// "under 1 ms", "12 ms", "1.5 seconds".
pub fn format_duration_ms(ms: u64) -> String {
    match ms {
        0 => zn_i18n::t(zn_i18n::MsgId::StateCitePreviewUnder1Ms).to_string(),
        1..=999 => zn_i18n::tf(
            zn_i18n::MsgId::StateCitePreviewMs,
            &[("ms", zn_i18n::Arg::UInt(ms))],
        ),
        _ => zn_i18n::tf(
            zn_i18n::MsgId::StateCitePreviewSecs,
            &[("secs", zn_i18n::Arg::Decimal(ms as f64 / 1000.0, 1))],
        ),
    }
}

/// What a preview's `elapsed_ms` measures, as a plain sentence. The timer runs around the whole
/// formatting call (`CiteRuntime::format_items`): finding and parsing the style, converting the
/// items, building the formatter's engine for the style, and formatting the citation and the
/// reference list. With citeproc-js it also covers starting the JavaScript worker when it is
/// not running yet (the first preview after launch).
pub fn timing_sentence(items: usize, elapsed_ms: u64, engine: CiteRuntimeEngine) -> String {
    let citations = zn_i18n::tp(
        zn_i18n::MsgId::StateCitePreviewCitationCount,
        items as i64,
        &[("count", zn_i18n::Arg::Int(items as i64))],
    );
    let includes = zn_i18n::t(match engine {
        CiteRuntimeEngine::CiteprocJs => zn_i18n::MsgId::StateCitePreviewIncStart,
        _ => zn_i18n::MsgId::StateCitePreviewIncLoad,
    });
    let elapsed = format_duration_ms(elapsed_ms);
    zn_i18n::tf(
        zn_i18n::MsgId::StateCitePreviewFormatted,
        &[
            ("citations", zn_i18n::Arg::Text(&citations)),
            ("elapsed", zn_i18n::Arg::Text(&elapsed)),
            ("includes", zn_i18n::Arg::Text(includes.as_str())),
        ],
    )
}

/// "4.2× faster than citeproc-js", "1.3× slower than citeproc-js" or "About as fast as
/// citeproc-js", comparing `engine_ms` with `js_ms`. Times under 1 ms count as 1 ms; ratios
/// within 5% of 1 count as equal.
pub fn speed_vs_citeproc_js(engine_ms: u64, js_ms: u64) -> String {
    let engine = engine_ms.max(1) as f64;
    let js = js_ms.max(1) as f64;
    let ratio = js / engine;
    let times = |x: f64| {
        if x >= 10.0 {
            format!("{x:.0}×")
        } else {
            format!("{x:.1}×")
        }
    };
    if (0.95..=1.05).contains(&ratio) {
        zn_i18n::t(zn_i18n::MsgId::StateCitePreviewAboutSame).to_string()
    } else if ratio > 1.0 {
        let t = times(ratio);
        zn_i18n::tf(
            zn_i18n::MsgId::StateCitePreviewFaster,
            &[("times", zn_i18n::Arg::Text(&t))],
        )
    } else {
        let t = times(1.0 / ratio);
        zn_i18n::tf(
            zn_i18n::MsgId::StateCitePreviewSlower,
            &[("times", zn_i18n::Arg::Text(&t))],
        )
    }
}

/// Localized speed sample note shown under engine times in Settings > Citations.
pub fn speed_sample_note() -> gpui::SharedString {
    zn_ui_theme::tr(zn_i18n::MsgId::StateCitePreviewSampleNote)
}

/// Said once under the engine times in the compare-all view. The "How do these differ?" text in
/// Settings > Citations says how long a whole document takes.
pub const SPEED_SAMPLE_NOTE: &str = "This is a very small sample, so these times say little about a whole document. Whole-document speed is described under “How do these differ?”.";

/// Width of the Settings left menu, in pixels.
pub const SETTINGS_NAV_WIDTH_PX: f32 = 236.0;
/// Narrowest Settings pane that still shows the style list and its preview side by side.
pub const CITE_SIDE_BY_SIDE_MIN_PANE_PX: f32 = 900.0;
/// Share of the row the preview column takes beside the style list.
pub const CITE_PREVIEW_SHARE: f32 = 0.4;
/// Narrowest the preview column gets beside the style list.
pub const CITE_PREVIEW_MIN_PX: f32 = 320.0;

/// How the style list and its live preview sit in Settings > Citations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiteColumns {
    /// List on the left, preview on the right.
    SideBySide,
    /// Preview below the list (narrow pane).
    Stacked,
}

/// The width of the Settings pane (everything right of the left menu) in a window
/// `viewport_px` wide.
pub fn settings_pane_width(viewport_px: f32) -> f32 {
    (viewport_px - SETTINGS_NAV_WIDTH_PX).max(0.0)
}

/// Side by side from a pane of [`CITE_SIDE_BY_SIDE_MIN_PANE_PX`], stacked below that.
pub fn cite_columns_for_pane(pane_px: f32) -> CiteColumns {
    if pane_px >= CITE_SIDE_BY_SIDE_MIN_PANE_PX {
        CiteColumns::SideBySide
    } else {
        CiteColumns::Stacked
    }
}

/// Width of the preview column in a row `row_px` wide: 40%, never under 320 px.
pub fn cite_preview_column_width(row_px: f32) -> f32 {
    (row_px * CITE_PREVIEW_SHARE).max(CITE_PREVIEW_MIN_PX)
}
