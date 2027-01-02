use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext as _, Bounds, ClickTiming, Context, Div, Element, ElementId, Entity,
    FontWeight, GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement,
    LayoutId, MouseButton, ObjectFit, ParentElement, Pixels, Render, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement, Style, Styled, StyledImage, Window, div, img, px,
    relative,
};
use zn_ui_theme::{
    ThemeTokens, WhenExt, ZnTextInput, icon, parse_hex_color, v_divider, with_alpha,
};

use crate::reader_view::ReaderView;
use crate::right_panel::{
    RightPanelAction, RightPanelProps, RightPanelTab, render_cited_by_tab, render_figures_tab,
    render_info_tab, render_references_tab,
};
use crate::session_and_ops::summarize_pdf_pages;

/// Fallback viewport height (px) before the scroll container's first layout pass.
pub(crate) const SIDEBAR_FALLBACK_VIEWPORT_H: f32 = 800.0;
/// Overscan (px) above and below the viewport for fixed-height sidebar lists.
pub(crate) const SIDEBAR_OVERSCAN_PX: f32 = 400.0;
/// Generous overscan (px) above and below the viewport for estimated-height card lists.
pub(crate) const SIDEBAR_ESTIMATED_OVERSCAN_PX: f32 = 600.0;
/// Minimum row count before applying virtualization to variable/secondary sidebar lists.
pub(crate) const SIDEBAR_VIRTUALIZE_THRESHOLD: usize = 24;

/// Ordered render segment for a virtualized sidebar list (spacers + mounted index ranges).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WindowSegment {
    Spacer(f32),
    Range(std::ops::Range<usize>),
}

/// Reads positive scroll offset (relative to top padding) and viewport height from a `ScrollHandle`.
pub(crate) fn scroll_metrics(scroll_handle: &ScrollHandle, pad_top_px: f32) -> (f32, f32) {
    let scroll_y = ((-f32::from(scroll_handle.offset().y)) - pad_top_px).max(0.0);
    let viewport_h = f32::from(scroll_handle.bounds().size.height);
    (scroll_y, viewport_h)
}

/// Computes `(start_idx, end_idx, top_spacer_px, bottom_spacer_px)` for a uniform-stride vertical
/// list so only visible rows plus overscan are mounted while preserving exact total scroll height.
pub(crate) fn visible_fixed_window(
    total: usize,
    row_stride: f32,
    scroll_y: f32,
    viewport_h: f32,
    overscan_px: f32,
) -> (usize, usize, f32, f32) {
    if total == 0 {
        return (0, 0, 0.0, 0.0);
    }
    if !row_stride.is_finite() || row_stride <= 0.0 {
        return (0, total, 0.0, 0.0);
    }

    let clamped_scroll = if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    };
    let effective_vp_h = if !viewport_h.is_finite() || viewport_h <= 1.0 {
        SIDEBAR_FALLBACK_VIEWPORT_H
    } else {
        viewport_h
    };
    let overscan = if overscan_px.is_finite() {
        overscan_px.max(0.0)
    } else {
        0.0
    };

    let total_height = total as f32 * row_stride;
    let max_scroll = (total_height - effective_vp_h).max(0.0);
    let effective_scroll = clamped_scroll.min(max_scroll);

    let win_top = (effective_scroll - overscan).max(0.0);
    let win_bot = effective_scroll + effective_vp_h + overscan;

    let start_idx = ((win_top / row_stride).floor() as usize).min(total.saturating_sub(1));
    let end_idx = ((win_bot / row_stride).ceil() as usize)
        .max(start_idx + 1)
        .min(total);

    let top_spacer_px = start_idx as f32 * row_stride;
    let bottom_spacer_px = (total - end_idx) as f32 * row_stride;
    (start_idx, end_idx, top_spacer_px, bottom_spacer_px)
}

/// Scroll offset that brings the row spanning `row_top..row_top + row_h` into a viewport
/// `viewport_h` px tall now scrolled to `scroll_y` (all in content px), or `None` when the row is
/// already fully in view. A row partly in view is moved just inside the nearer edge, `margin` px
/// in, so following steady scrolling moves the list smoothly; a row out of view is centred.
pub(crate) fn follow_row_scroll(
    row_top: f32,
    row_h: f32,
    scroll_y: f32,
    viewport_h: f32,
    margin: f32,
) -> Option<f32> {
    if ![row_top, row_h, scroll_y, viewport_h, margin]
        .iter()
        .all(|v| v.is_finite())
        || viewport_h <= 0.0
    {
        return None;
    }
    let row_bottom = row_top + row_h.max(0.0);
    let view_bottom = scroll_y + viewport_h;
    if row_top >= scroll_y && row_bottom <= view_bottom {
        return None;
    }
    let target = if row_bottom <= scroll_y || row_top >= view_bottom {
        row_top + row_h / 2.0 - viewport_h / 2.0
    } else if row_top < scroll_y || row_h + 2.0 * margin > viewport_h {
        row_top - margin
    } else {
        row_bottom + margin - viewport_h
    };
    Some(target.max(0.0))
}

/// Adjusts a stride-based spacer height (`skipped * (item_h + gap)`) for a flex-col container
/// with `.gap(px(gap_px))`, compensating for the flex gap inserted next to the spacer.
pub(crate) fn gap_adjusted_spacer(raw_spacer_px: f32, gap_px: f32) -> f32 {
    if raw_spacer_px <= 0.0 {
        0.0
    } else {
        (raw_spacer_px - gap_px).max(0.0)
    }
}

/// Builds an ordered sequence of mounted ranges and gap-adjusted spacers covering `start_idx..end_idx`
/// plus any valid `pinned` indices (e.g., active edit/tag/expanded cards) in natural sorted order.
pub(crate) fn build_window_segments(
    total: usize,
    start_idx: usize,
    end_idx: usize,
    pinned: &[usize],
    row_stride: f32,
    gap_px: f32,
) -> Vec<WindowSegment> {
    if total == 0 {
        return Vec::new();
    }
    let start = start_idx.min(total);
    let end = end_idx.clamp(start, total);

    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(1 + pinned.len());
    if start < end {
        ranges.push((start, end));
    }
    for &idx in pinned {
        if idx < total {
            ranges.push((idx, idx + 1));
        }
    }
    if ranges.is_empty() {
        return Vec::new();
    }

    ranges.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }

    let mut segments = Vec::with_capacity(merged.len() * 2 + 1);
    let mut cursor = 0usize;
    for (s, e) in merged {
        if s > cursor {
            let skipped = s - cursor;
            let spacer_h = gap_adjusted_spacer(skipped as f32 * row_stride, gap_px);
            if spacer_h > 0.0 {
                segments.push(WindowSegment::Spacer(spacer_h));
            }
        }
        segments.push(WindowSegment::Range(s..e));
        cursor = e;
    }
    if cursor < total {
        let skipped = total - cursor;
        let spacer_h = gap_adjusted_spacer(skipped as f32 * row_stride, gap_px);
        if spacer_h > 0.0 {
            segments.push(WindowSegment::Spacer(spacer_h));
        }
    }
    segments
}

/// Standard Zotero 5-color highlight palette used in the Annotations color filter strip.
pub const ANNOTATION_FILTER_COLORS: [(&str, &str); 5] = [
    ("Yellow", "#ffd400"),
    ("Red", "#ff6666"),
    ("Green", "#5fb236"),
    ("Blue", "#2ea8e5"),
    ("Purple", "#a28ae5"),
];

/// Quick-pick annotation tags surfaced inside the inline `+ Tag` picker.
pub const PRESET_ANNOTATION_TAGS: [&str; 3] = ["key-finding", "methods", "follow-up"];

