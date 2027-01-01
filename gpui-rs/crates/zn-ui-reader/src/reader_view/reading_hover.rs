//! Reading View interactions for [`ReaderView`]: hover cards for in-text citations and figure /
//! table mentions, right-click pinned preview cards for internal and external PDF links (the same
//! cards the PDF view shows), enlarging a figure in place, and following links or scrolling to a
//! reference inside Reading View. Also the small read-only probe used by the UI harness.
//!
//! This is a child module of `reader_view` so it can use the reader's private state.

use super::*;
use crate::reading_selection::{
    ReadingSelection, fallback_selection_rects, pdf_rects_for_selection, sentence_range_at,
    word_bounds_at,
};
use crate::reading_view::{
    ReadingLightbox, ReadingOverlay, ReflowBlock, build_structured_blocks, canonical_figure_key,
    clear_pending_reading_jump, extract_inline_citations, request_reading_page_jump,
    request_reading_reference_jump,
};

/// Size of the box the Reading View selection bar is laid out in. The bar sits in its top-left
/// corner; the box only tells the window how much room to keep free when it snaps the bar inside
/// the window edges.
const READING_BAR_BOX_W: f32 = 620.0;
const READING_BAR_BOX_H: f32 = 84.0;
const READING_BAR_BOX_H_WITH_COMMENT: f32 = 140.0;

/// Prefix of popover keys created by the Reading View (PDF view keys use `cite:` / `fig:`).
const RV_KEY_PREFIX: &str = "rv-";

/// Read-only snapshot of the Reading View state, for the UI harness.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadingViewProbe {
    /// The document has finished loading and being analysed.
    pub ready: bool,
    /// The reader is showing the Reading View (not the PDF view).
    pub reading_view: bool,
    /// `(number, title)` of every reference found in the paper.
    pub references: Vec<(usize, String)>,
    /// `(label, page)` of every figure / table found in the paper.
    pub figures: Vec<(String, usize)>,
    /// `"citation"`, `"figure"`, `"internal_link"`, or `"external_link"` while a Reading View card
    /// is open.
    pub hover_kind: Option<String>,
    /// Reference numbers the open citation card shows.
    pub hover_ref_indices: Vec<usize>,
    /// Titles of the references the open citation card shows.
    pub hover_ref_titles: Vec<String>,
    /// Label of the figure the open figure card shows.
    pub hover_figure_label: Option<String>,
    /// Window position the card is anchored at.
    pub hover_anchor: Option<(f32, f32)>,
    /// Label of the figure enlarged over the Reading View.
    pub lightbox_label: Option<String>,
    /// PDF page of the enlarged figure.
    pub lightbox_page: Option<usize>,
    /// Text is selected in the Reading View (or a sticky note position is being placed).
    pub has_selection: bool,
    /// The selected text, once the selection is final.
    pub selected_text: Option<String>,
    /// The annotation bar for the selection is showing.
    pub has_floating_bar: bool,
    /// Number of annotations the reader holds.
    pub annotation_count: usize,
}

fn dummy_anchor() -> NormalizedRect {
    NormalizedRect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    }
}

