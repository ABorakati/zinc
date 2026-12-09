use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui::{
    div, list, px, AnyView, App, AppContext, ClickEvent, Context, Entity, FocusHandle, FontWeight,
    Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    Point, Render, SharedString, StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::{
    AppState, CardDensity, ChildSummary, CitationCopy, DragItemsPayload, GroupBy, ItemSummary,
    LibraryView, MenuAction, ViewMode,
};
use zn_ui_theme::bidi::{bidi_isolate, field_direction, safe_truncate_chars, Dir};
use zn_ui_theme::{
    elastic_listener, format_number, glow_layer_rounded, icon, item_type_icon, item_type_label,
    list_checkbox, mix_hsla, parse_hex_color, pressable, stretch_layer, with_alpha, ScrollEdges,
    ThemeTokens, WhenExt,
};

use crate::drag::{build_drag_payload, DragGhostView};
use crate::groups::{
    authors_text, child_label, child_look, compute_groups, extra_attachments, field_str,
    is_regular, is_starred, needs_full_text, open_label, plural, webpage_of, DisplayGroup,
    STAR_TAG,
};
use crate::menus::item_context_menu;
use crate::ItemsPaneView;

/// Flattened row model for the virtualised Quiet Paper CardList.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CardListRow {
    GroupHeader {
        label: String,
        count: i64,
        group_key: String,
        collapsed: bool,
    },
    Item {
        item_index: usize,
        expanded: bool,
    },
    Child {
        parent_index: usize,
        parent_key: String,
        child: ChildSummary,
        child_index: usize,
        is_last: bool,
    },
}

/// Vertical padding `(top, bottom)` of a group header row; always equal so content is centred.
pub(crate) fn group_header_padding(_scale: f32) -> (f32, f32) {
    (10.0, 10.0)
}

/// Height of the card's title row (title line vs. hover action buttons).
fn card_title_row_height(compact: bool, scale: f32) -> f32 {
    let title_lh = (if compact { 19.5 } else { 21.5 }) * scale;
    let right_btns_h = if compact { 22.0 } else { 24.0 };
    title_lh.max(right_btns_h).ceil()
}

/// Height of a tag pill inside a card, growing with large UI scales so text never clips.
fn card_tag_pill_height(compact: bool, scale: f32) -> f32 {
    let tag_font = (if compact { 10.2 } else { 11.0 }) * scale;
    let base: f32 = if compact { 17.0 } else { 20.0 };
    base.max((tag_font * 1.45).ceil() + 2.0)
}

/// Height of an action button or count chip in a card's bottom row.
fn card_action_btn_height(compact: bool, scale: f32) -> f32 {
    let btn_font = 12.0 * scale;
    let base: f32 = if compact { 22.0 } else { 26.0 };
    base.max((btn_font * 1.45).ceil() + 6.0)
}

/// Fixed row height of a collapsed card, derived from the actual vertical chrome, margins,
/// fixed-height buttons/pills, and scaled text lines so nothing clips at any density or UI scale.
pub(crate) fn card_row_height(
    compact: bool,
    show_abstract: bool,
    show_tags: bool,
    scale: f32,
) -> f32 {
    let outer_pad_y = 4.0; // pt(2) + pb(2)
    let card_border_y = 2.0; // border_1 top + bottom
    let card_pad_y = if compact { 12.0 } else { 20.0 }; // pt + pb
    let title_h = card_title_row_height(compact, scale);
    let meta_mt = if compact { 2.0 } else { 3.0 };
    let meta_font = (if compact { 11.8 } else { 12.8 }) * scale;
    let meta_pill_h = if compact { 16.0 } else { 18.0 };
    let meta_h = meta_mt + (meta_font * 1.45).ceil().max(meta_pill_h);
    let abstract_h = if show_abstract {
        let abs_mt = if compact { 2.0 } else { 4.0 };
        let abs_lh = (if compact { 14.5 } else { 16.5 }) * scale;
        abs_mt + (abs_lh * 2.0).ceil()
    } else {
        0.0
    };
    let tags_h = if show_tags {
        let tags_mt = if compact { 3.0 } else { 5.0 };
        tags_mt + card_tag_pill_height(compact, scale)
    } else {
        0.0
    };
    let actions_mt = if compact { 4.0 } else { 7.0 };
    let actions_shadow_pb = 4.0;
    let actions_h = actions_mt + card_action_btn_height(compact, scale) + actions_shadow_pb;
    outer_pad_y
        + card_border_y
        + card_pad_y
        + title_h
        + meta_h
        + abstract_h
        + tags_h
        + actions_h
        + 2.0
}

/// Horizontal pixels a card adds around its tags row: the outer row's padding (10 px each side),
/// the card's own padding (10 px each side), the left icon column (22 px) and the gap before the
/// right column (12 px).
pub const CARD_TAGS_CHROME_W: f32 = 74.0;

/// Width a card's tags row may use at the given card width.
pub fn tags_row_width(card_width: f32) -> f32 {
    (card_width - CARD_TAGS_CHROME_W).max(0.0)
}

// Card list geometry (px, before the UI scale) that a card and its child rows share, so the
// children line up with the card they belong to.
/// Padding the list row puts around a card, each side.
const CARD_OUTER_PX: f32 = 10.0;
/// Padding inside a card, each side.
const CARD_PX: f32 = 10.0;
/// Width of the card's left column (type icon and expand chevron).
const CARD_ICON_COL_W: f32 = 22.0;
/// Gap between the card's left column and its title column.
const CARD_COL_GAP: f32 = 12.0;
/// Width of the vertical guide line beside the child rows.
const CARD_GUIDE_W: f32 = 2.0;
/// Space below an expanded card's last line, before its first child row.
const CARD_EXPANDED_PB: f32 = 5.0;
/// Vertical padding of a child row, above and below its card.
const CARD_CHILD_PAD_Y: f32 = 3.0;
/// Extra padding below the last child so it ends where a card's own content ends (7 px more than
/// `CARD_CHILD_PAD_Y`, as `CARD_CHILD_TAIL` in the scrollbar model counts).
const CARD_CHILD_LAST_PB: f32 = 10.0;

/// Distances from a card's left content edge to the child guide line's left edge and to the
/// child cards' left edge. The guide sits centred under the expand chevron, and the child cards
/// start at the parent's title column.
pub(crate) fn child_row_offsets() -> (f32, f32) {
    (
        (CARD_ICON_COL_W - CARD_GUIDE_W) / 2.0,
        CARD_ICON_COL_W + CARD_COL_GAP,
    )
}

/// Estimated label advance of a tag pill as a fraction of its font size (sans, medium weight).
const TAG_CHAR_W: f32 = 0.56;

/// Gap between tag pills, matching the row's gap.
pub const TAG_PILL_GAP: f32 = 4.0;

/// Estimated width of the pill drawn for `tag`, padding and border included, capped at the pill's
/// `max_w` (164 px).
pub fn tag_pill_width(tag: &str, font_size: f32, pad_x: f32) -> f32 {
    let chars = tag.chars().count().max(1) as f32;
    (chars * font_size * TAG_CHAR_W + pad_x * 2.0 + 2.0)
        .ceil()
        .min(164.0)
}

/// Estimated width of the `+N` chip at `font_size`.
pub fn tag_overflow_chip_width(hidden: usize, font_size: f32) -> f32 {
    let chars = hidden.to_string().chars().count() as f32 + 1.0;
    (chars * font_size * TAG_CHAR_W).ceil()
}

/// Horizontal gap between action buttons in a card's action row.
pub const CARD_ACTION_GAP: f32 = 6.0;

/// Estimated width of a card action button (with or without its text label).
pub fn card_action_button_width(label: &str, labeled: bool, compact: bool, scale: f32) -> f32 {
    let icon_w: f32 = if compact { 13.0 } else { 14.0 };
    if compact || !labeled {
        let pad: f32 = if compact { 6.0 } else { 8.0 };
        (pad * 2.0 + icon_w + 2.0).ceil()
    } else {
        let font_size = 12.0 * scale;
        let text_w = (label.chars().count() as f32 * font_size * 0.62).ceil();
        (20.0 + icon_w + 5.0 + text_w + 4.0).ceil()
    }
}