/// Decoupled state and callbacks for the enhanced Annotations sidebar tab.
pub struct SidebarAnnotationsControls {
    /// Active color filter hex (e.g. `Some("#ffd400".into())`), or `None` for All.
    pub filter_color: Option<String>,
    /// Annotation ID whose inline `+ Tag` picker is currently expanded.
    pub tagging_annotation_id: Option<String>,
    /// Optional inline text input shown in the expanded `+ Tag` picker.
    pub tag_input: Option<Entity<ZnTextInput>>,
    /// Whether the `"Save to PDF"` action is currently available/highlighted.
    pub can_save_to_pdf: bool,
    /// Invoked when the user picks `All` (`None`) or a color filter dot (`Some(hex)`).
    pub on_filter_color: Rc<dyn Fn(&mut ReaderView, Option<String>, &mut Context<ReaderView>)>,
    /// Invoked when the user toggles the inline `+ Tag` picker for an annotation.
    pub on_toggle_tag_editor:
        Rc<dyn Fn(&mut ReaderView, Option<String>, &mut Window, &mut Context<ReaderView>)>,
    /// Invoked to add `(annotation_id, tag)` to an annotation.
    pub on_add_tag: Rc<dyn Fn(&mut ReaderView, String, String, &mut Context<ReaderView>)>,
    /// Invoked to remove `(annotation_id, tag)` from an annotation.
    pub on_remove_tag: Rc<dyn Fn(&mut ReaderView, String, String, &mut Context<ReaderView>)>,
    /// Invoked to delete an annotation by `annotation_id`.
    pub on_delete_annotation: Rc<dyn Fn(&mut ReaderView, String, &mut Context<ReaderView>)>,
    /// Invoked when the user clicks `"Save to PDF"` in the Annotations tab header.
    pub on_save_to_pdf: Rc<dyn Fn(&mut ReaderView, &mut Context<ReaderView>)>,
    /// Invoked to create a child note from the selected visible annotations.
    pub on_note_from_annotations:
        Rc<dyn Fn(&mut ReaderView, Vec<String>, &mut Context<ReaderView>)>,
}

impl Default for SidebarAnnotationsControls {
    fn default() -> Self {
        Self {
            filter_color: None,
            tagging_annotation_id: None,
            tag_input: None,
            can_save_to_pdf: true,
            on_filter_color: Rc::new(|_, _, _| {}),
            on_toggle_tag_editor: Rc::new(|_, _, _, _| {}),
            on_add_tag: Rc::new(|_, _, _, _| {}),
            on_remove_tag: Rc::new(|_, _, _, _| {}),
            on_delete_annotation: Rc::new(|_, _, _| {}),
            on_save_to_pdf: Rc::new(|_, _| {}),
            on_note_from_annotations: Rc::new(|_, _, _| {}),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Thumbnails,
    Outline,
    Annotations,
    FindResults,
    References,
    CitedBy,
    Figures,
    Info,
}

impl SidebarTab {
    pub const NAV_TABS: &'static [SidebarTab] = &[
        SidebarTab::Thumbnails,
        SidebarTab::Outline,
        SidebarTab::Annotations,
        SidebarTab::FindResults,
    ];

    pub const EXTRA_TABS: &'static [SidebarTab] = &[
        SidebarTab::References,
        SidebarTab::CitedBy,
        SidebarTab::Figures,
        SidebarTab::Info,
    ];

    pub const ALL: &'static [SidebarTab] = &[
        SidebarTab::Thumbnails,
        SidebarTab::Outline,
        SidebarTab::Annotations,
        SidebarTab::FindResults,
        SidebarTab::References,
        SidebarTab::CitedBy,
        SidebarTab::Figures,
        SidebarTab::Info,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Thumbnails => "thumbnails",
            Self::Outline => "outline",
            Self::Annotations => "annotations",
            Self::FindResults => "find",
            Self::References => "references",
            Self::CitedBy => "cited-by",
            Self::Figures => "figures",
            Self::Info => "info",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "thumbnails" => Some(Self::Thumbnails),
            "outline" => Some(Self::Outline),
            "annotations" => Some(Self::Annotations),
            "find" => Some(Self::FindResults),
            "references" => Some(Self::References),
            "cited-by" => Some(Self::CitedBy),
            "figures" => Some(Self::Figures),
            "info" => Some(Self::Info),
            _ => None,
        }
    }

    pub fn from_right_panel_tab(tab: RightPanelTab) -> Self {
        match tab {
            RightPanelTab::References => Self::References,
            RightPanelTab::CitedBy => Self::CitedBy,
            RightPanelTab::Figures => Self::Figures,
            RightPanelTab::Info => Self::Info,
        }
    }

    pub fn as_right_panel_tab(self) -> Option<RightPanelTab> {
        match self {
            Self::References => Some(RightPanelTab::References),
            Self::CitedBy => Some(RightPanelTab::CitedBy),
            Self::Figures => Some(RightPanelTab::Figures),
            Self::Info => Some(RightPanelTab::Info),
            _ => None,
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Thumbnails => "layout-grid",
            Self::Outline => "list-tree",
            Self::Annotations => "highlighter",
            Self::FindResults => "search",
            Self::References => "book-open",
            Self::CitedBy => "quote",
            Self::Figures => "image",
            Self::Info => "info",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Thumbnails => "Thumbnails",
            Self::Outline => "Outline",
            Self::Annotations => "Annotations",
            Self::FindResults => "Find Results",
            Self::References => "References",
            Self::CitedBy => "Cited by",
            Self::Figures => "Figures",
            Self::Info => "Info",
        }
    }

    pub fn label_tr(self) -> SharedString {
        zn_ui_theme::tr(match self {
            Self::Thumbnails => zn_i18n::MsgId::ReaderTabThumbnails,
            Self::Outline => zn_i18n::MsgId::ReaderTabOutline,
            Self::Annotations => zn_i18n::MsgId::ReaderTabAnnotations,
            Self::FindResults => zn_i18n::MsgId::ReaderTabFindResults,
            Self::References => zn_i18n::MsgId::ReaderTabReferences,
            Self::CitedBy => zn_i18n::MsgId::ReaderTabCitedBy,
            Self::Figures => zn_i18n::MsgId::ReaderTabFigures,
            Self::Info => zn_i18n::MsgId::ReaderTabInfo,
        })
    }
}

struct SidebarTabTooltip(SharedString);

impl Render for SidebarTabTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(240.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

fn sidebar_tab_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| SidebarTabTooltip(text.clone())).into()
}

/// Invisible full-size overlay element recording each sidebar tab button's painted bounds.
struct SidebarTabBoundsTracker {
    tab_id: &'static str,
    bounds_map: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
}

impl Element for SidebarTabBoundsTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        self.bounds_map.borrow_mut().insert(self.tab_id, bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

fn render_tab_button(
    tab: SidebarTab,
    active_tab: SidebarTab,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    bounds_map: &Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let active = active_tab == tab;
    let fg = if active {
        theme.primary
    } else {
        theme.muted_foreground
    };
    let active_bg = theme.primary_soft;
    let active_border = theme.primary_line;

    div()
        .id(SharedString::from(format!("reader-sb-tab-{}", tab.id())))
        .relative()
        .flex()
        .flex_none()
        .size(px(26.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(active_bg).border_1().border_color(active_border)
        })
        .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
        .tooltip(sidebar_tab_tooltip(tab.label_tr()))
        .click_timing(ClickTiming::Press)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.sidebar_tab = tab;
            if tab == SidebarTab::FindResults {
                this.needs_sidebar_find_focus = true;
            }
            this.persist_session();
            cx.notify();
        }))
        .child(icon(tab.icon_name(), 14., fg))
        .child(div().absolute().inset_0().child(SidebarTabBoundsTracker {
            tab_id: tab.id(),
            bounds_map: Rc::clone(bounds_map),
        }))
}