impl ReaderView {
    /// Hover, card and figure actions coming from the Reading View.
    pub(super) fn handle_reading_overlay_action(
        &mut self,
        action: ReadingViewAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            ReadingViewAction::ScrollActivity => self.note_scroll_activity(cx),
            ReadingViewAction::HoverCitation {
                ref_indices,
                raw_text,
                x,
                y,
            } => {
                if self.reading_selection.as_ref().is_some_and(|s| s.dragging) {
                    return;
                }
                let key = format!("{RV_KEY_PREFIX}cite:{ref_indices:?}:{raw_text}");
                let popover = ActiveReaderPopover::Citation {
                    page_index: self.current_page,
                    anchor_rect: dummy_anchor(),
                    raw_text,
                    ref_indices,
                };
                self.schedule_hover_popover(key, popover, Some((x, y)), cx);
            }
            ReadingViewAction::HoverFigure {
                label,
                page_index,
                x,
                y,
            } => {
                if self.reading_selection.as_ref().is_some_and(|s| s.dragging) {
                    return;
                }
                let (shown, caption, target_page) = match self.find_reading_figure(&label) {
                    Some((id, caption, page)) => (id, caption, page),
                    None => (
                        label.clone(),
                        zn_ui_theme::tr_args(
                            zn_i18n::MsgId::ReaderInDocument,
                            &[("label", label.as_str())],
                        )
                        .to_string(),
                        page_index,
                    ),
                };
                let key = format!("{RV_KEY_PREFIX}fig:{shown}");
                let popover = ActiveReaderPopover::FigureMention {
                    page_index: target_page,
                    anchor_rect: dummy_anchor(),
                    label: shown,
                    caption,
                    target_page,
                };
                self.schedule_hover_popover(key, popover, Some((x, y)), cx);
            }
            ReadingViewAction::PreviewInternalLink {
                source_page,
                link_index,
                target_page,
                target_y,
                x,
                y,
            } => {
                let key = format!("{RV_KEY_PREFIX}link:{source_page}:{link_index}");
                self.open_reading_internal_link(
                    key,
                    source_page,
                    target_page,
                    target_y,
                    x,
                    y,
                    cx,
                );
            }
            ReadingViewAction::ClickInternalLink {
                target_page,
                target_y,
                ..
            } => {
                self.close_popover(cx);
                self.jump_reading_to_page_at(target_page, target_y, cx);
            }
            ReadingViewAction::PreviewExternalLink {
                source_page,
                link_index,
                url,
                x,
                y,
            } => {
                let key = format!("{RV_KEY_PREFIX}ext:{source_page}:{link_index}");
                self.reading_popover_anchor = Some((x, y));
                self.pin_popover(
                    key,
                    ActiveReaderPopover::ExternalLink {
                        page_index: source_page,
                        anchor_rect: dummy_anchor(),
                        url,
                    },
                    cx,
                );
            }
            ReadingViewAction::ClickExternalLink { url, .. } => {
                self.close_popover(cx);
                self.open_external_url(&url, cx);
            }
            ReadingViewAction::HoverEnd => {
                // A card still waiting for its dwell never opens once the pointer has left.
                self.cancel_pending_hover();
                self.popover_hit_hovered = false;
                if self.active_popover.is_some() {
                    self.schedule_unpinned_popover_hide(cx);
                }
            }
            ReadingViewAction::CardHover(hovered) => {
                self.popover_card_hovered = hovered;
                if hovered {
                    self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
                } else {
                    self.schedule_unpinned_popover_hide(cx);
                }
            }
            ReadingViewAction::Popover(act) => self.handle_reading_popover_action(act, cx),
            ReadingViewAction::DismissPopover => {
                if self.popover_pinned {
                    self.close_popover(cx);
                }
            }
            ReadingViewAction::OpenFigure { label, page_index } => {
                self.open_reading_figure(&label, page_index, cx);
            }
            ReadingViewAction::CloseFigure => {
                if self.reading_lightbox.take().is_some() {
                    self.reading_lightbox_scroll
                        .set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            }
            ReadingViewAction::SelectionStart {
                block_idx,
                page_index,
                offset,
                click_count,
                x,
                y,
            } => {
                self.cancel_pending_hover();
                if self.active_popover.is_some() && !self.popover_pinned {
                    self.close_popover(cx);
                }
                let tool = self.active_tool;
                match tool {
                    Some(AnnotationTool::Note) => {
                        // A sticky note is placed with one click; there is no text to select.
                        self.selection = Some(TextSelection {
                            page_index,
                            anchor: (0.12, 0.20),
                            focus: (0.12, 0.20),
                            dragging: false,
                            is_note_pin: true,
                            rects: vec![NormalizedRect {
                                x: 0.12,
                                y: 0.20,
                                w: 0.03,
                                h: 0.03,
                            }],
                            text: String::new(),
                            is_placeholder: false,
                            translation: None,
                        });
                        self.reading_selection = None;
                        self.reading_floating_anchor = Some((x, y));
                        self.selection_comment_open = true;
                        cx.notify();
                    }
                    // Drawing tools have nothing to do with the text of the Reading View.
                    Some(AnnotationTool::Area | AnnotationTool::Ink | AnnotationTool::Eraser) => {}
                    _ if click_count >= 2 => {
                        // Double click selects the word, triple click the whole block.
                        let range = self
                            .reading_text_blocks
                            .borrow()
                            .iter()
                            .find(|b| b.block_idx == block_idx)
                            .and_then(|b| {
                                if click_count >= 3 {
                                    (!b.text.trim().is_empty()).then(|| 0..b.text.len())
                                } else {
                                    word_bounds_at(&b.text, offset)
                                }
                            });
                        if let Some(range) = range {
                            self.reading_selection = Some(ReadingSelection {
                                anchor_block: block_idx,
                                anchor_offset: range.start,
                                focus_block: block_idx,
                                focus_offset: range.end,
                                dragging: false,
                                anchor_window_pos: (x, y),
                            });
                            self.finalize_reading_selection(x, y, cx);
                        }
                    }
                    _ => {
                        self.reading_selection = Some(ReadingSelection {
                            anchor_block: block_idx,
                            anchor_offset: offset,
                            focus_block: block_idx,
                            focus_offset: offset,
                            dragging: true,
                            anchor_window_pos: (x, y),
                        });
                        self.selection = None;
                        self.reading_floating_anchor = None;
                        self.selection_comment_open = false;
                        cx.notify();
                    }
                }
            }
            ReadingViewAction::SelectionUpdate {
                block_idx,
                offset,
                x,
                y,
            } => {
                if let Some(sel) = self.reading_selection.as_mut()
                    && sel.dragging
                {
                    sel.anchor_window_pos = (x, y);
                    if (sel.focus_block, sel.focus_offset) != (block_idx, offset) {
                        sel.focus_block = block_idx;
                        sel.focus_offset = offset;
                        cx.notify();
                    }
                }
            }
            ReadingViewAction::SelectionEnd { x, y } => {
                // Only the release of a drag that started on text ends a selection.
                if self.reading_selection.as_ref().is_some_and(|s| s.dragging) {
                    self.finalize_reading_selection(x, y, cx);
                }
            }
            ReadingViewAction::SelectionClear => {
                self.reading_selection = None;
                self.reading_floating_anchor = None;
                self.clear_selection(cx);
            }
            ReadingViewAction::ReadAloudFromSelection => {
                self.read_aloud_from_reading_selection(cx);
            }
            // Handled by `handle_reading_view_action` itself.
            _ => {}
        }
    }

