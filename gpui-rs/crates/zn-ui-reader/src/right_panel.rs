//! Pure, stateless Quiet Paper right-hand Reader Inspector Panel (`320px` wide).
//!
//! Renders four tabs: `References`, `Cited by`, `Figures`, and `Info`, emitting
//! typed [`RightPanelAction`] callbacks so the host `ReaderView` owns all mutable state.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, ClickTiming, Div, Entity, FontWeight, HighlightStyle, Hsla, InteractiveElement, ObjectFit,
    ParentElement, RenderImage, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement,
    Styled, StyledImage, StyledText, Window, div, img, px,
};
use serde_json::Value;
use zn_db::db::items::ItemDetail;
use zn_ui_theme::{
    ThemeTokens, WhenExt, ZnTextInput, divider, icon, item_type_icon,
    item_type_label, with_alpha,
};

use crate::references_engine::{
    CitedByEntry, ExtractedFigure, ExtractedReference, ReaderDocumentAnalysis,
};
use crate::session_and_ops::PageOpsSummary;
use crate::sidebar::{
    SIDEBAR_ESTIMATED_OVERSCAN_PX, SIDEBAR_VIRTUALIZE_THRESHOLD, WindowSegment,
    build_window_segments, gap_adjusted_spacer, scroll_metrics, visible_fixed_window,
};

const PANEL_WIDTH: f32 = 320.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightPanelTab {
    References,
    CitedBy,
    Figures,
    Info,
}

impl RightPanelTab {
    pub const ALL: &'static [RightPanelTab] = &[
        RightPanelTab::References,
        RightPanelTab::CitedBy,
        RightPanelTab::Figures,
        RightPanelTab::Info,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::References => "references",
            Self::CitedBy => "cited-by",
            Self::Figures => "figures",
            Self::Info => "info",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::References => "Refs",
            Self::CitedBy => "Cited by",
            Self::Figures => "Figures",
            Self::Info => "Info",
        }
    }

    pub fn label_tr(self) -> SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::References => MsgId::ReaderRightTabRefs,
            Self::CitedBy => MsgId::ReaderTabCitedBy,
            Self::Figures => MsgId::ReaderTabFigures,
            Self::Info => MsgId::ReaderTabInfo,
        })
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::References => "book-open",
            Self::CitedBy => "quote",
            Self::Figures => "image",
            Self::Info => "info",
        }
    }
}

pub struct RightPanelProps<'a> {
    pub active_tab: RightPanelTab,
    pub analysis: &'a ReaderDocumentAnalysis,
    pub figure_thumbs: &'a HashMap<String, Arc<RenderImage>>,
    pub filter_query: &'a str,
    pub hide_in_library: bool,
    pub expanded_ref_index: Option<usize>,
    pub filter_input: Entity<ZnTextInput>,
    pub item_detail: Option<&'a ItemDetail>,
    pub item_title: &'a str,
    pub page_ops_summary: Option<PageOpsSummary>,
    pub current_page: usize,
}

#[derive(Debug, Clone)]
pub enum RightPanelAction {
    SwitchTab(RightPanelTab),
    ToggleHideInLibrary,
    ToggleExpandRef(usize),
    JumpToPage(usize),
    OpenLibraryItem(String),
    AddReferenceToLibrary(ExtractedReference),
    AddCitedByToLibrary(CitedByEntry),
    CopyRefBibtex(ExtractedReference),
    RefreshOnline,
    OpenExternalUrl(String),
    RotateCurrentPage(i16),
    ExtractCurrentPage,
    DeleteCurrentPage,
}

pub fn render_right_panel(
    props: RightPanelProps<'_>,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let tab_bar = render_tab_bar(&props, theme, on_action.clone());

    let body = match props.active_tab {
        RightPanelTab::References => render_references_tab(&props, theme, None, on_action),
        RightPanelTab::CitedBy => render_cited_by_tab(&props, theme, None, on_action),
        RightPanelTab::Figures => render_figures_tab(&props, theme, None, on_action),
        RightPanelTab::Info => render_info_tab(&props, theme, on_action),
    };

    div()
        .flex()
        .flex_none()
        .flex_col()
        .w(px(PANEL_WIDTH))
        .h_full()
        .min_h_0()
        .border_l_1()
        .border_color(theme.border)
        .bg(theme.card)
        .child(tab_bar)
        .child(body)
}

// ------------------------------------------------------------------------------------------------
// Top tab strip (4 Quiet Paper icon+label buttons)
// ------------------------------------------------------------------------------------------------