/// Estimated width of a card count chip (notes or extra attachments).
pub fn card_count_chip_width(label: &str, is_notes: bool, compact: bool, scale: f32) -> f32 {
    let icon_w = if compact { 13.0 } else { 14.0 };
    let pad = if compact {
        6.0
    } else if is_notes {
        10.0
    } else {
        9.0
    };
    let font_size = 12.0 * scale;
    let text_w = (label.chars().count() as f32 * font_size * 0.62).ceil();
    (pad * 2.0 + icon_w + 5.0 + text_w + 4.0).ceil()
}

/// Responsive fit plan for a card's bottom action row so buttons never slice off at the right edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardActionFit {
    /// Keep text label on the primary button (`Open PDF` / `Find full text`).
    pub primary_labeled: bool,
    /// Keep text labels on secondary buttons (`Open webpage`, `Cite`, `Quick Copy`).
    pub secondary_labeled: bool,
    /// How many items in the action row fit whole inside `available_width`.
    pub visible_count: usize,
}

fn row_total_width(widths: &[f32], gap: f32) -> f32 {
    if widths.is_empty() {
        return 0.0;
    }
    widths.iter().sum::<f32>() + gap * (widths.len().saturating_sub(1) as f32)
}

fn prefix_fit_count(widths: &[f32], available_width: f32, gap: f32) -> usize {
    let mut used = 0.0;
    let mut count = 0usize;
    for (idx, &w) in widths.iter().enumerate() {
        let next = used + w + if idx == 0 { 0.0 } else { gap };
        if next > available_width {
            break;
        }
        used = next;
        count += 1;
    }
    count
}

/// Fit a card's action buttons inside `available_width`:
/// 1. Full labels if everything fits.
/// 2. Primary CTA stays labeled; secondary buttons drop to icon-only (with tooltips).
/// 3. If still too wide, primary also drops to icon-only and only whole buttons that fit are drawn.
pub fn fit_card_actions(
    full_widths: &[f32],
    secondary_compact_widths: &[f32],
    all_compact_widths: &[f32],
    available_width: f32,
    gap: f32,
) -> CardActionFit {
    let total = full_widths.len();
    if total == 0 || !(available_width > 0.0) || !available_width.is_finite() {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: true,
            visible_count: total,
        };
    }

    if row_total_width(full_widths, gap) <= available_width {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: true,
            visible_count: total,
        };
    }

    if row_total_width(secondary_compact_widths, gap) <= available_width {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: false,
            visible_count: total,
        };
    }

    let sec_fit = prefix_fit_count(secondary_compact_widths, available_width, gap);
    let all_fit = prefix_fit_count(all_compact_widths, available_width, gap);
    if all_fit > sec_fit || sec_fit == 0 {
        CardActionFit {
            primary_labeled: false,
            secondary_labeled: false,
            visible_count: all_fit.max(1).min(total),
        }
    } else {
        CardActionFit {
            primary_labeled: true,
            secondary_labeled: false,
            visible_count: sec_fit,
        }
    }
}

/// Which tag pills a card draws: `shown` pills (a prefix, in order), how many the `+N` chip hides,
/// and whether the first pill shrinks with an ellipsis instead of being cut mid-word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagPillFit {
    pub shown: usize,
    pub hidden: usize,
    pub truncate_first: bool,
}

/// Fit `pill_widths` into `available_width` without ever cutting a pill mid-word: keep the widest
/// prefix that fits together with the `+N` chip for everything else. When not even the first pill
/// fits, it shrinks with an ellipsis (`truncate_first`) and the chip is dropped. A width of zero
/// or less (not measured yet) keeps every pill.
pub fn fit_tag_pills(
    pill_widths: &[f32],
    available_width: f32,
    gap: f32,
    chip_width: f32,
) -> TagPillFit {
    let total = pill_widths.len();
    if total == 0 {
        return TagPillFit {
            shown: 0,
            hidden: 0,
            truncate_first: false,
        };
    }
    if !(available_width > 0.0) || !available_width.is_finite() {
        return TagPillFit {
            shown: total,
            hidden: 0,
            truncate_first: false,
        };
    }

    let mut used = 0.0;
    let mut shown = 0usize;
    for (idx, width) in pill_widths.iter().enumerate() {
        let with_pill = used + width + if idx == 0 { 0.0 } else { gap };
        let hidden = total - (shown + 1);
        let needed = with_pill + if hidden > 0 { gap + chip_width } else { 0.0 };
        if needed > available_width {
            break;
        }
        used = with_pill;
        shown += 1;
    }

    if shown == 0 {
        TagPillFit {
            shown: 1,
            hidden: total - 1,
            truncate_first: true,
        }
    } else {
        TagPillFit {
            shown,
            hidden: total - shown,
            truncate_first: false,
        }
    }
}

/// One-line hover tooltip for a tag pill whose label is truncated.
struct CardTooltip(SharedString);

impl Render for CardTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(320.))
            .rounded(px(6.))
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

/// Hover tooltip showing a tag's full name.
pub(crate) fn tag_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| CardTooltip(text.clone())).into()
}

