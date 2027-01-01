mod a11y;
mod card_thumbs;
mod cards;
mod drag;
#[cfg(not(target_arch = "wasm32"))]
mod file_drop;
mod fulltext;
mod groups;
mod customise;
mod menus;
mod new_tab;
mod place;
mod scrollbar;
mod table;
mod trash_keys;

pub use crate::menus::{item_context_menu, quick_search_mode_menu, tools_menu};
pub use crate::new_tab::NewTabView;
pub use crate::scrollbar::ScrollbarGeometry;
mod toolbar;

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::discriminant;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use gpui::ExternalPaths;
use gpui::{
    App, AppContext, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight,
    HighlightStyle, InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListOffset,
    ListState, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    Role, ScrollStrategy, StatefulInteractiveElement, Styled, StyledText, Subscription,
    UniformListScrollHandle, Window, div, point, px,
};
use zn_ui_state::attachment_kind::in_order;
use zn_ui_state::backend::child_menu::CHILD_MENU_W;
use zn_ui_state::{
    ActiveAdvancedSearch, ActiveTab, AppState, CardDensity, CardTileMode, CardViewConfig,
    CitationCopy, GroupBy, LibraryView, MenuAction, PopupMenuItem, QuickSearchMode, SortLevel,
    TableColumnAction, ViewMode,
};
use zn_ui_theme::{
    ElasticScroll, ScrollInertia, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, auto_bidi,
    clamp_scroll_step, format_number, glass_panel, hot_call, icon, is_context_menu_key, is_rtl,
    is_tab_key, mix_hsla, with_alpha,
};

use crate::cards::{CardListRow, render_cards_view};

pub use crate::cards::{
    CARD_ACTION_GAP, CardActionFit, TAG_PILL_GAP, TagPillFit, card_action_button_width,
    card_count_chip_width, fit_card_actions, fit_tag_pills, tag_overflow_chip_width,
    tag_pill_width, tags_row_width,
};
use crate::fulltext::render_fulltext_view;
use crate::groups::{compute_groups, webpage_of};
use crate::table::{TableCol, TableRow, clamp_col_width, render_table_view};
use crate::toolbar::{
    render_duplicates_banner, render_search_filter_bar, render_sort_bar, render_tag_filter_bar,
    render_toolbar,
};
pub use crate::toolbar::{
    SortBarMode, TAG_FILTER_BAR_PX, TAG_FILTER_CHIP_MAX_W, TAG_FILTER_GAP_X,
    TAG_FILTER_MAX_LINES, TagFilterBarFit, ToolbarMode, fit_tag_filter_bar,
    sort_bar_mode_for_width, tag_filter_bar_inner_width, tag_filter_chip_width,
    tag_filter_clear_width, tag_filter_leading_width, tag_filter_more_width,
    toolbar_mode_for_width,
};

/// Group headings as shown in the list: `(label, count)` in display order.
/// Empty when the list is not grouped. Used by tests and diagnostics.
pub fn displayed_groups(st: &AppState) -> Vec<(String, i64)> {
    compute_groups(st)
        .into_iter()
        .map(|g| (g.label, g.count))
        .collect()
}

/// Rows the scrolling list lays out: `(group header rows, item rows)`, honouring collapsed
/// groups. The list is a single virtualised scroller over all of these rows.
pub fn displayed_row_counts(st: &AppState) -> (usize, usize) {
    let mut headers = 0usize;
    let mut items = 0usize;
    for row in crate::cards::build_card_rows(st) {
        match row {
            CardListRow::GroupHeader { .. } => headers += 1,
            CardListRow::Item { .. } => items += 1,
            CardListRow::Child { .. } => {}
        }
    }
    (headers, items)
}

/// Vertical padding `(top, bottom)` in pixels inside a group header row at the given UI scale.
/// Always symmetric so the label, count badge and chevron sit in the middle of the row.
pub fn group_header_padding(scale: f32) -> (f32, f32) {
    crate::cards::group_header_padding(scale)
}

const PAGE_STEP: usize = 15;
/// Minimum width delta (px) before `on_children_prepainted` triggers a reconciliation re-render
/// when no responsive layout tier boundary changed.
pub(crate) const WIDTH_NOTIFY_THRESHOLD_PX: f32 = 1.5;

/// Cache key guarding `card_rows`, `table_rows` and the scrollbar model. It changes only when
/// the rows can change (see `AppState::list_rows_revision`), so scrolling, selection, detail
/// loads, toasts and sync polls never re-group all items or re-measure every card height.
/// The counts back up the revision: they catch child rows loaded by code that does not raise it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowCacheKey {
    pub(crate) rows_revision: u64,
    pub(crate) items_len: usize,
    pub(crate) total_items: i64,
    pub(crate) group_by: GroupBy,
    pub(crate) collapsed_len: usize,
    pub(crate) expanded_len: usize,
    pub(crate) expanded_children: usize,
}

impl RowCacheKey {
    /// O(expanded items): only the open items' child lists are counted.
    pub(crate) fn from_state(st: &AppState) -> Self {
        Self {
            rows_revision: st.list_rows_revision(),
            items_len: st.items.len(),
            total_items: st.total_items,
            group_by: st.group_by,
            collapsed_len: st.collapsed_groups.len(),
            expanded_len: st.expanded_items.len(),
            expanded_children: st
                .expanded_items
                .iter()
                .map(|key| st.item_children.get(key).map_or(0, Vec::len))
                .sum(),
        }
    }
}

/// Compact snapshot of every `AppState` and `ThemeTokens` field rendered by `ItemsPaneView`
/// (toolbar, tag filter bar, sort bar, duplicates banner, cards, table, and fulltext hits).
/// Used in `cx.observe(&state, ...)` to skip full-list repaints on unrelated state updates
/// (toasts, sync status, background service polls, item-pane detail loads, unrelated settings).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListObserveSnapshot {
    rows_key: RowCacheKey,
    groups_len: usize,
    items_ptr: usize,
    selected_len: usize,
    selected_ptr: usize,
    selected_hash: u64,
    primary_selected: Option<String>,
    focus_index: usize,
    view: LibraryView,
    library_id: i64,
    active_tab: ActiveTab,
    view_mode: ViewMode,
    qmode: QuickSearchMode,
    filter_query: String,
    active_advanced_search: Option<ActiveAdvancedSearch>,
    active_advanced_search_tree: bool,
    active_saved_search_hash: u64,
    search_collections_hash: u64,
    storage_quota_exceeded: Option<String>,
    /// Counts up during the first sync, while nothing else in the list changes.
    first_items_message: Option<String>,
    search_pending: bool,
    duplicates_loading: bool,
    duplicate_count: i64,
    duplicate_groups_len: usize,
    tag_filter: Vec<String>,
    sort_levels: Vec<SortLevel>,
    card_cfg: CardViewConfig,
    left_open: bool,
    right_open: bool,
    sidebar_width_px: i32,
    itempane_width_px: i32,
    elastic_scrolling: bool,
    visible_columns: Vec<String>,
    column_widths_hash: u64,
    plugin_columns_hash: u64,
    pending_table_column_action: Option<u64>,
    pending_scroll_to_item: Option<String>,
    pending_title_edit: Option<String>,
    collapsed_groups_hash: u64,
    expanded_items_hash: u64,
    tag_colors_hash: u64,
    read_keys_len: usize,
    selected_unread_mask: u16,
    fulltext_hits_len: usize,
    fulltext_hits_ptr: usize,
    fulltext_total: i64,
    semantic_results_mode: bool,
    hybrid_hits_len: usize,
    hybrid_hits_ptr: usize,
    semantic_enabled: bool,
    semantic_indexing: bool,
    semantic_indexed_items: usize,
    semantic_total_items: usize,
    theme_sig: u64,
    db_path: String,
}

/// "No items", or how far the first sync is while it fills an empty library.
fn empty_list_message(st: &AppState) -> gpui::SharedString {
    st.first_items_message()
        .map_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ListEmptyTitle), Into::into)
}

fn hash_str_set_xor(set: &std::collections::HashSet<String>) -> u64 {
    let mut acc = 0u64;
    for s in set {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

impl ListObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
        let selected_hash = {
            let mut h = DefaultHasher::new();
            let len = st.selected_keys.len();
            len.hash(&mut h);
            if len <= 16 {
                for k in &st.selected_keys {
                    k.hash(&mut h);
                }
            } else {
                st.selected_keys[0].hash(&mut h);
                st.selected_keys[len / 2].hash(&mut h);
                st.selected_keys[len - 1].hash(&mut h);
            }
            h.finish()
        };

        let column_widths_hash = {
            let mut acc = 0u64;
            for (k, v) in &st.column_widths {
                let mut h = DefaultHasher::new();
                k.hash(&mut h);
                v.to_bits().hash(&mut h);
                acc ^= h.finish();
            }
            acc
        };

        let plugin_columns_hash = {
            let mut h = DefaultHasher::new();
            st.plugins.columns.len().hash(&mut h);
            for c in &st.plugins.columns {
                c.plugin_id.hash(&mut h);
                c.id.hash(&mut h);
                c.label.hash(&mut h);
                c.width.to_bits().hash(&mut h);
            }
            if !st.plugins.columns.is_empty() {
                st.plugin_cells_revision().hash(&mut h);
            }
            st.plugins.plugins.len().hash(&mut h);
            for p in &st.plugins.plugins {
                p.id.hash(&mut h);
                p.enabled.hash(&mut h);
            }
            h.finish()
        };

        let pending_table_column_action = st.pending_table_column_action.as_ref().map(|act| {
            let mut h = DefaultHasher::new();
            match act {
                TableColumnAction::AutofitColumn(col) => {
                    1u8.hash(&mut h);
                    col.hash(&mut h);
                }
                TableColumnAction::AutofitAllColumns => 2u8.hash(&mut h),
                TableColumnAction::FitColumnsToWindow => 3u8.hash(&mut h),
            }
            h.finish()
        });

        let tag_colors_hash = {
            let mut acc = 0u64;
            for (k, tc) in &st.tag_colors {
                let mut h = DefaultHasher::new();
                k.hash(&mut h);
                tc.name.hash(&mut h);
                tc.color.hash(&mut h);
                tc.position.hash(&mut h);
                acc ^= h.finish();
            }
            acc
        };

        let mut selected_unread_mask = 0u16;
        let pk_unread = st
            .primary_selected
            .as_deref()
            .map(|pk| (pk, st.is_key_unread_in_list(pk)));
        if matches!(pk_unread, Some((_, true))) {
            selected_unread_mask |= 1;
        }
        for (idx, key) in st.selected_keys.iter().take(15).enumerate() {
            let unread = if let Some((pk, val)) = pk_unread
                && pk == key.as_str()
            {
                val
            } else {
                st.is_key_unread_in_list(key)
            };
            if unread {
                selected_unread_mask |= 1u16 << (idx + 1);
            }
        }

        let theme_sig = {
            let mut h = DefaultHasher::new();
            discriminant(&st.theme_mode).hash(&mut h);
            st.system_dark.hash(&mut h);
            discriminant(&st.color_scheme).hash(&mut h);
            st.custom_accent.hash(&mut h);
            discriminant(&st.font_choice).hash(&mut h);
            st.base_font_size.to_bits().hash(&mut h);
            discriminant(&st.title_font).hash(&mut h);
            discriminant(&st.card_surface).hash(&mut h);
            discriminant(&st.section_header).hash(&mut h);
            discriminant(&st.base_palette).hash(&mut h);
            discriminant(&st.contrast_level).hash(&mut h);
            discriminant(&st.corner_style).hash(&mut h);
            discriminant(&st.item_header_style).hash(&mut h);
            discriminant(&st.journal_color_style).hash(&mut h);
            st.custom_journal.hash(&mut h);
            st.custom_theme.is_some().hash(&mut h);
            if let Some(t) = theme {
                t.dark.hash(&mut h);
                t.scale.to_bits().hash(&mut h);
                t.base_size.to_bits().hash(&mut h);
                t.primary.h.to_bits().hash(&mut h);
                t.primary.s.to_bits().hash(&mut h);
                t.primary.l.to_bits().hash(&mut h);
                t.background.l.to_bits().hash(&mut h);
                t.card.l.to_bits().hash(&mut h);
                t.foreground.l.to_bits().hash(&mut h);
                t.radius_lg.to_bits().hash(&mut h);
                t.font_sans.hash(&mut h);
                t.font_title.hash(&mut h);
                t.locale_generation.hash(&mut h);
            }
            h.finish()
        };

        let active_saved_search_hash = match &st.view {
            LibraryView::SavedSearch(k) => {
                let mut h = DefaultHasher::new();
                st.saved_search_def(k).hash(&mut h);
                h.finish()
            }
            _ => 0,
        };

        // The search bar above the list names the collections of a search.
        let search_collections_hash = if active_saved_search_hash != 0
            || st.active_advanced_search.is_some()
        {
            let mut h = DefaultHasher::new();
            for c in &st.collections {
                (&c.key, &c.name).hash(&mut h);
            }
            h.finish()
        } else {
            0
        };

        Self {
            rows_key: RowCacheKey::from_state(st),
            groups_len: st.groups.len(),
            items_ptr: st.items.as_ptr() as usize,
            selected_len: st.selected_keys.len(),
            selected_ptr: st.selected_keys.as_ptr() as usize,
            selected_hash,
            primary_selected: st.primary_selected.clone(),
            focus_index: st.focus_index,
            view: st.view.clone(),
            library_id: st.library_id,
            active_tab: st.active_tab.clone(),
            view_mode: st.view_mode,
            qmode: st.qmode,
            filter_query: st.filter_query.clone(),
            active_advanced_search: st.active_advanced_search.clone(),
            active_advanced_search_tree: st.active_advanced_search_tree.is_some(),
            active_saved_search_hash,
            search_collections_hash,
            storage_quota_exceeded: st.storage_quota_exceeded.clone(),
            first_items_message: st.first_items_message(),
            search_pending: st.search_pending,
            duplicates_loading: st.duplicates_loading,
            duplicate_count: st.duplicate_count,
            duplicate_groups_len: st.duplicate_groups.len(),
            tag_filter: st.tag_filter.clone(),
            sort_levels: st.sort_levels.clone(),
            card_cfg: st.card_view_config(),
            left_open: st.left_open,
            right_open: st.right_open,
            sidebar_width_px: st.sidebar_width.round() as i32,
            itempane_width_px: st.itempane_width.round() as i32,
            elastic_scrolling: st.elastic_scrolling,
            visible_columns: st.visible_columns.clone(),
            column_widths_hash,
            plugin_columns_hash,
            pending_table_column_action,
            pending_scroll_to_item: st.pending_scroll_to_item().map(str::to_owned),
            pending_title_edit: st.pending_title_edit.clone(),
            collapsed_groups_hash: hash_str_set_xor(&st.collapsed_groups),
            expanded_items_hash: hash_str_set_xor(&st.expanded_items),
            tag_colors_hash,
            read_keys_len: st.read_keys.len(),
            selected_unread_mask,
            fulltext_hits_len: st.fulltext_hits.len(),
            fulltext_hits_ptr: st.fulltext_hits.as_ptr() as usize,
            fulltext_total: st.fulltext_total,
            semantic_results_mode: st.is_semantic_results_mode(),
            hybrid_hits_len: st.hybrid_search_hits.len(),
            hybrid_hits_ptr: st.hybrid_search_hits.as_ptr() as usize,
            semantic_enabled: st.semantic.enabled,
            semantic_indexing: st.semantic.indexing,
            semantic_indexed_items: st.semantic.indexed_items,
            semantic_total_items: st.semantic.total_items,
            theme_sig,
            db_path: st.db_path.clone(),
        }
    }
}

