//! Native GPUI / `ely-core` / `ely-charts` views for ```zinc-ui widgets.

use ely_charts::{BarChart, LineChart, PieChart, Points, ScatterChart, Series, compact, tint};
use ely_core::{
    buttons::{Button, ButtonVariant, CopyButton, SegmentedControl},
    forms::{CheckboxCard, RadioCard},
    overlays::HoverCard,
    primitives::{FocusRing as _, Icon, IconName, Tooltip},
    theme::{ActiveTheme as _, ControlSize, IconSize, Radius, TextSize},
    typography::{Ellipsis, tabular},
};
use gpui::{
    AnyElement, App, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use crate::contract::{ChatSidebarEvent, CitationKind, CitationPreview, SafeCitationTarget};
use crate::rich_markdown::format_section_label;
use crate::security::{is_primary_activation, sanitize_display_text};

use super::WidgetHost;
use super::schema::{
    CellSegment, ChartData, ChartSpec, ChoicesSpec, PaperEntry, PapersSpec, TableCell, TableSpec,
    WidgetSpec, chart_to_table, format_choices_reply, format_number, sorted_row_indices,
    table_to_tsv,
};
use super::state::{SortDir, WidgetState, read_state, update_state};

/// Rows shown before folding a long table behind "Show all".
pub(crate) const TABLE_FOLD_ROWS: usize = 6;

const TABLE_HEADER_H: f32 = 32.0;
const TABLE_ROW_H: f32 = 32.0;

#[derive(IntoElement)]
pub(crate) struct WidgetView {
    id: SharedString,
    spec: WidgetSpec,
    host: WidgetHost,
}

impl WidgetView {
    pub(crate) fn new(id: SharedString, spec: WidgetSpec, host: WidgetHost) -> Self {
        Self { id, spec, host }
    }
}

impl RenderOnce for WidgetView {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = read_state(&self.id, cx);
        match self.spec {
            WidgetSpec::Papers(papers) => render_papers(self.id, papers, &self.host, cx),
            WidgetSpec::Table(table) => render_table(self.id, table, &self.host, &state, cx),
            WidgetSpec::Chart(chart) => render_chart(self.id, chart, &self.host, &state, cx),
            WidgetSpec::Choices(choices) => {
                render_choices(self.id, choices, &self.host, &state, cx)
            }
        }
    }
}

/// Returns `true` if at least one item in `papers` is trusted and resolved in `host.previews`.
pub(crate) fn has_any_trusted_paper(papers: &PapersSpec, host: &WidgetHost) -> bool {
    papers
        .items
        .iter()
        .any(|entry| resolve_trusted_paper(entry, host).is_some())
}

struct ResolvedPaper<'a> {
    title: String,
    byline: Option<String>,
    locator_badge: Option<String>,
    entry: &'a PaperEntry,
}

fn resolve_trusted_paper<'a>(
    entry: &'a PaperEntry,
    host: &WidgetHost,
) -> Option<ResolvedPaper<'a>> {
    if !host.trusted.allows(&entry.target) {
        return None;
    }
    let exact_uri = entry.target.canonical_uri();
    let base_uri = format!("cite:{}", entry.target.item_key);
    let exact = host.previews.get(&exact_uri);
    let base = host.previews.get(&base_uri);
    let primary = base.or(exact)?;

    let raw_title = if !primary.paper_title.trim().is_empty() {
        primary.paper_title.as_str()
    } else if let Some(ex) = exact
        && !ex.paper_title.trim().is_empty()
    {
        ex.paper_title.as_str()
    } else {
        return None;
    };
    let title = sanitize_display_text(raw_title, 180, false);
    if title.is_empty() {
        return None;
    }

    // Authors and year live in `section` for `CitationKind::Paper` previews from Zinc.
    let byline = base
        .filter(|p| p.kind == CitationKind::Paper)
        .and_then(|p| p.section.as_deref())
        .or_else(|| {
            exact
                .filter(|p| p.kind == CitationKind::Paper)
                .and_then(|p| p.section.as_deref())
        })
        .or_else(|| exact.and_then(|p| p.section.as_deref()))
        .map(|s| sanitize_display_text(s, 120, false))
        .filter(|s| !s.is_empty());

    let locator_badge = if entry.target.locator.is_some() {
        exact
            .and_then(|p| p.page_label.as_deref().or(Some(p.short_label.as_str())))
            .map(|s| sanitize_display_text(s, 36, false))
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    Some(ResolvedPaper {
        title,
        byline,
        locator_badge,
        entry,
    })
}

fn child_id(base: &SharedString, suffix: &str) -> SharedString {
    SharedString::from(format!("{base}-{suffix}"))
}

fn card_shell(
    id: SharedString,
    label: impl Into<SharedString>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let theme = cx.theme();
    let colors = &theme.colors;
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(theme.radius(Radius::Lg))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .overflow_hidden()
}