fn render_tab_bar(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let mut bar = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .w_full()
        .min_h(px(38.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(6.))
        .py(px(4.))
        .gap(px(2.));

    for &tab in RightPanelTab::ALL {
        let active = props.active_tab == tab;
        let fg = if active {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let count_opt = match tab {
            RightPanelTab::References => Some(props.analysis.references.len()),
            RightPanelTab::CitedBy if !props.analysis.cited_by.is_empty() => {
                Some(props.analysis.cited_by.len())
            }
            RightPanelTab::Figures if !props.analysis.figures.is_empty() => {
                Some(props.analysis.figures.len())
            }
            _ => None,
        };

        let cb = on_action.clone();
        let mut btn = div()
            .id(SharedString::from(format!("rp-tab-{}", tab.id())))
            .flex()
            .flex_none()
            .h(px(28.))
            .items_center()
            .justify_center()
            .gap(px(3.5))
            .px(px(6.))
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .when(active, |d| {
                d.bg(theme.primary_soft)
                    .border_1()
                    .border_color(theme.primary_line)
            })
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .click_timing(ClickTiming::Press)
            .on_click(move |_ev, window, cx| {
                cb(RightPanelAction::SwitchTab(tab), window, cx);
            })
            .child(icon(tab.icon_name(), 12., fg))
            .child(
                div()
                    .text_size(px(10.5 * theme.scale))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(fg)
                    .whitespace_nowrap()
                    .child(tab.label_tr()),
            );

        if let Some(count) = count_opt {
            btn = btn.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(15.))
                    .min_w(px(16.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .px(px(4.))
                    .bg(if active {
                        theme.primary_tint
                    } else {
                        theme.border_soft
                    })
                    .child(
                        div()
                            .text_size(px(9.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if active {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .whitespace_nowrap()
                            .child(count.to_string()),
                    ),
            );
        }

        bar = bar.child(btn);
    }

    bar
}

// ------------------------------------------------------------------------------------------------
// References Tab
// ------------------------------------------------------------------------------------------------

fn reference_matches_query(r: &ExtractedReference, q: &str) -> bool {
    let q_lower = q.trim().to_ascii_lowercase();
    if q_lower.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {} {} {} {}",
        r.index,
        r.title,
        r.raw,
        r.authors.join(" "),
        r.year.as_deref().unwrap_or(""),
        r.venue.as_deref().unwrap_or(""),
        r.doi.as_deref().unwrap_or(""),
    )
    .to_ascii_lowercase();
    q_lower.split_whitespace().all(|tok| hay.contains(tok))
}

fn render_ref_meta(
    authors: &[String],
    year: Option<&str>,
    venue: Option<&str>,
    theme: &ThemeTokens,
) -> Option<Div> {
    let mut lead_parts: Vec<String> = Vec::new();
    if let Some(first) = authors.first() {
        if authors.len() > 1 {
            lead_parts.push(format!("{first} et al."));
        } else {
            lead_parts.push(first.clone());
        }
    }
    if let Some(y) = year.map(str::trim).filter(|s| !s.is_empty()) {
        lead_parts.push(y.to_owned());
    }
    let venue_clean = venue.map(str::trim).filter(|s| !s.is_empty());
    if lead_parts.is_empty() && venue_clean.is_none() {
        return None;
    }

    let mut text = lead_parts.join(" · ");
    let mut highlights = Vec::new();
    if let Some(v) = venue_clean {
        if !text.is_empty() {
            text.push_str(" · ");
        }
        let start = text.len();
        text.push_str(v);
        let end = text.len();
        highlights.push((
            start..end,
            HighlightStyle {
                color: Some(theme.journal),
                ..Default::default()
            },
        ));
    }

    let styled = if highlights.is_empty() {
        StyledText::new(text)
    } else {
        StyledText::new(text).with_highlights(highlights)
    };
    Some(
        div()
            .text_size(px(11. * theme.scale))
            .text_color(theme.muted_foreground)
            .child(styled),
    )
}

pub(crate) fn render_references_tab(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    scroll_handle: Option<&ScrollHandle>,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let all = &props.analysis.references;
    let in_lib_count = all.iter().filter(|r| r.in_library_key.is_some()).count();
    let visible: Vec<&ExtractedReference> = all
        .iter()
        .filter(|r| {
            (!props.hide_in_library || r.in_library_key.is_none())
                && reference_matches_query(r, props.filter_query)
        })
        .collect();

    let summary_text = if visible.len() == all.len() {
        zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderRefsSummary,
            &[
                ("total", zn_i18n::Arg::Int(all.len() as i64)),
                ("in_lib", zn_i18n::Arg::Int(in_lib_count as i64)),
            ],
        )
    } else {
        zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderRefsSummaryFiltered,
            &[
                ("visible", zn_i18n::Arg::Int(visible.len() as i64)),
                ("total", zn_i18n::Arg::Int(all.len() as i64)),
                ("in_lib", zn_i18n::Arg::Int(in_lib_count as i64)),
            ],
        )
    };

    let cb_toggle = on_action.clone();
    let cb_refresh = on_action.clone();
    let hover_bg = with_alpha(theme.foreground, 0.05);

    let header = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .border_b_1()
        .border_color(theme.border_soft)
        .px(px(10.))
        .py(px(8.))
        .gap(px(7.))
        // Filter input box
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(28.))
                .rounded(px(theme.radius_md))
                .bg(theme.background)
                .border_1()
                .border_color(theme.input)
                .px(px(8.))
                .gap(px(6.))
                .child(icon("search", 13., theme.muted_foreground))
                .child(div().flex_1().min_w_0().child(props.filter_input.clone())),
        )
        // Hide in library checkbox pill + Refresh button
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .gap(px(6.))
                .child(
                    div()
                        .id("rp-hide-in-library")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .px(px(7.))
                        .py(px(3.))
                        .rounded_full()
                        .border_1()
                        .border_color(if props.hide_in_library {
                            theme.primary_line
                        } else {
                            theme.border
                        })
                        .bg(if props.hide_in_library {
                            theme.primary_soft
                        } else {
                            theme.background
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(move |_ev, window, cx| {
                            cb_toggle(RightPanelAction::ToggleHideInLibrary, window, cx);
                        })
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .size(px(13.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_sm))
                                .border_1()
                                .border_color(if props.hide_in_library {
                                    theme.primary
                                } else {
                                    theme.input
                                })
                                .bg(if props.hide_in_library {
                                    theme.primary
                                } else {
                                    theme.background
                                })
                                .when(props.hide_in_library, |d| {
                                    d.child(icon("check", 9.5, theme.primary_foreground))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if props.hide_in_library {
                                    theme.primary_deep
                                } else {
                                    theme.secondary_foreground
                                })
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderHideInLibrary)),
                        ),
                )
                .child(compact_action_pill(
                    "rp-refs-refresh",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonRefresh),
                    Some("refresh-cw"),
                    theme.background,
                    theme.secondary_foreground,
                    Some(theme.border),
                    theme,
                    move |_ev, window, cx| {
                        cb_refresh(RightPanelAction::RefreshOnline, window, cx);
                    },
                )),
        )
        // Summary line
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(summary_text),
                ),
        );

    let pad_y = 8.0f32;
    let gap_px = 7.0f32;
    let mut list = div()
        .id("rp-refs-scroll")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p(px(pad_y))
        .gap(px(gap_px));
    if let Some(handle) = scroll_handle {
        list = list.track_scroll(handle);
    }

    if visible.is_empty() {
        let msg = zn_ui_theme::tr(if all.is_empty() {
            zn_i18n::MsgId::ReaderRefsEmptyExtract
        } else {
            zn_i18n::MsgId::ReaderRefsEmptyFilter
        });
        list = list.child(empty_panel_state("book-open", &msg, theme));
    } else {
        let segments = match scroll_handle {
            Some(handle) if visible.len() > SIDEBAR_VIRTUALIZE_THRESHOLD => {
                let row_stride = 55.0 + 47.0 * theme.scale;
                let (scroll_y, viewport_h) = scroll_metrics(handle, pad_y);
                let (start_idx, end_idx, _, _) = visible_fixed_window(
                    visible.len(),
                    row_stride,
                    scroll_y,
                    viewport_h,
                    SIDEBAR_ESTIMATED_OVERSCAN_PX,
                );
                let mut pinned = [0usize; 1];
                let pinned_len = props
                    .expanded_ref_index
                    .and_then(|exp| visible.iter().position(|r| r.index == exp))
                    .map_or(0, |pos| {
                        pinned[0] = pos;
                        1
                    });
                build_window_segments(
                    visible.len(),
                    start_idx,
                    end_idx,
                    &pinned[..pinned_len],
                    row_stride,
                    gap_px,
                )
            }
            _ => vec![WindowSegment::Range(0..visible.len())],
        };

        for segment in segments {
            match segment {
                WindowSegment::Spacer(height) => {
                    list = list.child(div().w_full().h(px(height)).flex_none());
                }
                WindowSegment::Range(range) => {
                    for &r in visible.iter().skip(range.start).take(range.len()) {
                        let expanded = props.expanded_ref_index == Some(r.index);
                        list = list.child(render_reference_card(
                            r,
                            expanded,
                            theme,
                            on_action.clone(),
                        ));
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
        .child(header)
        .child(list)
}

fn render_reference_card(
    r: &ExtractedReference,
    expanded: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let hover_bg = theme.section_header_hover();
    let idx = r.index;
    let meta = render_ref_meta(&r.authors, r.year.as_deref(), r.venue.as_deref(), theme);
    let cb_expand = on_action.clone();

    // Header row (clickable to expand/collapse)
    let header_row = div()
        .id(SharedString::from(format!("rp-ref-head-{idx}")))
        .flex()
        .flex_row()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .px(px(10.))
        .pt(px(9.))
        .pb(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_ev, window, cx| {
            cb_expand(RightPanelAction::ToggleExpandRef(idx), window, cx);
        })
        // [N] index badge
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .min_w(px(24.))
                .h(px(19.))
                .mt(px(1.))
                .px(px(4.))
                .rounded(px(theme.radius_sm))
                .bg(if expanded {
                    theme.primary_tint
                } else {
                    theme.muted
                })
                .child(
                    div()
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if expanded {
                            theme.primary_deep
                        } else {
                            theme.secondary_foreground
                        })
                        .whitespace_nowrap()
                        .child(format!("[{idx}]")),
                ),
        )
        // Title + metadata
        .child(
            div()
                .flex()
                .flex_1()
                .flex_col()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(r.title.clone()),
                )
                .children(meta),
        );

    // Compact action strip (sibling to header_row so clicks never collide)
    let mut action_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(10.))
        .pb(px(8.))
        .gap(px(6.));

    let mut left_pills = div().flex().flex_row().items_center().gap(px(5.));
    if let Some(ref lib_key) = r.in_library_key {
        left_pills = left_pills.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(3.))
                .h(px(20.))
                .px(px(7.))
                .rounded_full()
                .bg(theme.success)
                .child(icon("check", 10.5, theme.success_foreground))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.success_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderInLibrary)),
                ),
        );
        let key_owned = lib_key.clone();
        let cb_open = on_action.clone();
        left_pills = left_pills.child(compact_action_pill(
            SharedString::from(format!("rp-ref-open-{idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::CommonOpen),
            Some("library"),
            theme.background,
            theme.foreground,
            Some(theme.input),
            theme,
            move |_ev, window, cx| {
                cb_open(
                    RightPanelAction::OpenLibraryItem(key_owned.clone()),
                    window,
                    cx,
                );
            },
        ));
    } else {
        let ref_owned = r.clone();
        let cb_add = on_action.clone();
        left_pills = left_pills.child(compact_action_pill(
            SharedString::from(format!("rp-ref-add-{idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelPlusAdd),
            None,
            theme.primary_soft,
            theme.primary,
            Some(theme.primary_line),
            theme,
            move |_ev, window, cx| {
                cb_add(
                    RightPanelAction::AddReferenceToLibrary(ref_owned.clone()),
                    window,
                    cx,
                );
            },
        ));
    }

    action_row = action_row.child(left_pills);

    if let Some(pg) = r.page_index {
        let cb_jump = on_action.clone();
        action_row = action_row.child(compact_action_pill(
            SharedString::from(format!("rp-ref-pg-{idx}")),
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderPageAbbr,
                &[("page", zn_i18n::Arg::Int((pg + 1) as i64))],
            ),
            None,
            theme.muted,
            theme.muted_foreground,
            None,
            theme,
            move |_ev, window, cx| {
                cb_jump(RightPanelAction::JumpToPage(pg), window, cx);
            },
        ));
    }

    let mut card = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(theme.radius_lg))
        .overflow_hidden()
        .border_1()
        .border_color(if expanded {
            theme.primary_line
        } else {
            theme.border
        })
        .bg(theme.background)
        .child(header_row)
        .child(action_row);

    if expanded {
        let mut details = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme.border_soft)
            .bg(with_alpha(theme.muted, 0.6))
            .px(px(10.))
            .py(px(8.))
            .gap(px(6.));

        if r.authors.len() > 1 {
            details = details.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.secondary_foreground)
                    .child(r.authors.join(", ")),
            );
        }

        if let Some(ref doi) = r.doi {
            details = details.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .min_w_0()
                    .child(icon("hash", 11., theme.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(10.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(doi.clone()),
                    ),
            );
        }

        let mut btn_bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(5.))
            .pt(px(2.));

        // Copy BibTeX
        let ref_for_bib = r.clone();
        let cb_bib = on_action.clone();
        btn_bar = btn_bar.child(compact_action_pill(
            SharedString::from(format!("rp-ref-bib-{idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelCopyBibtex),
            Some("copy"),
            theme.background,
            theme.foreground,
            Some(theme.input),
            theme,
            move |_ev, window, cx| {
                cb_bib(
                    RightPanelAction::CopyRefBibtex(ref_for_bib.clone()),
                    window,
                    cx,
                );
            },
        ));

        // Jump in PDF
        if let Some(pg) = r.page_index {
            let cb_jump = on_action.clone();
            btn_bar = btn_bar.child(compact_action_pill(
                SharedString::from(format!("rp-ref-jump-{idx}")),
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelJumpInPdf),
                Some("file-text"),
                theme.background,
                theme.foreground,
                Some(theme.input),
                theme,
                move |_ev, window, cx| {
                    cb_jump(RightPanelAction::JumpToPage(pg), window, cx);
                },
            ));
        }

        // Open DOI / URL
        let external_url = r
            .doi
            .as_ref()
            .map(|d| format!("https://doi.org/{d}"))
            .or_else(|| r.url.clone());
        if let Some(url) = external_url {
            let label = zn_ui_theme::tr(if r.doi.is_some() {
                zn_i18n::MsgId::ReaderOpenDoi
            } else {
                zn_i18n::MsgId::ReaderOpenLink
            });
            let cb_url = on_action.clone();
            btn_bar = btn_bar.child(compact_action_pill(
                SharedString::from(format!("rp-ref-url-{idx}")),
                label,
                Some("external-link"),
                theme.background,
                theme.primary,
                Some(theme.primary_line),
                theme,
                move |_ev, window, cx| {
                    cb_url(RightPanelAction::OpenExternalUrl(url.clone()), window, cx);
                },
            ));
        }

        details = details.child(btn_bar);
        card = card.child(details);
    }

    card
}