fn item_citekey(item: &ItemSummary) -> Option<String> {
    if let Some(ck) = field_str(item, "citationKey") {
        let trimmed = ck.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(extra) = field_str(item, "extra") {
        for line in extra.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("Citation Key:")
                .or_else(|| trimmed.strip_prefix("citation key:"))
            {
                let val = rest.trim();
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

fn abstract_snippet(item: &ItemSummary) -> Option<String> {
    let raw = field_str(item, "abstractNote")?;
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(safe_truncate_chars(&collapsed, 220))
}

/// Join non-empty trimmed metadata segments with a single clean `" · "` separator
/// (never double `"· ·"` or trailing `"·"` when a field is empty).
pub(crate) fn join_meta_parts<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn build_card_rows(st: &AppState) -> Vec<CardListRow> {
    let groups = if st.group_by != GroupBy::None {
        compute_groups(st)
    } else {
        Vec::new()
    };
    build_card_rows_from(
        &st.items,
        st.group_by,
        &groups,
        &st.collapsed_groups,
        &st.expanded_items,
        &st.item_children,
    )
}

/// Pure flattening helper for grouping, collapsed groups, and expanded child attachment/note rows.
pub(crate) fn build_card_rows_from(
    items: &[ItemSummary],
    group_by: GroupBy,
    groups: &[DisplayGroup],
    collapsed_groups: &HashSet<String>,
    expanded_items: &HashSet<String>,
    item_children: &HashMap<String, Vec<ChildSummary>>,
) -> Vec<CardListRow> {
    let mut rows = Vec::with_capacity(items.len());
    if group_by != GroupBy::None {
        for group in groups {
            let collapsed = collapsed_groups.contains(&group.key);
            rows.push(CardListRow::GroupHeader {
                label: group.label.clone(),
                count: group.count,
                group_key: group.key.clone(),
                collapsed,
            });
            if !collapsed {
                for &idx in &group.item_indices {
                    push_card_item_and_children(
                        items,
                        idx,
                        expanded_items,
                        item_children,
                        &mut rows,
                    );
                }
            }
        }
    } else {
        for idx in 0..items.len() {
            push_card_item_and_children(items, idx, expanded_items, item_children, &mut rows);
        }
    }
    rows
}

fn push_card_item_and_children(
    items: &[ItemSummary],
    idx: usize,
    expanded_items: &HashSet<String>,
    item_children: &HashMap<String, Vec<ChildSummary>>,
    rows: &mut Vec<CardListRow>,
) {
    let Some(item) = items.get(idx) else {
        return;
    };
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && expanded_items.contains(&item.key);
    rows.push(CardListRow::Item {
        item_index: idx,
        expanded,
    });
    if expanded {
        if let Some(children) = item_children.get(&item.key) {
            let count = children.len();
            for (c_idx, child) in children.iter().enumerate() {
                rows.push(CardListRow::Child {
                    parent_index: idx,
                    parent_key: item.key.clone(),
                    child: child.clone(),
                    child_index: c_idx,
                    is_last: c_idx + 1 == count,
                });
            }
        }
    }
}

/// Which ends of the card list the view sits on. Read from the rows the list has laid out: the
/// first row at offset zero is the top, the last row's bottom at the view's bottom is the end.
/// A list whose rows all fit has no edges (it does not stretch).
fn card_list_edges(state: &gpui::ListState) -> ScrollEdges {
    let count = state.item_count();
    if count == 0 {
        return ScrollEdges::default();
    }
    let first = state.logical_scroll_top();
    let view = state.viewport_bounds();
    let top = first.item_ix == 0 && f32::from(first.offset_in_item) <= 0.5;
    let bottom = state
        .bounds_for_item(count - 1)
        .is_some_and(|b| b.bottom() <= view.bottom() + px(1.0) && b.bottom() > view.top());
    if top && bottom {
        return ScrollEdges::default();
    }
    ScrollEdges { top, bottom }
}

pub(crate) fn render_cards_view(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    stretch: f32,
    cx: &mut Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let (row_key, is_empty, empty_msg) = {
        let st = this.state.read(cx);
        let key = crate::RowCacheKey::from_state(this.state_gen, st);
        if this.card_rows_key != Some(key) {
            this.card_rows = build_card_rows(st);
            this.card_rows_key = Some(key);
        }
        let is_empty = st.items.is_empty() || this.card_rows.is_empty();
        let empty_msg = match st.view {
            LibraryView::Publications => "No items in My Publications",
            LibraryView::Trash => "Trash is empty",
            LibraryView::Duplicates => "No duplicate items",
            _ => "No items",
        };
        (key, is_empty, empty_msg)
    };

    let row_count = this.card_rows.len();

    if is_empty {
        return div()
            .flex()
            .flex_1()
            .size_full()
            .items_start()
            .justify_center()
            .pt(px(40.))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(empty_msg),
            )
            .into_any_element();
    }

    if this.card_list_count != row_count {
        this.card_list_state.reset(row_count);
        this.card_list_count = row_count;
    }

    // Heights of every row (from row counts and fixed row heights) let the scrollbar size and place
    // its thumb for the whole list, including rows still loading in the background. Cached across
    // scroll frames so scrolling stays O(1) instead of rebuilding prefix sums for all rows.
    let sb_key = (row_key, ViewMode::Cards, theme.scale.to_bits());
    if this.scrollbar_model_key != Some(sb_key) {
        let st = this.state.read(cx);
        let compact = st.card_density == CardDensity::Compact;
        let item_h = card_row_height(compact, st.show_card_abstract, st.show_card_tags, theme.scale);
        let (item_h, header_h, child_h, child_tail) =
            crate::scrollbar::card_heights(item_h, compact, theme.scale);
        let unloaded = (st.total_items.max(0) as usize).saturating_sub(st.items.len());
        this.scrollbar.model = crate::scrollbar::card_model(
            &this.card_rows,
            item_h,
            header_h,
            child_h,
            child_tail,
            unloaded,
        );
        this.scrollbar_model_key = Some(sb_key);
    }

    let list_state = this.card_list_state.clone();
    let edge_state = this.card_list_state.clone();
    let wheel = elastic_listener(&this.elastic, move || card_list_edges(&edge_state));
    let entity = cx.entity().clone();
    let vlist = list(list_state, move |row_idx, _window, cx| {
        entity.update(cx, |this, cx| render_single_card_row(this, row_idx, cx))
    })
    .size_full();
    let scrollbar = crate::scrollbar::render_scrollbar(this, ViewMode::Cards, theme, cx);
    // The tag pills only draw what fits the row's measured width, so a resize re-renders the
    // visible cards once with the new width and never cuts a pill mid-word.
    let measured_width = this.card_pane_width.clone();
    let entity_for_width = cx.entity().clone();

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .on_children_prepainted(move |bounds, _window, cx| {
            let width = bounds
                .iter()
                .map(|b| f32::from(b.size.width))
                .fold(0.0, f32::max);
            if (width - measured_width.get()).abs() > 0.5 {
                measured_width.set(width);
                entity_for_width.update(cx, |_, cx| cx.notify());
            }
        })
        .child(wheel)
        .child(stretch_layer(stretch, vlist))
        .children(scrollbar)
        .into_any_element()
}

fn render_single_card_row(
    this: &mut ItemsPaneView,
    row_idx: usize,
    cx: &mut Context<ItemsPaneView>,
) -> gpui::AnyElement {
    render_cards_range(this, row_idx..row_idx + 1, false, cx)
        .into_iter()
        .next()
        .unwrap_or_else(|| div().into_any_element())
}

fn render_cards_range(
    this: &mut ItemsPaneView,
    range: Range<usize>,
    uniform_height: bool,
    cx: &mut Context<ItemsPaneView>,
) -> Vec<gpui::AnyElement> {
    let theme = cx.global::<ThemeTokens>().clone();
    let st = this.state.read(cx);
    let compact = st.card_density == CardDensity::Compact;
    let card_width = this.card_pane_width.get();
    let row_h = card_row_height(compact, st.show_card_abstract, st.show_card_tags, theme.scale);
    let header_h = if uniform_height {
        row_h
    } else {
        38.0 * theme.scale
    };
    // tall enough for the child row's icon box and two lines of text plus its padding (they
    // were 36 px and the content spilled into the next row)
    let child_h = if uniform_height {
        row_h
    } else {
        crate::scrollbar::card_child_height(compact, theme.scale)
    };
    let mut out = Vec::with_capacity(range.len());

    for row_idx in range {
        let Some(row) = this.card_rows.get(row_idx) else {
            continue;
        };
        let el = match row {
            CardListRow::GroupHeader {
                label,
                count,
                group_key,
                collapsed,
            } => render_group_header(
                &this.state,
                row_idx,
                label,
                *count,
                group_key,
                *collapsed,
                uniform_height.then_some(header_h),
                &theme,
            )
            .into_any_element(),
            CardListRow::Item {
                item_index,
                expanded,
            } => {
                if let Some(item) = st.items.get(*item_index) {
                    let selected = st.is_selected(&item.key);
                    let unread = st.is_unread(item);
                    let has_children = (item.attachment_count + item.note_count) > 0;
                    render_card_row(
                        &this.state,
                        st,
                        item,
                        *item_index,
                        row_idx,
                        compact,
                        row_h,
                        selected,
                        unread,
                        has_children,
                        *expanded,
                        card_width,
                        &this.focus_handle,
                        &theme,
                    )
                    .into_any_element()
                } else {
                    div().h(px(row_h)).w_full().into_any_element()
                }
            }
            CardListRow::Child {
                parent_index,
                parent_key,
                child,
                child_index,
                is_last,
            } => render_card_child_row(
                &this.state,
                parent_key,
                child,
                *parent_index,
                *child_index,
                row_idx,
                *is_last,
                compact,
                child_h,
                &this.focus_handle,
                &theme,
            )
            .into_any_element(),
        };
        out.push(el);
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn render_group_header(
    state: &Entity<AppState>,
    row_idx: usize,
    label: &str,
    count: i64,
    group_key: &str,
    collapsed: bool,
    fixed_h: Option<f32>,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_c = state.clone();
    let gkey = group_key.to_owned();
    let hover_bg = theme.glass.row_hover;
    let (pad_top, pad_bottom) = group_header_padding(theme.scale);

    // Natural height (padding + content) unless a uniform row height is required. A fixed,
    // bottom-anchored box used to clip the top padding and push the label above centre.
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .justify_center()
        .when(fixed_h.is_some(), |d| {
            d.h(px(fixed_h.unwrap_or(0.))).overflow_hidden()
        })
        .child(
            div()
                .id(("card-group-hdr", row_idx))
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(8.))
                .border_t_1()
                .border_b_1()
                .border_color(with_alpha(theme.border, 0.60))
                .bg(with_alpha(theme.muted, 0.55))
                .px(px(20.))
                .pt(px(pad_top))
                .pb(px(pad_bottom))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_c.update(cx, |st, cx| {
                        if st.collapsed_groups.contains(&gkey) {
                            st.collapsed_groups.remove(&gkey);
                        } else {
                            st.collapsed_groups.insert(gkey.clone());
                        }
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(16.7 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.10))
                        .px(px(8.))
                        .py(px(1.))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child(format_number(count)),
                        ),
                )
                .child(div().flex_1())
                .child(icon(
                    if collapsed {
                        "chevron-right"
                    } else {
                        "chevron-down"
                    },
                    16.,
                    theme.muted_foreground,
                )),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_card_row(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    index: usize,
    row_idx: usize,
    compact: bool,
    row_h: f32,
    selected: bool,
    unread: bool,
    has_children: bool,
    expanded: bool,
    card_width: f32,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let key = item.key.clone();
    let title_str = if item.title.trim().is_empty() {
        "(untitled)".to_owned()
    } else {
        item.title.clone()
    };
    let starred = is_starred(item);
    let hover_card_bg = theme.glass.row_hover;
    let hover_btn_bg = with_alpha(theme.foreground, 0.08);
    let orange_hover_bg = mix_hsla(theme.orange, 0.14, theme.card);
    let card_group: SharedString = format!("card-row-{row_idx}").into();

    // Left column: unread dot + item type icon + optional twisty
    let mut left_col = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(CARD_ICON_COL_W))
        .items_center()
        .pt(px(3.));

    if unread {
        left_col = left_col.child(
            div()
                .absolute()
                .top(px(1.))
                .right(px(0.))
                .size(px(7.))
                .rounded_full()
                .bg(theme.primary),
        );
    }

    left_col = left_col.child(icon(
        item_type_icon(&item.item_type),
        if compact { 16. } else { 18. },
        with_alpha(theme.muted_foreground, 0.80),
    ));

    if has_children {
        let state_tw = state.clone();
        let key_tw = key.clone();
        let tw_sz = if compact { 16. } else { 20. };
        left_col = left_col.child(
            div()
                .id(("card-twisty", row_idx))
                .mt(px(if compact { 2. } else { 6. }))
                .flex()
                .flex_none()
                .size(px(tw_sz))
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_btn_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_tw.update(cx, |st, cx| st.toggle_item_children(&key_tw, cx));
                })
                .child(icon(
                    if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    tw_sz - 4.,
                    theme.muted_foreground,
                )),
        );
    }

    // Quick-action hover buttons (right side of title row): appear cleanly on card hover
    // without causing layout shifts or cluttering the resting view.
    let state_more = state.clone();
    let item_more = item.clone();
    let more_btn = div()
        .id(("card-more", row_idx))
        .flex()
        .flex_none()
        .size(px(22.))
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .opacity(0.35)
        .cursor_pointer()
        .group_hover(card_group.clone(), |s| s.opacity(1.0))
        .hover(move |s| s.bg(hover_btn_bg).opacity(1.0))
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            state_more.update(cx, |st, cx| {
                let menu = item_context_menu(st, &item_more);
                st.open_popup_menu(ev.position(), 236., menu, cx);
            });
        })
        .child(icon("ellipsis", 15., theme.muted_foreground));

    let mut right_btns = div()
        .flex()
        .flex_none()
        .flex_row_reverse()
        .items_center()
        .gap(px(2.))
        .h(px(if compact { 22. } else { 24. }))
        .child(more_btn);

    if st.show_card_actions {
        if st.show_card_star {
            let state_star = state.clone();
            let key_star = key.clone();
            right_btns = right_btns.child(
                div()
                    .id(("card-star", row_idx))
                    .flex()
                    .flex_none()
                    .size(px(22.))
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .opacity(if starred { 1.0 } else { 0.0 })
                    .cursor_pointer()
                    .group_hover(card_group.clone(), |s| s.opacity(1.0))
                    .hover(move |s| s.bg(hover_btn_bg).opacity(1.0))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_star.update(cx, |st, cx| st.toggle_star(&key_star, cx));
                    })
                    .child(icon(
                        "star",
                        15.,
                        if starred {
                            theme.amber
                        } else {
                            with_alpha(theme.muted_foreground, 0.70)
                        },
                    )),
            );
        }

        if is_regular(item) {
            let state_qcite = state.clone();
            let key_qcite = key.clone();
            right_btns = right_btns.child(
                div()
                    .id(("card-hover-cite", row_idx))
                    .flex()
                    .flex_none()
                    .size(px(22.))
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .opacity(0.0)
                    .cursor_pointer()
                    .group_hover(card_group.clone(), |s| s.opacity(1.0))
                    .hover(move |s| s.bg(hover_btn_bg).opacity(1.0))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_qcite.update(cx, |st, cx| st.copy_citation(&key_qcite, false, cx));
                    })
                    .child(icon("copy", 14., theme.muted_foreground)),
            );
        }

        if let Some(ref pa) = item.primary_attachment {
            let state_qpdf = state.clone();
            let att_key = pa.key.clone();
            let it_key = key.clone();
            let it_title = title_str.clone();
            right_btns = right_btns.child(
                div()
                    .id(("card-hover-pdf", row_idx))
                    .flex()
                    .flex_none()
                    .size(px(22.))
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .opacity(0.0)
                    .cursor_pointer()
                    .group_hover(card_group.clone(), |s| s.opacity(1.0))
                    .hover(move |s| s.bg(orange_hover_bg).opacity(1.0))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_qpdf.update(cx, |st, cx| {
                            st.open_attachment_tab(&att_key, &it_title, &it_key, cx);
                        });
                    })
                    .child(icon("file-text", 14., theme.orange)),
            );
        }
    }

    let item_lang = field_str(item, "language");
    let item_lang_opt = item_lang.as_deref();
    let title_dir = field_direction("title", None, item_lang_opt).resolve(&title_str);
    let title_display = if title_dir == Dir::Rtl {
        bidi_isolate(&title_str, Dir::Rtl)
    } else {
        title_str.clone()
    };

    let title_row = div()
        .flex()
        .w_full()
        .items_start()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(theme.font_card_title.clone())
                .text_size(px((if compact { 14. } else { 15. }) * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px((if compact { 19.5 } else { 21.5 }) * theme.scale))
                .text_color(theme.foreground)
                .truncate()
                .when(title_dir == Dir::Rtl, |d| d.text_right())
                .child(title_display),
        )
        .child(right_btns);

    let mut right_col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(title_row);

    // Metadata line: creators · publication (primary/90) · year · item type · DOI pill · @citekey pill
    let meta_size = px((if compact { 11.8 } else { 12.8 }) * theme.scale);
    let authors = authors_text(item).trim().to_owned();
    let pub_opt = item
        .publication
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let year_opt = item.year.map(|y| y.to_string());
    let type_lbl = item_type_label(&item.item_type).trim();
    let doi_opt = field_str(item, "DOI");
    let citekey_opt = item_citekey(item);

    let mut meta_row = div()
        .mt(px(if compact { 2. } else { 3. }))
        .flex()
        .min_w_0()
        .items_center()
        .gap_x(px(4.))
        .overflow_hidden();

    let mut had_prev = false;
    if !authors.is_empty() {
        let authors_dir = field_direction("creator", None, item_lang_opt).resolve(&authors);
        let authors_display = if authors_dir == Dir::Rtl {
            bidi_isolate(&authors, Dir::Rtl)
        } else {
            authors
        };
        meta_row = meta_row.child(
            div()
                .min_w_0()
                .max_w(px(240.))
                .text_size(meta_size)
                .text_color(theme.muted_foreground)
                .truncate()
                .when(authors_dir == Dir::Rtl, |d| d.text_right())
                .child(authors_display),
        );
        had_prev = true;
    }

    if st.show_card_venue {
        if let Some(pub_title) = pub_opt {
            if had_prev {
                meta_row = meta_row.child(meta_sep(meta_size, theme));
            }
            let clipped_pub = safe_truncate_chars(pub_title, 36);
            let pub_dir =
                field_direction("publicationTitle", None, item_lang_opt).resolve(&clipped_pub);
            let pub_display = if pub_dir == Dir::Rtl {
                bidi_isolate(&clipped_pub, Dir::Rtl)
            } else {
                clipped_pub
            };
            meta_row = meta_row.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(meta_size)
                    .text_color(with_alpha(theme.primary, 0.90))
                    .whitespace_nowrap()
                    .when(pub_dir == Dir::Rtl, |d| d.text_right())
                    .child(pub_display),
            );
            had_prev = true;
        }
    }

    let trailing_str = join_meta_parts([year_opt.as_deref().unwrap_or(""), type_lbl]);
    if !trailing_str.is_empty() {
        if had_prev {
            meta_row = meta_row.child(meta_sep(meta_size, theme));
        }
        meta_row = meta_row.child(
            div()
                .flex_none()
                .text_size(meta_size)
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(bidi_isolate(&trailing_str, Dir::Ltr)),
        );
    }

    if st.show_card_doi {
        if let Some(doi) = doi_opt {
            let clean_doi = doi
                .trim()
                .trim_start_matches("https://doi.org/")
                .trim_start_matches("http://doi.org/")
                .trim_start_matches("doi:")
                .trim_start_matches("DOI:")
                .trim();
            if !clean_doi.is_empty() {
                meta_row = meta_row.child(
                    div()
                        .ml(px(2.))
                        .flex()
                        .flex_none()
                        .h(px(if compact { 16. } else { 18. }))
                        .max_w(px(180.))
                        .items_center()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(with_alpha(theme.muted, 0.75))
                        .px(px(5.))
                        .child(
                            div()
                                .min_w_0()
                                .font_family(theme.font_mono.clone())
                                .text_size(px((if compact { 10.0 } else { 10.6 }) * theme.scale))
                                .text_color(with_alpha(theme.muted_foreground, 0.92))
                                .truncate()
                                .child(bidi_isolate(&format!("doi:{clean_doi}"), Dir::Ltr)),
                        ),
                );
            }
        }
    }

    if st.show_card_citekey {
        if let Some(ck) = citekey_opt {
            meta_row = meta_row.child(
                div()
                    .ml(px(2.))
                    .flex()
                    .flex_none()
                    .h(px(if compact { 16. } else { 18. }))
                    .max_w(px(150.))
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(with_alpha(theme.primary, 0.24))
                    .bg(with_alpha(theme.primary, 0.08))
                    .px(px(5.))
                    .child(
                        div()
                            .min_w_0()
                            .font_family(theme.font_mono.clone())
                            .text_size(px((if compact { 10.0 } else { 10.6 }) * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .truncate()
                            .child(bidi_isolate(&format!("@{ck}"), Dir::Ltr)),
                    ),
            );
        }
    }
    right_col = right_col.child(meta_row);

    // Optional muted 2-line abstract snippet
    if st.show_card_abstract {
        if let Some(snippet) = abstract_snippet(item) {
            let abs_lh = (if compact { 14.5 } else { 16.5 }) * theme.scale;
            let abs_dir = field_direction("abstractNote", None, item_lang_opt).resolve(&snippet);
            let abs_display = if abs_dir == Dir::Rtl {
                bidi_isolate(&snippet, Dir::Rtl)
            } else {
                snippet
            };
            right_col = right_col.child(
                div()
                    .mt(px(if compact { 2. } else { 4. }))
                    .h(px(abs_lh * 2.0))
                    .w_full()
                    .overflow_hidden()
                    .text_size(px((if compact { 11.0 } else { 11.8 }) * theme.scale))
                    .line_height(px(abs_lh))
                    .text_color(with_alpha(theme.muted_foreground, 0.90))
                    .when(abs_dir == Dir::Rtl, |d| d.text_right())
                    .child(abs_display),
            );
        }
    }

    // Colored tag pills row: whole pills only, the rest counted by a "+N" chip
    if st.show_card_tags {
        let mut badge_list: Vec<(String, Option<Hsla>, usize)> = Vec::new();
        if let Some(tags) = &item.tags {
            for t in tags {
                if t.tag == STAR_TAG {
                    continue;
                }
                if let Some(tc) = st.tag_colors.get(&t.tag) {
                    badge_list.push((t.tag.clone(), parse_hex_color(&tc.color), tc.position));
                } else {
                    badge_list.push((t.tag.clone(), None, usize::MAX));
                }
            }
        }
        badge_list.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

        if !badge_list.is_empty() {
            let tag_font = (if compact { 10.2 } else { 11. }) * theme.scale;
            let pill_pad = if compact { 6. } else { 8. };
            let pill_widths: Vec<f32> = badge_list
                .iter()
                .map(|(name, _, _)| tag_pill_width(name, tag_font, pill_pad))
                .collect();
            let chip_width = tag_overflow_chip_width(badge_list.len(), 10.5 * theme.scale);
            let fit = fit_tag_pills(
                &pill_widths,
                tags_row_width(card_width),
                TAG_PILL_GAP,
                chip_width,
            );
            let mut tags_row = div()
                .flex()
                .items_center()
                .gap(px(TAG_PILL_GAP))
                .mt(px(if compact { 3. } else { 5. }))
                .w_full()
                .min_w_0()
                .overflow_hidden();

            for (t_idx, (tag_name, color_opt, _)) in
                badge_list.into_iter().take(fit.shown).enumerate()
            {
                let (bg, border, text_c) = if let Some(c) = color_opt {
                    (
                        with_alpha(c, 0.16),
                        with_alpha(c, 0.38),
                        mix_hsla(c, 0.62, theme.foreground),
                    )
                } else {
                    (theme.muted, theme.border, theme.muted_foreground)
                };
                let state_tag = state.clone();
                let tag_c = tag_name.clone();
                let tag_tip = tag_name.clone();
                let tag_dir = field_direction("tags", None, item_lang_opt).resolve(&tag_name);
                let tag_display = if tag_dir == Dir::Rtl {
                    bidi_isolate(&tag_name, Dir::Rtl)
                } else {
                    tag_name
                };
                // One pill wider than the whole row shrinks with an ellipsis instead of being cut.
                let shrink = fit.truncate_first && t_idx == 0;
                let tag_id: SharedString = format!("card-tag-{row_idx}-{t_idx}").into();
                let pill_h = card_tag_pill_height(compact, theme.scale);
                tags_row = tags_row.child(
                    div()
                        .id(tag_id)
                        .flex()
                        .h(px(pill_h))
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .px(px(pill_pad))
                        .cursor_pointer()
                        .tooltip(tag_tooltip(tag_tip))
                        .when(shrink, |d| d.flex_1().min_w_0().overflow_hidden())
                        .when(!shrink, |d| d.flex_none().max_w(px(164.)))
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            state_tag.update(cx, |st, cx| st.toggle_tag_filter(&tag_c, cx));
                        })
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(tag_font))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_c)
                                .truncate()
                                .when(tag_dir == Dir::Rtl, |d| d.text_right())
                                .child(tag_display),
                        ),
                );
            }

            if fit.hidden > 0 && !fit.truncate_first {
                tags_row = tags_row.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("+{}", fit.hidden)),
                );
            }
            right_col = right_col.child(tags_row);
        }
    }

    // Actions & attachment/note count badges row
    // Fit whole buttons into the card width (collapsing secondary labels to icon-only with
    // tooltips before dropping trailing buttons) so no button is ever sliced off at the edge.
    let mut actions_row = div()
        .debug_selector(move || format!("card-actions-row-{row_idx}"))
        .flex()
        .items_center()
        .gap(px(CARD_ACTION_GAP))
        .mt(px(if compact { 4. } else { 7. }))
        .mx(px(-4.))
        .px(px(4.))
        .pb(px(4.))
        .overflow_hidden();

    enum CardActionSpec {
        PrimaryPdf {
            att_key: String,
            label: &'static str,
        },
        FindFullText,
        OpenWebpage(String),
        Cite,
        QuickCopy,
        Notes(i64),
        ExtraAtts(i64),
    }

    let mut specs: Vec<CardActionSpec> = Vec::with_capacity(6);
    if let Some(ref pa) = item.primary_attachment {
        specs.push(CardActionSpec::PrimaryPdf {
            att_key: pa.key.clone(),
            label: open_label(&pa.content_type),
        });
    }
    if needs_full_text(item) {
        specs.push(CardActionSpec::FindFullText);
    }
    let webpage_opt = webpage_of(item);
    if let Some(url) = webpage_opt.clone() {
        specs.push(CardActionSpec::OpenWebpage(url));
    }
    if is_regular(item) {
        specs.push(CardActionSpec::Cite);
        if !compact {
            specs.push(CardActionSpec::QuickCopy);
        }
    }
    if st.show_card_icons && item.note_count > 0 {
        specs.push(CardActionSpec::Notes(item.note_count));
    }
    let extra_atts = extra_attachments(item);
    let badge_atts = if extra_atts > 0 {
        extra_atts
    } else if item.attachment_count > 0 && item.primary_attachment.is_none() {
        item.attachment_count
    } else {
        0
    };
    if st.show_card_icons && badge_atts > 0 {
        specs.push(CardActionSpec::ExtraAtts(badge_atts));
    }

    let action_avail = tags_row_width(card_width);
    let full_widths: Vec<f32> = specs
        .iter()
        .map(|s| match s {
            CardActionSpec::PrimaryPdf { label, .. } => {
                card_action_button_width(label, !compact, compact, theme.scale)
            }
            CardActionSpec::FindFullText => {
                card_action_button_width("Find full text", !compact, compact, theme.scale)
            }
            CardActionSpec::OpenWebpage(_) => {
                card_action_button_width("Open webpage", !compact, compact, theme.scale)
            }
            CardActionSpec::Cite => {
                card_action_button_width("Cite", !compact, compact, theme.scale)
            }
            CardActionSpec::QuickCopy => {
                card_action_button_width("Quick Copy", !compact, compact, theme.scale)
            }
            CardActionSpec::Notes(n) => {
                let lbl = if compact {
                    n.to_string()
                } else {
                    plural(*n, "note")
                };
                card_count_chip_width(&lbl, true, compact, theme.scale)
            }
            CardActionSpec::ExtraAtts(n) => {
                card_count_chip_width(&n.to_string(), false, compact, theme.scale)
            }
        })
        .collect();
    let sec_compact_widths: Vec<f32> = specs
        .iter()
        .map(|s| match s {
            CardActionSpec::PrimaryPdf { label, .. } => {
                card_action_button_width(label, !compact, compact, theme.scale)
            }
            CardActionSpec::FindFullText => {
                card_action_button_width("Find full text", !compact, compact, theme.scale)
            }
            CardActionSpec::OpenWebpage(_) => {
                card_action_button_width("Open webpage", false, compact, theme.scale)
            }
            CardActionSpec::Cite => card_action_button_width("Cite", false, compact, theme.scale),
            CardActionSpec::QuickCopy => {
                card_action_button_width("Quick Copy", false, compact, theme.scale)
            }
            CardActionSpec::Notes(n) => {
                card_count_chip_width(&n.to_string(), true, compact, theme.scale)
            }
            CardActionSpec::ExtraAtts(n) => {
                card_count_chip_width(&n.to_string(), false, compact, theme.scale)
            }
        })
        .collect();
    let all_compact_widths: Vec<f32> = specs
        .iter()
        .map(|s| match s {
            CardActionSpec::PrimaryPdf { label, .. } => {
                card_action_button_width(label, false, compact, theme.scale)
            }
            CardActionSpec::FindFullText => {
                card_action_button_width("Find full text", false, compact, theme.scale)
            }
            CardActionSpec::OpenWebpage(_) => {
                card_action_button_width("Open webpage", false, compact, theme.scale)
            }
            CardActionSpec::Cite => card_action_button_width("Cite", false, compact, theme.scale),
            CardActionSpec::QuickCopy => {
                card_action_button_width("Quick Copy", false, compact, theme.scale)
            }
            CardActionSpec::Notes(n) => {
                card_count_chip_width(&n.to_string(), true, compact, theme.scale)
            }
            CardActionSpec::ExtraAtts(n) => {
                card_count_chip_width(&n.to_string(), false, compact, theme.scale)
            }
        })
        .collect();

    let action_fit = fit_card_actions(
        &full_widths,
        &sec_compact_widths,
        &all_compact_widths,
        action_avail,
        CARD_ACTION_GAP,
    );
    let primary_labeled = !compact && action_fit.primary_labeled;
    let secondary_labeled = !compact && action_fit.secondary_labeled;
    let has_any_action = !specs.is_empty();

    for spec in specs.into_iter().take(action_fit.visible_count) {
        match spec {
            CardActionSpec::PrimaryPdf { att_key, label } => {
                let state_open = state.clone();
                let it_key = key.clone();
                let it_title = title_str.clone();
                actions_row = actions_row.child(card_action_btn(
                    ("card-open-pdf", row_idx),
                    "file-text",
                    label,
                    ActionTint::Orange,
                    true,
                    compact,
                    primary_labeled,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_open.update(cx, |st, cx| {
                            st.open_attachment_tab(&att_key, &it_title, &it_key, cx);
                        });
                    },
                ));
            }
            CardActionSpec::FindFullText => {
                let state_ft = state.clone();
                let key_ft = key.clone();
                actions_row = actions_row.child(card_action_btn(
                    ("card-find-ft", row_idx),
                    "download",
                    "Find full text",
                    ActionTint::Blue,
                    true,
                    compact,
                    primary_labeled,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_ft.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::FindFullText(key_ft.clone()), cx);
                        });
                    },
                ));
            }
            CardActionSpec::OpenWebpage(url) => {
                actions_row = actions_row.child(card_action_btn(
                    ("card-open-web", row_idx),
                    "external-link",
                    "Open webpage",
                    ActionTint::Neutral,
                    false,
                    compact,
                    secondary_labeled,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    },
                ));
            }
            CardActionSpec::Cite => {
                let state_cite = state.clone();
                let key_cite = key.clone();
                actions_row = actions_row.child(card_action_btn(
                    ("card-cite", row_idx),
                    "copy",
                    "Cite",
                    ActionTint::Neutral,
                    false,
                    compact,
                    secondary_labeled,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_cite.update(cx, |st, cx| st.copy_citation(&key_cite, false, cx));
                    },
                ));
            }
            CardActionSpec::QuickCopy => {
                let state_qc = state.clone();
                let key_qc = key.clone();
                actions_row = actions_row.child(card_action_btn(
                    ("card-quick-copy", row_idx),
                    "clipboard-copy",
                    "Quick Copy",
                    ActionTint::Neutral,
                    false,
                    compact,
                    secondary_labeled,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_qc.update(cx, |st, cx| {
                            let keys = if st.is_selected(&key_qc) && st.selected_keys.len() > 1 {
                                st.selected_keys.clone()
                            } else {
                                vec![key_qc.clone()]
                            };
                            let toast_title = if keys.len() > 1 {
                                format!("Quick Copied {} citations", keys.len())
                            } else {
                                "Quick Copied citation".into()
                            };
                            st.copy_citations(
                                CitationCopy {
                                    keys,
                                    bibliography: true,
                                    toast_title,
                                    show_text: true,
                                    start_drag: true,
                                },
                                cx,
                            );
                        });
                    },
                ));
            }
            CardActionSpec::Notes(n) => {
                let state_notes = state.clone();
                let key_notes = key.clone();
                let label = if compact || !secondary_labeled {
                    n.to_string()
                } else {
                    plural(n, "note")
                };
                actions_row = actions_row.child(count_chip(
                    ("card-notes", row_idx),
                    "sticky-note",
                    label,
                    true,
                    compact,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_notes.update(cx, |st, cx| {
                            st.open_item_notes_in_pane(key_notes.clone(), index, cx);
                        });
                    },
                ));
            }
            CardActionSpec::ExtraAtts(n) => {
                let state_atts = state.clone();
                let key_atts = key.clone();
                actions_row = actions_row.child(count_chip(
                    ("card-atts", row_idx),
                    "paperclip",
                    n.to_string(),
                    false,
                    compact,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_atts.update(cx, |st, cx| st.toggle_item_children(&key_atts, cx));
                    },
                ));
            }
        }
    }

    if has_any_action {
        right_col = right_col.child(actions_row);
    }

    // Card surface + click / double-click / right-click / drag handlers
    let state_click = state.clone();
    let key_click = key.clone();
    let primary_att = item.primary_attachment.clone();
    let title_dbl = title_str.clone();
    let focus_click = focus_handle.clone();

    let state_ctx = state.clone();
    let item_ctx = item.clone();
    let focus_ctx = focus_handle.clone();

    let drag_payload = build_drag_payload(st, item);
    let state_drag = state.clone();

    let card = div()
        .id(("card-item", row_idx))
        .debug_selector(move || format!("card-surface-{row_idx}"))
        .group(card_group)
        .relative()
        .flex()
        .when(!expanded, |d| d.flex_1())
        .when(expanded, |d| d.flex_none())
        .w_full()
        .items_start()
        .gap(px(CARD_COL_GAP))
        .px(px(CARD_PX))
        .pt(px(if compact { 6. } else { 10. }))
        .pb(px(if expanded {
            CARD_EXPANDED_PB
        } else if compact {
            6.
        } else {
            10.
        }))
        .overflow_hidden()
        .cursor_pointer()
        // Every card is rounded, whatever its state; the gap between rows separates them, so
        // no divider line is drawn. Selected adds only an outline. It is a border, not a box
        // shadow: GPUI paints a shadow under the whole card, and the translucent card fill
        // would let it show through as a grey fill. The border is always there (transparent
        // when not selected) so selecting a card does not shift its content by a pixel.
        .rounded(px(10.))
        .bg(theme.glass.row)
        .border_1()
        .border_color(if selected {
            theme.glass.row_selected_ring
        } else {
            with_alpha(theme.glass.row_selected_ring, 0.)
        })
        .when(!selected, |d| d.hover(move |s| s.bg(hover_card_bg)))
        .on_drag(
            drag_payload,
            move |payload: &DragItemsPayload,
                  _pos: Point<Pixels>,
                  window: &mut Window,
                  cx: &mut App| {
                let quick_copy = window.modifiers().shift;
                if quick_copy {
                    let keys = payload.keys.clone();
                    state_drag.update(cx, |st, cx| {
                        st.trigger_quick_copy_drag(&keys, cx);
                    });
                }
                let ghost = DragGhostView::new(payload, quick_copy);
                cx.new(|_| ghost)
            },
        )
        .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_click.focus(window, cx);
            let mods = ev.modifiers();
            let ctrl = mods.control || mods.platform;
            let shift = mods.shift;
            let mut open_url: Option<String> = None;
            state_click.update(cx, |st, cx| {
                st.select_item(key_click.clone(), index, shift, ctrl, cx);
                if ev.click_count() >= 2 && !shift && !ctrl {
                    if let Some(ref pa) = primary_att {
                        st.open_attachment_tab(&pa.key, &title_dbl, &key_click, cx);
                    } else if let Some(ref url) = webpage_opt {
                        open_url = Some(url.clone());
                    }
                }
            });
            if let Some(url) = open_url {
                cx.open_url(&url);
            }
        })
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                focus_ctx.focus(window, cx);
                state_ctx.update(cx, |st, cx| {
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), index, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
                });
            },
        )
        // The glow follows the pointer on every card, selected or not; selection adds the outline.
        .child(glow_layer_rounded(theme, 10.))
        .when(st.show_list_checkboxes, |d| {
            let state_cb = state.clone();
            let key_cb = key.clone();
            let focus_cb = focus_handle.clone();
            d.child(
                div()
                    .id(("card-checkbox-wrap", row_idx))
                    .flex()
                    .flex_none()
                    .items_start()
                    .justify_center()
                    .pt(px(3.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        focus_cb.focus(window, cx);
                        let shift = ev.modifiers().shift;
                        state_cb.update(cx, |st, cx| {
                            st.toggle_select_item(key_cb.clone(), index, shift, cx);
                        });
                    })
                    .child(list_checkbox(("card-checkbox", row_idx), selected, false, theme)),
            )
        })
        .child(left_col)
        .child(right_col);

    // A collapsed card has a fixed height, so every row of the virtualised list is the same size.
    // An expanded card takes its content's height, so the gap above its first child does not
    // depend on which rows (tags, abstract) the card shows.
    div()
        .flex()
        .flex_col()
        .flex_none()
        .when(!expanded, |d| d.h(px(row_h)))
        .w_full()
        .px(px(CARD_OUTER_PX))
        .pt(px(2.))
        .pb(px(if expanded { 0. } else { 2. }))
        .overflow_hidden()
        .child(card)
}