fn card_header(
    icon: IconName,
    title: String,
    subtitle: Option<String>,
    trailing: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = &theme.colors;
    div()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(colors.border)
        .bg(colors.sunken)
        .flex()
        .flex_row()
        .items_start()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_start()
                .gap_1p5()
                .child(
                    div()
                        .pt(px(2.))
                        .flex_none()
                        .child(Icon::new(icon).size(IconSize::Xs).color(colors.fg_muted)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme.text_size(TextSize::Sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.fg)
                        .child(title),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .when_some(subtitle, |row, sub| {
                    row.child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(theme.radius(Radius::Sm))
                            .bg(colors.surface)
                            .border_1()
                            .border_color(colors.border)
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg_muted)
                            .child(sub),
                    )
                })
                .when_some(trailing, |row, actions| row.child(actions)),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 1. Papers card
// ---------------------------------------------------------------------------

fn render_papers(id: SharedString, papers: PapersSpec, host: &WidgetHost, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let resolved: Vec<ResolvedPaper<'_>> = papers
        .items
        .iter()
        .filter_map(|entry| resolve_trusted_paper(entry, host))
        .collect();

    let count_label = zn_i18n::tp(
        zn_i18n::MsgId::ChatWidgetPaperCount,
        resolved.len() as i64,
        &[("count", zn_i18n::Arg::Int(resolved.len() as i64))],
    );
    let aria = format!("{}, {count_label}", papers.title);
    let mut shell = card_shell(id.clone(), aria, cx).child(card_header(
        IconName::BookOpen,
        papers.title.clone(),
        Some(count_label),
        None,
        cx,
    ));

    let mut list = div().w_full().min_w_0().flex().flex_col();
    for (idx, item) in resolved.into_iter().enumerate() {
        if idx > 0 {
            list = list.child(div().w_full().h(px(1.)).bg(colors.border));
        }
        let target = item.entry.target.clone();
        let emit = host.emit.clone();
        let row_id = SharedString::from(format!("{id}-paper-{idx}"));
        let row_aria = match item.byline.as_deref() {
            Some(by) => zn_ui_theme::tf(
                zn_i18n::MsgId::A11yChatOpenPaperBy,
                &[
                    ("title", zn_i18n::Arg::Text(&item.title)),
                    ("by", zn_i18n::Arg::Text(by)),
                ],
            ),
            None => zn_ui_theme::tf(
                zn_i18n::MsgId::A11yChatOpenPaper,
                &[("title", zn_i18n::Arg::Text(&item.title))],
            ),
        };
        let row = div()
            .id(row_id)
            .debug_selector(move || format!("widget-paper-{idx}"))
            .role(Role::Link)
            .aria_label(row_aria)
            .tab_index(0)
            .w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_ring(cx)
            .cursor_pointer()
            .hover(|s| s.bg(colors.hover))
            .active(|s| s.bg(colors.active))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |event, _, cx| {
                if is_primary_activation(event) {
                    emit(
                        ChatSidebarEvent::OpenCitation {
                            target: target.clone(),
                        },
                        cx,
                    );
                }
            })
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.text_size(TextSize::Sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg)
                            .child(item.title),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(IconSize::Xs)
                            .color(colors.fg_subtle),
                    ),
            )
            .when(
                item.byline.is_some() || item.locator_badge.is_some(),
                |el| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .when_some(item.byline, |row, by| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(by),
                                )
                            })
                            .when_some(item.locator_badge, |row, badge| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .py(px(0.5))
                                        .rounded_full()
                                        .bg(colors.sunken)
                                        .border_1()
                                        .border_color(colors.border)
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.accent)
                                        .child(badge),
                                )
                            }),
                    )
                },
            )
            .when_some(item.entry.note.clone(), |el, note| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(note),
                )
            });

        list = list.child(row);
    }

    shell = shell.child(list);
    shell.into_any_element()
}

// ---------------------------------------------------------------------------
// 2. Sortable, horizontally scrollable, foldable table card
// ---------------------------------------------------------------------------

fn render_table(
    id: SharedString,
    table: TableSpec,
    host: &WidgetHost,
    state: &WidgetState,
    cx: &App,
) -> AnyElement {
    let row_count = table.rows.len();
    let count_badge = zn_i18n::tp(
        zn_i18n::MsgId::ChatWidgetRowCount,
        row_count as i64,
        &[("count", zn_i18n::Arg::Int(row_count as i64))],
    );
    let tsv = table_to_tsv(&table, Some(host), state.sort);
    let copy = CopyButton::new(child_id(&id, "copy-tsv"), tsv);
    let aria = zn_ui_theme::tf(
        zn_i18n::MsgId::A11yChatTableSummary,
        &[
            ("title", zn_i18n::Arg::Text(&table.title)),
            ("columns", zn_i18n::Arg::Int(table.columns.len() as i64)),
            ("rows", zn_i18n::Arg::Text(&count_badge)),
        ],
    );

    card_shell(id.clone(), aria, cx)
        .child(card_header(
            IconName::Table,
            table.title.clone(),
            Some(count_badge),
            Some(copy.into_any_element()),
            cx,
        ))
        .child(render_table_body(id, &table, host, state, cx))
        .into_any_element()
}

