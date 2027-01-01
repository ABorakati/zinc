//! Viewport-virtualized renderer for the Quiet Paper scholarly Reading View.

use gpui::{AnyElement, anchored};
use zn_ui_theme::{ElasticScroll, ScrollEdges, elastic_viewport};

use crate::citations_overlay::{render_citation_popover, render_internal_link_card};

use super::*;

struct ReadingItemContext<'a> {
    model: &'a ReadingDocModel,
    tier_b_spans: &'a [InlineSpanLayout],
    empty_layout: &'a InlineSpanLayout,
    active_hover_slot: &'a Rc<Cell<Option<usize>>>,
    body_font: &'a SharedString,
    font_size: f32,
    line_height: f32,
    max_width: f32,
    palette: ReadingPalette,
    theme: &'a ThemeTokens,
    dispatch: &'a Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
    select: &'a SelectionPaint<'a>,
    offer_recognition: bool,
    ai_chat_enabled: bool,
}

/// Cached, viewport-virtualized renderer for the Quiet Paper scholarly Reading View.
#[allow(
    clippy::too_many_arguments,
    reason = "Public renderer entry point matching ReaderView call site"
)]
pub(crate) fn render_reading_view_cached(
    title: &str,
    doc: Option<&PdfDocumentData>,
    annotations: &[ReaderAnnotation],
    figures: &[ReadingFigureAsset],
    page_links: &[Vec<PdfLinkHit>],
    find_query: &str,
    appearance: PageAppearance,
    current_page: usize,
    options: &ReadingViewOptions,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    pane_width: f32,
    cache: &mut ReadingViewCache,
    tier_a_loading: bool,
    overlay: ReadingOverlay<'_>,
    elastic: Option<(&ElasticScroll, f32)>,
    translation_controls: Option<Div>,
    mut translate: Option<&mut dyn FnMut(&SharedString, usize, Hsla, Hsla) -> Div>,
    on_action: impl Fn(ReadingViewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let dispatch: Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)> = Rc::new(on_action);

    let palette = ReadingPalette::build(appearance, theme);
    let paper_bg = palette.paper_bg;
    let ink = palette.ink;
    let rule_color = palette.rule_color;
    let accent = palette.accent;
    let fig_teal = palette.fig_teal;

    let max_width = options.clamped_max_width();
    let full_width = options.is_full_width();
    let typography_bar = render_typography_bar(translation_controls, options, current_page, palette, theme, &dispatch);

    if tier_a_loading && !cache.has_ready_model_for(title, doc, figures, page_links) {
        return render_reading_view_skeleton_surface(
            typography_bar,
            paper_bg,
            rule_color,
            max_width,
            full_width,
            theme,
        );
    }

    cache.ensure_tier_a(title, doc, figures, page_links);
    cache.ensure_tier_b(
        doc,
        annotations,
        find_query,
        appearance,
        accent,
        fig_teal,
        theme.amber,
    );
    cache.ensure_layout(options, pane_width, theme.scale);

    // Block ids come from the document model, so a rebuilt model starts a fresh registry.
    if cache.selectable_gen != cache.tier_a_gen {
        overlay.text_blocks.borrow_mut().clear();
        cache.selectable_gen = cache.tier_a_gen;
    }
    let selection_bg = with_alpha(theme.primary, 0.28);
    let read_aloud_bg = with_alpha(accent, if appearance.is_dark() { 0.18 } else { 0.14 });
    let read_aloud_word_bg = with_alpha(accent, if appearance.is_dark() { 0.34 } else { 0.28 });

    let font_size = options.clamped_font_size();
    let line_height = (font_size * 1.68).round();
    let body_font = SharedString::from(options.font_family.clone());

    sync_reading_nav_and_resolve_jumps(cache, &overlay.ref_bounds, scroll_handle);

    let Some(model) = cache.tier_a.as_ref() else {
        return render_reading_view_skeleton_surface(
            typography_bar,
            paper_bg,
            rule_color,
            max_width,
            full_width,
            theme,
        );
    };

    if overlay.popover.is_none() {
        cache.active_hover_slot.set(None);
    }

    let (slice, notes_placeholder_h, is_big_jump) =
        compute_reading_visible_slice(cache, scroll_handle, annotations.len());

    let mount_notes = !annotations.is_empty() && slice.end >= model.items.len();
    let effective_bottom_spacer = slice.bottom_spacer
        + if !annotations.is_empty() && !mount_notes {
            notes_placeholder_h
        } else {
            0.0
        };
    let has_top_spacer = slice.top_spacer > 0.0;
    let has_bottom_spacer = effective_bottom_spacer > 0.0;

    // Seamless full-width editorial column centered on the Quiet Paper surface (zero card border/shadow).
    // `article` explicitly sets `.line_height(px(line_height))` so the larger wheel-scroll line height
    // configured on `reader-reading-canvas` never leaks into prose typography.
    let mut article = div()
        .flex()
        .flex_col()
        .w_full()
        .when(!full_width, |d| d.max_w(px(max_width + 96.0)))
        .px(px(48.))
        .pt(px(ARTICLE_PAD_TOP))
        .pb(px(72.))
        .line_height(px(line_height));

    if has_top_spacer {
        article = article.child(div().w_full().flex_none().h(px(slice.top_spacer)));
    }

    let select = SelectionPaint {
        blocks: &overlay.text_blocks,
        selection: overlay.selection.as_ref(),
        selection_bg,
        read_aloud: overlay.read_aloud_highlight.clone(),
        read_aloud_bg,
        read_aloud_word: overlay.read_aloud_word_highlight.clone(),
        read_aloud_word_bg,
        active_find: overlay.active_find_highlight.clone(),
        active_find_bg: with_alpha(rgb(0xF97316).into(), 0.55),
    };
    let mut mounted_refs: Vec<(usize, usize)> = Vec::new();
    let empty_layout = InlineSpanLayout {
        highlights: Vec::new(),
        click_targets: Rc::new(Vec::new()),
        rtl: false,
    };
    let item_ctx = ReadingItemContext {
        model,
        tier_b_spans: &cache.tier_b_spans,
        empty_layout: &empty_layout,
        active_hover_slot: &cache.active_hover_slot,
        body_font: &body_font,
        font_size,
        line_height,
        max_width,
        palette,
        theme,
        dispatch: &dispatch,
        select: &select,
        offer_recognition: overlay.offer_recognition,
        ai_chat_enabled: overlay.ai_chat_enabled,
    };

    for (_rel_idx, vec_idx) in (slice.start..slice.end).enumerate() {
        let gap_below = item_gap_below(&model.items, vec_idx);
        let child_el = render_reading_item(
            &model.items[vec_idx],
            vec_idx,
            &item_ctx,
            &mut mounted_refs,
        );
        // Keep the translation inside the measured row so navigation, virtual
        // scrolling and the original selectable text all retain their block IDs.
        let mut row = div()
            .flex()
            .flex_col()
            .w_full()
            .when(gap_below > 0.0, |d| d.pb(px(gap_below)))
            .child(child_el);
        if let (Some(render), CachedReadingItem::Paragraph { text, .. }) =
            (translate.as_mut(), &model.items[vec_idx])
            && !text.trim().is_empty()
        {
            row = row.child(render(text, vec_idx, ink, accent));
        }
        article = article.child(row);
    }

    if has_bottom_spacer {
        article = article.child(div().w_full().flex_none().h(px(effective_bottom_spacer)));
    }

    if mount_notes {
        article = article.child(render_reading_annotations_section(
            annotations,
            palette,
            theme,
            &dispatch,
        ));
    }

    let article = attach_virtualized_reading_nav_bounds(
        article,
        slice,
        has_top_spacer,
        has_bottom_spacer,
        mount_notes,
        annotations.len(),
        mounted_refs,
        cache.layout_gen,
        &cache.heights,
        &overlay.ref_bounds,
        scroll_handle,
        is_big_jump,
        &cache.scroll_adjust_scheduled,
    );

    let scroll_viewport = wrap_reading_scroll_viewport(
        article,
        paper_bg,
        line_height,
        scroll_handle,
        overlay.popover_pinned,
        elastic,
        &dispatch,
    );

    let scrollbar_cb = Rc::clone(&dispatch);
    // Seamless full-viewport Quiet Paper surface: sticky 1px-hairline top bar + continuous scroll canvas.
    let mut root = div()
        .relative()
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(paper_bg)
        .child(typography_bar)
        .child(scroll_viewport)
        .child(crate::scrollbar::reader_scrollbar_with_on_scroll(
            scroll_handle,
            gpui::Axis::Vertical,
            ink,
            move |window, cx| {
                scrollbar_cb(ReadingViewAction::ScrollActivity, window, cx);
            },
        ));

    let ReadingOverlay {
        popover,
        popover_anchor,
        popover_pinned,
        resolved_refs,
        popover_thumb,
        link_card,
        lightbox,
        lightbox_scroll,
        ref_bounds: _,
        selection: _,
        text_blocks: _,
        floating_bar,
        floating_bar_anchor,
        read_aloud_highlight: _,
        read_aloud_word_highlight: _,
        active_find_highlight: _,
        offer_recognition: _,
        ai_chat_enabled: _,
    } = overlay;

    root = append_reading_overlay_popovers(
        root,
        popover,
        popover_anchor,
        popover_pinned,
        &resolved_refs,
        popover_thumb,
        link_card,
        floating_bar,
        floating_bar_anchor,
        theme,
        &dispatch,
    );

    if let Some(lb) = lightbox {
        root = root.child(render_reading_lightbox(
            &lb,
            lightbox_scroll,
            &body_font,
            font_size,
            palette,
            theme,
            &dispatch,
        ));
    }

    root
}