    /// Turn the finished drag (or double click) into a selection the annotation bar can act on:
    /// the selected text, the PDF page it is on, and the word boxes it covers there.
    fn finalize_reading_selection(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(mut sel) = self.reading_selection.take() else {
            return;
        };
        sel.dragging = false;
        let selected_text = !sel.is_empty();
        if sel.is_empty()
            && matches!(
                self.active_tool,
                Some(AnnotationTool::Highlight | AnnotationTool::Underline)
            )
        {
            // A single click with a marking tool marks the sentence under the pointer.
            let sentence = self
                .reading_text_blocks
                .borrow()
                .iter()
                .find(|b| b.block_idx == sel.anchor_block)
                .and_then(|b| sentence_range_at(&b.text, sel.anchor_offset));
            if let Some(range) = sentence {
                sel.anchor_offset = range.start;
                sel.focus_offset = range.end;
            }
        }

        let picked = sel
            .extract_text(&self.reading_text_blocks.borrow())
            .filter(|(_, text)| !text.trim().is_empty());
        let Some((page_index, text)) = picked else {
            // A plain click: nothing selected, so drop the old selection and its bar.
            self.selection = None;
            self.reading_floating_anchor = None;
            self.selection_comment_open = false;
            cx.notify();
            return;
        };

        let provenance = {
            let blocks = self.reading_text_blocks.borrow();
            let cache = self.reading_cache.borrow();
            cache
                .pdf_provenance_for_selection(&sel, &blocks, |p| self.read_aloud_words(p))
                .filter(|(_, prov_rects, _)| !prov_rects.is_empty())
                .map(|(prov_page, prov_rects, _)| (prov_page, prov_rects))
        };
        // A paragraph that continues onto the next page may have its text there.
        let (page_index, rects) = provenance.unwrap_or_else(|| {
            [page_index, page_index + 1]
                .into_iter()
                .find_map(|page| {
                    let words = self.doc.as_deref()?.words(page);
                    pdf_rects_for_selection(words, &text).map(|rects| (page, rects))
                })
                .unwrap_or_else(|| (page_index, fallback_selection_rects()))
        });
        self.selection = Some(TextSelection {
            page_index,
            anchor: (0.0, 0.0),
            focus: (0.0, 0.0),
            dragging: false,
            is_note_pin: false,
            rects,
            text,
            is_placeholder: false,
            translation: None,
        });
        self.reading_selection = Some(sel);
        self.reading_floating_anchor = Some((x, y));
        if selected_text {
            self.auto_translate_finished_selection(cx);
        }
        cx.notify();
    }