#[allow(dead_code)]
pub fn render_sidebar(
    view: &mut ReaderView,
    theme: &ThemeTokens,
    sidebar_scroll: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Div {
    let defaults = SidebarAnnotationsControls::default();
    render_sidebar_with_controls(view, theme, sidebar_scroll, &defaults, cx)
}

pub fn render_sidebar_with_controls(
    view: &mut ReaderView,
    theme: &ThemeTokens,
    sidebar_scroll: &ScrollHandle,
    controls: &SidebarAnnotationsControls,
    cx: &mut Context<ReaderView>,
) -> Div {
    let active_tab = view.sidebar_tab;
    let hover_bg = with_alpha(theme.foreground, 0.06);

    let mut tab_strip = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .w_full()
        .min_h(px(36.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(4.))
        .py(px(4.))
        .gap(px(2.));

    for &tab in SidebarTab::NAV_TABS {
        tab_strip = tab_strip.child(render_tab_button(
            tab,
            active_tab,
            theme,
            hover_bg,
            &view.sidebar_tab_bounds,
            cx,
        ));
    }

    tab_strip = tab_strip.child(v_divider(16., theme).id("reader-sb-tab-divider"));

    for &tab in SidebarTab::EXTRA_TABS {
        tab_strip = tab_strip.child(render_tab_button(
            tab,
            active_tab,
            theme,
            hover_bg,
            &view.sidebar_tab_bounds,
            cx,
        ));
    }

    let header_right = if active_tab == SidebarTab::Annotations {
        let on_save_to_pdf = Rc::clone(&controls.on_save_to_pdf);
        let save_fg = if controls.can_save_to_pdf {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let save_bg = if controls.can_save_to_pdf {
            theme.primary_soft
        } else {
            theme.muted
        };
        let save_border = if controls.can_save_to_pdf {
            theme.primary_line
        } else {
            theme.border
        };
        let save_hover = with_alpha(theme.primary, 0.18);

        div()
            .id("reader-ann-save-to-pdf")
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .h(px(22.))
            .px(px(7.))
            .rounded(px(theme.radius_sm))
            .bg(save_bg)
            .border_1()
            .border_color(save_border)
            .cursor_pointer()
            .hover(move |s| s.bg(save_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                (on_save_to_pdf)(this, cx);
            }))
            .child(icon("save", 11., save_fg))
            .child(
                div()
                    .text_size(px(10.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(save_fg)
                    .whitespace_nowrap()
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSaveToPdf)),
            )
            .into_any_element()
    } else {
        div()
            .text_size(px(10.5 * theme.scale))
            .text_color(theme.muted_foreground)
            .child(match active_tab {
                SidebarTab::Thumbnails => zn_i18n::tf(
                    zn_i18n::MsgId::ReaderPagesShort,
                    &[("count", zn_i18n::Arg::Int(view.page_count() as i64))],
                ),
                SidebarTab::Outline => {
                    format!("{}", view.doc.as_ref().map_or(0, |d| d.outline.len()))
                }
                SidebarTab::Annotations => format!("{}", view.annotations.len()),
                SidebarTab::FindResults => format!("{}", view.find_matches.len()),
                SidebarTab::References => format!("{}", view.doc_analysis.references.len()),
                SidebarTab::CitedBy => format!("{}", view.doc_analysis.cited_by.len()),
                SidebarTab::Figures => format!("{}", view.doc_analysis.figures.len()),
                SidebarTab::Info => String::new(),
            })
            .into_any_element()
    };

    let tab_title = zn_ui_theme::rtl::LogicalStyled::flex_row_dir(
        div().flex().flex_none(),
        theme.dir,
    )
        .items_center()
        .justify_between()
        .gap(px(6.))
        .px(px(10.))
        .py(px(6.))
        .bg(theme.section_header_bg())
        .border_b_1()
        .border_color(theme.section_header_border())
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(active_tab.label_tr()),
        )
        .child(header_right);

    let body = match active_tab {
        SidebarTab::Thumbnails => {
            render_thumbnails_body(view, theme, sidebar_scroll, cx).into_any_element()
        }
        SidebarTab::Outline => {
            render_outline_body(view, theme, sidebar_scroll, cx).into_any_element()
        }
        SidebarTab::Annotations => {
            render_annotations_body(view, theme, sidebar_scroll, controls, cx).into_any_element()
        }
        SidebarTab::FindResults => {
            render_find_results_body(view, theme, sidebar_scroll, cx).into_any_element()
        }
        SidebarTab::References | SidebarTab::CitedBy | SidebarTab::Figures | SidebarTab::Info => {
            let item_detail = view.state.read(cx).selected_detail.clone();
            let page_ops_summary = view.doc.as_deref().map(summarize_pdf_pages);
            let rp_tab = active_tab
                .as_right_panel_tab()
                .unwrap_or(RightPanelTab::References);
            let props = RightPanelProps {
                active_tab: rp_tab,
                analysis: &view.doc_analysis,
                figure_thumbs: &view.figure_thumbs,
                filter_query: &view.ref_filter_query,
                hide_in_library: view.hide_in_library,
                expanded_ref_index: view.expanded_ref_index,
                filter_input: view.ref_filter_input.clone(),
                item_detail: item_detail.as_ref(),
                item_title: &view.title,
                page_ops_summary,
                current_page: view.current_page,
            };
            let entity = cx.entity();
            let on_action = move |act: RightPanelAction, _win: &mut Window, cx: &mut App| {
                entity.update(cx, |this, cx| this.handle_right_panel_action(act, cx));
            };
            match rp_tab {
                RightPanelTab::References => {
                    render_references_tab(&props, theme, Some(sidebar_scroll), on_action)
                }
                RightPanelTab::CitedBy => {
                    render_cited_by_tab(&props, theme, Some(sidebar_scroll), on_action)
                }
                RightPanelTab::Figures => {
                    render_figures_tab(&props, theme, Some(sidebar_scroll), on_action)
                }
                RightPanelTab::Info => render_info_tab(&props, theme, on_action),
            }
            .into_any_element()
        }
    };

    div()
        .flex()
        .flex_none()
        .flex_col()
        .w(px(236.))
        .h_full()
        .min_h_0()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.card)
        .child(tab_strip)
        .child(tab_title)
        .child(body)
}