fn sync_reading_nav_and_resolve_jumps(
    cache: &mut ReadingViewCache,
    ref_bounds: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
) {
    let owner_ptr = Rc::as_ptr(ref_bounds) as usize;
    let need_nav_tier_a = cache
        .synced_nav
        .is_none_or(|(ptr, a_gen, _)| ptr != owner_ptr || a_gen != cache.tier_a_gen);
    let need_nav_layout = cache.synced_nav.is_none_or(|(ptr, a_gen, l_gen)| {
        ptr != owner_ptr || a_gen != cache.tier_a_gen || l_gen != cache.layout_gen
    });

    if need_nav_tier_a || need_nav_layout {
        let tops = compute_child_tops(&cache.heights.borrow().item_heights);
        if let Some(model_for_sync) = cache.tier_a.as_ref() {
            with_reading_nav_slot(ref_bounds, |slot| {
                if need_nav_tier_a {
                    slot.anchors = model_for_sync.anchors.clone();
                    slot.block_texts = model_for_sync.block_texts.clone();
                    slot.ref_index_to_item_idx = model_for_sync.ref_index_to_item_idx.clone();
                }
                slot.child_tops = tops;
            });
            cache.synced_nav = Some((owner_ptr, cache.tier_a_gen, cache.layout_gen));
        }
    }

    // If an outline/page/reference jump was queued before this frame, resolve its target offset
    // right now from cached item heights so this very frame mounts the destination slice.
    with_reading_nav_slot(ref_bounds, |slot| {
        if let Some(req) = slot.pending_jump.take() {
            if let Some(child_idx) =
                match_reading_destination(&slot.anchors, &slot.block_texts, &req)
                && let Some(&top) = slot.child_tops.get(child_idx)
            {
                let max_y = f32::from(scroll_handle.max_offset().y);
                let target_y = reading_scroll_offset_for_child(
                    child_idx,
                    top,
                    (max_y > 0.0).then_some(max_y),
                );
                let off = scroll_handle.offset();
                scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                slot.last_matched = slot
                    .anchors
                    .iter()
                    .find(|a| a.child_index == child_idx)
                    .cloned();
                slot.pending_refine_item = Some((child_idx, 0, READING_JUMP_TOP_MARGIN, 0.0));
            }
        } else if let Some(ref_idx) = slot.pending_ref_jump.take()
            && let Some(&item_idx) = slot.ref_index_to_item_idx.get(&ref_idx)
            && let Some(&top) = slot.child_tops.get(item_idx)
        {
            let max_y = f32::from(scroll_handle.max_offset().y);
            let target_y = reading_scroll_offset_for_child(
                item_idx,
                top,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_refine_item = Some((item_idx, 0, READING_JUMP_TOP_MARGIN, 0.0));
        } else if let Some((child_idx, intra_frac)) = slot.pending_child_jump.take()
            && let Some(&top) = slot.child_tops.get(child_idx)
        {
            let max_y = f32::from(scroll_handle.max_offset().y);
            let viewport_h = f32::from(scroll_handle.bounds().size.height);
            let top_margin = if viewport_h > 1.0 {
                (viewport_h * 0.22).clamp(READING_JUMP_TOP_MARGIN, 180.0)
            } else {
                READING_JUMP_TOP_MARGIN
            };
            let est_h = estimated_child_height(&slot.child_tops, child_idx);
            let target_y = reading_scroll_offset_for_anchor(
                child_idx,
                top,
                est_h,
                intra_frac,
                top_margin,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_refine_item = Some((child_idx, 0, top_margin, intra_frac));
        }
    });
}

fn compute_reading_visible_slice(
    cache: &ReadingViewCache,
    scroll_handle: &ScrollHandle,
    annotations_len: usize,
) -> (VisibleSlice, f32, bool) {
    let scroll_y = (-f32::from(scroll_handle.offset().y)).max(0.0);
    let viewport_h = f32::from(scroll_handle.bounds().size.height);
    let prev_render_scroll_y = cache.last_render_scroll_y.replace(scroll_y);
    let jump_threshold = viewport_h.max(300.0);
    let is_big_jump = viewport_h > 1.0 && (scroll_y - prev_render_scroll_y).abs() > jump_threshold;
    let (overscan_above, overscan_below) = if is_big_jump {
        (0.0, 0.0)
    } else {
        (READING_OVERSCAN_ABOVE, READING_OVERSCAN_BELOW)
    };
    let mut store = cache.heights.borrow_mut();
    let slice = if viewport_h <= 1.0 && store.item_heights.len() <= READING_SMALL_DOC_ITEM_LIMIT {
        VisibleSlice {
            start: 0,
            end: store.item_heights.len(),
            top_spacer: 0.0,
            bottom_spacer: 0.0,
            total_height: store.height_index.total_height(),
        }
    } else {
        let s = store.height_index.visible_slice(
            scroll_y,
            viewport_h,
            overscan_above,
            overscan_below,
            READING_FALLBACK_WINDOW_H,
        );
        VisibleSlice {
            start: s.start,
            end: s.end,
            top_spacer: s.top_spacer,
            bottom_spacer: s.bottom_spacer,
            total_height: s.total_height,
        }
    };
    let notes_h = if annotations_len == 0 {
        0.0
    } else {
        if store.notes_measured_count != annotations_len || store.notes_height <= 0.0 {
            store.notes_height = 18.0 + 52.0 + (annotations_len as f32) * 76.0;
            store.notes_measured_count = 0;
        }
        store.notes_height
    };
    (slice, notes_h, is_big_jump)
}

fn render_reading_item(
    item: &CachedReadingItem,
    rel_idx: usize,
    ctx: &ReadingItemContext<'_>,
    mounted_refs: &mut Vec<(usize, usize)>,
) -> Div {
    let p = ctx.palette;
    let theme = ctx.theme;
    let font_size = ctx.font_size;
    let line_height = ctx.line_height;

    match item {
        CachedReadingItem::TitleHeader {
            meta_text,
            display_title,
            title_rtl,
        } => {
            let title_sz = (font_size * 1.65).clamp(24.0, 34.0);
            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.))
                .pb(px(20.))
                .border_b_1()
                .border_color(p.rule_color)
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .line_height(px((11. * theme.scale * 1.4).round()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted_ink)
                        .child(meta_text.clone()),
                )
                .child(
                    div()
                        .w_full()
                        .when(*title_rtl, |d| d.text_right())
                        .font_family(SharedString::from("Source Serif 4"))
                        .text_size(px(title_sz))
                        .line_height(px((title_sz * 1.28).round()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child(display_title.clone()),
                )
        }
        CachedReadingItem::EmptyNotice => div()
            .py(px(24.))
            .font_family(ctx.body_font.clone())
            .text_size(px(font_size))
            .line_height(px(line_height))
            .text_color(p.muted_ink)
            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNoExtractableText))
            .children(ctx.offer_recognition.then(|| {
                let dispatch = Rc::clone(ctx.dispatch);
                div().flex().mt(px(12.)).child(
                    zn_ui_theme::button(
                        "reading-view-recognise",
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderRecogniseTextLower),
                        None,
                        zn_ui_theme::ButtonVariant::Outline,
                        28.,
                        ctx.theme,
                    )
                    .debug_selector(|| "reading-view-recognise".into())
                    .on_click(move |_, window, cx| {
                        dispatch(ReadingViewAction::RecogniseText, window, cx);
                    }),
                )
            })),
        CachedReadingItem::Heading {
            level,
            display_text,
            rtl,
            is_references,
        } => {
            if *is_references {
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(px(20.))
                    .border_t_1()
                    .border_color(p.rule_color)
                    .child(
                        div()
                            .w_full()
                            .when(*rtl, |d| d.text_right())
                            .font_family(SharedString::from("Source Serif 4"))
                            .text_size(px(font_size + 4.5))
                            .line_height(px(((font_size + 4.5) * 1.3).round()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(display_text.clone()),
                    )
            } else {
                let (size_delta, top_pad, weight) = match level {
                    1 => (5.0, 14.0, FontWeight::SEMIBOLD),
                    2 => (2.5, 10.0, FontWeight::SEMIBOLD),
                    _ => (1.0, 6.0, FontWeight::MEDIUM),
                };
                let h_size = font_size + size_delta;
                let heading_page = ctx
                    .model
                    .item_page_bounds
                    .get(rel_idx)
                    .and_then(|b| b.map(|(pg, _, _)| pg))
                    .unwrap_or(0);
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .pt(px(top_pad))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(*rtl, |d| d.text_right())
                            .font_family(SharedString::from("Source Serif 4"))
                            .text_size(px(h_size))
                            .line_height(px((h_size * 1.34).round()))
                            .font_weight(weight)
                            .text_color(p.ink)
                            .child(display_text.clone()),
                    )
                    .when(ctx.ai_chat_enabled, |d| {
                        let ai_cb = Rc::clone(ctx.dispatch);
                        let ai_title = display_text.clone();
                        let hover_bg = p.hover_bg;
                        d.child(
                            div()
                                .id(SharedString::from(format!("reading-sec-ask-ai-{rel_idx}")))
                                .debug_selector(move || {
                                    format!("reading-sec-ask-ai-{rel_idx}")
                                })
                                .flex()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    ai_cb(
                                        ReadingViewAction::AskAiSection {
                                            title: ai_title.clone(),
                                            page_index: heading_page,
                                        },
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(icon("sparkles", 11., theme.primary))
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)),
                        )
                    })
            }
        }
        CachedReadingItem::Paragraph {
            item_idx,
            text,
            span_slot,
        } => {
            let layout = ctx
                .tier_b_spans
                .get(*span_slot)
                .unwrap_or(ctx.empty_layout);
            render_rich_inline_text_from_layout(
                format!("reading-para-{item_idx}"),
                *span_slot,
                ctx.model
                    .span_sources
                    .get(*span_slot)
                    .map_or(0, |s| s.page_index),
                text,
                layout,
                ctx.active_hover_slot,
                ctx.dispatch,
                ctx.select,
            )
            .w_full()
            .font_family(ctx.body_font.clone())
            .text_size(px(font_size))
            .line_height(px(line_height))
            .text_color(p.ink)
        }
        CachedReadingItem::Figure {
            item_idx,
            page_index,
            label,
            caption,
            image,
            caption_span_slot,
        } => {
            let cap_layout = caption_span_slot
                .and_then(|s| ctx.tier_b_spans.get(s).map(|l| (s, l)));
            render_inline_figure_block(
                *item_idx,
                *page_index,
                label,
                caption,
                image.as_ref(),
                cap_layout,
                ctx.active_hover_slot,
                ctx.body_font,
                font_size,
                ctx.max_width,
                p.ink,
                p.muted_ink,
                p.rule_color,
                p.figure_frame_bg,
                p.hover_bg,
                p.accent,
                p.fig_teal,
                theme,
                ctx.dispatch,
                ctx.select,
                ctx.ai_chat_enabled,
            )
        }
        CachedReadingItem::Table {
            item_idx,
            page_index,
            label,
            display_caption,
            headers,
            rows,
            fallback_image,
        } => render_inline_table_block(
            *item_idx,
            *page_index,
            label.as_deref(),
            display_caption.as_ref(),
            headers,
            rows,
            fallback_image.as_ref(),
            ctx.body_font,
            font_size,
            ctx.max_width,
            p.ink,
            p.muted_ink,
            p.rule_color,
            p.strong_rule_color,
            p.table_header_bg,
            p.table_alt_bg,
            p.figure_frame_bg,
            p.hover_bg,
            p.accent,
            theme,
            ctx.dispatch,
            ctx.ai_chat_enabled,
        ),
        CachedReadingItem::SynthesizedReferencesHeader => div()
            .flex()
            .flex_col()
            .w_full()
            .pt(px(20.))
            .border_t_1()
            .border_color(p.rule_color)
            .child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(font_size + 3.5))
                    .line_height(px(((font_size + 3.5) * 1.3).round()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.ink)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReferences)),
            ),
        CachedReadingItem::ReferenceItem {
            item_idx,
            page_index,
            ref_index,
            text,
            span_slot,
        } => {
            mounted_refs.push((rel_idx, *ref_index));
            let cite_cb = Rc::clone(ctx.dispatch);
            let page_cb = Rc::clone(ctx.dispatch);
            let ref_idx = *ref_index;
            let pg_idx = *page_index;
            let ref_size = (font_size - 2.5).max(12.5);
            let ref_lh = (ref_size * 1.54).round();
            let layout = ctx
                .tier_b_spans
                .get(*span_slot)
                .unwrap_or(ctx.empty_layout);
            let ref_text_el = render_rich_inline_text_from_layout(
                format!("reading-ref-text-{item_idx}"),
                *span_slot,
                *page_index,
                text,
                layout,
                ctx.active_hover_slot,
                ctx.dispatch,
                ctx.select,
            );
            div()
                .flex()
                .flex_row()
                .items_start()
                .w_full()
                .gap(px(10.))
                .child(
                    div()
                        .id(SharedString::from(format!("reading-ref-cite-{item_idx}")))
                        .flex()
                        .flex_none()
                        .min_w(px(30.))
                        .h(px(20.))
                        .mt(px(2.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_sm))
                        .bg(p.cite_bg)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.cite_hover_bg))
                        .on_click(move |_, window, cx| {
                            cite_cb(ReadingViewAction::ClickCitation(ref_idx), window, cx);
                        })
                        .text_size(px(10.5 * theme.scale))
                        .line_height(px((10.5 * theme.scale * 1.35).round()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.accent)
                        .child(format!("[{ref_idx}]")),
                )
                .child(
                    ref_text_el
                        .flex_1()
                        .min_w_0()
                        .font_family(ctx.body_font.clone())
                        .text_size(px(ref_size))
                        .line_height(px(ref_lh))
                        .text_color(p.ink),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("reading-ref-page-{item_idx}")))
                        .flex()
                        .flex_none()
                        .px(px(5.))
                        .py(px(1.))
                        .mt(px(2.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover_bg))
                        .on_click(move |_, window, cx| {
                            page_cb(ReadingViewAction::JumpToPdfPage(pg_idx), window, cx);
                        })
                        .text_size(px(10.5 * theme.scale))
                        .line_height(px((10.5 * theme.scale * 1.4).round()))
                        .text_color(p.muted_ink)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderReadingViewPdfPage,
                            &[("page", zn_i18n::Arg::Int((pg_idx + 1) as i64))],
                        )),
                )
        }
    }
}