    /// The annotation bar for the current Reading View selection should be showing.
    fn reading_bar_wanted(&self) -> bool {
        self.reading_floating_anchor.is_some()
            && self
                .selection
                .as_ref()
                .is_some_and(|s| !s.dragging && (!s.rects.is_empty() || s.is_note_pin))
    }

    /// The PDF view's annotation bar, laid out in a box of its own so the Reading View can anchor
    /// it at the pointer instead of at a PDF rectangle.
    fn reading_floating_bar(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Option<Div> {
        if !self.reading_bar_wanted() {
            return None;
        }
        // An anchor at the box's corner makes the bar's own placement land just inside it.
        let corner = NormalizedRect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
        let box_h = if self.selection_comment_open {
            READING_BAR_BOX_H_WITH_COMMENT
        } else {
            READING_BAR_BOX_H
        };
        let box_h = if self.selection.as_ref().is_some_and(|s| s.translation.is_some()) {
            box_h + 236.
        } else {
            box_h
        };
        let bar = self.render_floating_annotation_bar(
            theme,
            corner,
            0.0,
            0.0,
            READING_BAR_BOX_W,
            box_h,
            cx,
        )?;
        Some(
            div()
                .relative()
                .w(px(READING_BAR_BOX_W))
                .h(px(box_h))
                .child(bar),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_reading_internal_link(
        &mut self,
        key: String,
        source_page: usize,
        target_page: usize,
        target_y: Option<f32>,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        self.reading_popover_anchor = Some((x, y));
        if self.active_popover.is_some() && self.popover_key.as_deref() == Some(key.as_str()) {
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            self.popover_pinned = true;
            cx.notify();
            return;
        }
        let scale = self.link_card_render_scale.clamp(0.4, 4.0);
        self.open_internal_link_card(
            key,
            source_page,
            dummy_anchor(),
            target_page,
            target_y,
            scale,
            cx,
        );
    }

    /// Buttons on the Reading View hover card. "Go to reference" and internal-link "Go to"
    /// stay inside Reading View (and record Back history); everything else behaves as in PDF view.
    fn handle_reading_popover_action(&mut self, act: PopoverAction, cx: &mut Context<Self>) {
        match act {
            PopoverAction::GoToReference(idx) => {
                self.close_popover(cx);
                self.scroll_reading_to_reference(idx, cx);
            }
            PopoverAction::JumpToPageAt { page, y_frac } => {
                self.close_popover(cx);
                self.jump_reading_to_page_at(page, Some(y_frac), cx);
            }
            other => self.handle_popover_action(other, cx),
        }
    }

    /// Extract a short destination text snippet on `page` near `y_frac` so Reading View jumps
    /// land directly on the paragraph/theorem/equation rather than only the top of `page`.
    fn destination_snippet_at(&self, page: usize, y_frac: Option<f32>) -> Option<String> {
        let doc = self.doc.as_deref()?;
        let words = doc.words(page);
        let y = y_frac.filter(|v| v.is_finite())?;
        let mut near: Vec<&TextWord> = words
            .iter()
            .filter(|w| w.y.is_finite() && w.y >= (y - 0.02).max(0.0) && w.y <= (y + 0.08).min(1.0))
            .collect();
        if near.is_empty() {
            return None;
        }
        near.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.x.total_cmp(&b.x)));
        for line in near.chunk_by_mut(|a, b| a.line == b.line) {
            crate::rtl::words_in_logical_order(line, false, |w| *w);
        }
        let first_line = near[0].line;
        let snippet = near
            .into_iter()
            .filter(|w| w.line <= first_line + 1)
            .take(6)
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty());
        let snippet = crate::spacing::join_words(snippet);
        (snippet.len() >= 4).then_some(snippet)
    }