fn estimate_column_widths(table: &TableSpec) -> Vec<f32> {
    table
        .columns
        .iter()
        .enumerate()
        .map(|(col_idx, name)| {
            let max_chars = table
                .rows
                .iter()
                .map(|r| r[col_idx].plain.chars().count())
                .max()
                .unwrap_or(0)
                .max(name.chars().count());
            let est = (max_chars as f32) * 7.2 + 28.0;
            if col_idx == 0 {
                est.clamp(108.0, 148.0)
            } else if table.numeric_cols[col_idx] {
                est.clamp(76.0, 120.0)
            } else {
                est.clamp(92.0, 156.0)
            }
        })
        .collect()
}

fn render_table_body(
    id: SharedString,
    table: &TableSpec,
    host: &WidgetHost,
    state: &WidgetState,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let order = sorted_row_indices(table, state.sort);
    let total_rows = order.len();
    let folded = total_rows > TABLE_FOLD_ROWS && !state.expanded;
    let visible: &[usize] = if folded {
        &order[..TABLE_FOLD_ROWS]
    } else {
        &order[..]
    };

    let col_widths = estimate_column_widths(table);
    let pin_first = table.columns.len() >= 3;

    let body =
        if pin_first {
            // Keep column 0 pinned on the left so it remains readable at 280 px while columns 1..N scroll sideways.
            let mut left_col = div()
                .flex_none()
                .w(px(col_widths[0]))
                .border_r_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .child(render_sort_header(
                    id.clone(),
                    0,
                    &table.columns[0],
                    table.numeric_cols[0],
                    state.sort,
                    cx,
                ));

            for (vis_idx, &row_idx) in visible.iter().enumerate() {
                left_col = left_col.child(render_table_cell_box(
                    &id,
                    vis_idx,
                    row_idx,
                    0,
                    &table.rows[row_idx][0],
                    table.numeric_cols[0],
                    true,
                    host,
                    cx,
                ));
            }

            let scroll_width: f32 = col_widths[1..].iter().sum();
            let mut right_inner =
                div()
                    .min_w(px(scroll_width))
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(div().w_full().flex().flex_row().children(
                        (1..table.columns.len()).map(|col_idx| {
                            div()
                                .flex_1()
                                .min_w(px(col_widths[col_idx]))
                                .child(render_sort_header(
                                    id.clone(),
                                    col_idx,
                                    &table.columns[col_idx],
                                    table.numeric_cols[col_idx],
                                    state.sort,
                                    cx,
                                ))
                        }),
                    ));

            for (vis_idx, &row_idx) in visible.iter().enumerate() {
                right_inner = right_inner.child(div().w_full().flex().flex_row().children(
                    (1..table.columns.len()).map(|col_idx| {
                        div()
                            .flex_1()
                            .min_w(px(col_widths[col_idx]))
                            .child(render_table_cell_box(
                                &id,
                                vis_idx,
                                row_idx,
                                col_idx,
                                &table.rows[row_idx][col_idx],
                                table.numeric_cols[col_idx],
                                false,
                                host,
                                cx,
                            ))
                    }),
                ));
            }

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .child(left_col)
                .child(
                    div()
                        .id(child_id(&id, "table-scroll-x"))
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scroll()
                        .child(right_inner),
                )
        } else {
            // 1 or 2 columns fit comfortably without pinning.
            let mut simple =
                div().w_full().min_w_0().flex().flex_col().child(
                    div().w_full().min_w_0().flex().flex_row().children(
                        (0..table.columns.len()).map(|col_idx| {
                            div()
                                .min_w(px(if col_idx == 0 { 112.0 } else { 76.0 }))
                                .when(col_idx == 0, |el| el.flex_1())
                                .when(col_idx > 0, |el| el.w(px(col_widths[col_idx])))
                                .child(render_sort_header(
                                    id.clone(),
                                    col_idx,
                                    &table.columns[col_idx],
                                    table.numeric_cols[col_idx],
                                    state.sort,
                                    cx,
                                ))
                        }),
                    ),
                );

            for (vis_idx, &row_idx) in visible.iter().enumerate() {
                simple = simple.child(div().w_full().min_w_0().flex().flex_row().children(
                    (0..table.columns.len()).map(|col_idx| {
                        div()
                            .min_w(px(if col_idx == 0 { 112.0 } else { 76.0 }))
                            .when(col_idx == 0, |el| el.flex_1())
                            .when(col_idx > 0, |el| el.w(px(col_widths[col_idx])))
                            .child(render_table_cell_box(
                                &id,
                                vis_idx,
                                row_idx,
                                col_idx,
                                &table.rows[row_idx][col_idx],
                                table.numeric_cols[col_idx],
                                col_idx == 0,
                                host,
                                cx,
                            ))
                    }),
                ));
            }
            simple
        };

    let footer = (total_rows > TABLE_FOLD_ROWS).then(|| {
        let toggle_id = id.clone();
        let expanded = state.expanded;
        let total_s = total_rows.to_string();
        let shown_s = TABLE_FOLD_ROWS.to_string();
        let status_text = if expanded {
            zn_ui_theme::tr_args(
                zn_i18n::MsgId::ChatWidgetShowingAllRows,
                &[("total", total_s.as_str())],
            )
        } else {
            zn_ui_theme::tr_args(
                zn_i18n::MsgId::ChatWidgetShowingNOfRows,
                &[("shown", shown_s.as_str()), ("total", total_s.as_str())],
            )
        };
        let button_label = zn_ui_theme::tr(if expanded {
            zn_i18n::MsgId::ItemPaneShowFewer
        } else {
            zn_i18n::MsgId::ChatWidgetShowAll
        });
        div()
            .w_full()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(colors.border)
            .bg(colors.sunken)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child(status_text),
            )
            .child(
                div()
                    .debug_selector(|| "widget-table-toggle-rows".to_owned())
                    .child(
                        Button::new(child_id(&id, "toggle-rows"), button_label)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .on_click(move |event, window, cx| {
                                if is_primary_activation(event) {
                                    update_state(toggle_id.clone(), window, cx, |st| {
                                        st.expanded = !st.expanded;
                                    });
                                }
                            }),
                    ),
            )
    });

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(body)
        .children(footer)
        .into_any_element()
}