/// Center library pane: toolbar (quick search, List/Classic toggle, Tools, Add),
/// Group/Sort bar, optional Duplicates banner, and virtualised Cards, virtualised
/// Classic Table (with drag-to-resize and drag-to-reorder columns), or Full-text
/// search results with full keyboard navigation.
pub struct ItemsPaneView {
    pub(crate) state: Entity<AppState>,
    pub(crate) search_input: Entity<ZnTextInput>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) card_list_state: ListState,
    pub(crate) card_list_count: usize,
    /// Where the two views are scrolled to, by [`ViewMode`].
    places: [place::Place; 2],
    /// The view that was drawn last.
    drawn_mode: Option<ViewMode>,
    pub(crate) card_rows: Vec<CardListRow>,
    pub(crate) card_rows_key: Option<RowCacheKey>,
    pub(crate) card_pane_width: std::rc::Rc<std::cell::Cell<f32>>,
    /// Where the button is that opens the options: a press there is not one outside of them.
    /// The line with the grouping and the sorting, which is as wide as the list.
    pub(crate) sort_bar: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    pub(crate) customise_button: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    pub(crate) toolbar_width: std::rc::Rc<std::cell::Cell<f32>>,
    pub(crate) tag_bar_width: std::rc::Rc<std::cell::Cell<f32>>,
    last_pane_layout: Option<crate::cards::PaneLayoutSnapshot>,
    width_beside: f32,
    pub(crate) table_scroll_handle: UniformListScrollHandle,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) file_drop_paper: file_drop::FileDropPaper,
    /// How many files from the desktop are being dragged over the list.
    #[cfg(not(target_arch = "wasm32"))]
    file_drop_count: Rc<std::cell::Cell<usize>>,
    pub(crate) table_rows: Vec<TableRow>,
    pub(crate) table_rows_key: Option<RowCacheKey>,
    pub(crate) table_cols: Vec<TableCol>,
    pub(crate) table_total_width: f32,
    pub(crate) table_header_scroll_x: f32,
    pub(crate) table_header_cell_bounds:
        std::rc::Rc<std::cell::RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
    pub(crate) table_hscroll: crate::table::TableHScrollState,
    pub(crate) resizing_col: Option<(String, f32, f32)>,
    pub(crate) scrollbar: crate::scrollbar::ScrollbarState,
    pub(crate) scrollbar_model_key: Option<(RowCacheKey, ViewMode, u32)>,
    /// Hash of the card options, height-affecting tier (`actions_in_rail`) and UI scale the card
    /// rows were last measured with (see `cards::card_layout_key`). A change re-measures every
    /// card row (keeping the scroll position) and rebuilds the card scrollbar model alongside
    /// `scrollbar_model_key`.
    pub(crate) card_layout_key: Option<u64>,
    /// PDF first-page thumbnails and site favicons for the cards' tiles.
    pub(crate) card_thumbs: crate::card_thumbs::CardThumbs,
    /// Previous frame's card list scroll position, used to detect scroll activity automatically.
    last_card_scroll_top: Option<ListOffset>,
    /// Last observed vertical scroll direction for the card list (`+1` down, `-1` up, `0` initial).
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "directional thumbnail prefetch is native-only")
    )]
    pub(crate) card_scroll_dir: i8,
    /// Previous frame's table scroll offset, used to detect scroll activity automatically.
    last_table_scroll_offset: Option<Point<Pixels>>,
    /// Rubber-band stretch when the list is scrolled past its first or last row.
    pub(crate) elastic: ElasticScroll,
    /// Synthesized kinetic scroll inertia for phaseless pointer wheel streams (e.g. browser WASM).
    pub(crate) inertia: ScrollInertia,
    /// Last view mode that ran inertia, so switching between Cards/Table cancels active coasting.
    last_inertia_view_mode: Option<ViewMode>,
    /// Selected child row `(parent_key, child_key)` under an expanded item, if any.
    pub(crate) selected_child: Rc<RefCell<Option<(String, String)>>>,
    /// The key and the type of the attachment or note to select if the one in `selected_child` is removed.
    child_after_removal: RefCell<Option<(String, String)>>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for ItemsPaneView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ItemsPaneView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        // Keep ~180px overdraw (~2 cards above/below viewport) to stay snappy during fast scroll.
        let card_list_state = ListState::new(0, ListAlignment::Top, px(180.));
        let weak_for_scroll = cx.weak_entity();
        card_list_state.set_scroll_handler(move |_ev, _window, cx| {
            let _ = weak_for_scroll.update(cx, |this, cx| {
                this.note_scroll_activity(cx);
            });
        });
        let table_scroll_handle = UniformListScrollHandle::new();

        let (initial_query, initial_qmode) = {
            let st = state.read(cx);
            (st.filter_query.clone(), st.qmode)
        };
        let initial_placeholder = crate::toolbar::search_placeholder_for_mode(initial_qmode, false);

        let search_input = cx.new(|cx| {
            ZnTextInput::new(initial_placeholder, cx)
                .with_value(initial_query.clone())
                .with_transparent_bg()
                .with_font_size(13.0)
                .with_search_role()
                .with_aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ListSearchLibraryAria))
        });

        let state_for_input = state.clone();
        let sub_input = cx.subscribe(
            &search_input,
            move |_this, input, event: &TextInputEvent, cx| {
                hot_call(|| match event {
                    TextInputEvent::Changed(q) => {
                        let q = q.clone();
                        state_for_input.update(cx, |st, cx| {
                            st.type_filter_query(q, cx);
                        });
                    }
                    TextInputEvent::Cancel => {
                        input.update(cx, |inp, cx| inp.set_text("", cx));
                        state_for_input.update(cx, |st, cx| {
                            if !st.filter_query.is_empty() {
                                st.set_filter_query(String::new(), cx);
                            }
                        });
                    }
                    TextInputEvent::Submit(_) => {
                        state_for_input.update(cx, |st, cx| st.flush_filter_query(cx));
                    }
                })
            },
        );

        let input_for_state = search_input.clone();
        let mut last_qmode = initial_qmode;
        let mut last_locale_gen = zn_i18n::active_generation();
        let mut last_snapshot =
            ListObserveSnapshot::from_state(state.read(cx), cx.try_global::<ThemeTokens>());

        let sub_state = cx.observe(&state, move |this, st_entity, cx| {
            hot_call(|| {
                this.select_after_removal(&st_entity, cx);
                let (query, qmode, has_prewarms) = {
                    let st = st_entity.read(cx);
                    (
                        st.filter_query.clone(),
                        st.qmode,
                        st.has_pending_thumb_prewarms(),
                    )
                };
                let cur_locale_gen = zn_i18n::active_generation();
                let placeholder_changed = qmode != last_qmode || cur_locale_gen != last_locale_gen;
                last_qmode = qmode;
                last_locale_gen = cur_locale_gen;

                // Render the card thumbnails of just-added PDFs now, even for cards scrolled
                // off-screen, so they show at once when the user reaches them.
                if has_prewarms {
                    let (att_keys, cfg) = st_entity.update(cx, |st, _| {
                        (st.take_pending_thumb_prewarms(), st.card_view_config())
                    });
                    if !matches!(cfg.tile, CardTileMode::Off) {
                        // The tile size of `CardMetrics::new` in `cards.rs` (not UI-scaled), so the
                        // thumbnail lands under the cache key the card itself asks for.
                        let (tile_w, tile_h) = if cfg.density == CardDensity::Compact {
                            (40.0, 52.0)
                        } else {
                            (44.0, 58.0)
                        };
                        for att_key in &att_keys {
                            this.card_thumbs
                                .request_pdf_thumb(att_key, tile_w, tile_h, &st_entity, cx);
                        }
                    }
                }

                let text_differs = input_for_state.read(cx).text() != query;
                if placeholder_changed || text_differs {
                    let tb_w = this.toolbar_width.get();
                    let scale = cx.try_global::<ThemeTokens>().map_or(1.0, |t| t.scale);
                    let narrow = crate::toolbar::is_narrow_toolbar_mode(
                        toolbar_mode_for_width(tb_w, scale),
                    );
                    input_for_state.update(cx, |inp, cx| {
                        if placeholder_changed {
                            inp.set_placeholder(
                                crate::toolbar::search_placeholder_for_mode(qmode, narrow),
                                cx,
                            );
                        }
                        if inp.text() != query {
                            inp.set_text(query, cx);
                        }
                    });
                }

                let next_snapshot = ListObserveSnapshot::from_state(
                    st_entity.read(cx),
                    cx.try_global::<ThemeTokens>(),
                );
                if next_snapshot != last_snapshot {
                    last_snapshot = next_snapshot;
                    cx.notify();
                }
            })
        });

        Self {
            state,
            search_input,
            focus_handle,
            card_list_state,
            card_list_count: 0,
            places: Default::default(),
            drawn_mode: None,
            card_rows: Vec::new(),
            card_rows_key: None,
            card_pane_width: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            sort_bar: std::rc::Rc::default(),
            customise_button: std::rc::Rc::default(),
            toolbar_width: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            tag_bar_width: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            last_pane_layout: None,
            width_beside: 0.,
            table_scroll_handle,
            table_rows: Vec::new(),
            table_rows_key: None,
            table_cols: Vec::new(),
            table_total_width: 0.0,
            table_header_scroll_x: 0.0,
            table_header_cell_bounds: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            table_hscroll: Default::default(),
            resizing_col: None,
            scrollbar: Default::default(),
            scrollbar_model_key: None,
            card_layout_key: None,
            card_thumbs: crate::card_thumbs::CardThumbs::new(),
            last_card_scroll_top: None,
            card_scroll_dir: 0,
            last_table_scroll_offset: None,
            elastic: ElasticScroll::new(),
            inertia: ScrollInertia::new(),
            last_inertia_view_mode: None,
            selected_child: Rc::new(RefCell::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            file_drop_paper: Rc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            file_drop_count: Rc::default(),
            child_after_removal: RefCell::new(None),
            _subscriptions: vec![sub_input, sub_state],
        }
    }

    /// Key of the currently selected child attachment or note row, if any.
    pub fn selected_child_key(&self) -> Option<String> {
        self.selected_child
            .borrow()
            .as_ref()
            .map(|(_, child_key)| child_key.clone())
    }

    /// Drops any stale child selection when its parent collapsed or changed selection. When the child itself was
    /// removed, its neighbour is selected, so that the next Delete does not remove the item.
    fn reconcile_selected_child(&self, st: &AppState) {
        let mut slot = self.selected_child.borrow_mut();
        let mut after_removal = self.child_after_removal.borrow_mut();
        let is_child = |parent_key: &str, key: &str| {
            st.item_children.get(parent_key).is_some_and(|kids| kids.iter().any(|c| c.key == key))
        };
        *slot = slot.take().and_then(|(parent_key, child_key)| {
            if st.primary_selected.as_deref() != Some(parent_key.as_str())
                || !st.expanded_items.contains(&parent_key)
            {
                return None;
            }
            if is_child(&parent_key, &child_key) {
                return Some((parent_key, child_key));
            }
            let (next, _) = after_removal.take().filter(|(key, _)| is_child(&parent_key, key))?;
            Some((parent_key, next))
        });
        *after_removal = slot
            .as_ref()
            .and_then(|(parent_key, child_key)| trash_keys::row_after_removal(st, parent_key, child_key));
    }

    /// When the selected attachment or note is gone, selects its neighbour in the list. The item pane follows only after
    /// "Move to Trash" in the menu of that row: a removal in the item pane or by a sync leaves the pane where it is.
    fn select_after_removal(&self, state: &Entity<AppState>, cx: &mut App) {
        let before = self.selected_child_key();
        let trashed = state.read(cx).extra.trashed_child.clone();
        if trashed.is_some() {
            state.update(cx, |st, _| st.extra.trashed_child = None);
        }
        self.reconcile_selected_child(state.read(cx));
        let Some((parent_key, child_key)) = self.selected_child.borrow().clone() else {
            return;
        };
        if before.as_ref() == Some(&child_key) || trashed != before {
            return;
        }
        state.update(cx, |st, cx| {
            let kind = st
                .item_children
                .get(&parent_key)
                .and_then(|kids| kids.iter().find(|c| c.key == child_key))
                .map(|c| c.item_type.clone());
            if let Some(kind) = kind
                && let Some(at) = st.items.iter().position(|item| item.key == parent_key)
            {
                select_child_in_state(st, at, &parent_key, &child_key, &kind, false, cx);
            }
        });
    }

    /// Record active scroll motion so thumbnail/favicon background work, hover glow animations,
    /// and mid-scroll repaints defer until scrolling settles.
    pub(crate) fn note_scroll_activity(&self, cx: &mut Context<Self>) {
        zn_ui_theme::notify_scroll_activity();
        self.card_thumbs.note_scroll_activity(cx);
    }

    /// Record active scroll motion along with an estimated vertical pixel delta for velocity-aware
    /// thumbnail promotion gating.
    pub(crate) fn note_scroll_activity_with_delta(&self, delta_px: f32, cx: &mut Context<Self>) {
        zn_ui_theme::notify_scroll_activity();
        self.card_thumbs
            .note_scroll_activity_with_delta(delta_px, cx);
    }

    fn detect_scroll_activity(
        &mut self,
        in_fulltext: bool,
        view_mode: ViewMode,
        cur_rows_key: RowCacheKey,
        cx: &mut Context<Self>,
    ) {
        if in_fulltext {
            return;
        }
        let same_rows = match view_mode {
            ViewMode::Cards => self.card_rows_key == Some(cur_rows_key),
            ViewMode::Table => self.table_rows_key == Some(cur_rows_key),
        };
        match view_mode {
            ViewMode::Cards => {
                let cur = self.card_list_state.logical_scroll_top();
                let prev = self.last_card_scroll_top.replace(cur);
                if (same_rows || self.card_thumbs.is_scrolling())
                    && let Some(p) = prev
                    && (p.item_ix != cur.item_ix
                        || (f32::from(p.offset_in_item) - f32::from(cur.offset_in_item)).abs()
                            > 0.5)
                {
                    let dy_signed = if self.scrollbar.model.rows() == self.card_rows.len()
                        && !self.card_rows.is_empty()
                    {
                        let cur_y = self
                            .scrollbar
                            .model
                            .offset_of(cur.item_ix, f32::from(cur.offset_in_item));
                        let prev_y = self
                            .scrollbar
                            .model
                            .offset_of(p.item_ix, f32::from(p.offset_in_item));
                        cur_y - prev_y
                    } else {
                        let item_delta = cur.item_ix as f32 - p.item_ix as f32;
                        let off_delta =
                            f32::from(cur.offset_in_item) - f32::from(p.offset_in_item);
                        item_delta * 96.0 + off_delta
                    };
                    if dy_signed > 0.5 {
                        self.card_scroll_dir = 1;
                    } else if dy_signed < -0.5 {
                        self.card_scroll_dir = -1;
                    }
                    self.note_scroll_activity_with_delta(dy_signed.abs(), cx);
                }
            }
            ViewMode::Table => {
                let cur = self.table_scroll_handle.0.borrow().base_handle.offset();
                let prev = self.last_table_scroll_offset.replace(cur);
                if same_rows
                    && let Some(p) = prev
                {
                    let dy = (f32::from(p.y) - f32::from(cur.y)).abs();
                    if dy > 0.5 {
                        self.note_scroll_activity_with_delta(dy, cx);
                    }
                }
            }
        }
    }

    /// What the quick search box shows right now. (Tests use it to see that typing is not delayed.)
    pub fn search_text(&self, cx: &App) -> String {
        self.search_input.read(cx).text().to_owned()
    }

    /// Put the keyboard in the quick search box (Ctrl+F or Ctrl+Shift+K).
    /// The width of what the app shows beside the library, such as AI Chat. The list then has its new layout in the
    /// first frame after that opens or closes.
    pub fn set_width_beside(&mut self, width: f32) {
        self.width_beside = width;
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.search_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// How far the list is stretched past its first or last row right now, in pixels (positive
    /// moves the rows down, negative up; zero at rest). Tests use it to see the elastic effect.
    pub fn overscroll_stretch(&self) -> f32 {
        self.elastic.stretch()
    }

    /// Whether synthesized kinetic scroll inertia is currently coasting the list.
    pub fn is_scroll_coasting(&self) -> bool {
        self.inertia.is_coasting()
    }

    fn apply_scroll_inertia(
        &mut self,
        in_fulltext: bool,
        view_mode: ViewMode,
        elastic_on: bool,
        window: &Window,
        cx: &App,
    ) {
        if in_fulltext
            || self.scrollbar.dragging()
            || self
                .last_inertia_view_mode
                .is_some_and(|prev| prev != view_mode)
        {
            self.inertia.cancel();
            self.last_inertia_view_mode = if in_fulltext { None } else { Some(view_mode) };
            return;
        }
        self.last_inertia_view_mode = Some(view_mode);

        match view_mode {
            ViewMode::Cards => {
                let Some(step) = self.inertia.frame(window, cx) else {
                    return;
                };
                let cur_y = f32::from(self.card_list_state.scroll_px_offset_for_scrollbar().y);
                let max_y = f32::from(self.card_list_state.max_offset_for_scrollbar().y);
                let clamped = clamp_scroll_step(cur_y, max_y, step.dy);
                if clamped.applied_dy.abs() > 0.01 {
                    self.card_list_state
                        .set_offset_from_scrollbar(gpui::point(px(0.), px(clamped.next_y)));
                    zn_ui_theme::notify_scroll_activity();
                }
                let hit_end = clamped.hit_boundary
                    || (step.dy < 0.0 && self.card_list_state.is_scrolled_to_end() == Some(true));
                if hit_end {
                    self.inertia.cancel();
                    if elastic_on && !cx.reduce_motion() && step.velocity.abs() > 200.0 {
                        self.elastic.bounce_from_momentum(step.dy, step.velocity);
                    }
                }
            }
            ViewMode::Table => {
                let base_handle = self.table_scroll_handle.0.borrow().base_handle.clone();
                self.inertia
                    .frame_handle(&base_handle, Some((&self.elastic, elastic_on)), window, cx);
            }
        }
    }

    /// Does the quick search box have the keyboard? (Tests use it to see that Ctrl+F worked.)
    pub fn search_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.search_input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn on_col_resize_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // If the mouse button was released outside the window, finalize and clear any active resize drag.
        if self.resizing_col.is_some() && ev.pressed_button.is_none() {
            self.resizing_col = None;
            self.state.update(cx, |st, cx| {
                st.save_prefs_now();
                cx.notify();
            });
            return;
        }
        let Some((col_key, start_x, start_w)) = self.resizing_col.clone() else {
            return;
        };
        let dx = f32::from(ev.position.x) - start_x;
        let next_w = clamp_col_width(start_w + dx);
        self.state.update(cx, |st, cx| {
            st.column_widths.insert(col_key, next_w);
            cx.notify();
        });
    }

    fn on_col_resize_end(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.resizing_col.take().is_some() {
            self.state.update(cx, |st, cx| {
                st.save_prefs_now();
                cx.notify();
            });
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reverse) = is_tab_key(&ev.keystroke) {
            cx.stop_propagation();
            if reverse {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }
        let app: &App = cx;
        if self.search_input.read(app).focus_handle(app).is_focused(window) {
            return;
        }
        if self.state.read(cx).open_dialog.is_some() {
            return;
        }
        self.reconcile_selected_child(self.state.read(cx));

        if is_context_menu_key(&ev.keystroke) {
            cx.stop_propagation();
            self.open_context_menu_for_selection(window, cx);
            return;
        }

        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        let (select_all, copy_citation, copy_bibliography) = {
            let shortcuts = &self.state.read(cx).shortcuts;
            (
                shortcuts.matches("library.select_all", &ev.keystroke),
                shortcuts.matches("library.copy_citation", &ev.keystroke),
                shortcuts.matches("library.copy_bibliography", &ev.keystroke),
            )
        };

        // Open the Advanced Search window (Ctrl+Shift+F / Cmd+Shift+F unless changed in Settings)
        if self
            .state
            .read(cx)
            .shortcuts
            .matches("library.advanced_search", &ev.keystroke)
        {
            cx.stop_propagation();
            self.state
                .update(cx, |st, cx| st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx));
            return;
        }

        // Select all visible items (Ctrl+A / Cmd+A unless changed in Settings)
        if select_all {
            cx.stop_propagation();
            self.state.update(cx, |st, cx| {
                let order = visible_item_indices(st);
                if order.is_empty() {
                    return;
                }
                st.selected_keys = order
                    .iter()
                    .filter_map(|&i| st.items.get(i).map(|it| it.key.clone()))
                    .collect();
                if st.primary_selected.is_none() {
                    st.primary_selected = st.selected_keys.first().cloned();
                    st.load_selected_detail_sync();
                }
                cx.notify();
            });
            return;
        }

        // Copy citation for primary/selected items (Ctrl+Shift+A by default)
        if copy_citation {
            cx.stop_propagation();
            self.quick_copy_selected(false, cx);
            return;
        }

        // Copy bibliography for primary/selected items (Ctrl+Shift+C by default)
        if copy_bibliography {
            cx.stop_propagation();
            self.quick_copy_selected(true, cx);
            return;
        }

        // Keep clipboard imports on the item list itself, not on any nested editor.
        if self.focus_handle.is_focused(window) && ctrl && !mods.alt && !mods.shift && key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                let handled = self
                    .state
                    .update(cx, |st, cx| st.paste_identifiers(&text, cx));
                if handled {
                    cx.stop_propagation();
                }
            }
            return;
        }

        if ctrl || mods.alt {
            return;
        }

        // Keys 1..=9: toggle colored tag assigned to position 1..=9 on selected items
        if !mods.shift && key.len() == 1 {
            if let Some(ch) = key.chars().next() {
                if ('1'..='9').contains(&ch) {
                    cx.stop_propagation();
                    let slot = (ch as u8 - b'1') as usize;
                    self.toggle_colored_tag_slot(slot, cx);
                    return;
                }
            }
        }

        match key {
            "up" => {
                cx.stop_propagation();
                self.navigate_relative(-1, mods.shift, ScrollStrategy::Top, cx);
            }
            "down" => {
                cx.stop_propagation();
                self.navigate_relative(1, mods.shift, ScrollStrategy::Bottom, cx);
            }
            "pageup" => {
                cx.stop_propagation();
                self.navigate_relative(
                    -(PAGE_STEP as isize),
                    mods.shift,
                    ScrollStrategy::Center,
                    cx,
                );
            }
            "pagedown" => {
                cx.stop_propagation();
                self.navigate_relative(
                    PAGE_STEP as isize,
                    mods.shift,
                    ScrollStrategy::Center,
                    cx,
                );
            }
            "left" | "right" if !mods.shift => {
                cx.stop_propagation();
                let expand = matches!(
                    zn_ui_theme::DirExt::horizontal_nav(cx.global::<ThemeTokens>().dir, key),
                    Some(zn_ui_theme::LogicalStep::Forward)
                );
                self.handle_tree_arrow(expand, cx);
            }
            // `=` is the same key as `+` without Shift.
            "+" | "=" | "-" => {
                cx.stop_propagation();
                let open = key != "-";
                if !open {
                    *self.selected_child.borrow_mut() = None;
                }
                self.state
                    .update(cx, |st, cx| set_all_items_open(st, open, cx));
            }
            "home" => {
                cx.stop_propagation();
                self.navigate_edge(true, mods.shift, cx);
            }
            "end" => {
                cx.stop_propagation();
                self.navigate_edge(false, mods.shift, cx);
            }
            "space" | " " | "m" | "M" if !mods.shift => {
                cx.stop_propagation();
                self.toggle_read_selected(cx);
            }
            "enter" if !mods.shift => {
                cx.stop_propagation();
                self.activate_selected(cx);
            }
            "delete" | "backspace" => {
                cx.stop_propagation();
                // The next row is selected afterwards: holding the key must not remove one after the other.
                if !ev.is_held {
                    self.delete_selected(mods.shift, cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.handle_escape(cx);
            }
            _ => {}
        }
    }

    fn toggle_colored_tag_slot(&mut self, slot: usize, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            let keys: Vec<String> = if !st.selected_keys.is_empty() {
                st.selected_keys.clone()
            } else if let Some(ref pk) = st.primary_selected {
                vec![pk.clone()]
            } else {
                return;
            };

            let mut colored: Vec<_> = st.tag_colors.values().cloned().collect();
            colored.sort_by(|a, b| {
                a.position
                    .cmp(&b.position)
                    .then_with(|| a.name.cmp(&b.name))
            });

            let Some(tag_entry) = colored
                .iter()
                .find(|tc| tc.position == slot)
                .or_else(|| colored.get(slot))
            else {
                return;
            };
            let tag_name = tag_entry.name.clone();

            let all_have_tag = keys.iter().all(|k| {
                st.items
                    .iter()
                    .find(|i| i.key == *k)
                    .and_then(|i| i.tags.as_ref())
                    .is_some_and(|ts| ts.iter().any(|t| t.tag == tag_name))
            });

            if all_have_tag {
                for k in &keys {
                    st.remove_tag_from_item(k, &tag_name, cx);
                }
            } else {
                for k in &keys {
                    st.add_tag_to_item(k, &tag_name, cx);
                }
            }
        });
    }

    fn toggle_read_selected(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            let keys: Vec<String> = if !st.selected_keys.is_empty() {
                st.selected_keys.clone()
            } else if let Some(ref pk) = st.primary_selected {
                vec![pk.clone()]
            } else {
                return;
            };

            // The toggle saves the read marks as well, so Space and M survive a restart.
            st.toggle_read(&keys, cx);
            cx.notify();
        });
    }

    fn handle_escape(&mut self, cx: &mut Context<Self>) {
        let mut cleared_filter = false;
        self.state.update(cx, |st, cx| {
            if st.selected_keys.len() > 1 {
                if let Some(pk) = st
                    .primary_selected
                    .clone()
                    .or_else(|| st.selected_keys.first().cloned())
                {
                    st.selected_keys = vec![pk.clone()];
                    st.primary_selected = Some(pk);
                    st.load_selected_detail_sync();
                    cx.notify();
                }
            } else if !st.filter_query.is_empty() {
                st.set_filter_query(String::new(), cx);
                cleared_filter = true;
            } else {
                st.clear_tag_filter(cx);
            }
        });
        if cleared_filter {
            self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        }
    }

    /// The list's keys that also work while the sidebar or the details pane has the keyboard:
    /// Copy Citation, Copy Bibliography and Esc. Returns `true` when the key was one of them.
    pub fn handle_library_key(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        let (citation, bibliography) = {
            let shortcuts = &self.state.read(cx).shortcuts;
            (
                shortcuts.matches("library.copy_citation", ks),
                shortcuts.matches("library.copy_bibliography", ks),
            )
        };
        if citation || bibliography {
            self.quick_copy_selected(bibliography, cx);
        } else if ks.key == "escape" && !ks.modifiers.modified() {
            self.handle_escape(cx);
        } else {
            return false;
        }
        true
    }

    fn quick_copy_selected(&mut self, bibliography: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            let keys: Vec<String> = if !st.selected_keys.is_empty() {
                st.selected_keys.clone()
            } else if let Some(ref k) = st.primary_selected {
                vec![k.clone()]
            } else {
                return;
            };

            if keys.len() == 1 {
                st.copy_citation(&keys[0], bibliography, cx);
            } else {
                let toast_title = if bibliography {
                    zn_ui_theme::tp(
                        zn_i18n::MsgId::ListCopiedBibliography,
                        keys.len() as i64,
                        &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
                    )
                    .to_string()
                } else {
                    zn_ui_theme::tp(
                        zn_i18n::MsgId::ListCopiedCitations,
                        keys.len() as i64,
                        &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
                    )
                    .to_string()
                };
                st.copy_citations(
                    CitationCopy {
                        keys,
                        bibliography,
                        toast_title,
                        start_drag: false,
                    },
                    cx,
                );
            }
        });
    }

    fn open_context_menu_for_selection(&mut self, window: &Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let pos = point(
            px((f32::from(vp.width) * 0.45).clamp(120., 520.)),
            px((f32::from(vp.height) * 0.30).clamp(120., 360.)),
        );
        let child = self.selected_child.borrow().clone();
        self.state.update(cx, |st, cx| {
            // The attachment or note selected below an item has a menu of its own, but not after Select All or while
            // the list does not show it.
            if let Some((parent_key, child_key)) = child
                && st.selected_keys.len() <= 1
                && !st.fulltext_results_shown()
                && !st.is_semantic_results_mode()
                && let Some(index) = st.items.iter().position(|it| it.key == parent_key)
                && visible_item_indices(st).contains(&index)
                && let Some(child) = st
                    .item_children
                    .get(&parent_key)
                    .and_then(|children| children.iter().find(|c| c.key == child_key))
                    .cloned()
            {
                open_child_menu(st, index, &parent_key, &child, pos, cx);
                highlight_first_entry(st);
                return;
            }
            let item = st
                .primary_selected
                .as_deref()
                .and_then(|pk| st.items.iter().find(|it| it.key == pk))
                .or_else(|| st.items.get(st.focus_index))
                .cloned();
            let Some(item) = item else {
                return;
            };
            let Some(index) = st.items.iter().position(|it| it.key == item.key) else {
                return;
            };
            // No menu for an item that a collapsed group or search results hide, as with Delete.
            let shown = if st.fulltext_results_shown() || st.is_semantic_results_mode() {
                st.delete_target_keys().contains(&item.key)
            } else {
                visible_item_indices(st).contains(&index)
            };
            if !shown {
                return;
            }
            if !st.is_selected(&item.key) {
                st.select_item(item.key.clone(), index, false, false, cx);
            }
            let menu = item_context_menu(st, &item);
            st.open_popup_menu(pos, 236., menu, cx);
            highlight_first_entry(st);
            cx.notify();
        });
    }

    /// `Right`: open the primary item, or if already open, move to its first child row.
    /// `Left`: on a child row, move to its parent item; otherwise close the open parent item.
    fn handle_tree_arrow(&mut self, right: bool, cx: &mut Context<Self>) {
        let current_child = self.selected_child.borrow().clone();
        if !right {
            if let Some((parent_key, _)) = current_child {
                *self.selected_child.borrow_mut() = None;
                let mut scroll_target: Option<(usize, ViewMode)> = None;
                self.state.update(cx, |st, cx| {
                    if let Some(idx) = st.items.iter().position(|it| it.key == parent_key) {
                        let mode = st.view_mode;
                        st.editing_note_key = None;
                        st.select_item(parent_key.clone(), idx, false, false, cx);
                        scroll_target = Some((idx, mode));
                    }
                });
                if let Some((idx, mode)) = scroll_target {
                    self.scroll_to_item(idx, ScrollStrategy::Center, mode);
                }
                cx.notify();
                return;
            }
            self.state
                .update(cx, |st, cx| set_primary_item_open(st, false, cx));
            return;
        }

        if current_child.is_some() {
            return;
        }

        let mut moved_child: Option<(String, String, ViewMode)> = None;
        self.state.update(cx, |st, cx| {
            let Some(parent_key) = st.primary_selected.clone() else {
                return;
            };
            let Some(parent_idx) = st.items.iter().position(|it| it.key == parent_key) else {
                return;
            };
            let has_children = st
                .items
                .get(parent_idx)
                .is_some_and(|i| i.attachment_count + i.note_count > 0);
            if !has_children {
                return;
            }
            if !st.expanded_items.contains(&parent_key) {
                st.toggle_item_children(&parent_key, cx);
                return;
            }
            if let Some(first) = st
                .item_children
                .get(&parent_key)
                .and_then(|kids| in_order(kids, st.child_order).first().map(|&first| first.clone()))
            {
                let mode = st.view_mode;
                select_child_in_state(
                    st,
                    parent_idx,
                    &parent_key,
                    &first.key,
                    &first.item_type,
                    false,
                    cx,
                );
                moved_child = Some((parent_key, first.key, mode));
            }
        });
        if let Some((parent_key, child_key, mode)) = moved_child {
            *self.selected_child.borrow_mut() = Some((parent_key.clone(), child_key.clone()));
            self.scroll_to_child(&parent_key, &child_key, ScrollStrategy::Bottom, mode);
            cx.notify();
        }
    }

    /// `Enter`: on a selected child attachment, open it; on a selected child note, select its
    /// parent item (`docs/user-guide/library.md`); otherwise open the primary item's attachment/link.
    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let current_child = self.selected_child.borrow().clone();
        if let Some((parent_key, child_key)) = current_child {
            let mut select_parent: Option<(usize, ViewMode)> = None;
            self.state.update(cx, |st, cx| {
                let child = st
                    .item_children
                    .get(&parent_key)
                    .and_then(|kids| kids.iter().find(|c| c.key == child_key))
                    .cloned();
                let Some(child) = child else {
                    return;
                };
                if child.item_type == "attachment" {
                    let title = crate::groups::child_label(&child);
                    st.open_child(&parent_key, &title, &child, cx);
                } else if let Some(idx) = st.items.iter().position(|it| it.key == parent_key) {
                    let mode = st.view_mode;
                    st.editing_note_key = None;
                    st.select_item(parent_key.clone(), idx, false, false, cx);
                    select_parent = Some((idx, mode));
                }
            });
            if let Some((idx, mode)) = select_parent {
                *self.selected_child.borrow_mut() = None;
                self.scroll_to_item(idx, ScrollStrategy::Center, mode);
                cx.notify();
            }
            return;
        }
        self.open_selected_primary(cx);
    }

    fn navigate_relative(
        &mut self,
        delta: isize,
        shift: bool,
        strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        if shift {
            *self.selected_child.borrow_mut() = None;
            let mut target: Option<(usize, ViewMode)> = None;
            self.state.update(cx, |st, cx| {
                let order = visible_item_indices(st);
                if order.is_empty() {
                    return;
                }
                let current_pos = st
                    .primary_selected
                    .as_deref()
                    .and_then(|pk| {
                        order
                            .iter()
                            .position(|&i| st.items.get(i).is_some_and(|it| it.key == pk))
                    })
                    .or_else(|| order.iter().position(|&i| i == st.focus_index));

                let next_pos = match current_pos {
                    Some(pos) => {
                        let raw = pos as isize + delta;
                        raw.clamp(0, (order.len() - 1) as isize) as usize
                    }
                    None => {
                        if delta < 0 {
                            order.len() - 1
                        } else {
                            0
                        }
                    }
                };
                let item_idx = order[next_pos];
                if let Some(item) = st.items.get(item_idx) {
                    let key = item.key.clone();
                    let mode = st.view_mode;
                    st.select_item(key, item_idx, true, false, cx);
                    target = Some((item_idx, mode));
                }
            });

            if let Some((idx, mode)) = target {
                self.scroll_to_item(idx, strategy, mode);
            }
            return;
        }

        let current_child = self.selected_child.borrow().clone();
        let mut next_selected_child: Option<(String, String)> = None;
        let mut scroll_item: Option<(usize, ViewMode)> = None;
        let mut scroll_child: Option<(String, String, ViewMode)> = None;

        self.state.update(cx, |st, cx| {
            let entries = visible_nav_entries(st);
            if entries.is_empty() {
                return;
            }
            let current_pos = if let Some((ref pk, ref ck)) = current_child {
                entries.iter().position(|e| {
                    matches!(
                        e,
                        ListNavEntry::Child {
                            parent_key,
                            child_key,
                            ..
                        } if parent_key == pk && child_key == ck
                    )
                })
            } else {
                st.primary_selected
                    .as_deref()
                    .and_then(|pk| {
                        entries
                            .iter()
                            .position(|e| matches!(e, ListNavEntry::Item { key, .. } if key == pk))
                    })
                    .or_else(|| {
                        entries.iter().position(
                            |e| matches!(e, ListNavEntry::Item { item_index, .. } if *item_index == st.focus_index),
                        )
                    })
            };

            let next_pos = match current_pos {
                Some(pos) => (pos as isize + delta).clamp(0, (entries.len() - 1) as isize) as usize,
                None => {
                    if delta < 0 {
                        entries.len() - 1
                    } else {
                        0
                    }
                }
            };
            let mode = st.view_mode;
            match &entries[next_pos] {
                ListNavEntry::Item { item_index, key } => {
                    st.select_item(key.clone(), *item_index, false, false, cx);
                    scroll_item = Some((*item_index, mode));
                }
                ListNavEntry::Child {
                    parent_index,
                    parent_key,
                    child_key,
                    child_type,
                } => {
                    select_child_in_state(
                        st,
                        *parent_index,
                        parent_key,
                        child_key,
                        child_type,
                        false,
                        cx,
                    );
                    next_selected_child = Some((parent_key.clone(), child_key.clone()));
                    scroll_child = Some((parent_key.clone(), child_key.clone(), mode));
                }
            }
        });

        *self.selected_child.borrow_mut() = next_selected_child;
        if let Some((idx, mode)) = scroll_item {
            self.scroll_to_item(idx, strategy, mode);
        } else if let Some((pk, ck, mode)) = scroll_child {
            self.scroll_to_child(&pk, &ck, strategy, mode);
        }
        cx.notify();
    }

    fn navigate_edge(&mut self, to_start: bool, shift: bool, cx: &mut Context<Self>) {
        if shift {
            *self.selected_child.borrow_mut() = None;
            let mut target: Option<(usize, ViewMode)> = None;
            self.state.update(cx, |st, cx| {
                let order = visible_item_indices(st);
                if order.is_empty() {
                    return;
                }
                let item_idx = if to_start {
                    order[0]
                } else {
                    order[order.len() - 1]
                };
                if let Some(item) = st.items.get(item_idx) {
                    let key = item.key.clone();
                    let mode = st.view_mode;
                    st.select_item(key, item_idx, true, false, cx);
                    target = Some((item_idx, mode));
                }
            });

            if let Some((idx, mode)) = target {
                let strategy = if to_start {
                    ScrollStrategy::Top
                } else {
                    ScrollStrategy::Bottom
                };
                self.scroll_to_item(idx, strategy, mode);
            }
            return;
        }

        let strategy = if to_start {
            ScrollStrategy::Top
        } else {
            ScrollStrategy::Bottom
        };
        let mut next_selected_child: Option<(String, String)> = None;
        let mut scroll_item: Option<(usize, ViewMode)> = None;
        let mut scroll_child: Option<(String, String, ViewMode)> = None;

        self.state.update(cx, |st, cx| {
            let entries = visible_nav_entries(st);
            if entries.is_empty() {
                return;
            }
            let entry = if to_start {
                &entries[0]
            } else {
                &entries[entries.len() - 1]
            };
            let mode = st.view_mode;
            match entry {
                ListNavEntry::Item { item_index, key } => {
                    st.select_item(key.clone(), *item_index, false, false, cx);
                    scroll_item = Some((*item_index, mode));
                }
                ListNavEntry::Child {
                    parent_index,
                    parent_key,
                    child_key,
                    child_type,
                } => {
                    select_child_in_state(
                        st,
                        *parent_index,
                        parent_key,
                        child_key,
                        child_type,
                        false,
                        cx,
                    );
                    next_selected_child = Some((parent_key.clone(), child_key.clone()));
                    scroll_child = Some((parent_key.clone(), child_key.clone(), mode));
                }
            }
        });

        *self.selected_child.borrow_mut() = next_selected_child;
        if let Some((idx, mode)) = scroll_item {
            self.scroll_to_item(idx, strategy, mode);
        } else if let Some((pk, ck, mode)) = scroll_child {
            self.scroll_to_child(&pk, &ck, strategy, mode);
        }
        cx.notify();
    }

    fn scroll_to_child(
        &self,
        parent_key: &str,
        child_key: &str,
        strategy: ScrollStrategy,
        mode: ViewMode,
    ) {
        self.inertia.cancel();
        match mode {
            ViewMode::Cards => {
                if let Some(row_idx) = self.card_rows.iter().position(|r| {
                    matches!(
                        r,
                        CardListRow::Child {
                            parent_key: pk,
                            child,
                            ..
                        } if pk == parent_key && child.key == child_key
                    )
                }) {
                    self.card_list_state.scroll_to_reveal_item(row_idx);
                }
            }
            ViewMode::Table => {
                if let Some(row_idx) = self.table_rows.iter().position(|r| {
                    matches!(
                        r,
                        TableRow::Child {
                            parent_key: pk,
                            child,
                            ..
                        } if pk == parent_key && child.key == child_key
                    )
                }) {
                    self.table_scroll_handle.scroll_to_item(row_idx, strategy);
                }
            }
        }
    }

    fn scroll_to_item(&self, item_idx: usize, strategy: ScrollStrategy, mode: ViewMode) {
        self.inertia.cancel();
        match mode {
            ViewMode::Cards => {
                if let Some(row_idx) = self
                    .card_rows
                    .iter()
                    .position(|r| matches!(r, CardListRow::Item { item_index, .. } if *item_index == item_idx))
                {
                    self.card_list_state.scroll_to_reveal_item(row_idx);
                }
            }
            ViewMode::Table => {
                if let Some(row_idx) = self
                    .table_rows
                    .iter()
                    .position(|r| matches!(r, TableRow::Item(i) if *i == item_idx))
                {
                    self.table_scroll_handle.scroll_to_item(row_idx, strategy);
                }
            }
        }
    }

    /// After a reveal ("Open in Zinc", a web deep link), scroll the revealed row into view and
    /// give the list the keyboard so Up/Down continue from it. Runs after this frame rebuilt
    /// `card_rows` / `table_rows`, so the row index matches the items on screen. The request
    /// waits while the item is not in the loaded list yet.
    fn apply_pending_reveal_scroll(
        &mut self,
        in_fulltext: bool,
        view_mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (item_idx, library_shown) = {
            let st = self.state.read(cx);
            let Some(key) = st.pending_scroll_to_item() else {
                return;
            };
            let Some(idx) = st.items.iter().position(|i| i.key == key) else {
                return;
            };
            (idx, st.active_tab == ActiveTab::Library)
        };
        self.state.update(cx, |st, _| {
            st.take_pending_scroll_to_item();
        });
        self.inertia.cancel();
        if !in_fulltext {
            match view_mode {
                ViewMode::Cards => {
                    let row = self.card_rows.iter().position(|r| match r {
                        CardListRow::Item { item_index, .. } => *item_index == item_idx,
                        _ => false,
                    });
                    if let Some(row_idx) = row {
                        // Put the card at the top. `scroll_to_reveal_item` measures with the row
                        // heights it knows, and rows not laid out since `reset` count as zero.
                        self.card_list_state.scroll_to(ListOffset {
                            item_ix: row_idx,
                            offset_in_item: px(0.),
                        });
                    }
                }
                ViewMode::Table => self.scroll_to_item(item_idx, ScrollStrategy::Center, view_mode),
            }
        }
        // A reader tab opened by the same reveal keeps the keyboard.
        if library_shown {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn open_selected_primary(&mut self, cx: &mut Context<Self>) {
        let mut open_url: Option<String> = None;
        self.state.update(cx, |st, cx| {
            let Some(ref key) = st.primary_selected.clone() else {
                return;
            };
            if let Some(item) = st.items.iter().find(|i| i.key == *key).cloned() {
                let title = if item.title.trim().is_empty() {
                    "(untitled)".to_owned()
                } else {
                    item.title.clone()
                };
                if let Some(main) = st.main_file_to_open(&item) {
                    st.open_attachment(&main, &title, &item.key, cx);
                    return;
                }
                if let Some(att_key) = st.selected_detail.as_ref().and_then(|d| {
                    d.children
                        .iter()
                        .find(|c| c.item_type == "attachment")
                        .map(|c| c.key.clone())
                }) {
                    st.open_attachment(&att_key, &title, &item.key, cx);
                    return;
                }
                if let Some(url) = webpage_of(&item) {
                    open_url = Some(url);
                }
            } else if let Some(att_key) = st.selected_detail.as_ref().and_then(|d| {
                d.children
                    .iter()
                    .find(|c| c.item_type == "attachment")
                    .map(|c| c.key.clone())
            }) {
                let title = st
                    .selected_detail
                    .as_ref()
                    .and_then(|d| d.data.get("title").and_then(|v| v.as_str()))
                    .unwrap_or("(untitled)")
                    .to_owned();
                st.open_attachment(&att_key, &title, key, cx);
            }
        });
        if let Some(url) = open_url {
            cx.open_url(&url);
        }
    }


    /// Eagerly predict the new center pane width when sidebars toggle, resize, or the viewport
    /// changes so Frame 1 already renders the right `CardTier`, `ToolbarMode`, `SortBarMode`, and
    /// tag fit instead of flashing stale layout until `on_children_prepainted` fires.
    fn sync_pane_width_for_layout(
        &mut self,
        window: &Window,
        theme_scale: f32,
        cx: &mut Context<Self>,
    ) {
        let viewport_w = f32::from(window.viewport_size().width);
        let (next_layout, qmode) = {
            let st = self.state.read(cx);
            (
                crate::cards::PaneLayoutSnapshot::from_state(st, viewport_w, self.width_beside),
                st.qmode,
            )
        };
        let Some(prev_layout) = self.last_pane_layout.replace(next_layout) else {
            return;
        };
        let prev_card = self.card_pane_width.get();
        let prev_tb = self.toolbar_width.get();
        let prev_ref = if prev_card > 0.0 { prev_card } else { prev_tb };
        let Some(next_ref) =
            crate::cards::estimate_center_pane_width(prev_ref, prev_layout, next_layout)
        else {
            return;
        };
        let delta = next_ref - prev_ref;
        let prev_toolbar_ref = if prev_tb > 0.0 { prev_tb } else { prev_card };
        if prev_card > 0.0 {
            self.card_pane_width.set((prev_card + delta).max(160.0));
        }
        if prev_tb > 0.0 {
            self.toolbar_width.set((prev_tb + delta).max(160.0));
        }
        let prev_tag = self.tag_bar_width.get();
        if prev_tag > 0.0 {
            self.tag_bar_width.set((prev_tag + delta).max(160.0));
        }
        let next_toolbar_ref = if self.toolbar_width.get() > 0.0 {
            self.toolbar_width.get()
        } else {
            self.card_pane_width.get()
        };
        let prev_narrow = crate::toolbar::is_narrow_toolbar_mode(toolbar_mode_for_width(
            prev_toolbar_ref,
            theme_scale,
        ));
        let next_narrow = crate::toolbar::is_narrow_toolbar_mode(toolbar_mode_for_width(
            next_toolbar_ref,
            theme_scale,
        ));
        if prev_narrow != next_narrow {
            let ph = crate::toolbar::search_placeholder_for_mode(qmode, next_narrow);
            self.search_input
                .update(cx, |inp, cx| inp.set_placeholder(ph, cx));
        }
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        #[cfg(not(target_arch = "wasm32"))]
        let render_started = std::time::Instant::now();
        let theme = cx.global::<ThemeTokens>().clone();
        self.reconcile_selected_child(self.state.read(cx));
        self.sync_pane_width_for_layout(window, theme.scale, cx);
        let (in_fulltext, in_semantic, view_mode, cur_rows_key) = {
            let st = self.state.read(cx);
            (
                st.qmode == QuickSearchMode::Fulltext && !st.filter_query.trim().is_empty(),
                st.is_semantic_results_mode(),
                st.view_mode,
                RowCacheKey::from_state(st),
            )
        };
        let in_special_results = in_fulltext || in_semantic;

        let elastic_on = !in_special_results && self.state.read(cx).elastic_scrolling;
        // Advance synthesized kinetic scroll inertia before scroll-activity detection and elastic
        // overscroll so coasting frames gate thumbnail uploads and hand off boundary hits cleanly.
        self.apply_scroll_inertia(in_special_results, view_mode, elastic_on, window, cx);

        // Detect scroll offset changes before promoting uploads or rendering cards so active
        // scroll frames stay free of UI-side GPU upload bursts.
        self.detect_scroll_activity(in_special_results, view_mode, cur_rows_key, cx);
        if !in_special_results && view_mode == ViewMode::Cards {
            crate::cards::sync_visible_thumb_keys(self, cx);
        }
        // Promote newly completed thumbnails/favicons using the velocity-aware scroll gate (0 on
        // fast flicks, up to 2 visible-only on slow reading scrolls, up to 6 per 1.5 ms frame once
        // settled), then drop evicted/cleared images from GPUI's GPU sprite atlas BEFORE painting
        // so freed tiles can be reused immediately and never leak.
        self.card_thumbs
            .follow_linked_base_dir(self.state.read(cx).attachments_base_dir.as_deref());
        self.card_thumbs.promote_ready_images(window);
        self.card_thumbs.drain_dropped_images(window);

        let toolbar = render_toolbar(self, &theme, window, cx);
        let search_filter_bar = render_search_filter_bar(self, &theme, cx);
        let tag_filter_bar = render_tag_filter_bar(self, &theme, cx);
        let sort_bar = if in_special_results {
            None
        } else {
            Some(render_sort_bar(self, &theme, window, cx))
        };
        let duplicates_banner = if in_special_results {
            None
        } else {
            render_duplicates_banner(&self.state, &theme, cx)
        };

        let stretch = self.elastic.frame(elastic_on, window, cx);

        let body = if in_semantic {
            render_semantic_hits_view(&self.state, &theme, cx)
        } else if in_fulltext {
            render_fulltext_view(&self.state, &theme, cx)
        } else {
            match view_mode {
                ViewMode::Cards => render_cards_view(self, &theme, stretch, cx),
                ViewMode::Table => render_table_view(self, &theme, window, stretch, cx),
            }
        };
        if self.card_thumbs.has_pending_dropped_images() {
            window.request_animation_frame();
        }
        if !in_special_results {
            self.keep_place(view_mode, cx);
        }
        self.apply_pending_reveal_scroll(in_special_results, view_mode, window, cx);

        #[cfg(not(target_arch = "wasm32"))]
        {
            thread_local! {
                static LAST_LIST_FRAME: std::cell::Cell<Option<std::time::Instant>> =
                    const { std::cell::Cell::new(None) };
            }
            let now = std::time::Instant::now();
            let render_ms = render_started.elapsed().as_secs_f64() * 1000.0;
            let frame_dt_ms = LAST_LIST_FRAME
                .with(|cell| cell.replace(Some(now)))
                .map(|prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let scrolling = self.card_thumbs.is_scrolling();
            if render_ms >= 24.0 {
                log::warn!(
                    "[zinc::scroll] list mode={view_mode:?} render_ms={render_ms:.1} frame_dt_ms={frame_dt_ms:.1} scrolling={scrolling} rows={}",
                    self.card_rows.len()
                );
            }
        }

        let mut root = glass_panel(&theme)
            .id("items-pane-root")
            .role(Role::Region)
            .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ListItemListAria))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            .on_mouse_move(cx.listener(Self::on_col_resize_move))
            .on_mouse_move(cx.listener(|this, ev, _w, cx| this.on_scrollbar_move(ev, cx)))
            .on_mouse_move(cx.listener(|this, ev, _w, cx| this.on_table_hscroll_move(ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_col_resize_end))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_scrollbar_drag(cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_table_hscroll_drag(cx)),
            )
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_col_resize_end))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_scrollbar_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_table_hscroll_drag(cx)),
            )
            .child(toolbar);

        if let Some(search_bar) = search_filter_bar {
            root = root.child(search_bar);
        }

        if let Some(tag_bar) = tag_filter_bar {
            root = root.child(tag_bar);
        }

        if let Some(bar) = sort_bar {
            root = root.child(bar);
        }

        if let Some(banner) = duplicates_banner {
            root = root.child(banner);
        }

        let list_role = if view_mode == ViewMode::Table {
            Role::Table
        } else {
            Role::List
        };
        let taken = crate::customise::open_place(self, &theme, window, cx).map_or(0., |place| place.taken_from_list);
        let list_area = div()
            .when(taken > 0., |d| if theme.dir == zn_ui_theme::Dir::Rtl { d.pl(px(taken)) } else { d.pr(px(taken)) })
            .id("items-list-container")
            .role(list_role)
            .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ListItemsAria))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded_b(px(theme.radius_panel_inner()))
            .overflow_hidden()
            .key_context("ItemsPane")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                }),
            )
            .child(body);

        // Files dragged in from the desktop go into the selected collection, or the library
        // root for any other view. The overlay shows the highlight above the list rows. The rows of
        // an expanded paper take the files first (`file_drop`), and then only they are highlighted.
        #[cfg(not(target_arch = "wasm32"))]
        let list_area = {
            let drop_bg = zn_ui_theme::with_alpha(theme.primary, 0.10);
            let drop_border = theme.primary;
            let (paper_move, paper_style) = (self.file_drop_paper.clone(), self.file_drop_paper.clone());
            if !cx.has_active_drag() {
                paper_move.borrow_mut().take();
                self.file_drop_count.set(0);
            }
            let label = Some(self.file_drop_count.get()).filter(|count| *count > 0).map(|count| {
                let st = self.state.read(cx);
                match self.file_drop_paper.borrow().as_deref() {
                    Some(key) => {
                        let title = st.items.iter().find(|item| item.key == key).map_or("", |item| item.title.as_str());
                        st.attach_files_label(title, count)
                    }
                    None => st.add_files_label(count),
                }
            });
            let count_move = Rc::clone(&self.file_drop_count);
            list_area
                .relative()
                // This runs before the rows note which paper is under the pointer.
                .on_drag_move::<ExternalPaths>(move |ev, _, cx| {
                    paper_move.borrow_mut().take();
                    let over = ev.bounds.contains(&ev.event.position);
                    count_move.set(if over { ev.drag(cx).paths().len() } else { 0 });
                })
                .on_drop::<ExternalPaths>(cx.listener(
                    |this, paths: &ExternalPaths, _window, cx| {
                        let files = paths.paths().to_vec();
                        this.state.update(cx, |st, cx| {
                            let collection = match &st.view {
                                LibraryView::Collection(key) => Some(key.clone()),
                                _ => None,
                            };
                            st.add_dropped_files(files, collection, cx);
                        });
                    },
                ))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_b(px(theme.radius_panel_inner()))
                        .drag_over::<ExternalPaths>(move |style, _paths, _window, _cx| {
                            if paper_style.borrow().is_some() {
                                return style;
                            }
                            style.bg(drop_bg).border_2().border_color(drop_border)
                        }),
                )
                .children(label.map(|text| zn_ui_theme::file_drop_label(text, &theme)))
        };

        root.child(list_area)
    }
}