    /// Jump to `(target_page, target_y)` while staying in Reading View, pushing Back history.
    pub(super) fn jump_reading_to_page_at(
        &mut self,
        target_page: usize,
        target_y: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        self.push_nav_history();
        let display_page = self
            .display_page_for_raw(target_page)
            .unwrap_or_else(|| target_page.min(count - 1));
        self.current_page = display_page;
        let snippet = self.destination_snippet_at(target_page, target_y);
        let heading_at_y = self.doc.as_deref().and_then(|d| {
            d.outline
                .iter()
                .find(|e| {
                    e.page == target_page
                        && target_y.is_none_or(|y| {
                            (e.y_frac.unwrap_or(0.0) - y).abs() <= 0.06
                        })
                })
                .map(|e| e.title.clone())
        });
        self.reading_elastic.reset();
        if let Some(new_y) = request_reading_page_jump(
            &self.reading_ref_bounds,
            &self.reading_scroll,
            target_page,
            target_y,
            snippet,
            heading_at_y,
            self.doc.as_deref(),
            &self.title,
        ) {
            self.last_scroll_y = new_y;
        }
        self.persist_session();
        cx.notify();
    }

    /// Scroll the Reading View to the entry for reference `ref_index` in its reference list,
    /// using cached virtualized item offsets when the reference is currently offscreen.
    /// Falls back to the References panel if the entry does not exist in the Reading View list.
    fn scroll_reading_to_reference(&mut self, ref_index: usize, cx: &mut Context<Self>) {
        self.reading_elastic.reset();
        let bounds = self.reading_ref_bounds.borrow().get(&ref_index).copied();
        let view = self.reading_scroll.bounds();
        if let Some(b) = bounds
            && f32::from(view.size.height) > 1.0
        {
            clear_pending_reading_jump(&self.reading_ref_bounds);
            let off = self.reading_scroll.offset();
            let max_y = f32::from(self.reading_scroll.max_offset().y).max(0.0);
            let dy = f32::from(b.origin.y) - f32::from(view.origin.y);
            let new_y = (f32::from(off.y) - dy + 24.0).clamp(-max_y, 0.0);
            self.last_scroll_y = (-new_y).max(0.0);
            self.reading_scroll.set_offset(point(off.x, px(new_y)));
            self.expanded_ref_index = Some(ref_index);
            cx.notify();
            return;
        }
        if let Some(target_y) = request_reading_reference_jump(
            &self.reading_ref_bounds,
            &self.reading_scroll,
            ref_index,
            self.doc.as_deref(),
            &self.title,
        ) {
            self.last_scroll_y = target_y;
            self.expanded_ref_index = Some(ref_index);
            self.persist_session();
            cx.notify();
            return;
        }
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::References;
        self.expanded_ref_index = Some(ref_index);
        self.persist_session();
        cx.notify();
    }

    /// `(label, caption, page)` of the figure or table that a mention such as "Fig. 2" refers to.
    fn find_reading_figure(&self, label: &str) -> Option<(String, String, usize)> {
        let want = canonical_figure_key(label);
        self.doc_analysis
            .figures
            .iter()
            .find(|f| {
                f.id.eq_ignore_ascii_case(label)
                    || want.as_deref().is_some_and(|w| {
                        canonical_figure_key(&f.id).as_deref() == Some(w)
                            || format!("{} {}", f.kind.to_ascii_lowercase(), f.number) == w
                    })
            })
            .map(|f| (f.id.clone(), f.caption.clone(), f.page_index))
    }