fn render_thumbnails_body(
    view: &mut ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let page_count = view.page_count();
    let current_page = view.current_page;
    let rotation = view.rotation;
    let appearance = view.appearance;
    let paper_bg = appearance.paper_color();
    let thumb_w = 124.0f32;
    let pad_y = 10.0f32;
    let gap_px = 10.0f32;
    let label_h = (15.0 * theme.scale).ceil();

    let mut list = div()
        .id("reader-sb-thumbs")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .items_center()
        .py(px(pad_y))
        .gap(px(gap_px));

    if page_count == 0 {
        return list.child(empty_sidebar_state(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNoPagesToPreview).as_ref(), theme));
    }

    let (base_pw, base_ph) = view
        .doc
        .as_ref()
        .map(|d| d.rotated_dims(0, rotation))
        .unwrap_or((612.0, 792.0));
    let base_thumb_h = (thumb_w * (base_ph / base_pw)).clamp(64.0, 210.0);
    // Card height = py(6.)*2 + frame(base_thumb_h) + gap(4.) + label(label_h); stride adds list gap.
    let row_stride = base_thumb_h + 16.0 + label_h + gap_px;

    // Keep the current page's thumbnail in view while the pages scroll. Only when the page
    // changes, so the list can still be scrolled by hand to look at other pages.
    if view.thumbs_followed_page != Some(current_page) {
        view.thumbs_followed_page = Some(current_page);
        let laid_out_h = f32::from(scroll_handle.bounds().size.height);
        let viewport_h = if laid_out_h > 1.0 {
            laid_out_h
        } else {
            SIDEBAR_FALLBACK_VIEWPORT_H
        };
        let row_top = pad_y + current_page.min(page_count - 1) as f32 * row_stride;
        let scroll_now = (-f32::from(scroll_handle.offset().y)).max(0.0);
        if let Some(target) =
            follow_row_scroll(row_top, row_stride - gap_px, scroll_now, viewport_h, gap_px)
        {
            let content_h = pad_y * 2.0 + page_count as f32 * row_stride - gap_px;
            let target = target.min((content_h - viewport_h).max(0.0));
            scroll_handle.set_offset(gpui::point(px(0.), px(-target)));
        }
    }

    let (scroll_y, viewport_h) = scroll_metrics(scroll_handle, pad_y);
    let (start_idx, end_idx, raw_top, raw_bottom) = visible_fixed_window(
        page_count,
        row_stride,
        scroll_y,
        viewport_h,
        SIDEBAR_OVERSCAN_PX,
    );
    let top_spacer = gap_adjusted_spacer(raw_top, gap_px);
    let bottom_spacer = gap_adjusted_spacer(raw_bottom, gap_px);

    // Sync the visible raw-page window first so the bounded thumbnail scheduler prioritizes
    // on-screen thumbnails (and evicts off-screen entries before visible ones when full).
    view.sync_visible_thumbnail_pages(start_idx..end_idx);

    // Request thumbnails lazily for the visible window plus a small band around current_page.
    for idx in start_idx..end_idx {
        view.ensure_thumbnail_rendered(idx, cx);
    }
    let cur_lo = current_page.saturating_sub(2);
    let cur_hi = (current_page + 4).min(page_count);
    for idx in cur_lo..cur_hi {
        if idx < start_idx || idx >= end_idx {
            view.ensure_thumbnail_rendered(idx, cx);
        }
    }

    if top_spacer > 0.0 {
        list = list.child(div().w_full().h(px(top_spacer)).flex_none());
    }

    let hover_bg = with_alpha(theme.foreground, 0.05);
    for page_idx in start_idx..end_idx {
        let (pw, ph) = view
            .doc
            .as_ref()
            .map(|d| d.rotated_dims(page_idx, rotation))
            .unwrap_or((612.0, 792.0));
        let thumb_h = (thumb_w * (ph / pw)).clamp(64.0, 210.0);
        let is_current = page_idx == current_page;
        let thumb_img = view.best_instant_thumbnail(page_idx);

        let mut frame = div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(thumb_w))
            .h(px(thumb_h))
            .rounded(px(theme.radius_sm))
            .overflow_hidden()
            .bg(paper_bg)
            .border_1()
            .border_color(if is_current {
                theme.primary
            } else {
                theme.border
            })
            .shadow(theme.sm_shadow());

        if let Some(thumb) = thumb_img {
            frame = frame.child(
                img(thumb)
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            let muted_ink = appearance.reading_muted_color();
            let title_rule = with_alpha(muted_ink, 0.32);
            let body_rule = with_alpha(muted_ink, 0.20);
            frame = frame.child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.5))
                            .child(div().h(px(4.)).w(relative(0.68)).rounded_full().bg(title_rule))
                            .child(div().h(px(2.5)).w(relative(0.92)).rounded_full().bg(body_rule))
                            .child(div().h(px(2.5)).w(relative(0.84)).rounded_full().bg(body_rule))
                            .child(div().h(px(2.5)).w(relative(0.76)).rounded_full().bg(body_rule)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(div().h(px(2.5)).w(relative(0.88)).rounded_full().bg(body_rule))
                            .child(div().h(px(2.5)).w(relative(0.62)).rounded_full().bg(body_rule)),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.5))
                                    .rounded(px(theme.radius_sm))
                                    .bg(with_alpha(paper_bg, 0.88))
                                    .text_size(px(11. * theme.scale))
                                    .text_color(muted_ink)
                                    .child(format!("{}", page_idx + 1)),
                            ),
                    ),
            );
        }

        list = list.child(
            div()
                .id(SharedString::from(format!("reader-thumb-{page_idx}")))
                .flex()
                .flex_none()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .rounded(px(theme.radius_md))
                .cursor_pointer()
                .when(is_current, |d| d.bg(theme.primary_soft))
                .when(!is_current, |d| d.hover(move |s| s.bg(hover_bg)))
                .click_timing(ClickTiming::Press)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.go_to_page(page_idx, cx);
                }))
                .child(frame)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(label_h))
                        .line_height(px(label_h))
                        .text_size(px(11. * theme.scale))
                        .font_weight(if is_current {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_current {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        })
                        .child(format!("{}", page_idx + 1)),
                ),
        );
    }

    if bottom_spacer > 0.0 {
        list = list.child(div().w_full().h(px(bottom_spacer)).flex_none());
    }

    list
}

fn render_outline_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Stateful<Div> {
    let entries = view
        .doc
        .as_ref()
        .map(|d| d.outline.as_slice())
        .unwrap_or(&[]);
    let current_page = view.current_page;
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let pad_y = 6.0f32;
    let gap_px = 2.0f32;

    let mut list = div()
        .id("reader-sb-outline")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .py(px(pad_y))
        .px(px(6.))
        .gap(px(gap_px));

    if entries.is_empty() {
        return list.child(empty_sidebar_state(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNoOutline).as_ref(), theme));
    }

    let (start_idx, end_idx, top_spacer, bottom_spacer) =
        if entries.len() > SIDEBAR_VIRTUALIZE_THRESHOLD {
            let row_stride = 10.0 + (16.0 * theme.scale).ceil() + gap_px;
            let (scroll_y, viewport_h) = scroll_metrics(scroll_handle, pad_y);
            let (s, e, raw_top, raw_bottom) = visible_fixed_window(
                entries.len(),
                row_stride,
                scroll_y,
                viewport_h,
                SIDEBAR_OVERSCAN_PX,
            );
            (
                s,
                e,
                gap_adjusted_spacer(raw_top, gap_px),
                gap_adjusted_spacer(raw_bottom, gap_px),
            )
        } else {
            (0, entries.len(), 0.0, 0.0)
        };

    if top_spacer > 0.0 {
        list = list.child(div().w_full().h(px(top_spacer)).flex_none());
    }

    for (idx, entry) in entries.iter().enumerate().take(end_idx).skip(start_idx) {
        let target_page = entry.page;
        let clicked_entry = entry.clone();
        let is_current = target_page == current_page;
        let indent = 8.0 + (entry.level.min(4) as f32) * 12.0;

        list = list.child(
            div()
                .id(SharedString::from(format!("reader-outline-{idx}")))
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .pl(px(indent))
                .pr(px(8.))
                .py(px(5.))
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .cursor_pointer()
                .when(is_current, |d| d.bg(theme.primary_soft))
                .when(!is_current, |d| d.hover(move |s| s.bg(hover_bg)))
                .click_timing(ClickTiming::Press)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.jump_to_outline_entry(&clicked_entry, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12. * theme.scale))
                        .font_weight(if entry.level == 0 {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_current {
                            theme.primary
                        } else {
                            theme.foreground
                        })
                        .child(entry.title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("{}", target_page + 1)),
                ),
        );
    }

    if bottom_spacer > 0.0 {
        list = list.child(div().w_full().h(px(bottom_spacer)).flex_none());
    }

    list
}