fn render_sort_header(
    widget_id: SharedString,
    col_idx: usize,
    label: &str,
    numeric: bool,
    current_sort: Option<(usize, SortDir)>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let active_dir = current_sort
        .filter(|(col, _)| *col == col_idx)
        .map(|(_, dir)| dir);
    let icon = match active_dir {
        Some(SortDir::Asc) => IconName::ArrowUp,
        Some(SortDir::Desc) => IconName::ArrowDown,
        None => IconName::ChevronsUpDown,
    };
    let icon_color = if active_dir.is_some() {
        colors.accent
    } else {
        colors.fg_subtle
    };
    let aria = match active_dir {
        Some(SortDir::Asc) => zn_ui_theme::tf(
            zn_i18n::MsgId::A11yChatSortAsc,
            &[("label", zn_i18n::Arg::Text(label))],
        ),
        Some(SortDir::Desc) => zn_ui_theme::tf(
            zn_i18n::MsgId::A11yChatSortDesc,
            &[("label", zn_i18n::Arg::Text(label))],
        ),
        None => zn_ui_theme::tf(
            zn_i18n::MsgId::A11yChatSortBy,
            &[("label", zn_i18n::Arg::Text(label))],
        ),
    };
    let sort_id = widget_id.clone();

    div()
        .id(SharedString::from(format!(
            "{widget_id}-col-head-{col_idx}"
        )))
        .debug_selector(move || format!("widget-col-head-{col_idx}"))
        .role(Role::Button)
        .aria_label(aria)
        .tab_index(0)
        .h(px(TABLE_HEADER_H))
        .w_full()
        .min_w_0()
        .px_2p5()
        .border_b_1()
        .border_color(colors.border)
        .bg(colors.sunken)
        .focus_ring(cx)
        .cursor_pointer()
        .hover(|s| s.bg(colors.hover))
        .active(|s| s.bg(colors.active))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |event, window, cx| {
            if is_primary_activation(event) {
                update_state(sort_id.clone(), window, cx, |st| {
                    st.sort = match st.sort {
                        Some((c, SortDir::Asc)) if c == col_idx => Some((col_idx, SortDir::Desc)),
                        Some((c, SortDir::Desc)) if c == col_idx => None,
                        _ => Some((col_idx, SortDir::Asc)),
                    };
                });
            }
        })
        .flex()
        .flex_row()
        .items_center()
        .when(numeric, |el| el.justify_end())
        .gap_1()
        .child(
            div()
                .min_w_0()
                .text_size(theme.text_size(TextSize::Xs))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active_dir.is_some() {
                    colors.fg
                } else {
                    colors.fg_muted
                })
                .child(Ellipsis::new(label.to_owned())),
        )
        .child(Icon::new(icon).size(IconSize::Xs).color(icon_color))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_table_cell_box(
    widget_id: &SharedString,
    vis_idx: usize,
    row_idx: usize,
    col_idx: usize,
    cell: &TableCell,
    numeric_col: bool,
    primary_col: bool,
    host: &WidgetHost,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let striped = vis_idx % 2 == 1;
    let has_citation = cell
        .segments
        .iter()
        .any(|seg| matches!(seg, CellSegment::Citation { .. }));

    let content: AnyElement = if cell.is_empty {
        div()
            .text_size(theme.text_size(TextSize::Xs))
            .text_color(colors.fg_subtle)
            .child("-")
            .into_any_element()
    } else if !has_citation {
        let base = if numeric_col || cell.sort_num.is_some() {
            tabular(div())
        } else {
            div()
        };
        base.min_w_0()
            .text_size(theme.text_size(TextSize::Xs))
            .when(primary_col, |el| el.font_weight(FontWeight::MEDIUM))
            .text_color(colors.fg)
            .child(Ellipsis::new(cell.plain.clone()))
            .into_any_element()
    } else {
        let mut row = div()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .overflow_hidden();
        for (seg_idx, seg) in cell.segments.iter().enumerate() {
            match seg {
                CellSegment::Text(t) => {
                    let clean = t.trim();
                    if !clean.is_empty() {
                        let base = if numeric_col { tabular(div()) } else { div() };
                        row = row.child(
                            base.min_w_0()
                                .text_size(theme.text_size(TextSize::Xs))
                                .when(primary_col, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(colors.fg)
                                .child(Ellipsis::new(clean.to_owned())),
                        );
                    }
                }
                CellSegment::Citation { target, label } => {
                    let chip_id =
                        SharedString::from(format!("{widget_id}-r{row_idx}-c{col_idx}-s{seg_idx}"));
                    row = row.child(render_cell_citation(chip_id, target, label, host, cx));
                }
            }
        }
        row.into_any_element()
    };

    let cell_id = SharedString::from(format!("{widget_id}-cell-{row_idx}-{col_idx}"));
    div()
        .id(cell_id)
        .h(px(TABLE_ROW_H))
        .w_full()
        .min_w_0()
        .px_2p5()
        .when(vis_idx > 0, |el| {
            el.border_t_1().border_color(colors.border)
        })
        .when(striped, |el| el.bg(colors.sunken.opacity(0.45)))
        .flex()
        .flex_row()
        .items_center()
        .when(numeric_col && !primary_col, |el| el.justify_end())
        .when(
            !cell.is_empty && !has_citation && cell.plain.chars().count() > 14,
            |el| el.tooltip(Tooltip::text(cell.plain.clone())),
        )
        .child(content)
        .into_any_element()
}

fn render_cell_citation(
    id: SharedString,
    target: &SafeCitationTarget,
    label: &str,
    host: &WidgetHost,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let uri = target.canonical_uri();
    let preview = host
        .trusted
        .allows(target)
        .then(|| {
            host.previews
                .get(&uri)
                .or_else(|| host.previews.get(&format!("cite:{}", target.item_key)))
        })
        .flatten();

    let Some(preview) = preview else {
        let shown = sanitize_display_text(label, 36, false);
        return div()
            .id(id)
            .flex_none()
            .text_size(theme.text_size(TextSize::Xs))
            .text_color(colors.fg_subtle)
            .child(shown)
            .into_any_element();
    };

    let shown = sanitize_display_text(&preview.short_label, 36, false);
    let shown = if shown.is_empty() {
        sanitize_display_text(label, 36, false)
    } else {
        shown
    };
    let target_click = target.clone();
    let emit = host.emit.clone();

    let pill = div()
        .id(child_id(&id, "pill"))
        .role(Role::Link)
        .aria_label(zn_ui_theme::tf(
                zn_i18n::MsgId::ChatOpenLabel,
                &[("label", zn_i18n::Arg::Text(&shown))],
            ))
        .tab_index(0)
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .rounded_full()
        .border_1()
        .border_color(colors.border)
        .bg(colors.hover)
        .text_size(theme.text_size(TextSize::Xs))
        .text_color(colors.accent)
        .focus_ring(cx)
        .cursor_pointer()
        .hover(|s| s.bg(colors.active).border_color(colors.accent))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |event, _, cx| {
            if is_primary_activation(event) {
                emit(
                    ChatSidebarEvent::OpenCitation {
                        target: target_click.clone(),
                    },
                    cx,
                );
            }
        })
        .child(shown);

    let preview_owned: CitationPreview = preview.clone();
    HoverCard::new(id, pill, move |_, cx| {
        let theme = cx.theme();
        let colors = &theme.colors;
        let title = sanitize_display_text(&preview_owned.paper_title, 120, false);
        let section = preview_owned
            .section
            .as_deref()
            .map(|s| format_section_label(&sanitize_display_text(s, 80, false)));
        let page = preview_owned
            .page_label
            .as_deref()
            .map(|s| sanitize_display_text(s, 32, false));
        let meta = match (section.as_deref(), page.as_deref()) {
            (Some(s), Some(p)) if !s.is_empty() && !p.is_empty() => Some(format!("{s} · {p}")),
            (Some(s), _) if !s.is_empty() => Some(s.to_owned()),
            (_, Some(p)) if !p.is_empty() => Some(p.to_owned()),
            _ => None,
        };
        let quote = preview_owned
            .quote
            .as_deref()
            .map(|q| sanitize_display_text(q, 240, true))
            .filter(|q| !q.is_empty());

        div()
            .w(px(240.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg)
                    .child(title),
            )
            .when_some(meta, |card, m| {
                card.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(m),
                )
            })
            .when_some(quote, |card, q| {
                card.child(
                    div()
                        .pl(px(8.))
                        .border_l_2()
                        .border_color(colors.accent)
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(q),
                )
            })
    })
    .into_any_element()
}