    /// Enlarge a figure or table in place. Never leaves the Reading View.
    pub(super) fn open_reading_figure(
        &mut self,
        label: &str,
        page_index: usize,
        cx: &mut Context<Self>,
    ) {
        let lightbox = match self.find_reading_figure(label) {
            Some((id, caption, page)) => ReadingLightbox {
                image: self.figure_thumbs.get(&id).cloned(),
                label: id,
                caption,
                page_index: page,
                table: None,
                zoom: None,
            },
            None => ReadingLightbox {
                label: label.to_owned(),
                caption: String::new(),
                page_index,
                image: None,
                table: None,
                zoom: None,
            },
        };
        self.close_popover(cx);
        self.reading_elastic.reset();
        self.reading_lightbox_scroll
            .set_offset(point(px(0.), px(0.)));
        self.reading_lightbox = Some(lightbox);
        cx.notify();
    }

    /// Drop Reading View overlays once the reader is back in the PDF view.
    pub(super) fn drop_stale_reading_overlays(&mut self) {
        if self.reading_view {
            return;
        }
        if self.reading_selection.take().is_some() {
            // The selection was made on Reading View text, which is no longer showing.
            self.selection = None;
            self.selection_comment_open = false;
        }
        self.reading_floating_anchor = None;
        self.reading_lightbox = None;
        self.reading_lightbox_scroll
            .set_offset(point(px(0.), px(0.)));
        self.reading_popover_anchor = None;
        if self
            .popover_key
            .as_deref()
            .is_some_and(|k| k.starts_with(RV_KEY_PREFIX))
        {
            self.active_popover = None;
            self.popover_key = None;
            self.popover_pinned = false;
            self.popover_hit_hovered = false;
            self.popover_card_hovered = false;
        }
    }