fn render_annotations_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    controls: &SidebarAnnotationsControls,
    cx: &mut Context<ReaderView>,
) -> Div {
    let total_count = view.annotations.len();
    // Read-only annotations show no controls that would change them.
    let locked = view.annotations_lock.is_some();
    let active_filter = controls
        .filter_color
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let filtered: Vec<(usize, &crate::pdf_engine::ReaderAnnotation)> = view
        .annotations
        .iter()
        .enumerate()
        .filter(|(_, ann)| match active_filter {
            Some(hex) => ann.color.trim().eq_ignore_ascii_case(hex),
            None => true,
        })
        .collect();
    let visible_count = filtered.len();

    // Pinned Color Filter Strip: `All` pill + 5 Zotero highlight color dots + `"Showing M of N"`.
    let on_filter_all = Rc::clone(&controls.on_filter_color);
    let all_active = active_filter.is_none();
    let pill_hover = theme.muted;

    let mut swatch_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .gap(px(4.))
        .child(
            div()
                .id("reader-ann-filter-all")
                .flex()
                .flex_none()
                .h(px(20.))
                .items_center()
                .justify_center()
                .px(px(8.))
                .rounded_full()
                .cursor_pointer()
                .border_1()
                .border_color(if all_active {
                    theme.primary
                } else {
                    theme.border
                })
                .bg(if all_active {
                    theme.primary
                } else {
                    theme.background
                })
                .when(!all_active, |d| d.hover(move |s| s.bg(pill_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (on_filter_all)(this, None, cx);
                }))
                .text_size(px(10. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if all_active {
                    theme.primary_foreground
                } else {
                    theme.muted_foreground
                })
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ListCompactAll)),
        );

    let mut dots = div().flex().flex_row().items_center().gap(px(5.));

    for (idx, (_name, hex)) in ANNOTATION_FILTER_COLORS.iter().enumerate() {
        let dot_color = parse_hex_color(hex).unwrap_or(theme.amber);
        let is_selected = active_filter.is_some_and(|c| c.eq_ignore_ascii_case(hex));
        let on_filter = Rc::clone(&controls.on_filter_color);
        let next_filter = if is_selected {
            None
        } else {
            Some((*hex).to_owned())
        };
        let dot_ring_hover = with_alpha(dot_color, 0.20);

        dots = dots.child(
            div()
                .id(SharedString::from(format!("reader-ann-filter-color-{idx}")))
                .flex()
                .flex_none()
                .size(px(20.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .border_1()
                .border_color(if is_selected {
                    theme.foreground
                } else {
                    gpui::Hsla::transparent_black()
                })
                .when(is_selected, |d| d.bg(with_alpha(dot_color, 0.22)))
                .when(!is_selected, |d| d.hover(move |s| s.bg(dot_ring_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (on_filter)(this, next_filter.clone(), cx);
                }))
                .child(
                    div()
                        .size(px(12.))
                        .rounded_full()
                        .bg(dot_color)
                        .border_1()
                        .border_color(with_alpha(theme.foreground, 0.16)),
                ),
        );
    }

    swatch_row = swatch_row.child(dots);

    let mut status_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .child(
            div()
                .text_size(px(10. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderShowingOfTotal,
                    &[
                        ("visible", zn_i18n::Arg::Int(visible_count as i64)),
                        ("total", zn_i18n::Arg::Int(total_count as i64)),
                    ],
                )),
        );

    if active_filter.is_some() {
        let on_clear = Rc::clone(&controls.on_filter_color);
        status_row = status_row.child(
            div()
                .id("reader-ann-filter-clear")
                .text_size(px(10. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    (on_clear)(this, None, cx);
                }))
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ListClear)),
        );
    }

    let on_note_from_annotations = Rc::clone(&controls.on_note_from_annotations);
    let note_hover = with_alpha(theme.primary, 0.14);
    let note_annotation_ids: Vec<String> = filtered
        .iter()
        .map(|(_, annotation)| annotation.id.clone())
        .collect();
    let mut filter_strip = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .gap(px(5.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(with_alpha(theme.muted, 0.45))
        .child(swatch_row)
        .child(status_row);
    if let Some(reason) = &view.annotations_lock {
        filter_strip = filter_strip.child(
            div()
                .id("reader-ann-read-only")
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(reason.clone()),
        );
    }
    if visible_count > 0 && !locked {
        filter_strip = filter_strip.child(
            div()
                .id("reader-ann-note-from-annotations")
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(move |style| style.bg(note_hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (on_note_from_annotations)(this, note_annotation_ids.clone(), cx);
                }))
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAddNoteFromAnnotations)),
        );
    }

    let hover_bg = with_alpha(theme.foreground, 0.04);
    let mut list = div()
        .id("reader-sb-annots")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(8.))
        .gap(px(8.));

    if view.annotations.is_empty() {
        list = list.child(empty_sidebar_state(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderSidebarNoAnnotsYet).as_ref(),
            theme,
        ));
    } else if filtered.is_empty() {
        list = list.child(empty_sidebar_state(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderSidebarNoAnnotsFilter).as_ref(),
            theme,
        ));
    } else {
        let editing_id = view.editing_annotation_id.clone();
        let tagging_id = controls.tagging_annotation_id.clone();
        let segments = if filtered.len() > SIDEBAR_VIRTUALIZE_THRESHOLD {
            let pad_y = 8.0f32;
            let gap_px = 8.0f32;
            let row_stride = 60.0 + 52.0 * theme.scale;
            let (scroll_y, viewport_h) = scroll_metrics(scroll_handle, pad_y);
            let (start_idx, end_idx, _, _) = visible_fixed_window(
                filtered.len(),
                row_stride,
                scroll_y,
                viewport_h,
                SIDEBAR_ESTIMATED_OVERSCAN_PX,
            );
            let mut pinned = [0usize; 2];
            let mut pinned_len = 0usize;
            if let Some(pos) = editing_id
                .as_deref()
                .and_then(|id| filtered.iter().position(|(_, a)| a.id == id))
            {
                pinned[pinned_len] = pos;
                pinned_len += 1;
            }
            if let Some(pos) = tagging_id
                .as_deref()
                .and_then(|id| filtered.iter().position(|(_, a)| a.id == id))
            {
                pinned[pinned_len] = pos;
                pinned_len += 1;
            }
            build_window_segments(
                filtered.len(),
                start_idx,
                end_idx,
                &pinned[..pinned_len],
                row_stride,
                gap_px,
            )
        } else {
            vec![WindowSegment::Range(0..filtered.len())]
        };

        for segment in segments {
            match segment {
                WindowSegment::Spacer(height) => {
                    list = list.child(div().w_full().h(px(height)).flex_none());
                }
                WindowSegment::Range(range) => {
                    for &(idx, ann) in filtered.iter().skip(range.start).take(range.len()) {
                        let target_page = ann.page_index;
                        let ann_id = ann.id.clone();
                        let part_of_pdf = view.annotation_store.is_pdf_mark(&ann.id);
                        let locked = locked || part_of_pdf;
                        let bar_color = parse_hex_color(&ann.color).unwrap_or(theme.amber);
                        let type_icon = match ann.annotation_type.as_str() {
                            "note" => "sticky-note",
                            "underline" => "underline",
                            "image" | "area" => "square",
                            "ink" => "pen-tool",
                            _ => "highlighter",
                        };
                        let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
                        let comment = ann.comment.clone();
                        let is_editing = editing_id.as_deref() == Some(ann.id.as_str());
                        let is_tagging = tagging_id.as_deref() == Some(ann.id.as_str());

                        let on_delete = Rc::clone(&controls.on_delete_annotation);
                        let del_ann_id = ann_id.clone();
                        let del_hover_bg = with_alpha(theme.destructive, 0.14);

                        let mut content = div()
                            .flex()
                            .flex_1()
                            .flex_col()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(icon(type_icon, 12., bar_color))
                                            .child(
                                                div()
                                                    .text_size(px(10.5 * theme.scale))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.muted_foreground)
                                                    .child(annotation_type_label(
                                                        &ann.annotation_type,
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(theme.radius_sm))
                                                    .bg(theme.muted)
                                                    .text_size(px(10. * theme.scale))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.muted_foreground)
                                                    .child(zn_ui_theme::tf(
                                                        zn_i18n::MsgId::ReaderPageAbbr,
                                                        &[(
                                                            "page",
                                                            zn_i18n::Arg::Int((target_page + 1) as i64),
                                                        )],
                                                    )),
                                            )
                                            .children((!locked).then(|| {
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "reader-ann-del-{idx}"
                                                    )))
                                                    .flex()
                                                    .flex_none()
                                                    .size(px(20.))
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(theme.radius_sm))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(del_hover_bg))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|_, _, _, cx| {
                                                            cx.stop_propagation()
                                                        }),
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        (on_delete)(this, del_ann_id.clone(), cx);
                                                    }))
                                                    .child(icon(
                                                        "trash-2",
                                                        11.,
                                                        theme.muted_foreground,
                                                    ))
                                            })),
                                    ),
                            );

                        if let Some(q) = quote {
                            content = content.child(
                                div()
                                    .font_family(theme.font_title.clone())
                                    .text_size(px(11.5 * theme.scale))
                                    .line_height(px(15.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(format!("“{q}”")),
                            );
                        }

                        if is_editing {
                            let cancel_hover = theme.muted;
                            let save_hover = with_alpha(theme.primary, 0.90);
                            content = content.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w_full()
                                    .gap(px(5.))
                                    .pt(px(2.))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                    )
                                    .child(view.annot_comment_input.clone())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_end()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "reader-ann-cancel-{idx}"
                                                    )))
                                                    .flex()
                                                    .h(px(22.))
                                                    .items_center()
                                                    .px(px(7.))
                                                    .rounded(px(theme.radius_sm))
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(cancel_hover))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.cancel_editing_annotation(cx);
                                                    }))
                                                    .text_size(px(10.5 * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel)),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "reader-ann-save-{idx}"
                                                    )))
                                                    .flex()
                                                    .h(px(22.))
                                                    .items_center()
                                                    .px(px(8.))
                                                    .rounded(px(theme.radius_sm))
                                                    .bg(theme.primary)
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(save_hover))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.save_editing_annotation_comment(cx);
                                                    }))
                                                    .text_size(px(10.5 * theme.scale))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.primary_foreground)
                                                    .gap(px(4.))
                                                    .child(icon(
                                                        "save",
                                                        11.,
                                                        theme.primary_foreground,
                                                    ))
                                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonSave)),
                                            ),
                                    ),
                            );
                        } else if !comment.trim().is_empty() {
                            content = content.child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .line_height(px(15.5 * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(comment.clone()),
                            );
                        } else if !locked {
                            content = content.child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .italic()
                                      .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderClickToAddComment)),
                            );
                        }

                        // Annotation tags (`#tag` pills with remove action) + `+ Tag` toggle.
                        let mut tags_row = div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .pt(px(2.))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            );

                        let rm_hover = with_alpha(theme.foreground, 0.12);
                        for (tag_idx, tag) in ann.tags.iter().enumerate() {
                            let on_rm = Rc::clone(&controls.on_remove_tag);
                            let rm_ann_id = ann_id.clone();
                            let rm_tag = tag.clone();

                            tags_row = tags_row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .h(px(18.))
                                    .pl(px(5.))
                                    .pr(px(3.))
                                    .gap(px(3.))
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .border_1()
                                    .border_color(theme.border_soft)
                                    .child(
                                        div()
                                            .text_size(px(9.5 * theme.scale))
                                            .text_color(theme.secondary_foreground)
                                            .child(format!("#{tag}")),
                                    )
                                    .children((!locked).then(|| {
                                        div()
                                            .id(SharedString::from(format!(
                                                "reader-ann-tag-rm-{idx}-{tag_idx}"
                                            )))
                                            .flex()
                                            .flex_none()
                                            .size(px(12.))
                                            .items_center()
                                            .justify_center()
                                            .rounded_full()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rm_hover))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                (on_rm)(
                                                    this,
                                                    rm_ann_id.clone(),
                                                    rm_tag.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(icon("x", 8.5, theme.muted_foreground))
                                    })),
                            );
                        }

                        let on_toggle_tag = Rc::clone(&controls.on_toggle_tag_editor);
                        let next_tag_target = if is_tagging {
                            None
                        } else {
                            Some(ann_id.clone())
                        };
                        let tag_toggle_hover = theme.muted;

                        tags_row = tags_row.children((!locked).then(|| {
                            div()
                                .id(SharedString::from(format!("reader-ann-tag-toggle-{idx}")))
                                .flex()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .h(px(18.))
                                .px(px(6.))
                                .gap(px(2.))
                                .rounded_full()
                                .border_1()
                                .border_color(if is_tagging {
                                    theme.primary
                                } else {
                                    theme.border
                                })
                                .bg(if is_tagging {
                                    theme.primary_soft
                                } else {
                                    theme.background
                                })
                                .cursor_pointer()
                                .when(!is_tagging, |d| d.hover(move |s| s.bg(tag_toggle_hover)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    (on_toggle_tag)(this, next_tag_target.clone(), window, cx);
                                }))
                                .text_size(px(9.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_tagging {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                })
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlusTag))
                        }));

                        content = content.child(tags_row);
                        if part_of_pdf {
                            content = content.child(
                                div()
                                    .text_size(px(10. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAnnotPartOfPdf)),
                            );
                        }

                        if is_tagging && !locked {
                            let mut picker = div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(px(5.))
                                .p(px(6.))
                                .mt(px(2.))
                                .rounded(px(theme.radius_md))
                                .bg(theme.card)
                                .border_1()
                                .border_color(theme.border_soft)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                );

                            if let Some(tag_input) = &controls.tag_input {
                                let input_handle = tag_input.clone();
                                let on_add_custom = Rc::clone(&controls.on_add_tag);
                                let custom_ann_id = ann_id.clone();
                                let add_btn_hover = with_alpha(theme.primary, 0.90);

                                picker = picker.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .w_full()
                                        .gap(px(4.))
                                        .child(div().flex_1().min_w_0().child(tag_input.clone()))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "reader-ann-tag-add-btn-{idx}"
                                                )))
                                                .flex()
                                                .flex_none()
                                                .h(px(22.))
                                                .items_center()
                                                .px(px(7.))
                                                .rounded(px(theme.radius_sm))
                                                .bg(theme.primary)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(add_btn_hover))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    let raw = input_handle
                                                        .read(cx)
                                                        .text()
                                                        .trim()
                                                        .to_owned();
                                                    let cleaned = raw
                                                        .trim_start_matches('#')
                                                        .trim()
                                                        .to_owned();
                                                    if !cleaned.is_empty() {
                                                        input_handle.update(cx, |inp, cx| {
                                                            inp.set_text("", cx)
                                                        });
                                                        (on_add_custom)(
                                                            this,
                                                            custom_ann_id.clone(),
                                                            cleaned,
                                                            cx,
                                                        );
                                                    }
                                                }))
                                                .text_size(px(10. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary_foreground)
                                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd)),
                                        ),
                                );
                            }

                            let mut presets_row = div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.));

                            let preset_hover = with_alpha(theme.primary, 0.14);
                            for (p_idx, preset) in PRESET_ANNOTATION_TAGS.iter().enumerate() {
                                let has_preset =
                                    ann.tags.iter().any(|t| t.eq_ignore_ascii_case(preset));
                                let on_add_p = Rc::clone(&controls.on_add_tag);
                                let on_rm_p = Rc::clone(&controls.on_remove_tag);
                                let p_ann_id = ann_id.clone();
                                let p_val = (*preset).to_owned();

                                presets_row = presets_row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "reader-ann-tag-preset-{idx}-{p_idx}"
                                        )))
                                        .flex()
                                        .flex_none()
                                        .h(px(18.))
                                        .items_center()
                                        .px(px(6.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(if has_preset {
                                            theme.primary_line
                                        } else {
                                            theme.border
                                        })
                                        .bg(if has_preset {
                                            theme.primary_soft
                                        } else {
                                            theme.background
                                        })
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(preset_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if has_preset {
                                                (on_rm_p)(
                                                    this,
                                                    p_ann_id.clone(),
                                                    p_val.clone(),
                                                    cx,
                                                );
                                            } else {
                                                (on_add_p)(
                                                    this,
                                                    p_ann_id.clone(),
                                                    p_val.clone(),
                                                    cx,
                                                );
                                            }
                                        }))
                                        .text_size(px(9.5 * theme.scale))
                                        .font_weight(if has_preset {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if has_preset {
                                            theme.primary
                                        } else {
                                            theme.secondary_foreground
                                        })
                                        .child(format!("#{preset}")),
                                );
                            }

                            picker = picker.child(presets_row);
                            content = content.child(picker);
                        }

                        let card_border = if is_editing {
                            theme.primary_line
                        } else {
                            theme.border_soft
                        };
                        let card_bg = if is_editing {
                            theme.primary_soft
                        } else {
                            theme.background
                        };

                        list = list.child(
                            div()
                                .id(SharedString::from(format!("reader-ann-{idx}")))
                                .flex()
                                .flex_none()
                                .flex_row()
                                .w_full()
                                .min_w_0()
                                .gap(px(8.))
                                .p(px(8.))
                                .rounded(px(theme.radius_lg))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .cursor_pointer()
                                .when(!is_editing, |d| d.hover(move |s| s.bg(hover_bg)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_annotation_in_sidebar(
                                        ann_id.clone(),
                                        target_page,
                                        comment.clone(),
                                        window,
                                        cx,
                                    );
                                }))
                                .child(div().w(px(3.)).flex_none().rounded_full().bg(bar_color))
                                .child(content),
                        );
                    }
                }
            }
        }
    }

    div()
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .child(filter_strip)
        .child(list)
}