#[allow(clippy::too_many_arguments)]
fn render_card_child_row(
    state: &Entity<AppState>,
    parent_key: &str,
    child: &ChildSummary,
    parent_index: usize,
    child_index: usize,
    row_idx: usize,
    is_last: bool,
    compact: bool,
    row_h: f32,
    focus_handle: &FocusHandle,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let ann_count = child.annotation_count;
    let is_attachment = child.item_type == "attachment";
    let hover_bg = theme.glass.row_hover;
    let open_hover = mix_hsla(theme.orange, 0.17, theme.card);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let p_key = parent_key.to_owned();
    let focus_c = focus_handle.clone();
    let row_id: SharedString = format!("card-child-{parent_index}-{child_index}-{row_idx}").into();

    let kind_subtitle = if is_attachment {
        child
            .content_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Attachment")
            .to_owned()
    } else {
        "Note".to_owned()
    };

    let mut inner = div()
        .id(row_id)
        .debug_selector(|| "card-child-row".into())
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(with_alpha(theme.border, 0.55))
        .bg(with_alpha(theme.muted, 0.30))
        .pl(px(14.))
        .pr(px(12.))
        .py(px(if compact { 4. } else { 7. }))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            focus_c.focus(window, cx);
            state_c.update(cx, |st, cx| {
                st.select_item(p_key.clone(), parent_index, false, false, cx);
                if ev.click_count() >= 2 && child_type == "attachment" {
                    st.open_attachment_tab(&child_key, &child_title, &p_key, cx);
                } else if child_type == "note" {
                    // open the note in the item pane, as creating a note does (selecting the
                    // parent above clears it first)
                    st.right_open = true;
                    st.collapsed_itempane_sections.remove("notes");
                    st.editing_note_key = Some(child_key.clone());
                    st.pending_section_jump = Some((p_key.clone(), "notes".into()));
                    cx.notify();
                }
            });
        })
        .child(glow_layer_rounded(theme, 8.))
        .child(
            div()
                .flex()
                .flex_none()
                .size(px(28.))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(with_alpha(ic_color, 0.12))
                .child(icon(ic_name, 15., ic_color)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(13. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(label.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(kind_subtitle),
                ),
        );

    if ann_count > 0 {
        inner = inner.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(with_alpha(theme.primary, 0.10))
                .px(px(8.))
                .py(px(2.))
                .child(icon("highlighter", 12., theme.primary))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .child(format_number(ann_count)),
                ),
        );
    }

    if is_attachment {
        let state_open = state.clone();
        let open_key = child.key.clone();
        let open_title = label;
        let open_parent = parent_key.to_owned();
        inner = inner.child(
            div()
                .id(("card-child-open", row_idx))
                .flex()
                .flex_none()
                .h(px(26.))
                .items_center()
                .gap(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(mix_hsla(theme.orange, 0.32, theme.card))
                .bg(mix_hsla(theme.orange, 0.10, theme.card))
                .px(px(9.))
                .cursor_pointer()
                .hover(move |s| s.bg(open_hover))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_open.update(cx, |st, cx| {
                        st.open_attachment_tab(&open_key, &open_title, &open_parent, cx);
                    });
                })
                .child(icon(
                    "file-text",
                    13.,
                    mix_hsla(theme.orange, 0.72, theme.foreground),
                ))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(mix_hsla(theme.orange, 0.72, theme.foreground))
                        .whitespace_nowrap()
                        .child("Open"),
                ),
        );
    }

    // The row is as wide as the parent's list row, so the child card ends at the parent's content
    // right edge. The guide line spans the whole row (the last row stops at its card), which
    // makes one unbroken line down the children.
    let (guide_left, content_left) = child_row_offsets();
    let last_pb = if is_last {
        CARD_CHILD_LAST_PB
    } else {
        CARD_CHILD_PAD_Y
    };
    let tail = if is_last {
        crate::scrollbar::card_child_tail(theme.scale)
    } else {
        0.0
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .h(px(row_h + tail))
        .w_full()
        .px(px(CARD_OUTER_PX))
        .pb(px(if is_last { 2. } else { 0. }))
        .overflow_hidden()
        .child(
            div()
                .relative()
                .flex()
                .flex_1()
                .w_full()
                .items_center()
                .px(px(CARD_PX))
                .pt(px(CARD_CHILD_PAD_Y))
                .pb(px(last_pb))
                .when(is_last, |d| {
                    d.border_b_1().border_color(with_alpha(theme.border, 0.60))
                })
                .child(
                    div()
                        .absolute()
                        .left(px(CARD_PX + guide_left))
                        .top(px(0.))
                        .bottom(px(if is_last { last_pb } else { 0. }))
                        .w(px(CARD_GUIDE_W))
                        .bg(with_alpha(theme.primary, 0.25)),
                )
                .child(inner.ml(px(content_left))),
        )
}