// ------------------------------------------------------------------------------------------------
// Cited-By Tab
// ------------------------------------------------------------------------------------------------

pub(crate) fn render_cited_by_tab(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    scroll_handle: Option<&ScrollHandle>,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let entries = &props.analysis.cited_by;
    let cb_refresh = on_action.clone();

    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .border_b_1()
        .border_color(theme.border_soft)
        .px(px(10.))
        .py(px(8.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tp(
                    zn_i18n::MsgId::ReaderCitingWorks,
                    entries.len() as i64,
                    &[("count", zn_i18n::Arg::Int(entries.len() as i64))],
                )),
        )
        .child(compact_action_pill(
            "rp-citedby-refresh",
            zn_ui_theme::tr(zn_i18n::MsgId::CommonRefresh),
            Some("refresh-cw"),
            theme.background,
            theme.secondary_foreground,
            Some(theme.border),
            theme,
            move |_ev, window, cx| {
                cb_refresh(RightPanelAction::RefreshOnline, window, cx);
            },
        ));

    let pad_y = 8.0f32;
    let gap_px = 8.0f32;
    let mut list = div()
        .id("rp-citedby-scroll")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p(px(pad_y))
        .gap(px(gap_px));
    if let Some(handle) = scroll_handle {
        list = list.track_scroll(handle);
    }

    if entries.is_empty() {
        list = list.child(empty_panel_state(
            "quote",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelNoCiting).as_ref(),
            theme,
        ));
    } else {
        let (start_idx, end_idx, top_spacer, bottom_spacer) = match scroll_handle {
            Some(handle) if entries.len() > SIDEBAR_VIRTUALIZE_THRESHOLD => {
                let row_stride = 64.0 + 47.0 * theme.scale;
                let (scroll_y, viewport_h) = scroll_metrics(handle, pad_y);
                let (s, e, raw_top, raw_bottom) = visible_fixed_window(
                    entries.len(),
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
            }
            _ => (0, entries.len(), 0.0, 0.0),
        };

        if top_spacer > 0.0 {
            list = list.child(div().w_full().h(px(top_spacer)).flex_none());
        }
        for (idx, entry) in entries.iter().enumerate().take(end_idx).skip(start_idx) {
            list = list.child(render_cited_by_card(idx, entry, theme, on_action.clone()));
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
        .child(header)
        .child(list)
}

fn render_cited_by_card(
    idx: usize,
    entry: &CitedByEntry,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let meta = render_ref_meta(
        &entry.authors,
        entry.year.as_deref(),
        entry.venue.as_deref(),
        theme,
    );

    let mut footer = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .gap(px(6.))
        .pt(px(2.));

    let mut badges = div().flex().flex_row().items_center().gap(px(5.));
    if let Some(count) = entry.citation_count {
        badges = badges.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .h(px(20.))
                .px(px(7.))
                .rounded_full()
                .bg(theme.warning)
                .child(icon("quote", 10., theme.warning_foreground))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.warning_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderCitedCount,
                    &[("count", zn_i18n::Arg::Int(count as i64))],
                )),
                ),
        );
    }

    if let Some(ref doi) = entry.doi {
        let url = format!("https://doi.org/{doi}");
        let cb_url = on_action.clone();
        badges = badges.child(compact_action_pill(
            SharedString::from(format!("rp-cb-doi-{idx}")),
            "DOI",
            Some("external-link"),
            theme.muted,
            theme.secondary_foreground,
            None,
            theme,
            move |_ev, window, cx| {
                cb_url(RightPanelAction::OpenExternalUrl(url.clone()), window, cx);
            },
        ));
    }

    footer = footer.child(badges);

    if let Some(ref key) = entry.in_library_key {
        let key_owned = key.clone();
        let cb_open = on_action.clone();
        footer = footer.child(compact_action_pill(
            SharedString::from(format!("rp-cb-open-{idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelInLibraryOpen),
            Some("check"),
            theme.success,
            theme.success_foreground,
            None,
            theme,
            move |_ev, window, cx| {
                cb_open(
                    RightPanelAction::OpenLibraryItem(key_owned.clone()),
                    window,
                    cx,
                );
            },
        ));
    } else {
        let entry_owned = entry.clone();
        let cb_add = on_action.clone();
        footer = footer.child(compact_action_pill(
            SharedString::from(format!("rp-cb-add-{idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelPlusAdd),
            None,
            theme.primary_soft,
            theme.primary,
            Some(theme.primary_line),
            theme,
            move |_ev, window, cx| {
                cb_add(
                    RightPanelAction::AddCitedByToLibrary(entry_owned.clone()),
                    window,
                    cx,
                );
            },
        ));
    }

    div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .p(px(10.))
        .gap(px(5.))
        .child(
            div()
                .font_family(theme.font_title.clone())
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(entry.title.clone()),
        )
        .children(meta)
        .child(footer)
}

// ------------------------------------------------------------------------------------------------
// Figures & Tables Tab
// ------------------------------------------------------------------------------------------------

pub(crate) fn render_figures_tab(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    scroll_handle: Option<&ScrollHandle>,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let figures = &props.analysis.figures;
    let fig_count = figures.iter().filter(|f| f.kind == "figure").count();
    let tbl_count = figures.iter().filter(|f| f.kind == "table").count();

    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .border_b_1()
        .border_color(theme.border_soft)
        .px(px(10.))
        .py(px(8.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderFiguresAndTables,
                    &[
                        ("figures", zn_i18n::Arg::Int(fig_count as i64)),
                        ("tables", zn_i18n::Arg::Int(tbl_count as i64)),
                    ],
                )),
        );

    let pad_y = 8.0f32;
    let gap_px = 8.0f32;
    let mut list = div()
        .id("rp-figures-scroll")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p(px(pad_y))
        .gap(px(gap_px));
    if let Some(handle) = scroll_handle {
        list = list.track_scroll(handle);
    }

    if figures.is_empty() {
        list = list.child(empty_panel_state(
            "image",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelNoFigures).as_ref(),
            theme,
        ));
    } else {
        let (start_idx, end_idx, top_spacer, bottom_spacer) = match scroll_handle {
            Some(handle) if figures.len() > SIDEBAR_VIRTUALIZE_THRESHOLD => {
                let thumb_count = figures
                    .iter()
                    .filter(|f| props.figure_thumbs.contains_key(&f.id))
                    .count();
                let thumb_ratio = thumb_count as f32 / figures.len() as f32;
                let row_stride = 58.0 + 36.0 * theme.scale + thumb_ratio * 143.0;
                let (scroll_y, viewport_h) = scroll_metrics(handle, pad_y);
                let (s, e, raw_top, raw_bottom) = visible_fixed_window(
                    figures.len(),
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
            }
            _ => (0, figures.len(), 0.0, 0.0),
        };

        if top_spacer > 0.0 {
            list = list.child(div().w_full().h(px(top_spacer)).flex_none());
        }
        for (idx, fig) in figures.iter().enumerate().take(end_idx).skip(start_idx) {
            let thumb = props.figure_thumbs.get(&fig.id).cloned();
            list = list.child(render_figure_card(
                idx,
                fig,
                thumb,
                theme,
                on_action.clone(),
            ));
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
        .child(header)
        .child(list)
}

fn render_figure_card(
    idx: usize,
    fig: &ExtractedFigure,
    thumb: Option<Arc<RenderImage>>,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let is_table = fig.kind == "table";
    let (pill_bg, pill_fg, pill_icon) = if is_table {
        (theme.success, theme.success_foreground, "table")
    } else {
        (theme.primary_soft, theme.primary, "image")
    };
    let page = fig.page_index;
    let hover_bg = with_alpha(theme.foreground, 0.035);

    let mut card = div()
        .id(SharedString::from(format!("rp-fig-{idx}")))
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .p(px(10.))
        .gap(px(7.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_ev, window, cx| {
            on_action(RightPanelAction::JumpToPage(page), window, cx);
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .h(px(20.))
                        .px(px(7.))
                        .rounded_full()
                        .bg(pill_bg)
                        .child(icon(pill_icon, 11., pill_fg))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pill_fg)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tf(
                                    zn_i18n::MsgId::ReaderRightPanelFigurePage,
                                    &[
                                        ("label", zn_i18n::Arg::Text(&fig.id)),
                                        ("page", zn_i18n::Arg::Int((page + 1) as i64)),
                                    ],
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderJump)),
                ),
        );

    if let Some(img_arc) = thumb {
        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(136.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(gpui::rgb(0xFFFFFF))
                .overflow_hidden()
                .p(px(4.))
                .child(
                    img(img_arc)
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain),
                ),
        );
    }

    card.child(
        div()
            .text_size(px(12. * theme.scale))
            .text_color(theme.foreground)
            .child(fig.caption.clone()),
    )
}

// ------------------------------------------------------------------------------------------------
// Info Tab
// ------------------------------------------------------------------------------------------------

fn detail_str<'a>(detail: &'a ItemDetail, key: &str) -> &'a str {
    detail
        .data
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn detail_authors(detail: &ItemDetail) -> Vec<String> {
    let Some(arr) = detail.data.get("creators").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|c| {
            if let Some(name) = c.get("name").and_then(Value::as_str) {
                let t = name.trim();
                if !t.is_empty() {
                    return Some(t.to_owned());
                }
            }
            let first = c
                .get("firstName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let last = c
                .get("lastName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            match (first.is_empty(), last.is_empty()) {
                (false, false) => Some(format!("{first} {last}")),
                (false, true) => Some(first.to_owned()),
                (true, false) => Some(last.to_owned()),
                (true, true) => None,
            }
        })
        .collect()
}

fn detail_venue(detail: &ItemDetail) -> &str {
    for field in [
        "publicationTitle",
        "bookTitle",
        "proceedingsTitle",
        "websiteTitle",
        "publisher",
    ] {
        let v = detail_str(detail, field);
        if !v.is_empty() {
            return v;
        }
    }
    ""
}

pub(crate) fn render_info_tab(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut scroll = div()
        .id("rp-info-scroll")
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p(px(10.))
        .gap(px(10.));

    let page_ops_card = render_page_ops_card(props, theme, on_action.clone());

    let Some(detail) = props.item_detail else {
        scroll = scroll
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(12.))
                    .gap(px(6.))
                    .child(
                        div()
                            .font_family(theme.font_title.clone())
                            .text_size(px(14. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(if props.item_title.trim().is_empty() {
                                zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelUntitledDoc)
                            } else {
                                SharedString::from(props.item_title.to_owned())
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNoLinkedMetadata)),
                    ),
            )
            .child(page_ops_card);
        return div()
            .flex()
            .flex_1()
            .flex_col()
            .min_h_0()
            .w_full()
            .child(scroll);
    };

    let item_type = detail_str(detail, "itemType");
    let title = {
        let t = detail_str(detail, "title");
        if t.is_empty() { props.item_title } else { t }
    };
    let authors = detail_authors(detail);
    let venue = detail_venue(detail);
    let date = detail_str(detail, "date");
    let doi = detail_str(detail, "DOI");
    let url = detail_str(detail, "url");
    let abstract_note = detail_str(detail, "abstractNote");

    let mut info_card = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .p(px(12.))
        .gap(px(8.));

    if !item_type.is_empty() {
        info_card = info_card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .child(icon(item_type_icon(item_type), 12.5, theme.primary))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary)
                        .child(item_type_label(item_type)),
                ),
        );
    }

    info_card = info_card.child(
        div()
            .font_family(theme.font_title.clone())
            .text_size(px(14.5 * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(title.to_owned()),
    );

    if !authors.is_empty() {
        info_card = info_card.child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.secondary_foreground)
                .child(authors.join(", ")),
        );
    }

    if !venue.is_empty() || !date.is_empty() {
        let mut venue_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        if !venue.is_empty() {
            venue_row = venue_row.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.journal)
                    .child(venue.to_owned()),
            );
        }
        if !date.is_empty() {
            venue_row = venue_row.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(date.to_owned()),
            );
        }
        info_card = info_card.child(venue_row);
    }

    if !doi.is_empty() || !url.is_empty() {
        info_card = info_card.child(divider(theme));
    }

    if !doi.is_empty() {
        let doi_url = if doi.starts_with("http://") || doi.starts_with("https://") {
            doi.to_owned()
        } else {
            format!("https://doi.org/{doi}")
        };
        let cb_doi = on_action.clone();
        info_card = info_card.child(
            div()
                .id("rp-info-doi")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .min_w_0()
                .cursor_pointer()
                .on_click(move |_ev, window, cx| {
                    cb_doi(
                        RightPanelAction::OpenExternalUrl(doi_url.clone()),
                        window,
                        cx,
                    );
                })
                .child(icon("external-link", 11.5, theme.primary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.primary)
                        .child(doi.to_owned()),
                ),
        );
    } else if !url.is_empty() {
        let ext = url.to_owned();
        let cb_url = on_action.clone();
        info_card = info_card.child(
            div()
                .id("rp-info-url")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .min_w_0()
                .cursor_pointer()
                .on_click(move |_ev, window, cx| {
                    cb_url(RightPanelAction::OpenExternalUrl(ext.clone()), window, cx);
                })
                .child(icon("external-link", 11.5, theme.primary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.primary)
                        .child(url.to_owned()),
                ),
        );
    }

    if !abstract_note.is_empty() {
        let snippet = truncate_chars(abstract_note, 340);
        info_card = info_card.child(divider(theme)).child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.secondary_foreground)
                .child(snippet),
        );
    }

    scroll = scroll.child(info_card);

    // Tags pills card
    if !detail.tags.is_empty() {
        let mut pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(5.));
        for t in &detail.tags {
            pills = pills.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .h(px(22.))
                    .px(px(8.))
                    .rounded_full()
                    .bg(theme.muted)
                    .border_1()
                    .border_color(theme.border_soft)
                    .child(icon("tag", 10.5, theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .whitespace_nowrap()
                            .child(t.tag.clone()),
                    ),
            );
        }

        scroll = scroll.child(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .p(px(10.))
                .gap(px(7.))
                .child(section_label(zn_ui_theme::tr(zn_i18n::MsgId::ColTags).as_ref(), detail.tags.len(), theme))
                .child(pills),
        );
    }

    // Child notes preview card
    let notes: Vec<_> = detail
        .children
        .iter()
        .filter(|c| c.item_type == "note")
        .collect();
    if !notes.is_empty() {
        let hover_bg = with_alpha(theme.foreground, 0.04);
        let mut notes_card = div()
            .flex()
            .flex_none()
            .flex_col()
            .w_full()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(10.))
            .gap(px(6.))
            .child(section_label(zn_ui_theme::tr(zn_i18n::MsgId::ColNotes).as_ref(), notes.len(), theme));

        for (idx, note) in notes.iter().enumerate() {
            let note_key = note.key.clone();
            let cb_note = on_action.clone();
            let preview = if note.title.trim().is_empty() {
                zn_i18n::t(zn_i18n::MsgId::ListUntitledNote).to_string()
            } else {
                truncate_chars(note.title.trim(), 140)
            };
            notes_card = notes_card.child(
                div()
                    .id(SharedString::from(format!("rp-info-note-{idx}")))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.))
                    .p(px(7.))
                    .rounded(px(theme.radius_md))
                    .bg(theme.muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |_ev, window, cx| {
                        cb_note(
                            RightPanelAction::OpenLibraryItem(note_key.clone()),
                            window,
                            cx,
                        );
                    })
                    .child(icon("sticky-note", 12., theme.amber))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(preview),
                    ),
            );
        }

        scroll = scroll.child(notes_card);
    }

    scroll = scroll.child(page_ops_card);

    div()
        .flex()
        .flex_1()
        .flex_col()
        .min_h_0()
        .w_full()
        .child(scroll)
}