fn render_find_results_body(
    view: &ReaderView,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<ReaderView>,
) -> Div {
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let active_bg = with_alpha(theme.primary, 0.14);
    let has_query = !view.find_query.trim().is_empty();
    let match_count = view.find_matches.len();

    let mut search_box = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .h(px(30.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.input)
        .bg(theme.background)
        .child(icon("search", 13., theme.muted_foreground))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(view.sidebar_find_input.clone()),
        );

    if has_query {
        search_box = search_box.child(
            div()
                .id("reader-sb-find-clear")
                .flex()
                .flex_none()
                .size(px(18.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.clear_find_query(cx);
                }))
                .child(icon("x", 12., theme.muted_foreground)),
        );
    }

    let mut search_header = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .px(px(8.))
        .py(px(8.))
        .gap(px(6.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(with_alpha(theme.muted, 0.35))
        .child(search_box);

    if has_query {
        let status_label = if match_count == 0 {
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderFindNoMatches).to_string()
        } else {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::ReaderFindCurrentOfTotal,
                match_count as u64,
                &[
                    (
                        "current",
                        zn_i18n::Arg::Int((view.active_match_idx + 1) as i64),
                    ),
                    ("count", zn_i18n::Arg::Int(match_count as i64)),
                ],
            )
            .to_string()
        };
        search_header = search_header.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(status_label),
                )
                .when(match_count > 0, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("reader-sb-find-prev")
                                    .flex()
                                    .size(px(20.))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.step_find(-1, cx);
                                    }))
                                    .child(icon("chevron-up", 12., theme.muted_foreground)),
                            )
                            .child(
                                div()
                                    .id("reader-sb-find-next")
                                    .flex()
                                    .size(px(20.))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.step_find(1, cx);
                                    }))
                                    .child(icon("chevron-down", 12., theme.muted_foreground)),
                            ),
                    )
                }),
        );
    }

    let mut list = div()
        .id("reader-sb-find")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .min_w_0()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(6.))
        .gap(px(4.));

    if !has_query {
        list = list.child(empty_sidebar_state(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderSidebarSearchPrompt).as_ref(),
            theme,
        ));
    } else if view.find_matches.is_empty() {
        list = list.child(empty_sidebar_state(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderSidebarNoSearchMatches).as_ref(),
            theme,
        ));
    } else {
        let (start_idx, end_idx, top_spacer, bottom_spacer) =
            if match_count > SIDEBAR_VIRTUALIZE_THRESHOLD {
                let pad_y = 6.0f32;
                let gap_px = 4.0f32;
                let row_stride = 18.0 + 45.0 * theme.scale;
                let (scroll_y, viewport_h) = scroll_metrics(scroll_handle, pad_y);
                let (s, e, raw_top, raw_bottom) = visible_fixed_window(
                    match_count,
                    row_stride,
                    scroll_y,
                    viewport_h,
                    SIDEBAR_ESTIMATED_OVERSCAN_PX,
                );
                (
                    s,
                    e,
                    gap_adjusted_spacer(raw_top, gap_px),
                    gap_adjusted_spacer(raw_bottom, gap_px),
                )
            } else {
                (0, match_count, 0.0, 0.0)
            };

        if top_spacer > 0.0 {
            list = list.child(div().w_full().h(px(top_spacer)).flex_none());
        }

        for (idx, m) in view
            .find_matches
            .iter()
            .enumerate()
            .take(end_idx)
            .skip(start_idx)
        {
            let is_active = idx == view.active_match_idx;
            let page = m.page;
            list = list.child(
                div()
                    .id(SharedString::from(format!("reader-find-hit-{idx}")))
                    .flex()
                    .flex_none()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_l_2()
                    .border_color(if is_active {
                        theme.primary
                    } else {
                        gpui::Hsla::transparent_black()
                    })
                    .cursor_pointer()
                    .when(is_active, |d| d.bg(active_bg))
                    .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.push_nav_history();
                        this.jump_to_find_match(idx, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageNumber,
                    &[("page", zn_i18n::Arg::Int((page + 1) as i64))],
                )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .line_height(px(15.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(crate::reader_view::match_snippet_text(m, theme)),
                    ),
            );
        }

        if bottom_spacer > 0.0 {
            list = list.child(div().w_full().h(px(bottom_spacer)).flex_none());
        }
    }

    div()
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .min_w_0()
        .child(search_header)
        .child(list)
}