// ---------------------------------------------------------------------------
// 3. Chart card (bar, line, pie, scatter) + numbers table toggle
// ---------------------------------------------------------------------------

fn render_chart(
    id: SharedString,
    chart: ChartSpec,
    host: &WidgetHost,
    state: &WidgetState,
    cx: &App,
) -> AnyElement {
    let as_table = chart_to_table(&chart);
    let tbl_id = SharedString::from(format!("{id}-tbl"));
    let tbl_state = read_state(&tbl_id, cx);
    let tsv = table_to_tsv(&as_table, None, tbl_state.sort);

    let kind_icon = match &chart.data {
        ChartData::Bar { .. } => IconName::ChartBar,
        ChartData::Line { .. } => IconName::ChartLine,
        ChartData::Pie { .. } => IconName::ChartPie,
        ChartData::Scatter { .. } => IconName::ChartArea,
    };
    let kind_word = zn_ui_theme::tr(match &chart.data {
        ChartData::Bar { .. } => zn_i18n::MsgId::ChatWidgetBarChart,
        ChartData::Line { .. } => zn_i18n::MsgId::ChatWidgetLineChart,
        ChartData::Pie { .. } => zn_i18n::MsgId::A11yChatDiagramPie,
        ChartData::Scatter { .. } => zn_i18n::MsgId::ChatWidgetScatterPlot,
    });

    let selected_tab = if state.show_table { "table" } else { "chart" };
    let toggle_id = id.clone();
    let switcher = SegmentedControl::new(child_id(&id, "chart-mode"), selected_tab)
        .segment(
            "chart",
            zn_ui_theme::tr(zn_i18n::MsgId::A11yChatDiagramChart),
            None,
        )
        .segment(
            "table",
            zn_ui_theme::tr(zn_i18n::MsgId::ChatWidgetTabTable),
            None,
        )
        .size(ControlSize::Sm)
        .on_change(move |value, window, cx| {
            let want_table = value.as_ref() == "table";
            update_state(toggle_id.clone(), window, cx, |st| {
                st.show_table = want_table;
            });
        });

    let copy = CopyButton::new(child_id(&id, "chart-copy"), tsv);
    let aria = match chart.unit.as_deref() {
        Some(u) => zn_ui_theme::tf(
            zn_i18n::MsgId::A11yChatChartSummaryUnit,
            &[
                ("kind", zn_i18n::Arg::Text(&kind_word)),
                ("title", zn_i18n::Arg::Text(&chart.title)),
                ("unit", zn_i18n::Arg::Text(u)),
            ],
        ),
        None => zn_ui_theme::tf(
            zn_i18n::MsgId::A11yChatChartSummary,
            &[
                ("kind", zn_i18n::Arg::Text(&kind_word)),
                ("title", zn_i18n::Arg::Text(&chart.title)),
            ],
        ),
    };

    let body: AnyElement = if state.show_table {
        render_table_body(tbl_id, &as_table, host, &tbl_state, cx)
    } else {
        render_chart_canvas(&id, &chart, cx)
    };

    let theme = cx.theme();
    let colors = &theme.colors;
    let unit_label = chart.unit.as_deref().map(|u| {
        zn_ui_theme::tf(
            zn_i18n::MsgId::ChatWidgetUnitLabel,
            &[("unit", zn_i18n::Arg::Text(u))],
        )
    });
    let toolbar = div()
        .w_full()
        .min_w_0()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(theme.text_size(TextSize::Xs))
                .text_color(colors.fg_muted)
                .child(unit_label.unwrap_or(kind_word)),
        )
        .child(
            div()
                .debug_selector(|| "widget-chart-mode".to_owned())
                .child(switcher),
        );

    card_shell(id, aria, cx)
        .child(card_header(
            kind_icon,
            chart.title,
            None,
            Some(copy.into_any_element()),
            cx,
        ))
        .child(toolbar)
        .child(body)
        .into_any_element()
}