fn render_page_ops_card(
    props: &RightPanelProps<'_>,
    theme: &ThemeTokens,
    on_action: impl Fn(RightPanelAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let cb_ccw = on_action.clone();
    let cb_cw = on_action.clone();
    let cb_extract = on_action.clone();
    let cb_delete = on_action;

    let mut card = div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .p(px(10.))
        .gap(px(7.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPageOperationsTitle)),
                )
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageNumber,
                    &[("page", zn_i18n::Arg::Int((props.current_page + 1) as i64))],
                )),
                ),
        );

    if let Some(ref summary) = props.page_ops_summary {
        card = card.child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.secondary_foreground)
                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderRightPanelPageOpsSummary,
                    &[
                        ("pages", zn_i18n::Arg::Int(summary.page_count as i64)),
                        ("dims", zn_i18n::Arg::Ltr(&summary.dimensions_label)),
                        ("size", zn_i18n::Arg::Ltr(&summary.file_size_label)),
                    ],
                )),
        );
    }

    let btns = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.))
        .child(compact_action_pill(
            "rp-page-rot-ccw",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelRotateCcw),
            Some("rotate-ccw"),
            theme.muted,
            theme.foreground,
            Some(theme.border),
            theme,
            move |_ev, window, cx| cb_ccw(RightPanelAction::RotateCurrentPage(-90), window, cx),
        ))
        .child(compact_action_pill(
            "rp-page-rot-cw",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelRotateCw),
            Some("rotate-cw"),
            theme.muted,
            theme.foreground,
            Some(theme.border),
            theme,
            move |_ev, window, cx| cb_cw(RightPanelAction::RotateCurrentPage(90), window, cx),
        ))
        .child(compact_action_pill(
            "rp-page-extract",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelExtractPage),
            Some("download"),
            theme.primary_soft,
            theme.primary_deep,
            Some(theme.primary_line),
            theme,
            move |_ev, window, cx| cb_extract(RightPanelAction::ExtractCurrentPage, window, cx),
        ))
        .child(compact_action_pill(
            "rp-page-delete",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRightPanelDeletePage),
            Some("trash-2"),
            theme.background,
            theme.destructive,
            Some(with_alpha(theme.destructive, 0.35)),
            theme,
            move |_ev, window, cx| cb_delete(RightPanelAction::DeleteCurrentPage, window, cx),
        ));

    card.child(btns)
}