#[derive(Clone, Copy)]
enum ActionTint {
    Orange,
    Blue,
    Neutral,
}

#[allow(clippy::too_many_arguments)]
fn card_action_btn(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: &'static str,
    tint: ActionTint,
    strong: bool,
    compact: bool,
    show_label: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, border, fg, hover_bg) = match tint {
        ActionTint::Orange => (
            mix_hsla(theme.orange, 0.11, theme.card),
            mix_hsla(theme.orange, 0.32, theme.card),
            mix_hsla(theme.orange, 0.72, theme.foreground),
            mix_hsla(theme.orange, 0.17, theme.card),
        ),
        ActionTint::Blue => (
            mix_hsla(theme.primary, 0.09, theme.card),
            mix_hsla(theme.primary, 0.28, theme.card),
            mix_hsla(theme.primary, 0.85, theme.foreground),
            mix_hsla(theme.primary, 0.15, theme.card),
        ),
        ActionTint::Neutral => (
            theme.card,
            theme.border,
            with_alpha(theme.foreground, 0.85),
            theme.accent,
        ),
    };

    let btn_h = card_action_btn_height(compact, theme.scale);
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(btn_h))
        .items_center()
        .justify_center()
        .gap(px(5.))
        .rounded(px(7.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(if compact {
            6.
        } else if show_label {
            10.
        } else {
            8.
        }))
        .cursor_pointer()
        .when(!show_label, |d| d.tooltip(tag_tooltip(label)))
        .on_click(on_click)
        .child(icon(icon_name, if compact { 13. } else { 14. }, fg));
    el = pressable(el, theme, hover_bg, true);

    if show_label {
        el = el.child(
            div()
                .text_size(px(12. * theme.scale))
                .font_weight(if strong {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        );
    }

    el
}

fn count_chip(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: String,
    is_notes: bool,
    compact: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg = if is_notes {
        with_alpha(theme.foreground, 0.85)
    } else {
        theme.muted_foreground
    };
    let hover_bg = theme.accent;
    let pad_x = if compact {
        6.
    } else if is_notes {
        10.
    } else {
        9.
    };

    let chip_h = card_action_btn_height(compact, theme.scale);
    let chip = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(chip_h))
        .items_center()
        .gap(px(5.))
        .rounded(px(7.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(pad_x))
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(icon_name, if compact { 13. } else { 14. }, fg))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        );
    pressable(chip, theme, hover_bg, true)
}