fn render_chart_canvas(id: &SharedString, chart: &ChartSpec, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let unit_for_fmt = chart.unit.clone();
    let make_fmt = move |v: f64| match unit_for_fmt.as_deref() {
        Some("%") => format!("{}%", compact(v)),
        _ => compact(v),
    };

    let mut content = div().w_full().min_w_0().p_3().flex().flex_col().gap_2p5();

    match &chart.data {
        ChartData::Bar {
            labels,
            series,
            horizontal,
            stacked,
        } => {
            let max_label_len = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0);
            let use_horizontal = horizontal.unwrap_or(labels.len() > 4 || max_label_len > 8);
            let mut bar =
                BarChart::new(child_id(id, "bar"), labels.iter().cloned()).format(make_fmt);
            if use_horizontal {
                bar = bar.horizontal();
            }
            if *stacked {
                bar = bar.stacked();
            }
            for s in series {
                bar = bar.series(Series::new(s.name.clone(), s.values.iter().copied()));
            }
            let h = if use_horizontal {
                (labels.len() as f32 * 30.0 + 56.0).clamp(150.0, 260.0)
            } else {
                188.0
            };
            content = content
                .child(div().w_full().min_w_0().child(bar.h(px(h))))
                .child(render_series_key(
                    series
                        .iter()
                        .enumerate()
                        .map(|(ix, s)| {
                            let (lo, hi) = value_range(&s.values);
                            let summary = format_range(lo, hi, chart.unit.as_deref());
                            (ix, s.name.clone(), summary)
                        })
                        .collect(),
                    chart.x_label.as_deref(),
                    chart.y_label.as_deref(),
                    cx,
                ));
        }
        ChartData::Line { labels, series } => {
            let mut line =
                LineChart::new(child_id(id, "line"), labels.iter().cloned()).format(make_fmt);
            for s in series {
                line = line.series(Series::new(s.name.clone(), s.values.iter().copied()));
            }
            content = content
                .child(div().w_full().min_w_0().child(line.h(px(192.))))
                .child(render_series_key(
                    series
                        .iter()
                        .enumerate()
                        .map(|(ix, s)| {
                            let first = s.values.first().copied().unwrap_or(0.0);
                            let last = s.values.last().copied().unwrap_or(0.0);
                            let summary = format!(
                                "{} to {}",
                                format_with_unit(first, chart.unit.as_deref()),
                                format_with_unit(last, chart.unit.as_deref()),
                            );
                            (ix, s.name.clone(), summary)
                        })
                        .collect(),
                    chart.x_label.as_deref(),
                    chart.y_label.as_deref(),
                    cx,
                ));
        }
        ChartData::Pie { slices } => {
            let total: f64 = slices.iter().map(|s| s.value).sum();
            let total_str = format_number(total);
            let center_label = chart.unit.clone().unwrap_or_else(|| "total".to_owned());
            let mut pie = PieChart::new(child_id(id, "pie")).donut(total_str, center_label);
            for slice in slices {
                pie = pie.slice(slice.label.clone(), slice.value);
            }
            // Breakdown rows pair each theme color with a distinct geometric marker, exact value and share.
            let mut breakdown = div()
                .w_full()
                .min_w_0()
                .pt_2()
                .border_t_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap_1();
            for (ix, slice) in slices.iter().enumerate() {
                let pct = if total > 0.0 {
                    (slice.value / total) * 100.0
                } else {
                    0.0
                };
                let color = tint(&colors, ix);
                breakdown = breakdown.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .child(series_marker(ix, color))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg)
                                        .child(Ellipsis::new(slice.label.clone())),
                                ),
                        )
                        .child(
                            tabular(div())
                                .flex_none()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(format!(
                                    "{} ({pct:.0}%)",
                                    format_with_unit(slice.value, chart.unit.as_deref())
                                )),
                        ),
                );
            }
            content = content
                .child(div().w_full().min_w_0().child(pie.h(px(184.))))
                .child(breakdown);
        }
        ChartData::Scatter { series } => {
            let x_axis = chart.x_label.clone().unwrap_or_else(|| "X".to_owned());
            let y_axis = chart
                .y_label
                .clone()
                .or_else(|| chart.unit.clone())
                .unwrap_or_else(|| "Y".to_owned());
            let mut scatter = ScatterChart::new(child_id(id, "scatter"))
                .axes(x_axis.clone(), y_axis.clone())
                .format(compact);
            for s in series {
                scatter = scatter.points(Points::new(s.name.clone(), s.points.iter().copied()));
            }
            content = content
                .child(div().w_full().min_w_0().child(scatter.h(px(196.))))
                .child(render_series_key(
                    series
                        .iter()
                        .enumerate()
                        .map(|(ix, s)| {
                            let n = s.points.len();
                            let n_s = n.to_string();
                            let summary = zn_ui_theme::tr_plural(
                                zn_i18n::MsgId::ChatWidgetPointCount,
                                n as u64,
                                &[("count", n_s.as_str())],
                            )
                            .to_string();
                            (ix, s.name.clone(), summary)
                        })
                        .collect(),
                    Some(&x_axis),
                    Some(&y_axis),
                    cx,
                ));
        }
    }

    content.into_any_element()
}

