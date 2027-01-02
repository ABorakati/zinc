//! Renders the virtualized PDF canvas, page sheets, overlays, and anchored popovers for
//! [`super::ReaderView`].

use gpui::{CursorStyle, Hsla, ObjectFit, StyledImage};
use zn_ui_theme::{ScrollEdges, elastic_viewport};

use crate::annotation_popup::{
    ANNOTATION_POPUP_EST_HEIGHT, ANNOTATION_POPUP_WIDTH, is_area_annotation,
    render_annotation_popup,
};
use crate::citations_overlay::{
    POPOVER_CARD_WIDTH, render_citation_popover, render_internal_link_card,
};
use crate::ink_and_area::render_ink_canvas;
use crate::pdf_engine::pdf_scroll_offset_for_destination;

use super::pdf_virtualize::{MountedRowWindow, PageOverlayIndex};
use super::read_aloud::ReadAloudMarks;
use super::*;

struct CanvasFrameState {
    horizontal: bool,
    scroll_main: f32,
    scroll_y: f32,
    viewport_main: f32,
    mounted_window: MountedRowWindow,
}

#[derive(Clone, Copy)]
struct OverlayPalette {
    sel_overlay_bg: Hsla,
    sel_overlay_border: Hsla,
    cite_rest_bg: Hsla,
    cite_hover_bg: Hsla,
    cite_border: Hsla,
    fig_rest_bg: Hsla,
    fig_hover_bg: Hsla,
    fig_border: Hsla,
    supp_rest_bg: Hsla,
    supp_hover_bg: Hsla,
    supp_border: Hsla,
    bib_rest_bg: Hsla,
    bib_hover_bg: Hsla,
    link_border: Hsla,
    link_hover_bg: Hsla,
}

impl OverlayPalette {
    fn for_theme(theme: &ThemeTokens) -> Self {
        let teal: Hsla = gpui::rgb(0x0D9488).into();
        let amber: Hsla = gpui::rgb(0xD97706).into();
        Self {
            sel_overlay_bg: with_alpha(theme.primary, 0.28),
            sel_overlay_border: with_alpha(theme.primary, 0.55),
            cite_rest_bg: with_alpha(theme.primary, 0.14),
            cite_hover_bg: with_alpha(theme.primary, 0.26),
            cite_border: with_alpha(theme.primary, 0.45),
            fig_rest_bg: with_alpha(teal, 0.13),
            fig_hover_bg: with_alpha(teal, 0.24),
            fig_border: with_alpha(teal, 0.45),
            supp_rest_bg: with_alpha(amber, 0.13),
            supp_hover_bg: with_alpha(amber, 0.24),
            supp_border: with_alpha(amber, 0.45),
            bib_rest_bg: with_alpha(theme.primary, 0.05),
            bib_hover_bg: with_alpha(theme.primary, 0.18),
            link_border: with_alpha(theme.primary, 0.50),
            link_hover_bg: with_alpha(theme.primary, 0.14),
        }
    }
}

struct PageSheetParams<'a> {
    disp_idx: usize,
    page_idx: usize,
    rot: u16,
    pw: f32,
    ph: f32,
    disp_w: f32,
    disp_h: f32,
    paper_bg: Hsla,
    spread_border: Hsla,
    eff_zoom: f32,
    render_scale: f32,
    win_scale_factor: f32,
    horizontal: bool,
    scroll_main: f32,
    scroll_x: f32,
    scroll_y: f32,
    viewport_w: f32,
    viewport_h: f32,
    viewport_main: f32,
    row_top: f32,
    active_tool: Option<AnnotationTool>,
    drawing_tool_active: bool,
    palette: OverlayPalette,
    active_pop_key: Option<&'a str>,
    selected_ann_id: Option<&'a str>,
    read_aloud_marks: &'a ReadAloudMarks,
    overlay_index: &'a PageOverlayIndex,
}

