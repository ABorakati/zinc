mod cards;
mod fulltext;
mod groups;
mod menus;
mod table;
mod toolbar;

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription, Window,
    div, px,
};
use zn_ui_state::{AppState, QuickSearchMode, ViewMode};
use zn_ui_theme::{
    TextInputEvent, ThemeTokens, ZnTextInput, card_surface, hot_call,
};

use crate::cards::render_cards_view;
use crate::fulltext::render_fulltext_view;
use crate::table::render_table_view;
use crate::toolbar::{render_sort_bar, render_toolbar};

/// Center library pane: toolbar (quick search, List/Classic toggle, Tools, Add),
/// Group/Sort bar, and scrollable Cards, Classic Table, or Full-text search results.
pub struct ItemsPaneView {
    state: Entity<AppState>,
    search_input: Entity<ZnTextInput>,
    _subscriptions: Vec<Subscription>,
}

impl ItemsPaneView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let initial_query = state.read(cx).filter_query.clone();
        let initial_placeholder = if state.read(cx).qmode == QuickSearchMode::Fulltext {
            "Search full text…"
        } else {
            "Search titles, authors, year…"
        };

        let search_input = cx.new(|cx| {
            ZnTextInput::new(initial_placeholder, cx)
                .with_value(initial_query)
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
        let mut last_is_ft = state.read(cx).qmode == QuickSearchMode::Fulltext;
        let sub_state = cx.observe(&state, move |_this, st_entity, cx| {
            let (query, is_ft) = {
                let st = st_entity.read(cx);
                (st.filter_query.clone(), st.qmode == QuickSearchMode::Fulltext)
            };
            let placeholder_changed = is_ft != last_is_ft;
            last_is_ft = is_ft;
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
            _subscriptions: vec![sub_input, sub_state],
        }
    }

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let st = self.state.read(cx);
        let in_fulltext =
            st.qmode == QuickSearchMode::Fulltext && !st.filter_query.trim().is_empty();
        let view_mode = st.view_mode;

        let toolbar = render_toolbar(&self.state, &self.search_input, &theme, cx);
        let sort_bar = if in_fulltext {
            None
        } else {
            Some(render_sort_bar(&self.state, &theme, cx))
        };

        let body = if in_fulltext {
            render_fulltext_view(&self.state, &theme, cx)
        } else {
            match view_mode {
                ViewMode::Cards => render_cards_view(&self.state, &theme, cx),
                ViewMode::Table => render_table_view(&self.state, &theme, cx),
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
                .child(body),
        )
    }
}

impl Render for ItemsPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}
