//! Reading View interactions for [`ReaderView`]: hover cards for in-text citations, figure /
//! table mentions, and internal / external PDF links (the same cards the PDF view shows),
//! enlarging a figure in place, and scrolling to a reference or link destination in Reading View.
//! Also the small read-only probe used by the UI harness.
//!
//! This is a child module of `reader_view` so it can use the reader's private state.

use super::*;
use crate::reading_view::{
    ReadingLightbox, ReadingOverlay, ReflowBlock, build_structured_blocks, canonical_figure_key,
    clear_pending_reading_jump, extract_inline_citations, request_reading_page_jump,
    request_reading_reference_jump,
};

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
    /// `"citation"` or `"figure"` while a Reading View hover card is open.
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
            ReadingViewAction::HoverCitation {
                ref_indices,
                raw_text,
                x,
                y,
            } => {
                let key = format!("{RV_KEY_PREFIX}cite:{ref_indices:?}:{raw_text}");
                let popover = ActiveReaderPopover::Citation {
                    page_index: self.current_page,
                    anchor_rect: dummy_anchor(),
                    raw_text,
                    ref_indices,
                };
                self.show_reading_hover(key, popover, x, y, cx);
            }
            ReadingViewAction::HoverFigure {
                label,
                page_index,
                x,
                y,
            } => {
                let (shown, caption, target_page) = match self.find_reading_figure(&label) {
                    Some((id, caption, page)) => (id, caption, page),
                    None => (label.clone(), format!("{label} in document"), page_index),
                };
                let key = format!("{RV_KEY_PREFIX}fig:{shown}");
                let popover = ActiveReaderPopover::FigureMention {
                    page_index: target_page,
                    anchor_rect: dummy_anchor(),
                    label: shown,
                    caption,
                    target_page,
                };
                self.show_reading_hover(key, popover, x, y, cx);
            }
            ReadingViewAction::HoverInternalLink {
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
                    false,
                    cx,
                );
            }
            ReadingViewAction::ClickInternalLink {
                source_page,
                link_index,
                target_page,
                target_y,
            } => {
                let key = format!("{RV_KEY_PREFIX}link:{source_page}:{link_index}");
                let (x, y) = self.reading_popover_anchor.unwrap_or((240.0, 200.0));
                self.open_reading_internal_link(
                    key,
                    source_page,
                    target_page,
                    target_y,
                    x,
                    y,
                    true,
                    cx,
                );
            }
            ReadingViewAction::HoverExternalLink {
                source_page,
                link_index,
                url,
                x,
                y,
            } => {
                let key = format!("{RV_KEY_PREFIX}ext:{source_page}:{link_index}");
                let popover = ActiveReaderPopover::ExternalLink {
                    page_index: source_page,
                    anchor_rect: dummy_anchor(),
                    url,
                };
                self.show_reading_hover(key, popover, x, y, cx);
            }
            ReadingViewAction::ClickExternalLink {
                source_page,
                link_index,
                url,
            } => {
                let key = format!("{RV_KEY_PREFIX}ext:{source_page}:{link_index}");
                if self.reading_popover_anchor.is_none() {
                    self.reading_popover_anchor = Some((240.0, 200.0));
                }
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
            ReadingViewAction::HoverEnd => {
                if self.active_popover.is_some() && self.popover_hit_hovered {
                    self.popover_hit_hovered = false;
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
                    cx.notify();
                }
            }
            // Handled by `handle_reading_view_action` itself.
            _ => {}
        }
    }

    fn show_reading_hover(
        &mut self,
        key: String,
        popover: ActiveReaderPopover,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if self.active_popover.is_some() && self.popover_key.as_deref() == Some(key.as_str()) {
            // Still over the same span: keep the card, keep it where it is.
            self.popover_hit_hovered = true;
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            return;
        }
        if self.popover_pinned {
            return;
        }
        self.reading_popover_anchor = Some((x, y));
        self.open_hover_popover(key, popover, cx);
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
        pin: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active_popover.is_some() && self.popover_key.as_deref() == Some(key.as_str()) {
            self.popover_hit_hovered = true;
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            if pin && !self.popover_pinned {
                self.popover_pinned = true;
                cx.notify();
            }
            return;
        }
        if !pin && self.popover_pinned {
            return;
        }
        self.reading_popover_anchor = Some((x, y));
        let scale = self.link_card_render_scale.clamp(0.4, 4.0);
        self.open_internal_link_card(
            key,
            source_page,
            dummy_anchor(),
            target_page,
            target_y,
            scale,
            pin,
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
        let words = doc.page_words.get(page)?;
        let y = y_frac.filter(|v| v.is_finite())?;
        let mut near: Vec<&TextWord> = words
            .iter()
            .filter(|w| w.y.is_finite() && w.y >= (y - 0.02).max(0.0) && w.y <= (y + 0.08).min(1.0))
            .collect();
        if near.is_empty() {
            return None;
        }
        near.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.x.total_cmp(&b.x)));
        let first_line = near[0].line;
        let snippet = near
            .into_iter()
            .filter(|w| w.line <= first_line + 1)
            .take(6)
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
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
            },
            None => ReadingLightbox {
                label: label.to_owned(),
                caption: String::new(),
                page_index,
                image: None,
            },
        };
        self.close_popover(cx);
        self.reading_lightbox = Some(lightbox);
        cx.notify();
    }

    /// Drop Reading View overlays once the reader is back in the PDF view.
    pub(super) fn drop_stale_reading_overlays(&mut self) {
        if self.reading_view {
            return;
        }
        self.reading_lightbox = None;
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
        ReadingOverlay {
            popover,
            popover_anchor: self.reading_popover_anchor,
            popover_pinned: self.popover_pinned,
            resolved_refs,
            popover_thumb,
            link_card,
            lightbox: self.reading_lightbox.clone(),
            ref_bounds: Rc::clone(&self.reading_ref_bounds),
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
            ready: self.doc.is_some() && !self.loading,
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
        }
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