impl Render for ItemsPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn open_semantic_hit_pdf(
    st: &mut AppState,
    item_key: &str,
    matched_att_key: Option<&str>,
    hit_title: &str,
    page_idx: usize,
    query: &str,
    cx: &mut Context<AppState>,
) {
    let q_opt = (!query.trim().is_empty()).then(|| query.trim().to_owned());
    st.pending_reader_jump = Some((item_key.to_owned(), page_idx, q_opt));

    if let Some(att_key) = matched_att_key.filter(|k| !k.is_empty()) {
        st.open_attachment_tab(att_key, hit_title, item_key, cx);
        return;
    }

    if let Some(att_key) = st.main_file_of(item_key) {
        st.open_attachment_tab(&att_key, hit_title, item_key, cx);
        return;
    }

    if let Some(att_key) = st.selected_detail.as_ref().and_then(|d| {
        d.children
            .iter()
            .find(|c| c.item_type == "attachment")
            .map(|c| c.key.clone())
    }) {
        st.open_attachment_tab(&att_key, hit_title, item_key, cx);
        return;
    }

    st.run_menu_action(MenuAction::OpenItemPrimary(item_key.to_owned()), cx);
}

fn semantic_match_badge(
    has_lexical: bool,
    has_semantic: bool,
) -> (&'static str, gpui::SharedString, bool) {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match (has_lexical, has_semantic) {
        (true, true) => ("sparkles", tr(MsgId::ListSemanticKeywordHybrid), true),
        (false, true) => ("sparkles", tr(MsgId::ListCompactSemantic), true),
        _ => ("search", tr(MsgId::ListSemanticKeyword), false),
    }
}