fn meta_sep(size: gpui::Pixels, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .flex_none()
        .text_size(size)
        .text_color(theme.muted_foreground)
        .child("·")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(
        key: &str,
        title: &str,
        year: Option<i64>,
        atts: i64,
        notes: i64,
    ) -> ItemSummary {
        ItemSummary {
            key: key.into(),
            item_type: "journalArticle".into(),
            title: title.into(),
            creators_summary: "Smith".into(),
            year,
            publication: Some("Nature".into()),
            date_added: "2026-01-01T00:00:00Z".into(),
            primary_attachment: None,
            attachment_count: atts,
            note_count: notes,
            fields: None,
            creators: None,
            tags: None,
        }
    }

    fn sample_child(key: &str, item_type: &str, title: &str) -> ChildSummary {
        ChildSummary {
            key: key.into(),
            item_type: item_type.into(),
            title: title.into(),
            content_type: if item_type == "attachment" {
                Some("application/pdf".into())
            } else {
                None
            },
            link_mode: None,
            has_file: item_type == "attachment",
            annotation_count: 2,
        }
    }

    #[test]
    fn flattens_grouped_items_collapsed_groups_and_expanded_children() {
        let items = vec![
            sample_item("A1", "Paper 1", Some(2026), 1, 1),
            sample_item("A2", "Paper 2", Some(2026), 0, 0),
            sample_item("B1", "Paper 3", Some(2025), 1, 0),
        ];
        let groups = vec![
            DisplayGroup {
                key: "2026".into(),
                label: "2026".into(),
                count: 2,
                item_indices: vec![0, 1],
            },
            DisplayGroup {
                key: "2025".into(),
                label: "2025".into(),
                count: 1,
                item_indices: vec![2],
            },
        ];

        let mut collapsed_groups = HashSet::new();
        collapsed_groups.insert("2025".to_owned());

        let mut expanded_items = HashSet::new();
        expanded_items.insert("A1".to_owned());

        let mut item_children = HashMap::new();
        item_children.insert(
            "A1".to_owned(),
            vec![
                sample_child("C1", "attachment", "paper.pdf"),
                sample_child("C2", "note", "Summary note"),
            ],
        );

        let rows = build_card_rows_from(
            &items,
            GroupBy::Year,
            &groups,
            &collapsed_groups,
            &expanded_items,
            &item_children,
        );

        assert_eq!(rows.len(), 6);
        assert!(matches!(
            &rows[0],
            CardListRow::GroupHeader { group_key, collapsed: false, count: 2, .. } if group_key == "2026"
        ));
        assert!(matches!(
            &rows[1],
            CardListRow::Item {
                item_index: 0,
                expanded: true
            }
        ));
        assert!(matches!(
            &rows[2],
            CardListRow::Child { parent_index: 0, child_index: 0, is_last: false, child, .. } if child.key == "C1"
        ));
        assert!(matches!(
            &rows[3],
            CardListRow::Child { parent_index: 0, child_index: 1, is_last: true, child, .. } if child.key == "C2"
        ));
        assert!(matches!(
            &rows[4],
            CardListRow::Item {
                item_index: 1,
                expanded: false
            }
        ));
        assert!(matches!(
            &rows[5],
            CardListRow::GroupHeader { group_key, collapsed: true, count: 1, .. } if group_key == "2025"
        ));
    }

    #[test]
    fn flattens_ungrouped_items_with_children() {
        let items = vec![
            sample_item("X1", "First", Some(2024), 1, 0),
            sample_item("X2", "Second", Some(2023), 0, 0),
        ];
        let mut expanded = HashSet::new();
        expanded.insert("X1".to_owned());
        expanded.insert("X2".to_owned()); // has no children, so must stay unexpanded

        let mut children = HashMap::new();
        children.insert(
            "X1".to_owned(),
            vec![sample_child("P1", "attachment", "doc.pdf")],
        );

        let rows = build_card_rows_from(
            &items,
            GroupBy::None,
            &[],
            &HashSet::new(),
            &expanded,
            &children,
        );

        assert_eq!(rows.len(), 3);
        assert!(matches!(
            rows[0],
            CardListRow::Item {
                item_index: 0,
                expanded: true
            }
        ));
        assert!(matches!(
            rows[1],
            CardListRow::Child {
                parent_index: 0,
                is_last: true,
                ..
            }
        ));
        assert!(matches!(
            rows[2],
            CardListRow::Item {
                item_index: 1,
                expanded: false
            }
        ));
    }

    #[test]
    fn join_meta_parts_omits_empty_and_never_doubles_dots() {
        assert_eq!(
            join_meta_parts(["Nature", "2026", "Journal Article"]),
            "Nature · 2026 · Journal Article"
        );
        assert_eq!(
            join_meta_parts(["", "2026", "", "Book", "  "]),
            "2026 · Book"
        );
        assert_eq!(join_meta_parts(["", "   "]), "");
        assert!(!join_meta_parts(["", "2026", ""]).contains("·"));
    }

    #[test]
    fn child_rows_line_up_with_the_card_above() {
        let (guide_left, content_left) = child_row_offsets();
        // The guide is centred under the chevron, which is centred in the icon column.
        assert_eq!(guide_left + CARD_GUIDE_W / 2.0, CARD_ICON_COL_W / 2.0);
        // Child cards start where the title column starts.
        assert_eq!(content_left, CARD_ICON_COL_W + CARD_COL_GAP);
        // The width constants the tag row's budget assumes are the ones the layout uses.
        assert_eq!(
            CARD_TAGS_CHROME_W,
            2.0 * CARD_OUTER_PX + 2.0 * CARD_PX + CARD_ICON_COL_W + CARD_COL_GAP
        );
    }

    #[test]
    fn abstract_snippet_truncates_utf8_arabic_cjk_and_emoji_safely() {
        let mut item = sample_item("U1", "Arabic & CJK", Some(2026), 0, 0);
        let long_text = "👩‍🔬🧬研究مرحبا ".repeat(40);
        let mut fields = serde_json::Map::new();
        fields.insert("abstractNote".into(), serde_json::Value::String(long_text));
        item.fields = Some(fields);
        let snippet = abstract_snippet(&item).expect("snippet");
        assert!(snippet.ends_with('…'));
        assert!(snippet.chars().count() <= 221);
    }
}