fn render_reading_annotations_section(
    annotations: &[ReaderAnnotation],
    palette: ReadingPalette,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> Div {
    let mut notes_block = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .pt(px(20.))
        .border_t_1()
        .border_color(palette.rule_color)
        .child(
            div()
                .font_family(SharedString::from("Source Serif 4"))
                .text_size(px(15.))
                .line_height(px(21.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.ink)
                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderAnnotationsCount,
                    &[("count", zn_i18n::Arg::Int(annotations.len() as i64))],
                )),
        );

    for (ann_idx, ann) in annotations.iter().enumerate() {
        let dot = parse_hex_color(&ann.color).unwrap_or(theme.amber);
        let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
        let page_index = ann.page_index;
        let jump_cb = Rc::clone(dispatch);

        let mut body = div().flex().flex_1().flex_col().min_w_0().gap(px(4.));
        if let Some(q) = quote {
            let clipped = safe_truncate_chars(q.trim(), 280);
            let (display_q, q_rtl) = format_bidi_display(&clipped);
            body = body.child(
                div()
                    .w_full()
                    .when(q_rtl, |d| d.text_right())
                    .font_family(SharedString::from("Literata"))
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(palette.ink)
                    .child(format!("“{display_q}”")),
            );
        }
        if !ann.comment.trim().is_empty() {
            let clipped = safe_truncate_chars(ann.comment.trim(), 280);
            let (display_c, c_rtl) = format_bidi_display(&clipped);
            body = body.child(
                div()
                    .w_full()
                    .when(c_rtl, |d| d.text_right())
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(palette.muted_ink)
                    .child(display_c),
            );
        }
        if !ann.tags.is_empty() {
            let mut tag_row = div().flex().flex_row().flex_wrap().gap(px(4.)).pt(px(2.));
            for t in &ann.tags {
                tag_row = tag_row.child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(with_alpha(palette.ink, 0.08))
                        .text_size(px(10. * theme.scale))
                        .line_height(px((10. * theme.scale * 1.4).round()))
                        .text_color(palette.muted_ink)
                        .child(t.clone()),
                );
            }
            body = body.child(tag_row);
        }

        notes_block = notes_block.child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.))
                .p(px(10.))
                .rounded(px(theme.radius_md))
                .bg(with_alpha(dot, 0.10))
                .child(div().w(px(3.)).flex_none().rounded_full().bg(dot))
                .child(body)
                .child(
                    div()
                        .id(SharedString::from(format!("reading-ann-page-{ann_idx}")))
                        .flex()
                        .flex_none()
                        .h(px(20.))
                        .items_center()
                        .px(px(6.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(palette.hover_bg))
                        .on_click(move |_, window, cx| {
                            jump_cb(ReadingViewAction::JumpToPdfPage(page_index), window, cx);
                        })
                        .text_size(px(10.5 * theme.scale))
                        .line_height(px((10.5 * theme.scale * 1.4).round()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.muted_ink)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderReadingViewPdfPage,
                            &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                        )),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .pt(px(18.))
        .child(notes_block)
}