// ------------------------------------------------------------------------------------------------
// Shared small UI helpers
// ------------------------------------------------------------------------------------------------

fn section_label(title: &str, count: usize, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(title.to_owned()),
        )
        .child(
            div()
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(count.to_string()),
        )
}

#[allow(clippy::too_many_arguments)]
fn compact_action_pill(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon_name: Option<&str>,
    bg: Hsla,
    fg: Hsla,
    border: Option<Hsla>,
    theme: &ThemeTokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.foreground, 0.06);
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(22.))
        .items_center()
        .justify_center()
        .gap(px(4.))
        .px(px(7.))
        .rounded(px(theme.radius_md))
        .bg(bg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click);

    if let Some(bc) = border {
        el = el.border_1().border_color(bc);
    }
    if let Some(ic) = icon_name {
        el = el.child(icon(ic, 11., fg));
    }
    el.child(
        div()
            .text_size(px(10.5 * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .whitespace_nowrap()
            .child(label.into()),
    )
}

fn empty_panel_state(icon_name: &str, message: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .w_full()
        .px(px(18.))
        .py(px(32.))
        .gap(px(8.))
        .child(icon(icon_name, 22., theme.muted_foreground))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(message.to_owned()),
        )
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{}…", collected.trim_end())
    } else {
        collected
    }
}