/// Distinct geometric markers paired with theme colors so series never rely on color alone.
fn series_marker(ix: usize, color: Hsla) -> AnyElement {
    let base = div().flex_none();
    match ix % 6 {
        // Solid circle
        0 => base
            .size(px(8.))
            .rounded_full()
            .bg(color)
            .into_any_element(),
        // Solid square
        1 => base
            .size(px(8.))
            .rounded(px(1.5))
            .bg(color)
            .into_any_element(),
        // Hollow ring
        2 => base
            .size(px(8.))
            .rounded_full()
            .border_2()
            .border_color(color)
            .into_any_element(),
        // Horizontal capsule bar
        3 => base
            .w(px(10.))
            .h(px(4.))
            .rounded_full()
            .bg(color)
            .into_any_element(),
        // Outlined square
        4 => base
            .size(px(8.))
            .rounded(px(1.5))
            .border_2()
            .border_color(color)
            .into_any_element(),
        // Tall pill
        _ => base
            .w(px(5.))
            .h(px(9.))
            .rounded_full()
            .bg(color)
            .into_any_element(),
    }
}

fn render_series_key(
    items: Vec<(usize, String, String)>,
    x_label: Option<&str>,
    y_label: Option<&str>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = &theme.colors;
    let axis_caption = match (x_label, y_label) {
        (Some(x), Some(y)) => Some(
            zn_ui_theme::tr_args(zn_i18n::MsgId::ChatWidgetAxesBoth, &[("x", x), ("y", y)])
                .to_string(),
        ),
        (Some(x), None) => Some(
            zn_ui_theme::tr_args(zn_i18n::MsgId::ChatWidgetAxesAcross, &[("x", x)]).to_string(),
        ),
        (None, Some(y)) => Some(
            zn_ui_theme::tr_args(zn_i18n::MsgId::ChatWidgetAxesValues, &[("y", y)]).to_string(),
        ),
        (None, None) => None,
    };

    div()
        .w_full()
        .min_w_0()
        .pt_2()
        .border_t_1()
        .border_color(colors.border)
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .children(items.into_iter().map(|(ix, name, summary)| {
                    let color = tint(colors, ix);
                    div()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(series_marker(ix, color))
                        .child(
                            div()
                                .text_size(theme.text_size(TextSize::Xs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.fg)
                                .child(name),
                        )
                        .child(
                            tabular(div())
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(summary),
                        )
                })),
        )
        .when_some(axis_caption, |col, cap| {
            col.child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_subtle)
                    .child(cap),
            )
        })
        .into_any_element()
}