fn wrap_reading_scroll_viewport(
    article: Div,
    paper_bg: Hsla,
    line_height: f32,
    scroll_handle: &ScrollHandle,
    has_pinned_popover: bool,
    elastic: Option<(&ElasticScroll, f32)>,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> AnyElement {
    let dismiss_cb = Rc::clone(dispatch);
    let scroll_cb = Rc::clone(dispatch);
    let mouse_up_cb = Rc::clone(dispatch);
    let mouse_up_out_cb = Rc::clone(dispatch);
    // Wheel scroll uses `window.line_height()` on the scroll container (~120px per 3-line notch);
    // `article` resets `.line_height(px(line_height))` so prose spacing stays untouched.
    let wheel_line_height = (line_height * 1.4).max(40.0);
    let scroll_canvas = div()
        .id("reader-reading-canvas")
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .line_height(px(wheel_line_height))
        .bg(paper_bg)
        .items_center()
        .when(has_pinned_popover, |d| {
            d.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                dismiss_cb(ReadingViewAction::DismissPopover, window, cx);
            })
        })
        .on_scroll(move |_, window, cx| {
            scroll_cb(ReadingViewAction::ScrollActivity, window, cx);
        })
        .on_mouse_up(MouseButton::Left, move |ev, window, cx| {
            mouse_up_cb(
                ReadingViewAction::SelectionEnd {
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        })
        .on_mouse_up_out(MouseButton::Left, move |ev, window, cx| {
            mouse_up_out_cb(
                ReadingViewAction::SelectionEnd {
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        })
        .child(article);

    if let Some((elastic, stretch)) = elastic {
        let edge_handle = scroll_handle.clone();
        elastic_viewport(
            elastic,
            stretch,
            move || ScrollEdges::of_handle(&edge_handle),
            scroll_canvas,
        )
        .min_w_0()
        .bg(paper_bg)
        .into_any_element()
    } else {
        scroll_canvas.into_any_element()
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Splits render_reading_view_cached overlay attachment without behavior changes"
)]
fn append_reading_overlay_popovers(
    mut root: Div,
    popover: Option<&ActiveReaderPopover>,
    popover_anchor: Option<(f32, f32)>,
    popover_pinned: bool,
    resolved_refs: &[PopoverRefView],
    popover_thumb: Option<Arc<RenderImage>>,
    link_card: Option<InternalLinkCard<'_>>,
    floating_bar: Option<Div>,
    floating_bar_anchor: Option<(f32, f32)>,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> Div {
    if let (Some(pop), Some((ax, ay))) = (popover, popover_anchor) {
        let action_dispatch = Rc::clone(dispatch);
        let on_popover_action = move |act: PopoverAction, window: &mut Window, cx: &mut App| {
            action_dispatch(ReadingViewAction::Popover(act), window, cx);
        };
        let card = match (pop, link_card) {
            (ActiveReaderPopover::InternalLink { .. }, Some(lc)) => {
                render_internal_link_card(lc, popover_pinned, theme, on_popover_action)
            }
            _ => render_citation_popover(
                pop,
                resolved_refs,
                popover_thumb,
                popover_pinned,
                theme,
                on_popover_action,
            ),
        };
        let hover_dispatch = Rc::clone(dispatch);
        let host = div()
            .id("reading-hover-card")
            .occlude()
            .pt(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_hover(move |hovered: &bool, window, cx| {
                hover_dispatch(ReadingViewAction::CardHover(*hovered), window, cx);
            })
            .child(card);
        root = root.child(deferred(
            anchored()
                .position(gpui::point(px(ax - 12.0), px(ay)))
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(8.))
                .child(host),
        ));
    }

    if let (Some(bar), Some((fx, fy))) = (floating_bar, floating_bar_anchor) {
        let host = div()
            .id("reading-selection-bar")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(bar);
        root = root.child(deferred(
            anchored()
                .position(gpui::point(px(fx - 20.0), px(fy + 10.0)))
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(10.))
                .child(host),
        ));
    }

    root
}

fn render_reading_lightbox(
    lb: &ReadingLightbox,
    lightbox_scroll: &ScrollHandle,
    body_font: &SharedString,
    font_size: f32,
    palette: ReadingPalette,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> gpui::Stateful<Div> {
    let scrim_cb = Rc::clone(dispatch);
    let close_cb = Rc::clone(dispatch);
    let pdf_cb = Rc::clone(dispatch);
    let zoom_out_cb = Rc::clone(dispatch);
    let zoom_reset_cb = Rc::clone(dispatch);
    let zoom_in_cb = Rc::clone(dispatch);
    let page_index = lb.page_index;
    let has_visual = lb.image.is_some() || lb.table.is_some();
    let zoom_readout = match lb.zoom {
        None => zn_ui_theme::tr(zn_i18n::MsgId::ReaderZoomFitShort).to_string(),
        Some(z) => format!("{}%", (z * 100.0).round() as i32),
    };
    let hover_bg = palette.hover_bg;
    let mut panel = div()
        .id("reading-lightbox-panel")
        .debug_selector(|| "reading-lightbox-panel".into())
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .max_w(px(1160.))
        .when(has_visual, |d| d.h_full().max_h(px(860.)))
        .when(!has_visual, |d| d.max_h_full())
        .gap(px(12.))
        .p(px(16.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(palette.rule_color)
        .bg(palette.paper_bg)
        .shadow(theme.raised_shadow())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(lightbox_zoom_layer(Rc::clone(dispatch)))
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(14. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(lb.label.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(2.))
                                .px(px(4.))
                                .py(px(2.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(palette.rule_color)
                                .bg(palette.figure_frame_bg)
                                .child(
                                    div()
                                        .id("reading-lightbox-zoom-out")
                                        .debug_selector(|| "reading-lightbox-zoom-out".into())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(24.))
                                        .rounded(px(theme.radius_sm))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(move |_, window, cx| {
                                            zoom_out_cb(
                                                ReadingViewAction::ZoomLightbox(1.0 / 1.2),
                                                window,
                                                cx,
                                            );
                                        })
                                        .child(icon("zoom-out", 14., palette.ink)),
                                )
                                .child(
                                    div()
                                        .id("reading-lightbox-zoom-readout")
                                        .debug_selector(|| "reading-lightbox-zoom-readout".into())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .h(px(24.))
                                        .min_w(px(44.))
                                        .px(px(6.))
                                        .rounded(px(theme.radius_sm))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(move |_, window, cx| {
                                            zoom_reset_cb(
                                                ReadingViewAction::ResetLightboxZoom,
                                                window,
                                                cx,
                                            );
                                        })
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.ink)
                                        .whitespace_nowrap()
                                        .child(zoom_readout),
                                )
                                .child(
                                    div()
                                        .id("reading-lightbox-zoom-in")
                                        .debug_selector(|| "reading-lightbox-zoom-in".into())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(24.))
                                        .rounded(px(theme.radius_sm))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(move |_, window, cx| {
                                            zoom_in_cb(
                                                ReadingViewAction::ZoomLightbox(1.2),
                                                window,
                                                cx,
                                            );
                                        })
                                        .child(icon("zoom-in", 14., palette.ink)),
                                ),
                        )
                        .child(
                            div()
                                .id("reading-lightbox-pdf")
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    pdf_cb(
                                        ReadingViewAction::JumpToPdfPage(page_index),
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(12. * theme.scale))
                                .text_color(palette.accent)
                                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderShowInPdfPage,
                    &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                )),
                        )
                        .child(
                            div()
                                .id("reading-lightbox-close")
                                .debug_selector(|| "reading-lightbox-close".into())
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    close_cb(ReadingViewAction::CloseFigure, window, cx);
                                })
                                .text_size(px(12. * theme.scale))
                                .text_color(palette.muted_ink)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonClose)),
                        ),
                ),
        );
    if let Some(image) = lb.image.as_ref() {
        if let Some(scale) = lb.zoom {
            let sz = image.size(0);
            let raw_w = (sz.width.0.max(1) as f32).max(1.0);
            let raw_h = (sz.height.0.max(1) as f32).max(1.0);
            let nat_w = (raw_w / 2.0).max(240.0);
            let nat_h = (nat_w * (raw_h / raw_w)).max(120.0);
            let disp_w = (nat_w * scale).round().max(64.0);
            let disp_h = (nat_h * scale).round().max(64.0);
            panel = panel.child(
                div()
                    .id("reading-lightbox-viewport")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .overflow_x_scroll()
                    .overflow_y_scroll()
                    .track_scroll(lightbox_scroll)
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(palette.rule_color)
                    .bg(palette.figure_frame_bg)
                    .p(px(12.))
                    .child(img(image.clone()).w(px(disp_w)).h(px(disp_h)).flex_none()),
            );
        } else {
            panel = panel.child(
                div()
                    .id("reading-lightbox-viewport")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(palette.rule_color)
                    .bg(palette.figure_frame_bg)
                    .p(px(12.))
                    .child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            );
        }
    } else if let Some(tbl) = lb.table.as_ref() {
        let scale = lb.zoom.unwrap_or(1.0);
        let base_cell_sz = (font_size - 2.5).max(12.0);
        let min_col_w = lb.zoom.map(|z| {
            let base_col_w = (760.0 / tbl.headers.len().max(1) as f32).clamp(90.0, 240.0);
            (base_col_w * z).clamp(56.0, 960.0)
        });
        let table_el = render_booktabs_table(
            &tbl.headers,
            &tbl.rows,
            body_font,
            base_cell_sz,
            scale,
            min_col_w,
            palette.ink,
            palette.muted_ink,
            palette.rule_color,
            palette.strong_rule_color,
            palette.table_header_bg,
            palette.table_alt_bg,
        );
        panel = panel.child(
            div()
                .id("reading-lightbox-viewport")
                .flex()
                .flex_1()
                .flex_col()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_x_scroll()
                .overflow_y_scroll()
                .track_scroll(lightbox_scroll)
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(palette.rule_color)
                .bg(palette.figure_frame_bg)
                .p(px(12.))
                .child(table_el),
        );
    }
    if !lb.caption.trim().is_empty() {
        panel = panel.child(
            div()
                .id("reading-lightbox-caption")
                .occlude()
                .flex_none()
                .max_h(px(130.))
                .overflow_y_scroll()
                .font_family(body_font.clone())
                .text_size(px((font_size - 2.0).max(12.5)))
                .line_height(px(((font_size - 2.0).max(12.5) * 1.5).round()))
                .text_color(palette.muted_ink)
                .child(lb.caption.trim().to_owned()),
        );
    }
    div()
        .id("reading-lightbox")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(28.))
        .bg(with_alpha(rgb(0x000000).into(), 0.62))
        .on_click(move |_, window, cx| {
            scrim_cb(ReadingViewAction::CloseFigure, window, cx);
        })
        .child(panel)
}