    /// Escape closes the enlarged figure first. Returns true if it did.
    pub(super) fn close_reading_lightbox(&mut self, cx: &mut Context<Self>) -> bool {
        if self.reading_lightbox.take().is_some() {
            self.reading_lightbox_scroll
                .set_offset(point(px(0.), px(0.)));
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Overlays to draw over the Reading View this frame.
    pub(super) fn reading_overlay<'a>(
        &'a self,
        link_card_layout: Option<LinkCardLayout>,
        render_scale: f32,
        link_card_section: Option<&'a str>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> ReadingOverlay<'a> {
        let popover = self.active_popover.as_ref().filter(|_| {
            self.popover_key
                .as_deref()
                .is_some_and(|k| k.starts_with(RV_KEY_PREFIX))
        });
        let resolved_refs = match popover {
            Some(ActiveReaderPopover::Citation { ref_indices, .. }) => {
                self.resolve_popover_refs(ref_indices)
            }
            _ => Vec::new(),
        };
        let popover_thumb = match popover {
            Some(ActiveReaderPopover::FigureMention { label, .. }) => {
                self.figure_thumbs.get(label).cloned()
            }
            _ => None,
        };
        let link_card = popover
            .filter(|p| matches!(p, ActiveReaderPopover::InternalLink { .. }))
            .and(link_card_layout)
            .and_then(|layout| {
                self.build_internal_link_card(layout, render_scale, link_card_section)
            });
        let (highlight_sentence, highlight_word) = {
            let ra = &self.state.read(cx).read_aloud;
            (ra.highlight_sentence, ra.highlight_word)
        };
        let read_aloud_highlight = if highlight_sentence {
            self.reading_view_read_aloud_match()
                .map(|(_, span_slot, range)| (span_slot, range))
        } else {
            None
        };
        let read_aloud_word_highlight = if highlight_word {
            self.reading_view_read_aloud_word_match()
        } else {
            None
        };
        let active_find_highlight = if self.find_highlights_shown() {
            self.find_matches
                .get(self.active_match_idx)
                .and_then(|m| self.reading_cache.borrow().resolve_search_match(m))
                .and_then(|target| target.active_span)
        } else {
            self.evidence_reading_highlight.clone()
        };
        ReadingOverlay {
            popover,
            popover_anchor: self.reading_popover_anchor,
            popover_pinned: self.popover_pinned,
            resolved_refs,
            popover_thumb,
            link_card,
            lightbox: self.reading_lightbox.clone(),
            lightbox_scroll: &self.reading_lightbox_scroll,
            ref_bounds: Rc::clone(&self.reading_ref_bounds),
            selection: self.reading_selection.clone(),
            text_blocks: Rc::clone(&self.reading_text_blocks),
            floating_bar: self.reading_floating_bar(theme, cx),
            floating_bar_anchor: self.reading_floating_anchor,
            read_aloud_highlight,
            read_aloud_word_highlight,
            active_find_highlight,
            offer_recognition: self.can_offer_recognition(),
            ai_chat_enabled: self.state.read(cx).ai_chat.enabled,
        }
    }

    // ---------------------------------------------------------------------------------------
    // UI harness hooks
    // ---------------------------------------------------------------------------------------

    /// Test hook: feed an action to the Reading View exactly as its mouse handlers would.
    #[doc(hidden)]
    pub fn reading_action_for_test(&mut self, action: ReadingViewAction, cx: &mut Context<Self>) {
        self.handle_reading_view_action(action, cx);
    }

    /// Test hook: snapshot of the Reading View state.
    #[doc(hidden)]
    pub fn reading_probe_for_test(&self) -> ReadingViewProbe {
        let popover = self.active_popover.as_ref().filter(|_| {
            self.popover_key
                .as_deref()
                .is_some_and(|k| k.starts_with(RV_KEY_PREFIX))
        });
        let (hover_kind, hover_ref_indices, hover_ref_titles, hover_figure_label) = match popover {
            Some(ActiveReaderPopover::Citation { ref_indices, .. }) => (
                Some("citation".to_owned()),
                ref_indices.clone(),
                self.resolve_popover_refs(ref_indices)
                    .into_iter()
                    .map(|r| r.title)
                    .collect(),
                None,
            ),
            Some(ActiveReaderPopover::FigureMention { label, .. }) => {
                (Some("figure".to_owned()), Vec::new(), Vec::new(), Some(label.clone()))
            }
            Some(ActiveReaderPopover::InternalLink { .. }) => {
                (Some("internal_link".to_owned()), Vec::new(), Vec::new(), None)
            }
            Some(ActiveReaderPopover::ExternalLink { .. }) => {
                (Some("external_link".to_owned()), Vec::new(), Vec::new(), None)
            }
            _ => (None, Vec::new(), Vec::new(), None),
        };
        ReadingViewProbe {
            ready: self.doc.is_some() && !self.loading && self.analysis_ready,
            reading_view: self.reading_view,
            references: self
                .doc_analysis
                .references
                .iter()
                .map(|r| (r.index, r.title.clone()))
                .collect(),
            figures: self
                .doc_analysis
                .figures
                .iter()
                .map(|f| (f.id.clone(), f.page_index))
                .collect(),
            hover_kind,
            hover_ref_indices,
            hover_ref_titles,
            hover_figure_label,
            hover_anchor: popover.and(self.reading_popover_anchor),
            lightbox_label: self.reading_lightbox.as_ref().map(|l| l.label.clone()),
            lightbox_page: self.reading_lightbox.as_ref().map(|l| l.page_index),
            has_selection: self.reading_selection.is_some() || self.selection.is_some(),
            selected_text: self
                .selection
                .as_ref()
                .map(|s| s.text.clone())
                .filter(|t| !t.is_empty()),
            has_floating_bar: self.reading_bar_wanted(),
            annotation_count: self.annotations.len(),
        }
    }

    /// Make sure `reading_text_blocks` holds the document's selectable blocks even if the
    /// Reading View has not been painted yet (the headless harness).
    fn seed_reading_text_blocks(&mut self) {
        if !self.reading_text_blocks.borrow().is_empty() {
            return;
        }
        self.ensure_reading_figures();
        let blocks = self.reading_cache.borrow_mut().selectable_blocks(
            &self.title,
            self.doc.as_deref(),
            &self.reading_figures_cache,
            self.doc_intel.links_by_page.as_slice(),
        );
        *self.reading_text_blocks.borrow_mut() = blocks;
    }

    /// Test hook: `(page, text)` of a short run of words from the first block of Reading View
    /// text that is long enough to select, for tests that must not hard-code the paper's text.
    #[doc(hidden)]
    pub fn reading_sample_phrase_for_test(&mut self) -> Option<(usize, String)> {
        self.seed_reading_text_blocks();
        self.reading_text_blocks.borrow().iter().find_map(|b| {
            let words: Vec<&str> = b.text.split_whitespace().collect();
            if words.len() < 12 {
                return None;
            }
            let phrase = words.get(3..7)?.join(" ");
            (b.text.contains(&phrase) && phrase.chars().filter(|c| c.is_alphabetic()).count() >= 12)
                .then(|| (b.page_index, phrase))
        })
    }

    /// Test hook: select `text` in the Reading View the way a drag over it does (press at its
    /// start, move to its end, release). Looks on `page_index` first, then on any page. Returns
    /// whether the reader now holds a selection.
    #[doc(hidden)]
    pub fn select_reading_text_for_test(
        &mut self,
        page_index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.seed_reading_text_blocks();
        let found = {
            let blocks = self.reading_text_blocks.borrow();
            let on_page = blocks
                .iter()
                .filter(|b| b.page_index == page_index)
                .find_map(|b| b.text.find(text).map(|at| (b.block_idx, b.page_index, at)));
            on_page.or_else(|| {
                blocks
                    .iter()
                    .find_map(|b| b.text.find(text).map(|at| (b.block_idx, b.page_index, at)))
            })
        };
        let Some((block_idx, block_page, start)) = found else {
            return false;
        };
        let end = start + text.len();
        let (x, y) = (320.0, 240.0);
        self.handle_reading_overlay_action(
            ReadingViewAction::SelectionStart {
                block_idx,
                page_index: block_page,
                offset: start,
                click_count: 1,
                x,
                y,
            },
            cx,
        );
        self.handle_reading_overlay_action(
            ReadingViewAction::SelectionUpdate {
                block_idx,
                offset: end,
                x: x + 120.0,
                y,
            },
            cx,
        );
        self.handle_reading_overlay_action(ReadingViewAction::SelectionEnd { x: x + 120.0, y }, cx);
        self.selection.is_some()
    }

    /// Test hook: save the current Reading View selection as an annotation through the bar's own
    /// path (color swatch, or Save with `comment`). Returns whether an annotation was added.
    #[doc(hidden)]
    pub fn commit_selection_for_test(
        &mut self,
        color_idx: usize,
        comment: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.annotations.len();
        if !comment.is_empty() {
            self.selection_comment_input
                .update(cx, |input, cx| input.set_text(comment, cx));
        }
        self.commit_selection_annotation(color_idx, cx);
        self.reading_selection = None;
        self.reading_floating_anchor = None;
        self.annotations.len() > before
    }

    /// Test hook: the first in-text citation of the Reading View text whose reference was found
    /// in the paper, as `(text of the citation, reference numbers)`.
    #[doc(hidden)]
    pub fn first_reading_citation_for_test(&self) -> Option<(String, Vec<usize>)> {
        let doc = self.doc.as_deref()?;
        let known: Vec<usize> = self.doc_analysis.references.iter().map(|r| r.index).collect();
        for block in build_structured_blocks(doc) {
            let ReflowBlock::Paragraph { text, .. } = block else {
                continue;
            };
            let cited = extract_inline_citations(&text);
            if let Some(&first) = cited.first().filter(|i| known.contains(i)) {
                let start = text.find(&format!("[{first}")).unwrap_or(0);
                let end = text[start..]
                    .find(']')
                    .map_or(text.len(), |e| start + e + 1);
                let raw = text.get(start..end).unwrap_or("").to_owned();
                let mut refs = extract_inline_citations(&raw);
                if refs.is_empty() {
                    refs.push(first);
                }
                return Some((raw, refs));
            }
        }
        None
    }
}