fn empty_sidebar_state(msg: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_center()
        .p(px(16.))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_center()
                .text_size(px(12. * theme.scale))
                .line_height(px(17. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(msg.to_owned()),
        )
}

fn annotation_type_label(ty: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match ty {
        "highlight" => MsgId::NoteHighlight,
        "underline" => MsgId::AdvSearchAnnotUnderline,
        "note" => MsgId::ReaderAnnotTypeStickyNote,
        "image" | "area" => MsgId::ReaderAnnotTypeArea,
        "ink" => MsgId::ReaderAnnotTypeDrawing,
        _ => MsgId::ReaderAnnotTypeGeneric,
    })
}

#[cfg(test)]
mod tests {
    use super::follow_row_scroll;

    #[test]
    fn thumbnail_follow_leaves_visible_rows_and_scrolls_to_hidden_ones() {
        let (h, view, margin) = (100.0, 500.0, 10.0);
        // Fully visible: no scroll.
        assert_eq!(follow_row_scroll(200.0, h, 0.0, view, margin), None);
        assert_eq!(follow_row_scroll(400.0, h, 0.0, view, margin), None);
        // Partly below the bottom edge: just enough to show it, plus the margin.
        assert_eq!(follow_row_scroll(450.0, h, 0.0, view, margin), Some(60.0));
        // Partly above the top edge: line it up under the top, less the margin.
        assert_eq!(follow_row_scroll(950.0, h, 1000.0, view, margin), Some(940.0));
        // Out of view (a jump): centred.
        assert_eq!(follow_row_scroll(3000.0, h, 0.0, view, margin), Some(2800.0));
        assert_eq!(follow_row_scroll(100.0, h, 2000.0, view, margin), Some(0.0));
        // Taller than the view: its top shows.
        assert_eq!(follow_row_scroll(450.0, 600.0, 0.0, view, margin), Some(440.0));
        // Nonsense input does nothing.
        assert_eq!(follow_row_scroll(f32::NAN, h, 0.0, view, margin), None);
        assert_eq!(follow_row_scroll(0.0, h, 0.0, 0.0, margin), None);
    }