fn value_range(values: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in values {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if lo.is_finite() && hi.is_finite() {
        (lo, hi)
    } else {
        (0.0, 0.0)
    }
}

fn format_with_unit(v: f64, unit: Option<&str>) -> String {
    let num = format_number(v);
    match unit {
        Some("%") => format!("{num}%"),
        Some(u) => format!("{num} {u}"),
        None => num,
    }
}

fn format_range(lo: f64, hi: f64, unit: Option<&str>) -> String {
    if (lo - hi).abs() < 1e-9 {
        format_with_unit(lo, unit)
    } else {
        format!("{} to {}", format_number(lo), format_with_unit(hi, unit))
    }
}

// ---------------------------------------------------------------------------
// 4. Choices card (puts visible plain text in the message box)
// ---------------------------------------------------------------------------

fn render_choices(
    id: SharedString,
    choices: ChoicesSpec,
    host: &WidgetHost,
    state: &WidgetState,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let multiple = choices.multiple;
    let mode_hint = zn_ui_theme::tr(if multiple {
        zn_i18n::MsgId::ChatWidgetPickOneOrMore
    } else {
        zn_i18n::MsgId::ChatWidgetPickOne
    });
    let aria = zn_ui_theme::tf(
        zn_i18n::MsgId::A11yChatChoiceQuestion,
        &[
            ("question", zn_i18n::Arg::Text(&choices.question)),
            ("hint", zn_i18n::Arg::Text(&mode_hint)),
        ],
    );

    let mut body = div()
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(theme.text_size(TextSize::Sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.fg)
                        .child(choices.question.clone()),
                )
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(mode_hint),
                ),
        );

    let mut options_col = div().w_full().min_w_0().flex().flex_col().gap_1p5();
    for (idx, opt) in choices.options.iter().enumerate() {
        let selected = state.picked.contains(&idx);
        let toggle_id = id.clone();
        let card_id = SharedString::from(format!("{id}-opt-{idx}"));

        let choice_el: AnyElement = if multiple {
            let mut card = CheckboxCard::new(card_id, selected, opt.label.clone()).on_change(
                move |checked, window, cx| {
                    update_state(toggle_id.clone(), window, cx, |st| {
                        toggle_multi(&mut st.picked, idx, checked);
                        st.applied_reply = false;
                    });
                },
            );
            if let Some(detail) = opt.detail.clone() {
                card = card.description(detail);
            }
            card.into_any_element()
        } else {
            let mut card = RadioCard::new(card_id, selected, opt.label.clone()).on_select(
                move |window, cx| {
                    update_state(toggle_id.clone(), window, cx, |st| {
                        st.picked = vec![idx];
                        st.applied_reply = false;
                    });
                },
            );
            if let Some(detail) = opt.detail.clone() {
                card = card.description(detail);
            }
            card.into_any_element()
        };

        options_col = options_col.child(
            div()
                .w_full()
                .min_w_0()
                .debug_selector(move || format!("widget-choice-{idx}"))
                .child(choice_el),
        );
    }

    let reply_text = format_choices_reply(&choices, &state.picked);
    let can_apply = reply_text.is_some();
    let reply_cb = host.reply.clone();
    let apply_id = id.clone();

    let button_label = zn_ui_theme::tr(if state.applied_reply {
        zn_i18n::MsgId::ChatWidgetInMessageBox
    } else {
        zn_i18n::MsgId::ChatAddToMessage
    });
    let button = Button::new(child_id(&id, "apply-choice"), button_label)
        .variant(if state.applied_reply {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Primary
        })
        .icon(if state.applied_reply {
            IconName::Check
        } else {
            IconName::CornerDownRight
        })
        .size(ControlSize::Sm)
        .disabled(!can_apply)
        .on_click(move |event, window, cx| {
            if is_primary_activation(event)
                && let Some(text) = reply_text.clone()
            {
                reply_cb(text, cx);
                update_state(apply_id.clone(), window, cx, |st| {
                    st.applied_reply = true;
                });
            }
        });

    let footer = div()
        .w_full()
        .pt_1()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(theme.text_size(TextSize::Xs))
                .text_color(colors.fg_subtle)
                .child(zn_ui_theme::tr(if state.applied_reply {
                    zn_i18n::MsgId::ChatWidgetChoiceReady
                } else {
                    zn_i18n::MsgId::ChatWidgetChoiceHint
                })),
        )
        .child(
            div()
                .debug_selector(|| "widget-choice-apply".to_owned())
                .child(button),
        );

    body = body.child(options_col).child(footer);
    card_shell(id, aria, cx).child(body).into_any_element()
}

fn toggle_multi(picked: &mut Vec<usize>, idx: usize, checked: bool) {
    if checked {
        if !picked.contains(&idx) {
            picked.push(idx);
            picked.sort_unstable();
        }
    } else {
        picked.retain(|&v| v != idx);
    }
}
