//! Find in the reader: the searchable text of every page, the list of matches that drops down
//! under the Find field (each match shown in its sentence, like Preview on macOS), and the
//! drop-down that holds the Find field itself when the toolbar has no room for it.
//!
//! The first [`OPEN_WORD_PAGES`] pages already have their words when a document opens, so
//! their text is built the moment Find is used. Later pages are read in the background, a batch
//! at a time, and their matches join the list as they arrive. A search is a plain substring scan
//! over text kept lowercased, so typing stays instant even in long books.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    Anchor, Animation, AnimationExt, HighlightStyle, ScrollStrategy, StyledText, Task,
    UniformListScrollHandle, anchored, deferred, ease_out_quint, uniform_list,
};

use super::*;
use crate::find_text::{MAX_FIND_MATCHES, PageFindText, normalize_query};
use crate::pdf_engine::OPEN_WORD_PAGES;

/// Pages read from the file per background step. Kept smaller on `wasm32`, where the
/// background executor shares the browser main thread, so typing stays responsive.
#[cfg(not(target_arch = "wasm32"))]
const FETCH_BATCH: usize = 32;
#[cfg(target_arch = "wasm32")]
const FETCH_BATCH: usize = 6;
/// Height of one row in the list of matches, before the theme's scale.
const RESULT_ROW_H: f32 = 62.0;
/// Widest the drop-down gets, before the theme's scale.
const DROPDOWN_W: f32 = 380.0;

/// The searchable text of the open document's pages.
#[derive(Default)]
pub(super) struct FindIndex {
    /// Monotonic document generation the text was built from, so a reload always starts fresh.
    doc_generation: u64,
    built: bool,
    /// One entry per page; `None` until the page's text is known (or when it has none).
    pages: Vec<Option<PageFindText>>,
    /// Pages being read in the background, in order.
    pending: Vec<usize>,
    /// How many of `pending` have been read.
    fetched: usize,
    _task: Option<Task<()>>,
}

impl FindIndex {
    /// While pages are still being read: the page being read now (1-based) and the page count.
    fn progress(&self) -> Option<(usize, usize)> {
        let page = *self.pending.get(self.fetched)?;
        Some((page + 1, self.pages.len()))
    }
}

/// UI state of Find that lives beside the index.
pub(super) struct FindUi {
    pub(super) index: FindIndex,
    /// The list of matches under the Find field is open (while Find is open with a query).
    pub(super) results_open: bool,
    pub(super) results_scroll: UniformListScrollHandle,
    /// Give the document keyboard focus at the next frame (after Escape closes Find).
    pub(super) refocus_reader: bool,
}

impl Default for FindUi {
    fn default() -> Self {
        Self {
            index: FindIndex::default(),
            results_open: false,
            results_scroll: UniformListScrollHandle::new(),
            refocus_reader: false,
        }
    }
}

impl ReaderView {
    /// Whether search highlights belong on the pages: only while a Find field is in view (the
    /// toolbar's, or the sidebar's Find Results tab). Closing Find hides them; opening it again
    /// brings back the last search.
    pub(super) fn find_highlights_shown(&self) -> bool {
        let sidebar_shown = if self.last_viewport_narrow {
            self.narrow_sidebar_open
        } else {
            self.sidebar_open
        };
        self.find_open || (sidebar_shown && self.sidebar_tab == SidebarTab::FindResults)
    }

