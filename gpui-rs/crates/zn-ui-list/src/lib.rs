mod cards;
mod drag;
mod fulltext;
mod groups;
mod menus;
mod table;
mod toolbar;

use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, ScrollStrategy, Styled,
    Subscription, UniformListScrollHandle, Window, div, px,
};
use zn_ui_state::{AppState, GroupBy, LibraryView, QuickSearchMode, ToastKind, ViewMode};
use zn_ui_theme::{
    TextInputEvent, ThemeTokens, ZnTextInput, card_surface, hot_call,
};

use crate::cards::{DEFAULT_CARDS_LIMIT, render_cards_view};
use crate::fulltext::render_fulltext_view;
use crate::groups::{compute_groups, webpage_of};
use crate::table::{TableCol, TableRow, render_table_view};
use crate::toolbar::{render_duplicates_banner, render_sort_bar, render_toolbar};

const PAGE_STEP: usize = 15;

/// Center library pane: toolbar (quick search, List/Classic toggle, Tools, Add),
/// Group/Sort bar, optional Duplicates banner, and scrollable Cards, Virtualised
/// Classic Table, or Full-text search results with full keyboard navigation.
pub struct ItemsPaneView {
    pub(crate) state: Entity<AppState>,
    search_input: Entity<ZnTextInput>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) table_scroll_handle: UniformListScrollHandle,
    pub(crate) table_rows: Vec<TableRow>,
    pub(crate) table_cols: Vec<TableCol>,
    pub(crate) cards_limit: usize,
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
        let table_scroll_handle = UniformListScrollHandle::new();

        let (initial_query, initial_is_ft, initial_view, initial_group) = {
            let st = state.read(cx);
            (
                st.filter_query.clone(),
                st.qmode == QuickSearchMode::Fulltext,
                st.view.clone(),
                st.group_by,
            )
        };
        let initial_placeholder = if initial_is_ft {
            "Search full text…"
        } else {
            "Search titles, authors, year…"
        };

        let search_input = cx.new(|cx| {
            ZnTextInput::new(initial_placeholder, cx)
                .with_value(initial_query.clone())
                .with_transparent_bg()
                .with_font_size(13.0)
        });

        let state_for_input = state.clone();
        let sub_input = cx.subscribe(
            &search_input,
            move |_this, input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(q) => {
                    let q = q.clone();
                    state_for_input.update(cx, |st, cx| {
                        st.set_filter_query(q, cx);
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
                TextInputEvent::Submit(_) => {}
            },
        );

        let input_for_state = search_input.clone();
        let mut last_is_ft = initial_is_ft;
        let mut last_view = initial_view;
        let mut last_query = initial_query;
        let mut last_group = initial_group;

        let sub_state = cx.observe(&state, move |this, st_entity, cx| {
            let (query, is_ft, view, group) = {
                let st = st_entity.read(cx);
                (
                    st.filter_query.clone(),
                    st.qmode == QuickSearchMode::Fulltext,
                    st.view.clone(),
                    st.group_by,
                )
            };
            let placeholder_changed = is_ft != last_is_ft;
            last_is_ft = is_ft;

            if view != last_view || query != last_query || group != last_group {
                this.cards_limit = DEFAULT_CARDS_LIMIT;
                last_view = view;
                last_query = query.clone();
                last_group = group;
            }

            input_for_state.update(cx, |inp, cx| {
                if placeholder_changed {
                    inp.set_placeholder(
                        if is_ft {
                            "Search full text…"
                        } else {
                            "Search titles, authors, year…"
                        },
                        cx,
                    );
                }
                if inp.text() != query {
                    inp.set_text(query, cx);
                }
            });
            cx.notify();
        });

        Self {
            state,
            search_input,
            focus_handle,
            table_scroll_handle,
            table_rows: Vec::new(),
            table_cols: Vec::new(),
            cards_limit: DEFAULT_CARDS_LIMIT,
            _subscriptions: vec![sub_input, sub_state],
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let app: &App = cx;
        if self.search_input.read(app).focus_handle(app).is_focused(window) {
            return;
        }
        if self.state.read(cx).open_dialog.is_some() {
            return;
        }

        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;

        // Ctrl+A / Cmd+A: Select all items
        if ctrl && !mods.shift && !mods.alt && key.eq_ignore_ascii_case("a") {
            cx.stop_propagation();
            self.state.update(cx, |st, cx| {
                if st.items.is_empty() {
                    return;
                }
                st.selected_keys = st.items.iter().map(|i| i.key.clone()).collect();
                if st.primary_selected.is_none() {
                    st.primary_selected = st.selected_keys.first().cloned();
                    st.load_selected_detail_sync();
                }
                cx.notify();
            });
            return;
        }

        // Ctrl+Shift+C / Cmd+Shift+C: Quick Copy bibliography
        if ctrl && mods.shift && !mods.alt && key.eq_ignore_ascii_case("c") {
            cx.stop_propagation();
            self.quick_copy_selected(true, cx);
            return;
        }

        // Ctrl+Shift+A / Cmd+Shift+A: Quick Copy in-text citation
        if ctrl && mods.shift && !mods.alt && key.eq_ignore_ascii_case("a") {
            cx.stop_propagation();
            self.quick_copy_selected(false, cx);
            return;
        }

        if ctrl || mods.alt {
            return;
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
                self.navigate_relative(-(PAGE_STEP as isize), mods.shift, ScrollStrategy::Center, cx);
            }
            "pagedown" => {
                cx.stop_propagation();
                self.navigate_relative(PAGE_STEP as isize, mods.shift, ScrollStrategy::Center, cx);
            }
            "home" => {
                cx.stop_propagation();
                self.navigate_edge(true, mods.shift, cx);
            }
            "end" => {
                cx.stop_propagation();
                self.navigate_edge(false, mods.shift, cx);
            }
            "enter" if !mods.shift => {
                cx.stop_propagation();
                self.open_selected_primary(cx);
            }
            "delete" | "backspace" if !mods.shift => {
                cx.stop_propagation();
                self.trash_selected(cx);
            }
            _ => {}
        }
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
                let (plain, _) = st.format_quick_copy_payload(&keys, bibliography);
                if !plain.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(plain.clone()));
                    st.toast(
                        if bibliography {
                            format!("Copied {} bibliography entries", keys.len())
                        } else {
                            format!("Copied {} citations", keys.len())
                        },
                        Some(plain),
                        ToastKind::Success,
                        cx,
                    );
                }
            }
        });
    }

    fn navigate_relative(
        &mut self,
        delta: isize,
        shift: bool,
        strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        let mut target_item_idx: Option<usize> = None;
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
                st.select_item(key, item_idx, shift, false, cx);
                target_item_idx = Some(item_idx);
            }
        });

        if let Some(idx) = target_item_idx {
            self.scroll_table_to_item(idx, strategy);
        }
    }

    fn navigate_edge(&mut self, to_start: bool, shift: bool, cx: &mut Context<Self>) {
        let mut target_item_idx: Option<usize> = None;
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
                st.select_item(key, item_idx, shift, false, cx);
                target_item_idx = Some(item_idx);
            }
        });

        if let Some(idx) = target_item_idx {
            let strategy = if to_start {
                ScrollStrategy::Top
            } else {
                ScrollStrategy::Bottom
            };
            self.scroll_table_to_item(idx, strategy);
        }
    }

    fn scroll_table_to_item(&self, item_idx: usize, strategy: ScrollStrategy) {
        if let Some(row_idx) = self
            .table_rows
            .iter()
            .position(|r| matches!(r, TableRow::Item(i) if *i == item_idx))
        {
            self.table_scroll_handle.scroll_to_item(row_idx, strategy);
        }
    }

    fn open_selected_primary(&mut self, cx: &mut Context<Self>) {
        let mut open_url: Option<String> = None;
        self.state.update(cx, |st, cx| {
            let Some(ref key) = st.primary_selected else {
                return;
            };
            let Some(item) = st.items.iter().find(|i| i.key == *key).cloned() else {
                return;
            };
            if let Some(ref pa) = item.primary_attachment {
                let title = if item.title.trim().is_empty() {
                    "(untitled)".to_owned()
                } else {
                    item.title.clone()
                };
                st.open_attachment_tab(&pa.key, &title, &item.key, cx);
            } else if let Some(url) = webpage_of(&item) {
                open_url = Some(url);
            }
        });
        if let Some(url) = open_url {
            cx.open_url(&url);
        }
    }

    fn trash_selected(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            if st.view == LibraryView::Trash || st.selected_keys.is_empty() {
                return;
            }
            let keys = st.selected_keys.clone();
            st.set_items_deleted(&keys, true, cx);
        });
    }

    fn render_inner(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let (in_fulltext, view_mode) = {
            let st = self.state.read(cx);
            (
                st.qmode == QuickSearchMode::Fulltext && !st.filter_query.trim().is_empty(),
                st.view_mode,
            )
        };

        let toolbar = render_toolbar(&self.state, &self.search_input, &theme, cx);
        let sort_bar = if in_fulltext {
            None
        } else {
            Some(render_sort_bar(&self.state, &theme, cx))
        };
        let duplicates_banner = if in_fulltext {
            None
        } else {
            render_duplicates_banner(&self.state, &theme, cx)
        };

        let body = if in_fulltext {
            render_fulltext_view(&self.state, &theme, cx)
        } else {
            match view_mode {
                ViewMode::Cards => render_cards_view(
                    &self.state,
                    &self.focus_handle,
                    self.cards_limit,
                    cx.entity(),
                    &theme,
                    cx,
                ),
                ViewMode::Table => render_table_view(self, &theme, cx),
            }
        };

        let mut root = card_surface(&theme)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            .child(toolbar);

        if let Some(bar) = sort_bar {
            root = root.child(bar);
        }

        if let Some(banner) = duplicates_banner {
            root = root.child(banner);
        }

        root.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(theme.card)
                .rounded_b(px(14.))
                .overflow_hidden()
                .key_context("ItemsPane")
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, _| {
                        this.focus_handle.focus(window);
                    }),
                )
                .child(body),
        )
    }
}

impl Render for ItemsPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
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