impl ReaderView {
    pub(super) fn render_pdf_canvas(
        &mut self,
        theme: &ThemeTokens,
        eff_zoom: f32,
        dpr: f32,
        viewport_w: f32,
        viewport_h: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (geom_key, prev_layout, canvas_geom) =
            self.compute_or_reuse_canvas_geometry(eff_zoom, viewport_w);
        let paper_bg = self.appearance.paper_color();
        let render_scale = (eff_zoom * CSS_PER_PT * dpr).clamp(0.4, 4.0);
        let frame = self.sync_canvas_scroll_and_preload(
            geom_key,
            prev_layout,
            &canvas_geom,
            render_scale,
            viewport_w,
            viewport_h,
            cx,
        );

        let rows = &canvas_geom.rows;
        let row_tops = &canvas_geom.row_tops;
        let page_layout = &canvas_geom.page_layout;
        let horizontal = frame.horizontal;

        // Search highlights show only while a Find field is in view.
        let shown_find_matches: &[SearchMatch] = if self.find_highlights_shown() {
            &self.find_matches
        } else {
            &[]
        };
        let overlay_index = PageOverlayIndex::build(&self.annotations, shown_find_matches);

        let mut canvas = self.build_pdf_canvas_scroller(theme, eff_zoom, horizontal, cx);

        let active_tool = self.active_tool;
        let drawing_tool_active = matches!(
            active_tool,
            Some(AnnotationTool::Ink | AnnotationTool::Area | AnnotationTool::Eraser)
        );
        let palette = OverlayPalette::for_theme(theme);
        let spread_border = with_alpha(theme.border, 0.75);
        let active_pop_key = self.popover_key.clone();
        let selected_ann_id = self.selected_annotation_id.clone();
        let read_aloud_marks = self.read_aloud_marks(cx).unwrap_or_default();
        let win_scale_factor = window.scale_factor();
        let scroll_x = (-f32::from(self.canvas_scroll.offset().x)).max(0.0);
        let mut desired_tiles: Vec<crate::tile_cache::TileKey> = Vec::new();
        let mut any_tile_missing = false;

        for (row_idx, row) in rows.iter().enumerate() {
            let mut row_div = div()
                .id(SharedString::from(format!("reader-row-{row_idx}")))
                .when(!horizontal, |d| d.flex_row())
                .when(horizontal, |d| d.flex_col())
                .items_center()
                .justify_center()
                .gap(px(SPREAD_GAP));

            for &disp_idx in row {
                let page_idx = self.raw_page_index(disp_idx);
                let rot = self.effective_page_rotation(page_idx);
                let (pw, ph) = self
                    .doc
                    .as_ref()
                    .map(|d| d.rotated_dims(page_idx, rot))
                    .unwrap_or((612.0, 792.0));
                let disp_w = (pw * CSS_PER_PT * eff_zoom).round().max(120.0);
                let disp_h = (ph * CSS_PER_PT * eff_zoom).round().max(160.0);

                if !frame.mounted_window.is_page_mounted(row_idx, page_idx) {
                    let placeholder = div()
                        .id(SharedString::from(format!("reader-page-{page_idx}")))
                        .flex_none()
                        .w(px(disp_w))
                        .h(px(disp_h))
                        .rounded(px(theme.radius_sm))
                        .bg(paper_bg)
                        .border_1()
                        .border_color(spread_border);
                    row_div = row_div.child(placeholder);
                    continue;
                }

                let sheet = self.render_page_sheet(
                    &PageSheetParams {
                        disp_idx,
                        page_idx,
                        rot,
                        pw,
                        ph,
                        disp_w,
                        disp_h,
                        paper_bg,
                        spread_border,
                        eff_zoom,
                        render_scale,
                        win_scale_factor,
                        horizontal,
                        scroll_main: frame.scroll_main,
                        scroll_x,
                        scroll_y: frame.scroll_y,
                        viewport_w,
                        viewport_h,
                        viewport_main: frame.viewport_main,
                        row_top: row_tops.get(row_idx).copied().unwrap_or(0.0),
                        active_tool,
                        drawing_tool_active,
                        palette,
                        active_pop_key: active_pop_key.as_deref(),
                        selected_ann_id: selected_ann_id.as_deref(),
                        read_aloud_marks: &read_aloud_marks,
                        overlay_index: &overlay_index,
                    },
                    theme,
                    &mut desired_tiles,
                    &mut any_tile_missing,
                    cx,
                );
                row_div = row_div.child(sheet);
            }

            canvas = canvas.child(row_div);
        }

        if !desired_tiles.is_empty() || self.tile_cache.stats().queued > 0 {
            self.tile_cache.set_desired(desired_tiles);
            if any_tile_missing {
                self.ensure_tile_progress_pump(cx);
            }
        }

        // Subtle demo status footer when showing the built-in synthetic PDF
        if self.doc.as_ref().is_some_and(|d| d.is_demo) {
            canvas = canvas.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.border_soft)
                    .child(icon("info", 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSampleDocBanner)),
                    ),
            );
        }

        let inline_sb = self.sidebar_open && viewport_w >= 760.0;
        let est_pane_w = (viewport_w - if inline_sb { SIDEBAR_WIDTH } else { 0.0 }).max(240.0);
        let est_pane_h = (viewport_h - 84.0).max(280.0);
        let pane_b_opt = *self.pane_bounds.borrow();
        let pane_w = pane_b_opt
            .map(|b| f32::from(b.size.width).max(240.0))
            .unwrap_or(est_pane_w);
        let pane_h = pane_b_opt
            .map(|b| f32::from(b.size.height).max(240.0))
            .unwrap_or(est_pane_h);

        let link_card_layout =
            self.prepare_internal_link_card(eff_zoom, pane_w, pane_h, render_scale, cx);

        let total_raw_pages = self.doc.as_deref().map_or(0, PdfDocumentData::page_count);
        let anchor_to_pane =
            |raw_page: usize, raw_rect: NormalizedRect| -> Option<(NormalizedRect, f32, f32)> {
                if raw_page >= total_raw_pages {
                    return None;
                }
                let safe_rect = sanitize_overlay_rect(raw_rect)?;
                let (row_top, disp_w, disp_h) = page_layout.get(&raw_page).copied()?;
                let rot = self.effective_page_rotation(raw_page);
                let r = safe_rect.rotate(rot);

                let page_left_in_pane =
                    match (self.page_bounds.borrow().get(&raw_page).copied(), pane_b_opt) {
                        (Some(pb), Some(paneb)) => f32::from(pb.left()) - f32::from(paneb.left()),
                        _ => ((pane_w - disp_w) * 0.5).max(8.0),
                    };
                let page_top_in_pane = if horizontal {
                    match (self.page_bounds.borrow().get(&raw_page).copied(), pane_b_opt) {
                        (Some(pb), Some(paneb)) => f32::from(pb.top()) - f32::from(paneb.top()),
                        _ => CANVAS_PAD_Y,
                    }
                } else {
                    row_top - frame.scroll_y
                };

                let ax = page_left_in_pane + r.x * disp_w;
                let ay = page_top_in_pane + r.y * disp_h;
                let aw = (r.w * disp_w).max(12.0);
                let ah = (r.h * disp_h).max(12.0);
                if !ax.is_finite() || !ay.is_finite() || !aw.is_finite() || !ah.is_finite() {
                    return None;
                }
                if ay + ah < -8.0 || ay > pane_h + 8.0 {
                    return None;
                }
                let norm_in_pane = NormalizedRect {
                    x: (ax / pane_w).clamp(0.0, 1.0),
                    y: (ay / pane_h).clamp(0.0, 1.0),
                    w: (aw / pane_w).clamp(0.0, 1.0),
                    h: (ah / pane_h).clamp(0.0, 1.0),
                };
                Some((norm_in_pane, ay, ah))
            };

        let selection_anchor = self.selection.as_ref().and_then(|sel| {
            if sel.dragging || (sel.rects.is_empty() && !sel.is_note_pin) {
                return None;
            }
            anchor_to_pane(sel.page_index, selection_anchor_rect(sel))
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_plugin_popup_views(selection_anchor.is_some(), pane_w, cx);
        let floating_bar = selection_anchor.and_then(|(norm_in_pane, anchor_y_px, anchor_h_px)| {
            self.render_floating_annotation_bar(
                theme,
                norm_in_pane,
                anchor_y_px,
                anchor_h_px,
                pane_w,
                pane_h,
                cx,
            )
        });

        let citation_popover = self.render_anchored_citation_popover(
            &anchor_to_pane,
            link_card_layout,
            render_scale,
            pane_w,
            pane_h,
            theme,
            cx,
        );
        if citation_popover.is_none() {
            *self.popover_bounds.borrow_mut() = None;
        }

        let annotation_popup_el = self.render_anchored_annotation_popup(
            &anchor_to_pane,
            pane_w,
            pane_h,
            theme,
            cx,
        );

        let page_ops_dropdown = self.render_page_ops_dropdown(pane_w, theme, cx);

        let elastic_on = self.state.read(cx).elastic_scrolling && !horizontal;
        let pdf_stretch = self.pdf_elastic.frame(elastic_on, window, cx);
        let canvas_viewport: AnyElement = if horizontal {
            canvas.into_any_element()
        } else {
            let edge_handle = self.canvas_scroll.clone();
            elastic_viewport(
                &self.pdf_elastic,
                pdf_stretch,
                move || ScrollEdges::of_handle(&edge_handle),
                canvas,
            )
            .h_full()
            .min_w_0()
            .bg(theme.muted)
            .into_any_element()
        };

        let scroll_entity = cx.entity();
        let mut wrapper = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(zoom_wheel_layer(cx.entity().downgrade(), eff_zoom))
            .child(canvas_viewport)
            .child(crate::scrollbar::reader_scrollbar_with_on_scroll(
                &self.canvas_scroll,
                if horizontal {
                    gpui::Axis::Horizontal
                } else {
                    gpui::Axis::Vertical
                },
                theme.foreground,
                move |_, cx| {
                    scroll_entity.update(cx, |this, cx| this.note_scroll_activity(cx));
                },
            ))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(PaneBoundsTracker {
                        slot: Rc::clone(&self.pane_bounds),
                    }),
            );
        if let Some(bar) = floating_bar {
            wrapper = wrapper.child(bar);
        }
        if let Some(pop) = citation_popover {
            wrapper = wrapper.child(pop);
        }
        if let Some(pills) = self.render_nav_history_pills(theme, cx) {
            wrapper = wrapper.child(pills);
        }
        if let Some(ann_pop) = annotation_popup_el {
            wrapper = wrapper.child(ann_pop);
        }
        if let Some(ops) = page_ops_dropdown {
            wrapper = wrapper.child(ops);
        }
        wrapper
    }

    fn compute_or_reuse_canvas_geometry(
        &mut self,
        eff_zoom: f32,
        viewport_w: f32,
    ) -> (
        crate::controls::CanvasGeometryKey,
        Option<(
            crate::controls::CanvasGeometryKey,
            Rc<crate::controls::CachedCanvasGeometry>,
        )>,
        Rc<crate::controls::CachedCanvasGeometry>,
    ) {
        let page_count = self.page_count();
        let canvas_params = crate::controls::CanvasLayoutParams {
            spread_mode: self.spread_mode,
            scroll_mode: self.scroll_mode,
            zoom: eff_zoom,
            view_w: viewport_w,
            spacing: crate::controls::CanvasSpacing::READER_DEFAULT,
        };
        let page_order = &self.page_order;
        let page_rotations = &self.page_rotations;
        let base_rotation = self.rotation;
        let doc_ref = self.doc.as_ref();
        let raw_page_fn = |disp_idx: usize| page_order.get(disp_idx).copied().unwrap_or(disp_idx);
        let page_rot_fn =
            |raw_p: usize| (base_rotation + page_rotations.get(&raw_p).copied().unwrap_or(0)) % 360;
        let rot_dims_fn = |raw_p: usize, rot: u16| {
            doc_ref
                .map(|d| d.rotated_dims(raw_p, rot))
                .unwrap_or((612.0, 792.0))
        };
        let geom_key = crate::controls::CanvasGeometryKey::compute(
            page_count,
            canvas_params,
            raw_page_fn,
            page_rot_fn,
            rot_dims_fn,
        );
        // The layout the current scroll offset was measured against, before this render's.
        let prev_layout = self.pdf_layout_rc.clone();
        let canvas_geom = if let Some((k, rc)) = self.pdf_layout_rc.as_ref()
            && *k == geom_key
        {
            Rc::clone(rc)
        } else {
            let computed = self
                .pdf_layout_cache
                .get_or_compute_with_key(
                    geom_key,
                    canvas_params,
                    raw_page_fn,
                    page_rot_fn,
                    rot_dims_fn,
                )
                .clone();
            let rc = Rc::new(computed);
            self.pdf_layout_rc = Some((geom_key, Rc::clone(&rc)));
            rc
        };
        (geom_key, prev_layout, canvas_geom)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Splits render_pdf_canvas into focused stage helpers without behavior changes"
    )]
    fn sync_canvas_scroll_and_preload(
        &mut self,
        geom_key: crate::controls::CanvasGeometryKey,
        prev_layout: Option<(
            crate::controls::CanvasGeometryKey,
            Rc<crate::controls::CachedCanvasGeometry>,
        )>,
        canvas_geom: &crate::controls::CachedCanvasGeometry,
        render_scale: f32,
        viewport_w: f32,
        viewport_h: f32,
        cx: &mut Context<Self>,
    ) -> CanvasFrameState {
        let rows = &canvas_geom.rows;
        let row_tops = &canvas_geom.row_tops;
        let row_heights = &canvas_geom.row_heights;
        let page_layout = &canvas_geom.page_layout;

        let scale_x100 = (render_scale * 100.0).round().max(10.0) as u32;
        if self.last_canvas_appearance != self.appearance
            || self.last_canvas_rotation != self.rotation
        {
            self.clear_page_bitmaps_for_visual_change();
            self.last_canvas_appearance = self.appearance;
            self.last_canvas_rotation = self.rotation;
            self.last_canvas_scale_x100 = Some(scale_x100);
        } else if self
            .last_canvas_scale_x100
            .is_some_and(|prev| prev != scale_x100)
        {
            self.demote_rendered_pages_to_stale();
            self.last_canvas_scale_x100 = Some(scale_x100);
        } else if self.last_canvas_scale_x100.is_none() {
            self.last_canvas_scale_x100 = Some(scale_x100);
        }

        let horizontal = self.scroll_mode.is_horizontal();
        let zoom_focus = self.zoom_focus.take();
        let zoom_anchor_scroll = match prev_layout.as_ref() {
            Some((prev_key, prev_geom))
                if self.pending_scroll_target.is_none()
                    && prev_key.same_pages_rescaled(&geom_key) =>
            {
                let bounds = self.canvas_scroll.bounds();
                let offset = self.canvas_scroll.offset();
                let (old_scroll, laid_out_main, origin_main, focus_main) = if horizontal {
                    (
                        -f32::from(offset.x),
                        f32::from(bounds.size.width),
                        f32::from(bounds.origin.x),
                        zoom_focus.map(|p| f32::from(p.x)),
                    )
                } else {
                    (
                        -f32::from(offset.y),
                        f32::from(bounds.size.height),
                        f32::from(bounds.origin.y),
                        zoom_focus.map(|p| f32::from(p.y)),
                    )
                };
                let viewport_main = if laid_out_main > 1.0 {
                    laid_out_main
                } else if horizontal {
                    viewport_w
                } else {
                    viewport_h
                };
                let anchor_offset = focus_main
                    .map(|f| (f - origin_main).clamp(0.0, viewport_main))
                    .unwrap_or(viewport_main / 2.0);
                prev_geom
                    .anchor_at(old_scroll.max(0.0) + anchor_offset)
                    .and_then(|anchor| {
                        canvas_geom.scroll_for_anchor(anchor, anchor_offset, viewport_main)
                    })
            }
            _ => None,
        };

        // Apply pending programmatic jump-to-page / search-match scroll (supports vertical fraction).
        if let Some((target_disp_page, y_frac)) = self.pending_scroll_target.take() {
            self.pdf_elastic.reset();
            if let Some(row_idx) = canvas_geom.row_of_display_page(target_disp_page) {
                let raw_p = self.raw_page_index(target_disp_page);
                let page_h = page_layout
                    .get(&raw_p)
                    .map(|(_, _, h)| *h)
                    .unwrap_or(row_heights[row_idx]);
                let target_main = if horizontal {
                    row_tops[row_idx] - CANVAS_PAD_X
                } else {
                    pdf_scroll_offset_for_destination(
                        row_tops[row_idx],
                        page_h,
                        Some(y_frac),
                        CANVAS_PAD_Y,
                    )
                };
                self.canvas_scroll.set_offset(if horizontal {
                    point(px(-target_main), px(0.))
                } else {
                    point(px(0.), px(-target_main))
                });
                self.last_scroll_y = target_main;
            }
        } else if let Some(target_main) = zoom_anchor_scroll {
            self.pdf_elastic.reset();
            self.canvas_scroll.set_offset(if horizontal {
                point(px(-target_main), px(0.))
            } else {
                point(px(0.), px(-target_main))
            });
            self.last_scroll_y = target_main;
            if self.zoom_mode == ZoomMode::Custom {
                self.sync_current_page_to_scroll(canvas_geom, target_main);
            }
        } else {
            let scroll_main = if horizontal {
                (-f32::from(self.canvas_scroll.offset().x)).max(0.0)
            } else {
                (-f32::from(self.canvas_scroll.offset().y)).max(0.0)
            };
            if (scroll_main - self.last_scroll_y).abs() > 4.0 {
                self.last_scroll_y = scroll_main;
                self.sync_current_page_to_scroll(canvas_geom, scroll_main);
            }
        }

        let scroll_main = if horizontal {
            (-f32::from(self.canvas_scroll.offset().x)).max(0.0)
        } else {
            (-f32::from(self.canvas_scroll.offset().y)).max(0.0)
        };
        let viewport_main = if horizontal { viewport_w } else { viewport_h };
        let scroll_y = (-f32::from(self.canvas_scroll.offset().y)).max(0.0);
        let strict_lo = scroll_main;
        let strict_hi = scroll_main + viewport_main;
        let mut visible_disp_pages: Vec<usize> = Vec::new();
        for (row_idx, row) in rows.iter().enumerate() {
            let top = row_tops[row_idx];
            let bot = top + row_heights[row_idx];
            if bot >= strict_lo && top <= strict_hi {
                for &disp_idx in row {
                    visible_disp_pages.push(disp_idx);
                }
            }
        }
        if visible_disp_pages.is_empty() && self.page_count() > 0 {
            visible_disp_pages.push(self.current_page.min(self.page_count() - 1));
        }
        let next_window = if visible_disp_pages.is_empty() {
            let cur = self.raw_page_index(self.current_page);
            (cur, cur)
        } else {
            let mut min_raw = usize::MAX;
            let mut max_raw = 0usize;
            for &disp_idx in &visible_disp_pages {
                let raw = self.raw_page_index(disp_idx);
                min_raw = min_raw.min(raw);
                max_raw = max_raw.max(raw);
            }
            (min_raw, max_raw)
        };
        if self.visible_page_range != next_window {
            self.visible_page_range = next_window;
            self.trim_page_cache();
        }
        let prioritized =
            prioritized_preload_pages(&visible_disp_pages, self.page_count(), |d| {
                self.raw_page_index(d)
            });
        self.schedule_visible_renders(&prioritized, render_scale, cx);

        let mut pinned_pages: HashSet<usize> = HashSet::new();
        if let Some(sel) = self.selection.as_ref() {
            pinned_pages.insert(sel.page_index);
        }
        if let Some(draft) = self.ink_draft.as_ref() {
            pinned_pages.insert(draft.page_index);
        }
        if let Some(draft) = self.area_draft.as_ref() {
            pinned_pages.insert(draft.page_index);
        }
        if let Some(pop) = self.active_popover.as_ref() {
            pinned_pages.insert(pop.anchor_info().0);
        }
        if let Some(sel_id) = self.selected_annotation_id.as_deref() {
            if let Some(ann) = self.annotations.iter().find(|a| a.id == sel_id) {
                pinned_pages.insert(ann.page_index);
            }
        }
        pinned_pages.extend(self.jump_highlight.iter().map(|(page, _)| *page));
        let mounted_window = pdf_virtualize::compute_mounted_rows(
            row_tops,
            row_heights,
            scroll_main,
            viewport_main,
            1,
            pinned_pages,
        );
        let mut mounted_raw_pages: HashSet<usize> = mounted_window.pinned_pages.clone();
        if let Some(mounted_rows) = rows.get(mounted_window.first_row..mounted_window.last_row_excl)
        {
            for row in mounted_rows {
                for &disp_idx in row {
                    mounted_raw_pages.insert(self.raw_page_index(disp_idx));
                }
            }
        }
        self.page_bounds
            .borrow_mut()
            .retain(|raw_page, _| mounted_raw_pages.contains(raw_page));

        CanvasFrameState {
            horizontal,
            scroll_main,
            scroll_y,
            viewport_main,
            mounted_window,
        }
    }

    fn build_pdf_canvas_scroller(
        &self,
        theme: &ThemeTokens,
        eff_zoom: f32,
        horizontal: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id("reader-pdf-canvas")
            .flex()
            .when(!horizontal, |d| d.flex_col())
            .when(horizontal, |d| d.flex_row())
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme.muted)
            .when(horizontal, |d| d.overflow_x_scroll())
            .when(!horizontal, |d| d.overflow_y_scroll())
            .track_scroll(&self.canvas_scroll)
            .items_center()
            .py(px(CANVAS_PAD_Y))
            .px(px(CANVAS_PAD_X))
            .gap(px(PAGE_GAP))
            .on_scroll(cx.listener(move |this, ev: &gpui::ScrollEvent, _, cx| {
                this.note_scroll_activity(cx);
                // Ctrl/Cmd + wheel is zoom, taken by `zoom_wheel_layer` before the canvas
                // scrolls. This is a fallback for a step that layer did not see.
                if (ev.modifiers.control || ev.modifiers.platform)
                    && let Some(factor) = wheel_zoom_factor_for(&ev.delta)
                {
                    this.zoom_around(ev.position);
                    this.zoom_by(factor, eff_zoom, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.focus_reader(window, cx);
                    if this.active_popover.is_some() {
                        this.close_popover(cx);
                    }
                    // A click on the page folds the list of matches away (Find stays open).
                    if this.find_ui.results_open && this.find_open {
                        this.find_ui.results_open = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.update_drag_selection(ev.position, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.finish_drag_selection(ev.position, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.finish_drag_selection(ev.position, cx);
                }),
            )
    }

    fn render_page_sheet(
        &self,
        p: &PageSheetParams<'_>,
        theme: &ThemeTokens,
        desired_tiles: &mut Vec<crate::tile_cache::TileKey>,
        any_tile_missing: &mut bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let page_idx = p.page_idx;
        let bitmap = self
            .cached_page(page_idx, p.render_scale)
            .or_else(|| self.cached_thumbnail_for_raw_page(page_idx));

        // The text cursor only where a drag marks text.
        let sheet_cursor = match p.active_tool {
            Some(AnnotationTool::Note) => CursorStyle::PointingHand,
            Some(AnnotationTool::Ink | AnnotationTool::Eraser) => CursorStyle::Arrow,
            Some(AnnotationTool::Area) => CursorStyle::Crosshair,
            Some(AnnotationTool::Highlight | AnnotationTool::Underline) | None => {
                CursorStyle::IBeam
            }
        };

        let mut sheet = div()
            .id(SharedString::from(format!("reader-page-{page_idx}")))
            .relative()
            .flex_none()
            .w(px(p.disp_w))
            .h(px(p.disp_h))
            .rounded(px(theme.radius_sm))
            .overflow_hidden()
            .bg(p.paper_bg)
            .border_1()
            .border_color(p.spread_border)
            .shadow(theme.raised_shadow())
            .cursor(sheet_cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.on_page_mouse_down(page_idx, ev, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.update_drag_selection(ev.position, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.finish_drag_selection(ev.position, cx);
                }),
            );

        if let Some(render_img) = bitmap {
            sheet = sheet.child(
                img(render_img)
                    .w(px(p.disp_w))
                    .h(px(p.disp_h))
                    .object_fit(ObjectFit::Fill),
            );
        } else {
            sheet = sheet.child(
                div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(self.appearance.reading_muted_color())
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderRenderingPage,
                    &[("page", zn_i18n::Arg::Int((p.disp_idx + 1) as i64))],
                )),
                    ),
            );
        }

        if let Some(tile_layer) =
            self.render_page_tile_layer(p, desired_tiles, any_tile_missing)
        {
            sheet = sheet.child(tile_layer);
        }

        // Invisible full-page tracker to capture exact window bounds for mouse selection
        sheet = sheet.child(
            div()
                .absolute()
                .inset_0()
                .child(PageBoundsTracker {
                    page_index: page_idx,
                    bounds_map: Rc::clone(&self.page_bounds),
                }),
        );

        sheet = self.append_page_annotations_layer(sheet, p, theme, cx);
        sheet = self.append_page_intel_overlays(sheet, p, theme, cx);
        sheet = self.append_page_selection_and_search_overlays(sheet, p, theme);
        sheet
    }

    fn render_page_tile_layer(
        &self,
        p: &PageSheetParams<'_>,
        desired_tiles: &mut Vec<crate::tile_cache::TileKey>,
        any_tile_missing: &mut bool,
    ) -> Option<Div> {
        if self.tile_doc_id == 0
            || !crate::pdf_virtualize_tiles::should_use_tiled_rendering(p.pw, p.ph, p.render_scale)
        {
            return None;
        }
        let (vis_x, vis_y, vis_w, vis_h) = if p.horizontal {
            let vx0 = (p.scroll_main - p.row_top).clamp(0.0, p.disp_w);
            let vx1 = (p.scroll_main + p.viewport_main - p.row_top).clamp(vx0, p.disp_w);
            let vy0 = (p.scroll_y - CANVAS_PAD_Y).max(0.0).clamp(0.0, p.disp_h);
            let vy1 = (vy0 + p.viewport_h).clamp(vy0, p.disp_h);
            (vx0, vy0, (vx1 - vx0).max(1.0), (vy1 - vy0).max(1.0))
        } else {
            let vy0 = (p.scroll_main - p.row_top).clamp(0.0, p.disp_h);
            let vy1 = (p.scroll_main + p.viewport_main - p.row_top).clamp(vy0, p.disp_h);
            let page_left_pad = ((p.viewport_w - p.disp_w) * 0.5).max(CANVAS_PAD_X);
            let vx0 = (p.scroll_x - page_left_pad).clamp(0.0, p.disp_w);
            let vx1 = (vx0 + p.viewport_w).clamp(vx0, p.disp_w);
            (vx0, vy0, (vx1 - vx0).max(1.0), (vy1 - vy0).max(1.0))
        };
        let (grid, tile_specs) = crate::pdf_virtualize_tiles::compute_visible_page_tiles(
            p.pw,
            p.ph,
            p.eff_zoom * CSS_PER_PT,
            p.win_scale_factor,
            [vis_x, vis_y, vis_w, vis_h],
            1,
        );
        let app_tag = self.appearance.to_tile_tag();
        let mut tile_layer = div().absolute().inset_0().overflow_hidden();
        let mut has_exact_tile = false;
        for spec in tile_specs {
            let tkey = crate::tile_cache::TileKey {
                doc_id: self.tile_doc_id,
                page_index: p.page_idx as u32,
                scale_q: grid.scale_q,
                rotation: p.rot,
                appearance: app_tag,
                kind: crate::tile_cache::TileKind::Tile {
                    col: spec.col,
                    row: spec.row,
                },
            };
            match self.tile_cache.lookup(tkey) {
                crate::tile_cache::TileLookup::Exact(cached) if !cached.provisional => {
                    if spec.primary {
                        has_exact_tile = true;
                        match &cached.paint {
                            crate::tile_cache::CachedTilePaint::Solid { color, .. } => {
                                tile_layer = tile_layer.child(
                                    div()
                                        .absolute()
                                        .left(px(spec.x_pt))
                                        .top(px(spec.y_pt))
                                        .w(px(spec.w_pt))
                                        .h(px(spec.h_pt))
                                        .bg(*color),
                                );
                            }
                            crate::tile_cache::CachedTilePaint::Image(timg) => {
                                tile_layer = tile_layer.child(
                                    img(Arc::clone(timg))
                                        .absolute()
                                        .left(px(spec.x_pt))
                                        .top(px(spec.y_pt))
                                        .w(px(spec.w_pt))
                                        .h(px(spec.h_pt))
                                        .object_fit(ObjectFit::Fill),
                                );
                            }
                        }
                    }
                }
                _ => {
                    *any_tile_missing = true;
                    desired_tiles.push(tkey);
                }
            }
        }
        has_exact_tile.then_some(tile_layer)
    }

    fn append_page_annotations_layer(
        &self,
        mut sheet: gpui::Stateful<Div>,
        p: &PageSheetParams<'_>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let page_idx = p.page_idx;
        let rot = p.rot;
        let disp_w = p.disp_w;
        let disp_h = p.disp_h;
        let page_ann_indices = p
            .overlay_index
            .annotations_by_page
            .get(&page_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Vector Ink strokes (saved annotations + live InkDraft) on this page
        let mut page_ink_strokes: Vec<(Vec<(f32, f32)>, Hsla, f32)> = Vec::new();
        for &ann_idx in page_ann_indices {
            let Some(ann) = self.annotations.get(ann_idx) else {
                continue;
            };
            if ann.annotation_type == "ink" {
                let col = parse_hex_color(&ann.color).unwrap_or(theme.primary);
                for path in &ann.ink_paths {
                    page_ink_strokes.push((path.clone(), col, 2.5));
                }
            }
        }
        if let Some(draft) = self.ink_draft.as_ref().filter(|d| d.page_index == page_idx) {
            let col = parse_hex_color(&draft.color).unwrap_or(theme.primary);
            page_ink_strokes.push((draft.points.clone(), col, draft.width));
        }
        if !page_ink_strokes.is_empty() {
            sheet = sheet.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(render_ink_canvas(page_ink_strokes, disp_w, disp_h, rot)),
            );
        }

        // Annotation overlays on this page (clickable to open per-annotation floating popup)
        for (a_idx, &ann_idx) in page_ann_indices.iter().enumerate() {
            let Some(ann) = self.annotations.get(ann_idx) else {
                continue;
            };
            let base_col = parse_hex_color(&ann.color).unwrap_or(theme.amber);
            let is_selected = p.selected_ann_id == Some(ann.id.as_str());
            let rects_to_draw = overlay_rects_for_annotation(ann);

            for (r_idx, raw_rect) in rects_to_draw.iter().enumerate() {
                let r = raw_rect.rotate(rot);
                let lx = (r.x * disp_w).clamp(0.0, disp_w);
                let ty = (r.y * disp_h).clamp(0.0, disp_h);
                let rw = (r.w * disp_w).max(6.0);
                let rh = (r.h * disp_h).max(6.0);
                let click_ann_id = ann.id.clone();

                let mut el = match ann.annotation_type.as_str() {
                    "underline" => div()
                        .id(SharedString::from(format!(
                            "reader-ann-ov-{page_idx}-{a_idx}-{r_idx}"
                        )))
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .w(px(rw))
                        .h(px(rh))
                        .border_b_2()
                        .border_color(with_alpha(base_col, 0.92))
                        .when(is_selected, |d| d.bg(with_alpha(base_col, 0.18))),
                    "note" => div()
                        .id(SharedString::from(format!(
                            "reader-ann-ov-{page_idx}-{a_idx}-{r_idx}"
                        )))
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .flex()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_sm))
                        .bg(base_col)
                        .shadow(theme.sm_shadow())
                        .when(is_selected, |d| d.border_2().border_color(theme.foreground))
                        .child(icon("sticky-note", 12., gpui::rgb(0xFFFFFF).into())),
                    "image" | "area" => div()
                        .id(SharedString::from(format!(
                            "reader-ann-ov-{page_idx}-{a_idx}-{r_idx}"
                        )))
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .w(px(rw))
                        .h(px(rh))
                        .rounded(px(theme.radius_sm))
                        .border_2()
                        .border_color(if is_selected { theme.primary } else { base_col })
                        .bg(with_alpha(base_col, if is_selected { 0.22 } else { 0.14 })),
                    "ink" => div()
                        .id(SharedString::from(format!(
                            "reader-ann-ov-{page_idx}-{a_idx}-{r_idx}"
                        )))
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .w(px(rw.max(18.0)))
                        .h(px(rh.max(18.0)))
                        .rounded(px(theme.radius_sm))
                        .when(is_selected, |d| {
                            d.border_1()
                                .border_color(theme.primary)
                                .bg(with_alpha(theme.primary, 0.08))
                        }),
                    _ => div()
                        .id(SharedString::from(format!(
                            "reader-ann-ov-{page_idx}-{a_idx}-{r_idx}"
                        )))
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .w(px(rw))
                        .h(px(rh))
                        .rounded(px(theme.radius_sm))
                        .bg(with_alpha(base_col, if is_selected { 0.44 } else { 0.32 }))
                        .when(is_selected, |d| {
                            d.border_1().border_color(theme.foreground)
                        }),
                };

                if !p.drawing_tool_active {
                    el = el
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let is_open = this.selected_annotation_id.as_deref()
                                == Some(click_ann_id.as_str());
                            this.select_annotation((!is_open).then(|| click_ann_id.clone()), cx);
                        }));
                }

                sheet = sheet.child(el);
            }
        }

        // Active Area crop drag draft
        if let Some(draft) = self.area_draft.as_ref().filter(|d| d.page_index == page_idx) {
            let r = draft.normalized_rect().rotate(rot);
            let col = parse_hex_color(&draft.color).unwrap_or(theme.primary);
            sheet = sheet.child(
                div()
                    .absolute()
                    .left(px(r.x * disp_w))
                    .top(px(r.y * disp_h))
                    .w(px((r.w * disp_w).max(4.0)))
                    .h(px((r.h * disp_h).max(4.0)))
                    .rounded(px(theme.radius_sm))
                    .border_2()
                    .border_color(col)
                    .bg(with_alpha(col, 0.16)),
            );
        }

        // Brief highlight on the place just jumped to: one box, or one strip per text line.
        let strips = self.jump_highlight.len() > 1;
        for (_, hl_rect) in self.jump_highlight.iter().filter(|(pg, _)| *pg == page_idx) {
            let r = hl_rect.rotate(rot);
            let mut mark = div()
                .absolute()
                .left(px((r.x * disp_w - 3.0).max(0.0)))
                .top(px((r.y * disp_h - 2.0).max(0.0)))
                .w(px((r.w * disp_w + 6.0).max(16.0)))
                .h(px((r.h * disp_h + 4.0).max(12.0)))
                .rounded(px(theme.radius_sm))
                .bg(with_alpha(theme.amber, 0.28));
            if !strips {
                mark = mark.border_1().border_color(with_alpha(theme.amber, 0.95));
            }
            sheet = sheet.child(mark);
        }

        sheet
    }

    fn append_page_intel_overlays(
        &self,
        mut sheet: gpui::Stateful<Div>,
        p: &PageSheetParams<'_>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        // Links and citations would take the strokes that start on them.
        if p.drawing_tool_active {
            return sheet;
        }
        let page_idx = p.page_idx;
        let rot = p.rot;
        let disp_w = p.disp_w;
        let disp_h = p.disp_h;
        let pal = p.palette;
        let render_scale = p.render_scale;

        // Clickable & hoverable inline citations
        for (c_idx, hit) in self.doc_intel.citations_on_page(page_idx).iter().enumerate() {
            let r = hit.rect.rotate(rot);
            let raw_text = hit.raw_text.clone();
            let ref_indices = hit.ref_indices.clone();
            let anchor_rect = hit.rect;
            let key = format!("cite:{page_idx}:{c_idx}");
            let is_active = p.active_pop_key == Some(key.as_str());
            let hover_key = key.clone();
            let hover_raw = raw_text.clone();
            let hover_refs = ref_indices.clone();

            sheet = sheet.child(
                div()
                    .id(SharedString::from(format!("reader-cite-{page_idx}-{c_idx}")))
                    .absolute()
                    .left(px((r.x * disp_w - 1.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.0).max(0.0)))
                    .w(px((r.w * disp_w + 2.0).max(12.0)))
                    .h(px((r.h * disp_h + 2.0).max(12.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(if is_active {
                        pal.cite_hover_bg
                    } else {
                        pal.cite_rest_bg
                    })
                    .border_b_1()
                    .border_color(pal.cite_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.cite_hover_bg))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.schedule_hover_popover(
                                hover_key.clone(),
                                ActiveReaderPopover::Citation {
                                    page_index: page_idx,
                                    anchor_rect,
                                    raw_text: hover_raw.clone(),
                                    ref_indices: hover_refs.clone(),
                                },
                                None,
                                cx,
                            );
                        } else {
                            this.cancel_pending_hover();
                            this.popover_hit_hovered = false;
                            this.schedule_unpinned_popover_hide(cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.pin_popover(
                            key.clone(),
                            ActiveReaderPopover::Citation {
                                page_index: page_idx,
                                anchor_rect,
                                raw_text: raw_text.clone(),
                                ref_indices: ref_indices.clone(),
                            },
                            cx,
                        );
                    })),
            );
        }

        // Clickable & hoverable Figure / Table mentions
        for (m_idx, hit) in self.doc_intel.mentions_on_page(page_idx).iter().enumerate() {
            let r = hit.rect.rotate(rot);
            let label = hit.label.clone();
            let kind = hit.kind.clone();
            let number = hit.number;
            let anchor_rect = hit.rect;
            let key = format!("fig:{page_idx}:{m_idx}");
            let is_active = p.active_pop_key == Some(key.as_str());
            let hover_key = key.clone();
            let hover_label = label.clone();
            let hover_kind = kind.clone();

            sheet = sheet.child(
                div()
                    .id(SharedString::from(format!("reader-mention-{page_idx}-{m_idx}")))
                    .absolute()
                    .left(px((r.x * disp_w - 1.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.0).max(0.0)))
                    .w(px((r.w * disp_w + 2.0).max(16.0)))
                    .h(px((r.h * disp_h + 2.0).max(12.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(if is_active {
                        pal.fig_hover_bg
                    } else {
                        pal.fig_rest_bg
                    })
                    .border_b_1()
                    .border_color(pal.fig_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.fig_hover_bg))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            let matched = this
                                .doc_analysis
                                .figures
                                .iter()
                                .find(|f| f.kind == hover_kind && f.number == number);
                            let (caption, target_page) = matched
                                .map(|f| (f.caption.clone(), f.page_index))
                                .unwrap_or_else(|| {
                                    (
                                        zn_ui_theme::tr_args(
                                            zn_i18n::MsgId::ReaderInDocument,
                                            &[("label", hover_label.as_str())],
                                        )
                                        .to_string(),
                                        page_idx,
                                    )
                                });
                            this.schedule_hover_popover(
                                hover_key.clone(),
                                ActiveReaderPopover::FigureMention {
                                    page_index: page_idx,
                                    anchor_rect,
                                    label: hover_label.clone(),
                                    caption,
                                    target_page,
                                },
                                None,
                                cx,
                            );
                        } else {
                            this.cancel_pending_hover();
                            this.popover_hit_hovered = false;
                            this.schedule_unpinned_popover_hide(cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let matched = this
                            .doc_analysis
                            .figures
                            .iter()
                            .find(|f| f.kind == kind && f.number == number);
                        let (caption, target_page) = matched
                            .map(|f| (f.caption.clone(), f.page_index))
                            .unwrap_or_else(|| {
                                (
                                    zn_ui_theme::tr_args(
                                        zn_i18n::MsgId::ReaderInDocument,
                                        &[("label", label.as_str())],
                                    )
                                    .to_string(),
                                    page_idx,
                                )
                            });
                        this.pin_popover(
                            key.clone(),
                            ActiveReaderPopover::FigureMention {
                                page_index: page_idx,
                                anchor_rect,
                                label: label.clone(),
                                caption,
                                target_page,
                            },
                            cx,
                        );
                    })),
            );
        }

        // Clickable & hoverable Supplementary / Appendix mentions
        for (s_idx, hit) in self
            .doc_intel
            .supplementary_on_page(page_idx)
            .iter()
            .enumerate()
        {
            let r = hit.rect.rotate(rot);
            let label = hit.label.clone();
            let kind = hit.kind.clone();
            let anchor_rect = hit.rect;
            let key = format!("supp:{page_idx}:{s_idx}");
            let is_active = p.active_pop_key == Some(key.as_str());
            let hover_key = key.clone();
            let hover_label = label.clone();
            let hover_kind = kind.clone();

            sheet = sheet.child(
                div()
                    .id(SharedString::from(format!("reader-supp-{page_idx}-{s_idx}")))
                    .absolute()
                    .left(px((r.x * disp_w - 1.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.0).max(0.0)))
                    .w(px((r.w * disp_w + 2.0).max(16.0)))
                    .h(px((r.h * disp_h + 2.0).max(12.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(if is_active {
                        pal.supp_hover_bg
                    } else {
                        pal.supp_rest_bg
                    })
                    .border_b_1()
                    .border_color(pal.supp_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.supp_hover_bg))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            let target_page = this.doc.as_ref().and_then(|d| {
                                d.outline
                                    .iter()
                                    .find(|o| {
                                        let tl = o.title.to_ascii_lowercase();
                                        tl.contains("appendix") || tl.contains("supplement")
                                    })
                                    .map(|o| o.page)
                            });
                            this.schedule_hover_popover(
                                hover_key.clone(),
                                ActiveReaderPopover::Supplementary {
                                    page_index: page_idx,
                                    anchor_rect,
                                    label: hover_label.clone(),
                                    kind: hover_kind.clone(),
                                    target_page,
                                },
                                None,
                                cx,
                            );
                        } else {
                            this.cancel_pending_hover();
                            this.popover_hit_hovered = false;
                            this.schedule_unpinned_popover_hide(cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let target_page = this.doc.as_ref().and_then(|d| {
                            d.outline
                                .iter()
                                .find(|o| {
                                    let tl = o.title.to_ascii_lowercase();
                                    tl.contains("appendix") || tl.contains("supplement")
                                })
                                .map(|o| o.page)
                        });
                        this.pin_popover(
                            key.clone(),
                            ActiveReaderPopover::Supplementary {
                                page_index: page_idx,
                                anchor_rect,
                                label: label.clone(),
                                kind: kind.clone(),
                                target_page,
                            },
                            cx,
                        );
                    })),
            );
        }

        // Bibliography entries on References pages
        for (b_idx, hit) in self
            .doc_intel
            .bib_entries_on_page(page_idx)
            .iter()
            .enumerate()
        {
            let r = hit.rect.rotate(rot);
            let ref_index = hit.ref_index;
            let anchor_rect = hit.rect;
            let key = format!("bib:{page_idx}:{b_idx}");
            let is_active = p.active_pop_key == Some(key.as_str());
            let hover_key = key.clone();

            sheet = sheet.child(
                div()
                    .id(SharedString::from(format!("reader-bib-{page_idx}-{b_idx}")))
                    .absolute()
                    .left(px((r.x * disp_w - 1.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.0).max(0.0)))
                    .w(px((r.w * disp_w + 4.0).max(18.0)))
                    .h(px((r.h * disp_h + 2.0).max(12.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(if is_active {
                        pal.bib_hover_bg
                    } else {
                        pal.bib_rest_bg
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.bib_hover_bg))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            let sites: Vec<(usize, NormalizedRect, String)> = this
                                .doc_intel
                                .all_citations_for_ref(ref_index)
                                .into_iter()
                                .map(|c| (c.page_index, c.rect, c.raw_text.clone()))
                                .collect();
                            this.schedule_hover_popover(
                                hover_key.clone(),
                                ActiveReaderPopover::BibReverseJump {
                                    page_index: page_idx,
                                    anchor_rect,
                                    ref_index,
                                    sites,
                                },
                                None,
                                cx,
                            );
                        } else {
                            this.cancel_pending_hover();
                            this.popover_hit_hovered = false;
                            this.schedule_unpinned_popover_hide(cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(first) = this.doc_intel.first_citation_for_ref(ref_index) {
                            let pg = first.page_index;
                            let yf = (first.rect.y - 0.16).clamp(0.0, 0.85);
                            this.close_popover(cx);
                            this.jump_to_page_at(pg, yf, cx);
                        } else {
                            this.pin_popover(
                                key.clone(),
                                ActiveReaderPopover::BibReverseJump {
                                    page_index: page_idx,
                                    anchor_rect,
                                    ref_index,
                                    sites: Vec::new(),
                                },
                                cx,
                            );
                        }
                    })),
            );
        }

        // Clickable URL / DOI / native PDF `/Link` annotations
        for (l_idx, hit) in self.doc_intel.links_on_page(page_idx).iter().enumerate() {
            let r = hit.rect.rotate(rot);
            let url = hit.target_url.clone();
            let right_url = url.clone();
            let target_page = hit.target_page;
            let target_y = hit.target_y;
            let anchor_rect = hit.rect;
            let key = format!("link:{page_idx}:{l_idx}");
            let is_active = p.active_pop_key == Some(key.as_str());
            sheet = sheet.child(
                div()
                    .id(SharedString::from(format!("reader-link-{page_idx}-{l_idx}")))
                    .absolute()
                    .left(px(r.x * disp_w))
                    .top(px(r.y * disp_h))
                    .w(px((r.w * disp_w).max(16.0)))
                    .h(px((r.h * disp_h).max(12.0)))
                    .rounded(px(theme.radius_sm))
                    .when(is_active, |d| d.bg(pal.link_hover_bg))
                    .border_b_1()
                    .border_color(pal.link_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.link_hover_bg))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(pg) = target_page {
                                this.open_internal_link_card(
                                    key.clone(),
                                    page_idx,
                                    anchor_rect,
                                    pg,
                                    target_y,
                                    render_scale,
                                    cx,
                                );
                            } else {
                                this.pin_popover(
                                    key.clone(),
                                    ActiveReaderPopover::ExternalLink {
                                        page_index: page_idx,
                                        anchor_rect,
                                        url: right_url.clone(),
                                    },
                                    cx,
                                );
                            }
                        }),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.follow_pdf_link(target_page, target_y, &url, cx);
                    })),
            );
        }

        sheet
    }

    fn append_page_selection_and_search_overlays(
        &self,
        mut sheet: gpui::Stateful<Div>,
        p: &PageSheetParams<'_>,
        theme: &ThemeTokens,
    ) -> gpui::Stateful<Div> {
        let page_idx = p.page_idx;
        let rot = p.rot;
        let disp_w = p.disp_w;
        let disp_h = p.disp_h;

        // Live translucent primary-blue text selection overlay on this page
        if let Some(sel) = self.selection.as_ref().filter(|s| s.page_index == page_idx) {
            for raw_rect in &sel.rects {
                let r = raw_rect.rotate(rot);
                let lx = (r.x * disp_w - 1.0).max(0.0);
                let ty = (r.y * disp_h - 1.0).max(0.0);
                let rw = (r.w * disp_w + 2.0).max(6.0);
                let rh = (r.h * disp_h + 2.0).max(8.0);
                sheet = sheet.child(
                    div()
                        .absolute()
                        .left(px(lx))
                        .top(px(ty))
                        .w(px(rw))
                        .h(px(rh))
                        .rounded(px(theme.radius_sm))
                        .bg(p.palette.sel_overlay_bg)
                        .border_1()
                        .border_color(p.palette.sel_overlay_border),
                );
            }
        }

        // Read Aloud: shade the sentence being read and underline the word.
        for (_, raw_rect) in p
            .read_aloud_marks
            .sentence
            .iter()
            .filter(|(pg, _)| *pg == page_idx)
        {
            let Some(safe_rect) = sanitize_overlay_rect(*raw_rect) else {
                continue;
            };
            let r = safe_rect.rotate(rot);
            sheet = sheet.child(
                div()
                    .absolute()
                    .left(px((r.x * disp_w - 2.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.5).max(0.0)))
                    .w(px((r.w * disp_w + 4.0).max(6.0)))
                    .h(px((r.h * disp_h + 3.0).max(8.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(with_alpha(theme.primary, 0.13)),
            );
        }
        for (_, raw_rect) in p
            .read_aloud_marks
            .word
            .iter()
            .filter(|(pg, _)| *pg == page_idx)
        {
            let Some(safe_rect) = sanitize_overlay_rect(*raw_rect) else {
                continue;
            };
            let r = safe_rect.rotate(rot);
            sheet = sheet.child(
                div()
                    .absolute()
                    .left(px((r.x * disp_w - 1.0).max(0.0)))
                    .top(px((r.y * disp_h - 1.0).max(0.0)))
                    .w(px((r.w * disp_w + 2.0).max(4.0)))
                    .h(px((r.h * disp_h + 2.5).max(8.0)))
                    .rounded(px(theme.radius_sm))
                    .bg(with_alpha(theme.primary, 0.22))
                    .border_b_2()
                    .border_color(with_alpha(theme.primary, 0.9)),
            );
        }

        // Bright search match highlight overlays on this page
        if let Some(match_indices) = p.overlay_index.matches_by_page.get(&page_idx) {
            for &match_idx in match_indices {
                let Some(m) = self.find_matches.get(match_idx) else {
                    continue;
                };
                let is_active = match_idx == self.active_match_idx;
                for raw_rect in &m.rects {
                    let Some(safe_rect) = sanitize_overlay_rect(*raw_rect) else {
                        continue;
                    };
                    let r = safe_rect.rotate(rot);
                    let lx = (r.x * disp_w - 2.0).max(0.0);
                    let ty = (r.y * disp_h - 1.5).max(0.0);
                    let rw = (r.w * disp_w + 4.0).max(8.0);
                    let rh = (r.h * disp_h + 3.0).max(10.0);
                    sheet = sheet.child(
                        div()
                            .when(is_active, |d| {
                                d.debug_selector(|| "reader-find-highlight-active".into())
                            })
                            .absolute()
                            .left(px(lx))
                            .top(px(ty))
                            .w(px(rw))
                            .h(px(rh))
                            .rounded(px(theme.radius_sm))
                            .bg(if is_active {
                                rgba(0xFB923CAA)
                            } else {
                                rgba(0xFACC1588)
                            })
                            .when(is_active, |d| {
                                d.border_2().border_color(gpui::rgb(0xEA580C))
                            }),
                    );
                }
            }
        }

        sheet
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Splits render_pdf_canvas into focused stage helpers without behavior changes"
    )]
    fn render_anchored_citation_popover(
        &self,
        anchor_to_pane: &impl Fn(usize, NormalizedRect) -> Option<(NormalizedRect, f32, f32)>,
        link_card_layout: Option<LinkCardLayout>,
        render_scale: f32,
        pane_w: f32,
        pane_h: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let link_preview_doc = self.doc.clone();
        let pop = self.active_popover.as_ref()?;
        let (pop_page, pop_rect) = pop.anchor_info();
        let (norm_in_pane, anchor_y_px, anchor_h_px) = anchor_to_pane(pop_page, pop_rect)?;
        let (card_w, card_h) = link_card_layout
            .filter(|_| matches!(pop, ActiveReaderPopover::InternalLink { .. }))
            .map(|l| (l.card_w, l.card_h))
            .unwrap_or((POPOVER_CARD_WIDTH, pop.estimated_height()));
        let placement = place_floating_card(norm_in_pane, pane_w, pane_h, card_w, card_h);

        let resolved = match pop {
            ActiveReaderPopover::Citation { ref_indices, .. } => {
                self.resolve_popover_refs(ref_indices)
            }
            _ => Vec::new(),
        };
        let fig_thumb = match pop {
            ActiveReaderPopover::FigureMention { label, .. } => {
                self.figure_thumbs.get(label).cloned()
            }
            _ => None,
        };
        let entity = cx.entity();
        let on_action = move |act: PopoverAction, _win: &mut Window, cx: &mut App| {
            entity.update(cx, |this, cx| this.handle_popover_action(act, cx));
        };
        let card = match (pop, link_card_layout) {
            (
                ActiveReaderPopover::InternalLink {
                    target_page,
                    target_y,
                    ..
                },
                Some(layout),
            ) => {
                let section = link_preview_doc
                    .as_deref()
                    .and_then(|d| outline_section_for(&d.outline, *target_page, *target_y));
                if let Some(lc) =
                    self.build_internal_link_card(layout, render_scale, section.as_deref())
                {
                    render_internal_link_card(lc, self.popover_pinned, theme, on_action)
                } else {
                    render_citation_popover(
                        pop,
                        &resolved,
                        fig_thumb,
                        self.popover_pinned,
                        theme,
                        on_action,
                    )
                }
            }
            _ => render_citation_popover(
                pop,
                &resolved,
                fig_thumb,
                self.popover_pinned,
                theme,
                on_action,
            ),
        };

        let mut host = div()
            .id("reader-anchored-popover-host")
            .occlude()
            .absolute()
            .left(px(placement.left))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.popover_card_hovered = *hovered;
                if *hovered {
                    this.popover_hide_gen = this.popover_hide_gen.wrapping_add(1);
                } else {
                    this.schedule_unpinned_popover_hide(cx);
                }
            }));

        if placement.placed_above {
            let bottom_offset = (pane_h - anchor_y_px).clamp(8.0, (pane_h - 40.0).max(8.0));
            host = host.bottom(px(bottom_offset)).pb(px(6.));
        } else {
            let top_offset = (anchor_y_px + anchor_h_px).clamp(8.0, (pane_h - 40.0).max(8.0));
            host = host.top(px(top_offset)).pt(px(6.));
        }

        Some(
            host.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(PaneBoundsTracker {
                        slot: Rc::clone(&self.popover_bounds),
                    }),
            )
            .child(card),
        )
    }

    fn render_anchored_annotation_popup(
        &self,
        anchor_to_pane: &impl Fn(usize, NormalizedRect) -> Option<(NormalizedRect, f32, f32)>,
        pane_w: f32,
        pane_h: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let sel_id = self.selected_annotation_id.as_ref()?;
        let ann = self.annotations.iter().find(|a| a.id == *sel_id)?.clone();
        let anchor_rect = anchor_rect_for_annotation(&ann);
        let (norm_in_pane, anchor_y_px, anchor_h_px) =
            anchor_to_pane(ann.page_index, anchor_rect)?;
        let placement = place_floating_card(
            norm_in_pane,
            pane_w,
            pane_h,
            ANNOTATION_POPUP_WIDTH,
            ANNOTATION_POPUP_EST_HEIGHT,
        );
        let entity = cx.entity();
        let cite_entity = entity.clone();
        let cite_quote_opt = ann
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let page_idx = ann.page_index;
        let ann_id = ann.id.clone();
        let is_area = is_area_annotation(&ann.annotation_type);
        let ai_chat_enabled = self.state.read(cx).ai_chat.enabled;
        let card = render_annotation_popup(
            &ann,
            self.popup_editing_comment,
            &self.popup_comment_input,
            ai_chat_enabled,
            theme,
            move |act, _win, cx| {
                entity.update(cx, |this, cx| this.handle_annotation_popup_action(act, cx));
            },
        );

        let mut card_host = div().relative().w(px(ANNOTATION_POPUP_WIDTH)).child(card);
        if let Some(quote) = cite_quote_opt {
            let cite_left = match (is_area, ai_chat_enabled) {
                (true, true) => 176.0,
                (true, false) => 108.0,
                (false, true) => 84.0,
                (false, false) => 11.0,
            };
            let cite_hover_bg = with_alpha(theme.primary, 0.16);
            card_host = card_host.child(
                div()
                    .id("reader-annot-cite-quote")
                    .debug_selector(|| "reader-annot-cite-quote".into())
                    .absolute()
                    .bottom(px(8.))
                    .left(px(cite_left))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .h(px(24.))
                    .items_center()
                    .gap(px(5.))
                    .px(px(8.))
                    .rounded(px(theme.radius_md))
                    .bg(theme.primary_soft)
                    .border_1()
                    .border_color(theme.primary_line)
                    .cursor_pointer()
                    .hover(move |s| s.bg(cite_hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cite_entity.update(cx, |this, cx| {
                            this.cite_quote_from_reader(&quote, page_idx, Some(&ann_id), cx);
                        });
                    })
                    .child(icon("quote", 11.5, theme.primary_deep))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteQuote)),
                    ),
            );
        }

        let mut host = div().absolute().left(px(placement.left));
        if placement.placed_above {
            let bottom_offset = (pane_h - (anchor_y_px - 8.0)).clamp(8.0, (pane_h - 40.0).max(8.0));
            host = host.bottom(px(bottom_offset));
        } else {
            let top_offset = (anchor_y_px + anchor_h_px + 8.0).clamp(8.0, (pane_h - 40.0).max(8.0));
            host = host.top(px(top_offset));
        }
        Some(host.child(card_host))
    }

    fn render_page_ops_dropdown(
        &self,
        pane_w: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.page_ops_menu_open {
            return None;
        }
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let del_hover = with_alpha(theme.destructive, 0.12);
        Some(
            div()
                .absolute()
                .top(px(8.))
                .left(px((pane_w * 0.5 - 108.0).max(12.0)))
                .w(px(216.))
                .flex()
                .flex_col()
                .p(px(5.))
                .gap(px(2.))
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow(theme.raised_shadow())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageNOperations,
                    &[("page", zn_i18n::Arg::Int((self.current_page + 1) as i64))],
                )),
                )
                .child(
                    div()
                        .id("reader-pop-rot-cw")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.page_ops_menu_open = false;
                            this.rotate_current_page(90, cx);
                        }))
                        .child(icon("rotate-cw", 13., theme.foreground))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderRotate90Cw)),
                        ),
                )
                .child(
                    div()
                        .id("reader-pop-rot-ccw")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.page_ops_menu_open = false;
                            this.rotate_current_page(-90, cx);
                        }))
                        .child(icon("rotate-ccw", 13., theme.foreground))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderRotate90Ccw)),
                        ),
                )
                .child(
                    div()
                        .id("reader-pop-extract")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.page_ops_menu_open = false;
                            this.extract_current_page(cx);
                        }))
                        .child(icon("download", 13., theme.primary))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderExtractPage)),
                        ),
                )
                .children(self.can_offer_recognition().then(|| {
                    div()
                        .id("reader-pop-recognise")
                        .debug_selector(|| "reader-pop-recognise".into())
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.page_ops_menu_open = false;
                            this.offer_recognition(cx);
                        }))
                        .child(icon("file-text", 13., theme.foreground))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderRecogniseText)),
                        )
                }))
                .child(
                    div()
                        .id("reader-pop-delete")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .hover(move |s| s.bg(del_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.page_ops_menu_open = false;
                            this.delete_current_page(cx);
                        }))
                        .child(icon("trash-2", 13., theme.destructive))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.destructive)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderDeletePage)),
                        ),
                ),
        )
    }
}