    /// Build the searchable text of the pages that have words, and start reading the rest in
    /// the background. Does nothing when it is already built for this document.
    pub(super) fn ensure_find_index(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            self.find_ui.index = FindIndex::default();
            return;
        };
        let generation = self.doc_generation;
        if self.find_ui.index.built && self.find_ui.index.doc_generation == generation {
            return;
        }
        let count = doc.page_count();
        let mut pages = Vec::with_capacity(count);
        let mut pending = Vec::new();
        for page in 0..count {
            let text = doc.page_find_text(page);
            if text.is_none() && page >= OPEN_WORD_PAGES {
                pending.push(page);
            }
            pages.push(text);
        }
        let task = (!pending.is_empty())
            .then(|| Self::read_pages_for_find(doc, generation, pending.clone(), cx));
        self.find_ui.index = FindIndex {
            doc_generation: generation,
            built: true,
            pages,
            pending,
            fetched: 0,
            _task: task,
        };
    }

    fn read_pages_for_find(
        doc: Arc<PdfDocumentData>,
        generation: u64,
        pending: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            for batch in pending.chunks(FETCH_BATCH) {
                let batch = batch.to_vec();
                let batch_len = batch.len();
                let doc = doc.clone();
                let made: Vec<(usize, PageFindText)> = cx
                    .background_executor()
                    .spawn(async move {
                        doc.words_of_pages(&batch)
                            .into_iter()
                            .filter_map(|(page, words)| {
                                PageFindText::from_words(&words).map(|text| (page, text))
                            })
                            .collect()
                    })
                    .await;
                let alive = this
                    .update(cx, |view, cx| {
                        view.add_find_pages(generation, batch_len, made, cx)
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }
        })
    }

    /// Take in pages read in the background, adding their matches for the current search.
    fn add_find_pages(
        &mut self,
        generation: u64,
        batch_len: usize,
        made: Vec<(usize, PageFindText)>,
        cx: &mut Context<Self>,
    ) {
        if self.find_ui.index.doc_generation != generation {
            return;
        }
        self.find_ui.index.fetched += batch_len;
        let needle = normalize_query(&self.find_query);
        let had_none = self.find_matches.is_empty();
        // Batches arrive in page order after every page already searched, so appending keeps
        // the matches in reading order.
        for (page, text) in made {
            if page >= self.find_ui.index.pages.len() {
                continue;
            }
            if !needle.is_empty() {
                text.search(page, &needle, &mut self.find_matches, MAX_FIND_MATCHES);
            }
            self.find_ui.index.pages[page] = Some(text);
        }
        if had_none && !self.find_matches.is_empty() && self.find_highlights_shown() {
            // The first match was on a page read just now: go there, as typing would have.
            self.jump_to_find_match(0, cx);
            return;
        }
        if self.find_open || !needle.is_empty() {
            cx.notify();
        }
    }

    /// Every match of `needle` (from [`normalize_query`]) on the pages read so far, in order.
    pub(super) fn search_find_index(&self, needle: &str) -> Vec<SearchMatch> {
        let mut out = Vec::new();
        if needle.is_empty() {
            return out;
        }
        for (page, text) in self.find_ui.index.pages.iter().enumerate() {
            if let Some(text) = text {
                text.search(page, needle, &mut out, MAX_FIND_MATCHES);
                if out.len() >= MAX_FIND_MATCHES {
                    break;
                }
            }
        }
        out
    }

    /// "3 / 120", "3 / 2000+", "0 / 0", or nothing before anything is typed.
    fn find_counter_label(&self) -> String {
        if self.find_matches.is_empty() {
            if self.find_query.trim().is_empty() {
                String::new()
            } else if self.find_ui.index.progress().is_some() {
                "0 / …".to_owned()
            } else {
                "0 / 0".to_owned()
            }
        } else {
            let more = if self.find_matches.len() >= MAX_FIND_MATCHES {
                "+"
            } else {
                ""
            };
            format!(
                "{} / {}{more}",
                self.active_match_idx + 1,
                self.find_matches.len()
            )
        }
    }

    /// The Find field: magnifier, text, match counter, list toggle, previous, next and close.
    /// `full_width` stretches it to fill the drop-down; otherwise it sits in the toolbar.
    pub(super) fn render_find_field(
        &self,
        full_width: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let counter = self.find_counter_label();
        let has_query = !self.find_query.trim().is_empty();
        let list_open = self.find_ui.results_open && has_query;
        div()
            .when(!full_width, |d| {
                d.debug_selector(|| "reader-find-inline".into())
            })
            .when(full_width, |d| {
                d.debug_selector(|| "reader-find-dropdown-field".into())
            })
            .flex()
            .when(full_width, |d| d.flex_1().w_full())
            .when(!full_width, |d| d.flex_none())
            .flex_row()
            .items_center()
            .h(px(30.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .pl(px(8.))
            .pr(px(3.))
            .gap(px(4.))
            .child(icon("search", 14., theme.muted_foreground))
            .child(
                div()
                    .when(full_width, |d| d.flex_1().min_w_0())
                    .when(!full_width, |d| d.w(px(132.)).min_w_0())
                    .child(self.find_input.clone()),
            )
            .when(!counter.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(4.))
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(counter),
                )
            })
            .when(has_query, |d| {
                d.child(
                    icon_button(
                        "reader-find-results-toggle",
                        "list",
                        22.,
                        13.,
                        list_open,
                        false,
                        theme,
                    )
                    .debug_selector(|| "reader-find-results-toggle".into())
                    .tooltip(toolbar_tooltip(zn_ui_theme::tr(if list_open {
                        zn_i18n::MsgId::ReaderFindHideList
                    } else {
                        zn_i18n::MsgId::ReaderFindShowList
                    })))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.find_ui.results_open = !this.find_ui.results_open;
                        if this.find_ui.results_open {
                            this.find_ui
                                .results_scroll
                                .scroll_to_item(this.active_match_idx, ScrollStrategy::Center);
                        }
                        cx.notify();
                    })),
                )
            })
            .child(
                icon_button(
                    "reader-find-prev",
                    "chevron-up",
                    22.,
                    13.,
                    false,
                    false,
                    theme,
                )
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPrevMatchTip)))
                .on_click(cx.listener(|this, _, _, cx| this.step_find(-1, cx))),
            )
            .child(
                icon_button(
                    "reader-find-next",
                    "chevron-down",
                    22.,
                    13.,
                    false,
                    false,
                    theme,
                )
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNextMatchTip)))
                .on_click(cx.listener(|this, _, _, cx| this.step_find(1, cx))),
            )
            .child(
                icon_button("reader-find-close", "x", 22., 13., false, false, theme)
                    .debug_selector(|| "reader-find-close".into())
                    .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderCloseFindTip)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_find(window, cx);
                    })),
            )
    }

    /// The card that drops down under the Find field, or under the Find button when the
    /// toolbar has no room for the field (`with_field`): the field itself, then the list of
    /// matches. Place the returned element inside the field's (or button's) wrapper; it sits
    /// at the wrapper's bottom-right corner and floats over the page, so opening it never
    /// moves the document. `None` when there is nothing to show.
    pub(super) fn render_find_dropdown(
        &self,
        with_field: bool,
        theme: &ThemeTokens,
        viewport: (f32, f32),
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.find_open {
            return None;
        }
        let show_results = self.find_ui.results_open && !self.find_query.trim().is_empty();
        if !with_field && !show_results {
            return None;
        }
        let (vp_w, vp_h) = viewport;
        let width = (DROPDOWN_W * theme.scale).min(vp_w - 16.0).max(200.0);

        let mut card = div()
            .id("reader-find-dropdown")
            .debug_selector(|| "reader-find-dropdown".into())
            .occlude()
            .flex()
            .flex_col()
            .w(px(width))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .overflow_hidden()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation());
        if with_field {
            card = card.child(
                div()
                    .flex()
                    .w_full()
                    .p(px(6.))
                    .child(self.render_find_field(true, theme, cx)),
            );
        }
        if show_results {
            card = card.child(self.render_find_results(with_field, theme, vp_h, cx));
        }

        // Fade in over 150 ms each time the card appears (skipped when the system asks for
        // reduced motion). It floats, so nothing else moves while it fades.
        let card = card.with_animation(
            "reader-find-dropdown-fade",
            Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
            |card, t| card.opacity(t),
        );
        Some(
            div().absolute().top(relative(1.)).right_0().child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .offset(point(px(0.), px(6.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(card),
                )
                .with_priority(1),
            ),
        )
    }

    /// The list of matches: a status line, then one row per match with its page and sentence.
    fn render_find_results(
        &self,
        below_field: bool,
        theme: &ThemeTokens,
        vp_h: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = self.find_matches.len();
        let progress = self.find_ui.index.progress();
        let status = match count {
            0 if progress.is_some() => zn_ui_theme::tr(zn_i18n::MsgId::ReaderFindSearching).to_string(),
            0 => zn_ui_theme::tr(zn_i18n::MsgId::ReaderFindNoMatches).to_string(),
            n if n >= MAX_FIND_MATCHES => zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderFindMatchCountPlus,
                &[("count", zn_i18n::Arg::Int(n as i64))],
            )
            .to_string(),
            n => zn_ui_theme::tr_plural(
                zn_i18n::MsgId::ReaderFindMatchCount,
                n as u64,
                &[("count", zn_i18n::Arg::Int(n as i64))],
            )
            .to_string(),
        };
        let progress_label = progress.map(|(page, total)| {
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderFindReadingPage,
                &[
                    ("page", zn_i18n::Arg::Int(page as i64)),
                    ("total", zn_i18n::Arg::Int(total as i64)),
                ],
            )
            .to_string()
        });

        let header = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .when(below_field, |d| {
                d.border_t_1().border_color(theme.border_soft)
            })
            .border_b_1()
            .border_color(theme.border_soft)
            .text_size(px(10.5 * theme.scale))
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .debug_selector(|| "reader-find-results-status".into())
                    .font_weight(FontWeight::MEDIUM)
                    .child(status),
            )
            .children(progress_label.map(|label| div().whitespace_nowrap().child(label)));

        let mut section = div().flex().flex_col().w_full().child(header);
        if count == 0 {
            return section;
        }

        let row_h = RESULT_ROW_H * theme.scale;
        let max_h = (vp_h * 0.62).clamp(150.0, 460.0);
        let list_h = (count as f32 * row_h).min(max_h);
        let list = uniform_list(
            "reader-find-results",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let theme = cx.global::<ThemeTokens>().clone();
                range
                    .map(|idx| this.render_find_result_row(idx, row_h, &theme, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .debug_selector(|| "reader-find-results".into())
        .track_scroll(&self.find_ui.results_scroll)
        .w_full()
        .h(px(list_h));
        section = section.child(list);
        section
    }

    fn render_find_result_row(
        &self,
        idx: usize,
        row_h: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(m) = self.find_matches.get(idx) else {
            return div().h(px(row_h)).into_any_element();
        };
        let active = idx == self.active_match_idx;
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let active_bg = with_alpha(theme.primary, 0.12);
        div()
            .id(ElementId::named_usize("reader-find-result", idx))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .h(px(row_h))
            .w_full()
            .min_w_0()
            .px(px(12.))
            .border_l_2()
            .border_color(if active {
                theme.primary
            } else {
                gpui::Hsla::transparent_black()
            })
            .cursor_pointer()
            .when(active, |d| d.bg(active_bg))
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.push_nav_history();
                this.jump_to_find_match(idx, cx);
            }))
            .child(
                div()
                    .text_size(px(10.5 * theme.scale))
                    .line_height(px(14. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    })
                    .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageNumber,
                    &[("page", zn_i18n::Arg::Int((m.page + 1) as i64))],
                )),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .line_height(px(16. * theme.scale))
                    .text_color(theme.foreground)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(match_snippet_text(m, theme)),
            )
            .into_any_element()
    }
}

/// A match's sentence with the matched words in bold on the same yellow the page uses.
pub(crate) fn match_snippet_text(m: &SearchMatch, theme: &ThemeTokens) -> StyledText {
    let r = m.snippet_match.clone();
    let valid = r.start < r.end
        && r.end <= m.snippet.len()
        && m.snippet.is_char_boundary(r.start)
        && m.snippet.is_char_boundary(r.end);
    let text = StyledText::new(m.snippet.clone());
    if !valid {
        return text;
    }
    text.with_highlights(vec![(
        r,
        HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            color: Some(theme.foreground),
            background_color: Some(rgba(0xFACC1566).into()),
            ..Default::default()
        },
    )])
}