    use super::{
        SIDEBAR_FALLBACK_VIEWPORT_H, WindowSegment, build_window_segments, gap_adjusted_spacer,
        visible_fixed_window,
    };

    #[test]
    fn visible_fixed_window_handles_empty_list() {
        let (start, end, top, bottom) = visible_fixed_window(0, 200.0, 0.0, 800.0, 400.0);
        assert_eq!((start, end), (0, 0));
        assert_eq!(top, 0.0);
        assert_eq!(bottom, 0.0);
    }

    #[test]
    fn visible_fixed_window_mounts_all_when_fewer_than_viewport() {
        let (start, end, top, bottom) = visible_fixed_window(4, 150.0, 0.0, 800.0, 400.0);
        assert_eq!((start, end), (0, 4));
        assert_eq!(top, 0.0);
        assert_eq!(bottom, 0.0);
    }

    #[test]
    fn visible_fixed_window_slices_middle_with_exact_spacers() {
        let total = 100usize;
        let stride = 200.0f32;
        let (start, end, top, bottom) = visible_fixed_window(total, stride, 5000.0, 800.0, 400.0);
        // win_top = 4600 -> floor(23) = 23; win_bot = 6200 -> ceil(31) = 31
        assert_eq!((start, end), (23, 31));
        assert_eq!(top, 4600.0);
        assert_eq!(bottom, 13800.0);
        let mounted_h = (end - start) as f32 * stride;
        assert_eq!(top + mounted_h + bottom, total as f32 * stride);
    }

    #[test]
    fn visible_fixed_window_handles_scrolled_to_bottom() {
        let total = 100usize;
        let stride = 200.0f32;
        let viewport_h = 800.0f32;
        let bottom_scroll = total as f32 * stride - viewport_h;
        let (start, end, top, bottom) =
            visible_fixed_window(total, stride, bottom_scroll, viewport_h, 400.0);
        assert_eq!(end, total);
        assert_eq!(start, 94);
        assert_eq!(bottom, 0.0);
        assert_eq!(top, 94.0 * stride);
        let mounted_h = (end - start) as f32 * stride;
        assert_eq!(top + mounted_h + bottom, total as f32 * stride);
    }

    #[test]
    fn visible_fixed_window_clamps_scroll_past_end() {
        let total = 50usize;
        let stride = 120.0f32;
        let (start, end, top, bottom) = visible_fixed_window(total, stride, 99_999.0, 600.0, 400.0);
        assert_eq!(end, total);
        assert!(start < end, "must still mount bottom-most rows");
        assert_eq!(bottom, 0.0);
        let mounted_h = (end - start) as f32 * stride;
        assert_eq!(top + mounted_h + bottom, total as f32 * stride);
    }

    #[test]
    fn visible_fixed_window_uses_fallback_for_zero_or_unmeasured_viewport() {
        let total = 100usize;
        let stride = 100.0f32;
        let (s0, e0, t0, b0) = visible_fixed_window(total, stride, 0.0, 0.0, 400.0);
        let (sf, ef, tf, bf) =
            visible_fixed_window(total, stride, 0.0, SIDEBAR_FALLBACK_VIEWPORT_H, 400.0);
        assert_eq!((s0, e0, t0, b0), (sf, ef, tf, bf));
        assert_eq!(s0, 0);
        assert_eq!(e0, 12);
        // Negative / NaN viewport height also fall back safely.
        assert_eq!(
            visible_fixed_window(total, stride, 0.0, -50.0, 400.0),
            (sf, ef, tf, bf)
        );
        assert_eq!(
            visible_fixed_window(total, stride, 0.0, f32::NAN, 400.0),
            (sf, ef, tf, bf)
        );
    }

    #[test]
    fn visible_fixed_window_preserves_total_height_invariant() {
        for &total in &[1usize, 5, 25, 100, 512] {
            for &stride in &[28.0f32, 63.0, 112.0, 201.5] {
                for &viewport_h in &[0.0f32, 320.0, 800.0, 1440.0] {
                    for &scroll_y in &[-50.0f32, 0.0, 250.0, 2_500.0, 50_000.0, f32::NAN] {
                        let (start, end, top, bottom) =
                            visible_fixed_window(total, stride, scroll_y, viewport_h, 400.0);
                        assert!(start < end);
                        assert!(end <= total);
                        assert!(top >= 0.0 && bottom >= 0.0);
                        let mounted_h = (end - start) as f32 * stride;
                        let sum = top + mounted_h + bottom;
                        let expected = total as f32 * stride;
                        assert!(
                            (sum - expected).abs() < 1e-2,
                            "height drift for total={total}, stride={stride}, vp={viewport_h}, scroll={scroll_y}: {sum} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn build_window_segments_pins_items_and_preserves_flex_gap_height() {
        let total = 100usize;
        let item_h = 90.0f32;
        let gap = 10.0f32;
        let stride = item_h + gap;
        let expected_flex_h = total as f32 * item_h + (total - 1) as f32 * gap;

        for pinned in [
            vec![],
            vec![5],
            vec![19],
            vec![25],
            vec![35],
            vec![80],
            vec![5, 5, 80, 999],
        ] {
            let segments = build_window_segments(total, 20, 35, &pinned, stride, gap);
            let mut child_count = 0usize;
            let mut height_sum = 0.0f32;
            let mut mounted = Vec::new();
            for seg in &segments {
                match seg {
                    WindowSegment::Spacer(h) => {
                        assert!(*h > 0.0);
                        child_count += 1;
                        height_sum += *h;
                    }
                    WindowSegment::Range(r) => {
                        for idx in r.clone() {
                            mounted.push(idx);
                            child_count += 1;
                            height_sum += item_h;
                        }
                    }
                }
            }
            let flex_total = height_sum + child_count.saturating_sub(1) as f32 * gap;
            assert!(
                (flex_total - expected_flex_h).abs() < 1e-2,
                "flex total drift for pinned={pinned:?}: {flex_total} != {expected_flex_h}"
            );
            // Strictly increasing without duplicates.
            for pair in mounted.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "mounted indices must stay strictly sorted"
                );
            }
            for idx in 20..35 {
                assert!(mounted.contains(&idx));
            }
            for &p in &pinned {
                if p < total {
                    assert!(mounted.contains(&p));
                }
            }
        }

        assert_eq!(gap_adjusted_spacer(0.0, 10.0), 0.0);
        assert_eq!(gap_adjusted_spacer(100.0, 10.0), 90.0);
    }
}