/// Quiet Paper Semantic & Hybrid search results view (`QuickSearchMode::Semantic`).
pub fn render_semantic_hits_view(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let st = state.read(cx);
    let hits = &st.hybrid_search_hits;
    let query = st.filter_query.trim().to_owned();
    let has_query = !query.is_empty();
    let indexing = st.semantic.indexing;
    let indexed_items = st.semantic.indexed_items;
    let total_items = st.semantic.total_items;

    let match_bg = mix_hsla(theme.amber, 0.34, theme.card);
    let hover_bg = theme.glass.row_hover;
    let selected_bg = theme.glass.row_selected;
    let open_pdf_bg = mix_hsla(theme.orange, 0.11, theme.card);
    let open_pdf_border = mix_hsla(theme.orange, 0.32, theme.card);
    let open_pdf_fg = theme.open_pill_fg;
    let open_pdf_hover = mix_hsla(theme.orange, 0.18, theme.card);
    let bar_track_bg = with_alpha(theme.foreground, 0.12);

    let mut scroll = div()
        .id("semantic-results-list")
        .debug_selector(|| "semantic-results-list".into())
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .pb(px(8.));

    if hits.is_empty() {
        let (empty_icon, empty_msg) = if indexing {
            (
                "rotate-cw",
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ListSemanticBuildingIndex,
                    &[
                        ("done", zn_i18n::Arg::Int(indexed_items as i64)),
                        ("total", zn_i18n::Arg::Int(total_items as i64)),
                    ],
                ),
            )
        } else if !has_query {
            (
                "sparkles",
                zn_ui_theme::tr(zn_i18n::MsgId::ListSemanticPrompt),
            )
        } else if !st.semantic.enabled {
            (
                "alert-circle",
                zn_ui_theme::tr(zn_i18n::MsgId::ListSemanticDisabled),
            )
        } else {
            ("search", zn_ui_theme::tr(zn_i18n::MsgId::ListSemanticNoMatches))
        };
        scroll = scroll.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .w_full()
                .gap(px(8.))
                .p(px(28.))
                .child(icon(empty_icon, 18., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(empty_msg),
                ),
        );
    } else {
        for (idx, hit) in hits.iter().enumerate() {
            let selected = st.is_selected(&hit.key);
            let title_str = if hit.title.trim().is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
            } else {
                hit.title.clone()
            };

            let rel = if hit.relevance.is_finite() {
                hit.relevance.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let rel_pct = (rel * 100.0).round() as u32;
            let (badge_icon, badge_label, badge_accent) =
                semantic_match_badge(hit.lexical_rank.is_some(), hit.semantic_score.is_some());

            let page_hint = hit.matched_page.map(|p| {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageAbbr,
                    &[("page", zn_i18n::Arg::Int(p as i64))],
                )
                .to_string()
            });
            let page_idx = hit
                .matched_page
                .map(|p| p.saturating_sub(1) as usize)
                .unwrap_or(0);

            let has_snippet = !hit.snippet.trim().is_empty();
            let snippet_block = if has_snippet {
                let (raw_plain, raw_mark_ranges) = crate::fulltext::parse_snippet(&hit.snippet);
                let (truncated_plain, mark_ranges) =
                    crate::fulltext::truncate_snippet_preserving_ranges(
                        &raw_plain,
                        raw_mark_ranges,
                        420,
                    );
                let query_ranges =
                    crate::fulltext::find_query_highlight_ranges(&truncated_plain, &query);
                let mut combined_ranges = mark_ranges;
                combined_ranges.extend(query_ranges);
                let merged_ranges = crate::fulltext::merge_ranges(combined_ranges);
                let (plain, shifted_ranges, snippet_rtl) =
                    crate::fulltext::isolate_styled_snippet(truncated_plain, merged_ranges);
                let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = shifted_ranges
                    .into_iter()
                    .map(|r| {
                        (
                            r,
                            HighlightStyle {
                                background_color: Some(match_bg),
                                font_weight: Some(FontWeight::SEMIBOLD),
                                ..Default::default()
                            },
                        )
                    })
                    .collect();
                Some((plain, highlights, snippet_rtl))
            } else {
                None
            };

            let mut meta = hit.creators_summary.clone();
            if let Some(y) = hit.year {
                if !meta.is_empty() {
                    meta.push(' ');
                }
                meta.push_str(&format!("({y})"));
            }

            let state_click = state.clone();
            let key_click = hit.key.clone();
            let att_key_click = hit.matched_attachment_key.clone();
            let hit_title_click = title_str.clone();
            let query_click = query.clone();

            let state_pdf = state.clone();
            let key_pdf = hit.key.clone();
            let att_key_pdf = hit.matched_attachment_key.clone();
            let hit_title_pdf = title_str.clone();
            let query_pdf = query.clone();

            let title_rtl = is_rtl(&title_str);
            let title_display = auto_bidi(&title_str);

            // Header row: title + relevance bar + % + Open PDF
            let relevance_meter = div()
                .flex()
                .flex_none()
                .h(px(22.))
                .items_center()
                .gap(px(6.))
                .rounded_full()
                .bg(with_alpha(theme.muted, 0.7))
                .px(px(8.))
                .child(
                    div()
                        .w(px(54.))
                        .h(px(5.))
                        .rounded_full()
                        .bg(bar_track_bg)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px(54. * rel))
                                .rounded_full()
                                .bg(theme.primary),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(format!("{rel_pct}%")),
                );

            let open_pdf_btn = div()
                .id(("sem-open-pdf", idx))
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(open_pdf_border)
                .bg(open_pdf_bg)
                .px(px(9.))
                .cursor_pointer()
                .hover(move |s| s.bg(open_pdf_hover))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_pdf.update(cx, |st, cx| {
                        st.select_item(key_pdf.clone(), idx, false, false, cx);
                        open_semantic_hit_pdf(
                            st,
                            &key_pdf,
                            att_key_pdf.as_deref(),
                            &hit_title_pdf,
                            page_idx,
                            &query_pdf,
                            cx,
                        );
                    });
                })
                .child(icon("file-text", 13., open_pdf_fg))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(open_pdf_fg)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuOpenPdf)),
                );

            let header_row = div()
                .flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.font_title.clone())
                        .text_size(px(15.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .when(title_rtl, |d| d.text_right())
                        .child(title_display),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .child(relevance_meter)
                        .child(open_pdf_btn),
                );

            // Meta + match-source badge + exact page pill
            let mut meta_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .mt(px(2.));

            if !meta.is_empty() {
                let meta_rtl = is_rtl(&meta);
                let meta_display = auto_bidi(&meta);
                meta_row = meta_row.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .when(meta_rtl, |d| d.text_right())
                        .child(meta_display),
                );
            }

            meta_row = meta_row.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(18.))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(if badge_accent {
                        with_alpha(theme.primary, 0.24)
                    } else {
                        theme.border
                    })
                    .bg(if badge_accent {
                        theme.primary_soft
                    } else {
                        theme.muted
                    })
                    .px(px(7.))
                    .child(icon(
                        badge_icon,
                        11.,
                        if badge_accent {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if badge_accent {
                                theme.primary_deep
                            } else {
                                theme.muted_foreground
                            })
                            .whitespace_nowrap()
                            .child(badge_label),
                    ),
            );

            if let Some(page_lbl) = page_hint {
                meta_row = meta_row.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(18.))
                        .items_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.10))
                        .px(px(7.))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(page_lbl),
                        ),
                );
            }

            let mut card = div()
                .id(("sem-hit", idx))
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .gap(px(4.))
                .rounded(px(theme.radius_lg))
                .px(px(14.))
                .py(px(10.))
                .cursor_pointer()
                .bg(if selected {
                    selected_bg
                } else {
                    theme.card_surface_bg()
                })
                .border_1()
                .border_color(theme.card_surface_border(selected))
                .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let mods = ev.modifiers();
                    let ctrl = mods.control || mods.platform;
                    state_click.update(cx, |st, cx| {
                        st.select_item(key_click.clone(), idx, false, ctrl, cx);
                        if ev.click_count() >= 2 && !ctrl {
                            open_semantic_hit_pdf(
                                st,
                                &key_click,
                                att_key_click.as_deref(),
                                &hit_title_click,
                                page_idx,
                                &query_click,
                                cx,
                            );
                        }
                    });
                })
                .child(header_row)
                .child(meta_row);

            if let Some((plain, highlights, snippet_rtl)) = snippet_block {
                card = card.child(
                    div()
                        .mt(px(3.))
                        .rounded(px(theme.radius_md))
                        .bg(with_alpha(theme.muted, 0.35))
                        .px(px(10.))
                        .py(px(7.))
                        .text_size(px(12.5 * theme.scale))
                        .line_height(px(18.5 * theme.scale))
                        .text_color(theme.foreground)
                        .when(snippet_rtl, |d| d.text_right())
                        .child(StyledText::new(plain).with_highlights(highlights)),
                );
            }

            scroll = scroll.child(div().w_full().px(px(10.)).py(px(2.)).child(card));
        }
    }

    let hit_count = hits.len() as i64;
    let footer = div()
        .flex()
        .flex_none()
        .h(px(30.))
        .w_full()
        .items_center()
        .justify_between()
        .border_t_1()
        .border_color(theme.border)
        .bg(with_alpha(theme.muted, 0.50))
        .px(px(14.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(icon("sparkles", 11.5, theme.primary))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child({
                            let formatted = format_number(hit_count);
                            zn_ui_theme::tp(
                                zn_i18n::MsgId::ListSemanticResultCount,
                                hit_count as i64,
                                &[("formatted", zn_i18n::Arg::Ltr(&formatted))],
                            )
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ListDoubleClickOpenPdf)),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(scroll)
        .child(footer)
        .into_any_element()
}

/// Left / Right: close or open the attachments and notes under the primary item.
fn set_primary_item_open(st: &mut AppState, open: bool, cx: &mut Context<AppState>) {
    let Some(key) = st.primary_selected.clone() else {
        return;
    };
    let has_children = st
        .items
        .iter()
        .any(|i| i.key == key && i.attachment_count + i.note_count > 0);
    if has_children && st.expanded_items.contains(&key) != open {
        st.toggle_item_children(&key, cx);
    }
}

/// `+` and `-`: open every listed item that has attachments or notes, or close every item.
fn set_all_items_open(st: &mut AppState, open: bool, cx: &mut Context<AppState>) {
    st.set_all_items_expanded(open, cx);
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ListNavEntry {
    Item {
        item_index: usize,
        key: String,
    },
    Child {
        parent_index: usize,
        parent_key: String,
        child_key: String,
        child_type: String,
    },
}

/// Flattened visible items and child rows of expanded items, in visual order.
fn visible_nav_entries(st: &AppState) -> Vec<ListNavEntry> {
    let order = visible_item_indices(st);
    let mut out = Vec::with_capacity(order.len());
    for item_index in order {
        let Some(item) = st.items.get(item_index) else {
            continue;
        };
        let key = item.key.clone();
        out.push(ListNavEntry::Item {
            item_index,
            key: key.clone(),
        });
        if (item.attachment_count + item.note_count) > 0 && st.expanded_items.contains(&key) {
            if let Some(children) = st.item_children.get(&key) {
                for child in in_order(children, st.child_order) {
                    out.push(ListNavEntry::Child {
                        parent_index: item_index,
                        parent_key: key.clone(),
                        child_key: child.key.clone(),
                        child_type: child.item_type.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Shared helper for selecting a child attachment or note row (mouse click or keyboard).
pub(crate) fn select_child_in_state(
    st: &mut AppState,
    parent_index: usize,
    parent_key: &str,
    child_key: &str,
    child_type: &str,
    open_right_for_note: bool,
    cx: &mut Context<AppState>,
) {
    st.select_item(parent_key.to_owned(), parent_index, false, false, cx);
    if child_type == "note" {
        if open_right_for_note {
            st.right_open = true;
        }
        st.set_itempane_section_collapsed("notes", false);
        st.editing_note_key = Some(child_key.to_owned());
        st.pending_section_jump = Some((parent_key.to_owned(), "notes".into()));
    } else {
        st.editing_note_key = None;
        if st.right_open {
            st.pending_section_jump = Some((parent_key.to_owned(), "attachments".into()));
            st.pending_attachment_jump = Some(child_key.to_owned());
        }
    }
    cx.notify();
}

/// Select an attachment or a note below an item and open its menu.
pub(crate) fn open_child_menu(
    st: &mut AppState,
    parent_index: usize,
    parent_key: &str,
    child: &zn_ui_state::ChildSummary,
    position: Point<Pixels>,
    cx: &mut Context<AppState>,
) {
    select_child_in_state(st, parent_index, parent_key, &child.key, &child.item_type, false, cx);
    let trash = MenuAction::Extra(zn_ui_state::backend::menus_extra::ExtraAction::TrashChild(child.key.clone()));
    let menu = st.child_menu(parent_key, &crate::groups::child_label(child), child, trash);
    st.open_popup_menu(position, CHILD_MENU_W, menu, cx);
}

/// A menu opened with the keyboard starts at its first entry.
fn highlight_first_entry(st: &mut AppState) {
    if let Some(open) = st.open_menu.as_mut() {
        open.highlight =
            open.items.iter().position(|it| matches!(it, PopupMenuItem::Action { disabled: false, .. }));
    }
}

fn visible_item_indices(st: &AppState) -> Vec<usize> {
    if st.group_by == GroupBy::None {
        return (0..st.items.len()).collect();
    }
    let groups = compute_groups(st);
    let mut out = Vec::with_capacity(st.items.len());
    for g in groups {
        if !st.collapsed_groups.contains(&g.key) {
            out.extend(g.item_indices);
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tree_key_tests {
    use gpui::{
        AppContext as _, Focusable as _, IntoElement, KeyDownEvent, Keystroke, TestAppContext,
        point, px, size,
    };
    use zn_ui_state::{AppState, GroupBy, ViewMode};

    use super::{ItemsPaneView, set_all_items_open, set_primary_item_open};

    #[gpui::test]
    fn arrow_and_plus_minus_keys_open_and_close_items_with_children(cx: &mut TestAppContext) {
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut st = AppState::open(None, true).expect("demo state");
                st.reload_items_sync();
                st
            })
        });
        state.update(cx, |st, cx| {
            let with_children: Vec<String> = st
                .items
                .iter()
                .filter(|i| i.attachment_count + i.note_count > 0)
                .map(|i| i.key.clone())
                .collect();
            let parent = with_children.first().expect("demo item with children").clone();
            st.primary_selected = Some(parent.clone());

            // Right opens, and a second Right leaves it open.
            set_primary_item_open(st, true, cx);
            set_primary_item_open(st, true, cx);
            assert!(st.expanded_items.contains(&parent));
            assert!(st.item_children.get(&parent).is_some_and(|c| !c.is_empty()));
            set_primary_item_open(st, false, cx);
            assert!(!st.expanded_items.contains(&parent));

            set_all_items_open(st, true, cx);
            assert_eq!(st.expanded_items.len(), with_children.len());
            set_all_items_open(st, false, cx);
            assert!(st.expanded_items.is_empty());
        });
    }

    #[gpui::test]
    fn keyboard_navigates_and_selects_child_rows_and_opens_item_menu(cx: &mut TestAppContext) {
        let mut app = AppState::open(None, true).expect("demo state");
        app.reload_items_sync();
        app.group_by = GroupBy::None;
        app.view_mode = ViewMode::Cards;
        let parent_idx = app
            .items
            .iter()
            .position(|i| i.attachment_count + i.note_count > 0)
            .expect("demo item with children");
        let parent_key = app.items[parent_idx].key.clone();
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        state.update(cx, |st, cx| {
            st.select_item(parent_key.clone(), parent_idx, false, false, cx);
        });

        let list_state = state.clone();
        let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));

        let draw = |vcx: &mut gpui::VisualTestContext| {
            let v = list.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), move |_, _| {
                v.into_element()
            });
        };
        let press_down = |vcx: &mut gpui::VisualTestContext, key: &'static str| {
            let ks = Keystroke::parse(key).unwrap();
            vcx.simulate_event(KeyDownEvent {
                keystroke: ks,
                is_held: false,
                prefer_character_input: false,
            });
            vcx.run_until_parked();
        };

        draw(vcx);
        vcx.update(|window, cx| {
            let fh = list.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        draw(vcx);

        // First Right opens the parent; second Right moves selection to its first child.
        press_down(vcx, "right");
        assert!(vcx.read(|cx| state.read(cx).expanded_items.contains(&parent_key)));
        assert_eq!(vcx.read(|cx| list.read(cx).selected_child_key()), None);

        let first_child_key = vcx.read(|cx| {
            state
                .read(cx)
                .item_children
                .get(&parent_key)
                .and_then(|kids| kids.first())
                .map(|c| c.key.clone())
                .expect("parent has child")
        });

        press_down(vcx, "right");
        assert_eq!(
            vcx.read(|cx| list.read(cx).selected_child_key()),
            Some(first_child_key.clone())
        );

        // Left on a child row returns to the parent without closing it; a second Left closes it.
        press_down(vcx, "left");
        assert_eq!(vcx.read(|cx| list.read(cx).selected_child_key()), None);
        assert!(vcx.read(|cx| state.read(cx).expanded_items.contains(&parent_key)));

        // Down from an open parent steps into its first child row.
        press_down(vcx, "down");
        assert_eq!(
            vcx.read(|cx| list.read(cx).selected_child_key()),
            Some(first_child_key)
        );

        // Closing all items with `-` while a child is selected keeps the parent selected.
        press_down(vcx, "-");
        assert_eq!(vcx.read(|cx| list.read(cx).selected_child_key()), None);
        assert_eq!(
            vcx.read(|cx| state.read(cx).primary_selected.clone()),
            Some(parent_key)
        );
        assert!(vcx.read(|cx| state.read(cx).expanded_items.is_empty()));

        // Shift+F10 opens the item context menu with the first entry highlighted.
        press_down(vcx, "shift-f10");
        assert!(vcx.read(|cx| {
            state
                .read(cx)
                .open_menu
                .as_ref()
                .is_some_and(|m| !m.items.is_empty() && m.highlight.is_some())
        }));
    }

    #[gpui::test]
    fn shift_moves_one_end_of_the_selection(cx: &mut TestAppContext) {
        let mut app = AppState::open(None, true).expect("demo state");
        app.reload_items_sync();
        app.group_by = GroupBy::None;
        app.view_mode = ViewMode::Table;
        let keys: Vec<String> = app.items.iter().map(|i| i.key.clone()).collect();
        assert!(keys.len() >= 5);
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        state.update(cx, |st, cx| st.select_item(keys[2].clone(), 2, false, false, cx));

        let list_state = state.clone();
        let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
        vcx.update(|window, cx| {
            let fh = list.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        vcx.run_until_parked();
        // Down twice, back up past the start, then down again and to the last item.
        for (key, from, to) in [
            ("shift-down", 2, 3),
            ("shift-down", 2, 4),
            ("shift-up", 2, 3),
            ("shift-up", 2, 2),
            ("shift-up", 1, 2),
            ("shift-up", 0, 2),
            ("shift-down", 1, 2),
            ("shift-end", 2, keys.len() - 1),
        ] {
            vcx.simulate_keystrokes(key);
            assert_eq!(vcx.read(|cx| state.read(cx).selected_keys.clone()), keys[from..=to], "{key}");
        }

        // The same for clicks with Shift. Without it, the next range starts at the new item.
        for (index, shift, from, to) in [(1, true, 1, 2), (4, true, 2, 4), (0, false, 0, 0), (1, true, 0, 1)] {
            state.update(vcx, |st, cx| st.select_item(keys[index].clone(), index, shift, false, cx));
            assert_eq!(vcx.read(|cx| state.read(cx).selected_keys.clone()), keys[from..=to]);
        }

        // Escape keeps the last item, and the next range starts there.
        state.update(vcx, |st, cx| st.select_item(keys[1].clone(), 1, false, false, cx));
        for (key, from, to) in [("shift-down", 1, 2), ("shift-down", 1, 3), ("escape", 3, 3), ("shift-down", 3, 4)] {
            vcx.simulate_keystrokes(key);
            assert_eq!(vcx.read(|cx| state.read(cx).selected_keys.clone()), keys[from..=to], "{key}");
        }

        // When the list is sorted again, the range still starts at the same item.
        state.update(vcx, |st, cx| {
            st.select_item(keys[1].clone(), 1, false, false, cx);
            st.items.reverse();
            let last = keys.len() - 1;
            st.select_item(keys[0].clone(), last, true, false, cx);
            assert_eq!(st.selected_keys, [keys[1].clone(), keys[0].clone()]);
        });

        // With nothing selected, the arrows continue from the row moved to last.
        state.update(vcx, |st, cx| {
            st.items.reverse();
            st.select_item(keys[0].clone(), 0, false, false, cx);
            st.select_item(keys[3].clone(), 3, true, false, cx);
            st.selected_keys.clear();
            st.primary_selected = None;
        });
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.read(|cx| state.read(cx).selected_keys.clone()), keys[4..=4]);
    }
}

#[cfg(test)]
mod inertia_tests {
    use gpui::{ScrollSource, TouchPhase};
    use zn_ui_theme::{ScrollEdges, ScrollInertiaEngine, clamp_scroll_step};

    /// Simulates a virtualised list (`offset_y` in `[-max_y, 0.0]`) driven by `ScrollInertiaEngine`.
    struct VirtualListSim {
        offset_y: f32,
        max_y: f32,
        engine: ScrollInertiaEngine,
    }

    impl VirtualListSim {
        fn new(offset_y: f32, max_y: f32) -> Self {
            Self {
                offset_y,
                max_y,
                engine: ScrollInertiaEngine::new(),
            }
        }

        fn edges(&self) -> ScrollEdges {
            ScrollEdges::from_offset(self.offset_y, self.max_y)
        }

        fn wheel(&mut self, dy: f32, phase: TouchPhase, source: ScrollSource, now: f32) {
            self.engine.on_capture_wheel(phase, source);
            let edges = self.edges();
            if !((dy > 0.0 && edges.top) || (dy < 0.0 && edges.bottom)) {
                let clamped = clamp_scroll_step(self.offset_y, self.max_y, dy);
                self.offset_y = clamped.next_y;
            }
            self.engine
                .record_wheel(dy, 0.0, phase, source, now, edges);
        }

        fn frame(&mut self, now: f32) -> f32 {
            let Some(step) = self.engine.advance(now) else {
                return 0.0;
            };
            let clamped = clamp_scroll_step(self.offset_y, self.max_y, step.dy);
            self.offset_y = clamped.next_y;
            if clamped.hit_boundary {
                self.engine.cancel();
            }
            clamped.applied_dy
        }
    }

    #[test]
    fn list_velocity_tracking_and_coasting_continues_after_finger_lift() {
        let mut sim = VirtualListSim::new(-500.0, 5000.0);
        let mut t = 0.0_f32;
        for _ in 0..8 {
            sim.wheel(-20.0, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        let offset_at_lift = sim.offset_y;
        assert!(sim.engine.is_armed());
        assert!((sim.engine.velocity() + 1250.0).abs() < 60.0);

        let mut coast_frames = 0usize;
        for _ in 0..300 {
            t += 0.016;
            let dy = sim.frame(t);
            if dy.abs() > 0.01 {
                assert!(dy < 0.0, "downward flick must coast downward");
                coast_frames += 1;
            }
            if !sim.engine.needs_animation_frame() {
                break;
            }
        }
        assert!(coast_frames >= 30, "expected smooth coast, got {coast_frames} frames");
        let coasted = offset_at_lift - sim.offset_y;
        assert!(
            coasted > 450.0 && coasted < 650.0,
            "expected ~560 px coast at 1250 px/s, got {coasted}"
        );
    }

    #[test]
    fn list_coasting_cancels_immediately_on_click_touch_and_reverse() {
        let mut sim = VirtualListSim::new(-1000.0, 5000.0);
        let mut t = 0.0_f32;
        for _ in 0..6 {
            sim.wheel(-24.0, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        t += 0.064;
        assert!(sim.frame(t) < 0.0);
        assert!(sim.engine.is_coasting());

        // Click / scrollbar drag cancels immediately.
        assert!(sim.engine.cancel());
        let stopped_at = sim.offset_y;
        assert_eq!(sim.frame(t + 0.016), 0.0);
        assert_eq!(sim.offset_y, stopped_at);

        // Restart downward coast, then reverse upward.
        t += 0.2;
        for _ in 0..6 {
            sim.wheel(-24.0, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        t += 0.064;
        assert!(sim.frame(t) < 0.0);
        assert!(sim.engine.is_coasting());

        // Reverse wheel cancels downward coast and coasts upward instead.
        for _ in 0..6 {
            t += 0.016;
            sim.wheel(20.0, TouchPhase::Moved, ScrollSource::Pointer, t);
        }
        t += 0.064;
        let up_dy = sim.frame(t);
        assert!(up_dy > 0.0, "expected upward coast after reversal, got {up_dy}");

        // Touch contact cancels active coast immediately.
        sim.wheel(0.0, TouchPhase::Started, ScrollSource::Touch, t + 0.016);
        assert!(!sim.engine.is_coasting());
        assert_eq!(sim.frame(t + 0.032), 0.0);
    }

    #[test]
    fn list_coasting_clamps_cleanly_at_top_and_bottom_bounds() {
        // Near bottom: 60 px remaining, fast downward flick must clamp at -max_y and stop.
        let mut bottom = VirtualListSim::new(-940.0, 1000.0);
        let mut t = 0.0_f32;
        for _ in 0..4 {
            bottom.wheel(-10.0, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        assert!(bottom.offset_y > -1000.0);
        for _ in 0..60 {
            t += 0.016;
            bottom.frame(t);
            assert!(
                bottom.offset_y >= -1000.0 && bottom.offset_y <= 0.0,
                "offset escaped bounds: {}",
                bottom.offset_y
            );
            if !bottom.engine.needs_animation_frame() {
                break;
            }
        }
        assert!((bottom.offset_y + 1000.0).abs() < 0.01);
        assert!(!bottom.engine.is_coasting());

        // Near top: 60 px remaining, fast upward flick must clamp at 0.0 and stop.
        let mut top = VirtualListSim::new(-60.0, 1000.0);
        let mut t = 0.0_f32;
        for _ in 0..4 {
            top.wheel(10.0, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        assert!(top.offset_y < 0.0);
        for _ in 0..60 {
            t += 0.016;
            top.frame(t);
            assert!(
                top.offset_y >= -1000.0 && top.offset_y <= 0.0,
                "offset escaped bounds: {}",
                top.offset_y
            );
            if !top.engine.needs_animation_frame() {
                break;
            }
        }
        assert!(top.offset_y.abs() < 0.01);
        assert!(!top.engine.is_coasting());
    }

    #[test]
    fn list_inertia_does_not_interfere_with_native_phased_or_browser_momentum() {
        // Desktop Wayland / macOS / Windows native phased stream.
        let mut desktop = VirtualListSim::new(-500.0, 5000.0);
        desktop.wheel(-20.0, TouchPhase::Started, ScrollSource::Pointer, 0.0);
        for i in 1..=6 {
            desktop.wheel(-24.0, TouchPhase::Moved, ScrollSource::Pointer, i as f32 * 0.016);
        }
        desktop.wheel(0.0, TouchPhase::Ended, ScrollSource::Pointer, 0.112);
        let after_lift = desktop.offset_y;
        assert_eq!(desktop.frame(0.2), 0.0);
        assert_eq!(desktop.offset_y, after_lift);

        // macOS/Windows browser native decelerating wheel tail.
        let mut mac_browser = VirtualListSim::new(-500.0, 5000.0);
        let mut t = 0.0_f32;
        for dy in [-18.0, -30.0, -34.0, -32.0] {
            mac_browser.wheel(dy, TouchPhase::Moved, ScrollSource::Pointer, t);
            t += 0.016;
        }
        let mut dy = -27.0_f32;
        for _ in 0..16 {
            mac_browser.wheel(dy, TouchPhase::Moved, ScrollSource::Pointer, t);
            assert_eq!(mac_browser.frame(t), 0.0);
            t += 0.016;
            dy *= 0.85;
        }
        let after_tail = mac_browser.offset_y;
        assert_eq!(mac_browser.frame(t + 0.1), 0.0);
        assert_eq!(mac_browser.offset_y, after_tail);
    }
}
