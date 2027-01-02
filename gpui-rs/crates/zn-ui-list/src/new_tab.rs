//! What a New Tab page has besides the list: the line with the filter and the buttons, Enter in the search box, and the
//! page without items. The rest is the list of the library in card view, where what opens takes the place of the page.

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::MenuAction;
use zn_ui_theme::bidi::safe_truncate_chars;
use zn_ui_theme::{ButtonVariant, LogicalStyled, ThemeTokens, WhenExt, button, format_number, icon, tf, tr, with_alpha};

use crate::open::open_item_in_place;
use crate::results::open_hit;
use crate::rows::{Scope, shown_items};
use crate::{ItemsPaneView, RowCacheKey};

pub(crate) struct NewTab {
    pub(crate) tab_id: SharedString,
    pub(crate) scope: Scope,
    /// How many items each scope lists, and the rows they were counted for.
    counts: [usize; 3],
    counted: Option<RowCacheKey>,
}

impl NewTab {
    pub(crate) fn count(&self, scope: Scope) -> usize {
        self.counts[scope as usize]
    }
}

impl ItemsPaneView {
    /// The page of the New Tab `tab_id`, in the window of `library`. Starts with the keyboard in its search box.
    pub fn for_new_tab(tab_id: String, library: &Entity<Self>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (state, card_thumbs) = {
            let library = library.read(cx);
            (library.state.clone(), library.card_thumbs.clone())
        };
        let page = NewTab { tab_id: tab_id.into(), scope: Scope::All, counts: [0; 3], counted: None };
        let mut view = Self::build(state, card_thumbs, Some(page), cx);
        view.focus_search(window, cx);
        view
    }

    pub(crate) fn new_tab_id(&self) -> Option<&SharedString> {
        self.new_tab.as_ref().map(|page| &page.tab_id)
    }

    /// Which items this view lists.
    pub(crate) fn scope(&self) -> Scope {
        self.new_tab.as_ref().map_or(Scope::All, |page| page.scope)
    }

    pub(crate) fn count_page_items(&mut self, cx: &gpui::App) {
        let st = self.state.read(cx);
        let key = RowCacheKey::from_state(st);
        if let Some(page) = self.new_tab.as_mut().filter(|page| page.counted != Some(key)) {
            page.counted = Some(key);
            page.counts = [Scope::All, Scope::Files, Scope::Notes]
                .map(|scope| st.items.iter().filter(|item| scope.matches(item)).count());
        }
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let Some(page) = self.new_tab.as_mut().filter(|page| page.scope != scope) else {
            return;
        };
        page.scope = scope;
        // Other rows: the list is built anew and starts at the top.
        self.card_rows_key = None;
        self.scrollbar_model_key = None;
        self.scrollbar.card_sync = Default::default();
        self.places = Default::default();
        self.deselect_hidden(cx);
        cx.notify();
    }

    /// A page that is in front keeps nothing selected that its filter hides: neither a key, a menu nor a drag may reach
    /// an item that nobody sees.
    pub(crate) fn deselect_hidden(&self, cx: &mut Context<Self>) {
        let scope = self.scope();
        let Some(tab) = self.new_tab_id().filter(|_| scope != Scope::All) else {
            return;
        };
        let st = self.state.read(cx);
        let in_front = matches!(&st.active_tab, zn_ui_state::ActiveTab::NewTab(id) if id == tab.as_ref());
        if in_front && !st.ranked_results_shown() && !st.selected_keys.is_empty() {
            self.state.update(cx, |st, cx| st.deselect_items(|item| !scope.matches(item), cx));
        }
    }

    /// Enter in the search box: search at once, then open the first item, or make a note with that title.
    pub(crate) fn submit_query(&mut self, cx: &mut Context<Self>) {
        let (scope, tab_id) = (self.scope(), self.new_tab_id().cloned());
        let Some(tab_id) = tab_id else {
            return;
        };
        let title = self.search_text(cx).trim().to_owned();
        self.state.update(cx, |st, cx| {
            if st.search_pending {
                st.flush_filter_query(cx);
            } else if let Some(&index) = shown_items(st, scope).first() {
                let key = st.items[index].key.clone();
                if st.ranked_results_shown() {
                    open_hit(st, &key, Some(&tab_id), cx);
                } else {
                    open_item_in_place(st, &key, &tab_id, cx);
                }
            } else if !title.is_empty() {
                st.create_and_open_note_tab(Some(&title), Some(&tab_id), cx);
            }
        });
    }

    fn create_note(&mut self, title: Option<String>, cx: &mut Context<Self>) {
        let tab_id = self.new_tab_id().cloned();
        self.state.update(cx, |st, cx| {
            st.create_and_open_note_tab(title.as_deref(), tab_id.as_deref(), cx);
        });
    }

    fn close_page(&mut self, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.new_tab_id().cloned() {
            self.state.update(cx, |st, cx| st.close_new_tab(&tab_id, cx));
        }
    }

    fn clear_page_filters(&mut self, cx: &mut Context<Self>) {
        self.set_scope(Scope::All, cx);
        self.search_input.update(cx, |input, cx| input.set_text("", cx));
        self.state.update(cx, |st, cx| {
            st.clear_search_filters(cx);
            if !st.tag_filter.is_empty() {
                st.run_menu_action(MenuAction::ClearTagFilter, cx);
            }
        });
    }
}

pub(crate) fn render_header(
    page: &NewTab,
    pane: &ItemsPaneView,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> impl IntoElement + use<> {
    let st = pane.state.read(cx);
    let results = st.ranked_results_shown();
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let mut pills = div()
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .items_center()
        .gap(px(3.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.muted)
        .p(px(2.));

    for (mode, id, label) in [
        (Scope::All, "new-tab-filter-all", tr(MsgId::ListCompactAll)),
        (Scope::Files, "new-tab-card-pdf", tr(MsgId::NewTabPdfsDocs)),
        (Scope::Notes, "new-tab-card-note", tr(MsgId::ColNotes)),
    ] {
        let active = !results && page.scope == mode;
        let count = if results { st.items.len() } else { page.count(mode) };
        pills = pills.child(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .px(px(10.))
                .py(px(4.))
                .cursor_pointer()
                .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_scope(mode, cx);
                }))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(label),
                )
                .when(!results || mode == Scope::All, |d| {
                    d.child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(format_number(count as i64)),
                    )
                }),
        );
    }

    let note_title = Some(st.filter_query.trim().to_owned()).filter(|title| !title.is_empty());

    let actions = div()
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .child(
            button(
                "new-tab-create-note",
                tr(MsgId::MenuNewNote),
                Some("plus"),
                ButtonVariant::Primary,
                30.,
                theme,
            )
            .debug_selector(|| "new-tab-create-note".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.create_note(note_title.clone(), cx);
            })),
        )
        .child(
            button(
                "new-tab-open-pdf-file",
                tr(MsgId::NewTabOpenPdfFile),
                Some("upload"),
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.run_menu_action(MenuAction::OpenImportDialog, cx);
                });
            })),
        )
        .child(
            button(
                "new-tab-open-library",
                tr(MsgId::SidebarLibrary),
                Some("library"),
                ButtonVariant::Ghost,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_page(cx))),
        );

    div()
        .id("new-tab-header")
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .flex_none()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_x(px(12.))
        .gap_y(px(8.))
        .px(px(16.))
        .pt(px(12.))
        .pb(px(10.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .child(pills)
        .child(actions)
}

/// What the page shows when it lists nothing.
pub(crate) fn render_empty(pane: &ItemsPaneView, theme: &ThemeTokens, cx: &Context<ItemsPaneView>) -> AnyElement {
    let st = pane.state.read(cx);
    let scope = pane.scope();
    let filtered = !st.filter_query.trim().is_empty()
        || st.active_advanced_search.is_some()
        || !st.tag_filter.is_empty()
        || scope != Scope::All;
    let trimmed = st.filter_query.trim();
    let title_text = if st.is_semantic_results_mode() && !trimmed.is_empty() {
        tf(
            MsgId::NewTabNoSemanticMatchesFor,
            &[("query", Arg::Text(trimmed))],
        )
    } else if st.fulltext_results_shown() && !trimmed.is_empty() {
        tf(
            MsgId::NewTabNoFulltextMatchesFor,
            &[("query", Arg::Text(trimmed))],
        )
    } else if !trimmed.is_empty() {
        tf(
            MsgId::NewTabNoMatchesFor,
            &[("query", Arg::Text(trimmed))],
        )
    } else {
        match scope {
            Scope::All => tr(MsgId::NewTabEmptyView),
            Scope::Files => tr(MsgId::NewTabEmptyPdfs),
            Scope::Notes => tr(MsgId::NewTabEmptyNotes),
        }
    };
    let subtitle_text = if !trimmed.is_empty() {
        tr(MsgId::NewTabEmptyQueryHint)
    } else {
        tr(MsgId::NewTabEmptyDefaultHint)
    };
    let create_label = if !trimmed.is_empty() {
        let truncated = safe_truncate_chars(trimmed, 36);
        tf(
            MsgId::NewTabCreateNoteTitled,
            &[("title", Arg::Text(&truncated))],
        )
    } else {
        tr(MsgId::MenuNewNote)
    };
    let note_title = (!trimmed.is_empty()).then(|| trimmed.to_owned());

    let mut actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .child(
            button(
                "new-tab-empty-create-note",
                create_label,
                Some("plus"),
                ButtonVariant::Primary,
                32.,
                theme,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.create_note(note_title.clone(), cx);
            })),
        );

    if filtered {
        actions = actions.child(
            button(
                "new-tab-empty-clear-filters",
                tr(MsgId::NewTabClearFilters),
                Some("x"),
                ButtonVariant::Outline,
                32.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.clear_page_filters(cx);
            })),
        );
    }

    actions = actions.child(
        button(
            "new-tab-empty-open-library",
            tr(MsgId::NewTabOpenLibrary),
            Some("library"),
            ButtonVariant::Ghost,
            32.,
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.close_page(cx))),
    );

    div()
        .flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .p(px(28.))
        .child(
            div()
                .w_full()
                .max_w(px(500.))
                .rounded(px(theme.radius_panel))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card_surface_bg())
                .px(px(24.))
                .py(px(28.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .size(px(40.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.muted)
                        .child(icon("search", 18., theme.muted_foreground)),
                )
                .child(
                    div()
                        .text_size(px(15. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .text_center()
                        .child(title_text),
                )
                .child(
                    div()
                        .text_size(px(12.8 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .child(subtitle_text),
                )
                .child(div().mt(px(6.)).child(actions)),
        )
        .into_any_element()
}
