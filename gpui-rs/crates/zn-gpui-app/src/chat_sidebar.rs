//! The chats of a window and the AI Chat sidebar.
//!
//! `AppState::chats` says which chats there are and where each one is: in the sidebar, in a tab of
//! its own, or closed. `ZincApp` has a [`Chat`] for each, with a conversation and an assistant that
//! no other chat shares. The sidebar opens only while AI Chat is turned on.
//!
//! The view keeps the keyboard in the pane (`ChatSidebarView::pane_focus`): once the user clicked
//! or tabbed into it, every key is the chat's, except the app-wide ones (see
//! `ZincApp::on_key_down` and `app_key_bindings`).

use std::rc::Rc;

use gpui::{AnyElement, App, Context, Entity, IntoElement, Window, div, prelude::*, px};
use zn_ui_chrome::{DragTabGhost, DragTabPayload};
use zn_ui_state::{ActiveTab, AppState, ChatPlace, DragItemsPayload};
use zn_ui_theme::ThemeTokens;

use super::ZincApp;
use crate::chat_controller::ChatController;

pub const CHAT_SIDEBAR_DEFAULT_W: f32 = 360.0;
pub const CHAT_SIDEBAR_MIN_W: f32 = 280.0;
pub const CHAT_SIDEBAR_MAX_W: f32 = 640.0;

/// Clamps sidebar width (logical px) to safe desktop bounds, falling back to default on NaN/Inf.
pub fn clamp_chat_sidebar_width(width: f32) -> f32 {
    if !width.is_finite() {
        return CHAT_SIDEBAR_DEFAULT_W;
    }
    width.clamp(CHAT_SIDEBAR_MIN_W, CHAT_SIDEBAR_MAX_W)
}

/// Strict 8-character uppercase ASCII alphanumeric Zinc/Zotero item key validator.
pub fn is_valid_zinc_item_key(key: &str) -> bool {
    key.len() == 8
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Parses an optional strict citation locator (`p=<1..=6 digits>`, 1-based) into
/// a 0-based page index for `ReaderView::go_to_page`.
///
/// Returns `Ok(None)` when `locator` is `None`, `Ok(Some(idx))` when strictly
/// valid, and `Err(())` for any malformed or unsafe locator string.
pub fn parse_page_locator(locator: Option<&str>) -> Result<Option<usize>, ()> {
    let Some(raw) = locator else {
        return Ok(None);
    };
    let page_str = raw.strip_prefix("p=").ok_or(())?;
    if page_str.is_empty() || page_str.len() > 6 || !page_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let page_1based: usize = page_str.parse().map_err(|_| ())?;
    if page_1based == 0 {
        return Err(());
    }
    Ok(Some(page_1based - 1))
}

/// Read-only metadata snapshot for one selected library item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSelectionItem {
    pub item_key: String,
    pub title: String,
    pub creators_summary: Option<String>,
    pub year: Option<i64>,
}

/// Read-only metadata snapshot for the currently active reader tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReaderContext {
    pub item_key: String,
    pub tab_id: String,
    pub title: String,
}

/// Read-only host context snapshot ready to push into `zn_chat_ui::ChatSidebarView`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostChatContext {
    pub selected_items: Vec<HostSelectionItem>,
    pub active_reader: Option<HostReaderContext>,
}

/// Host state for the optional desktop AI Chat sidebar owned by `ZincApp`.
pub struct ChatSidebarHost {
    pub open: bool,
    pub width: f32,
}

impl Default for ChatSidebarHost {
    fn default() -> Self {
        Self {
            open: false,
            width: CHAT_SIDEBAR_DEFAULT_W,
        }
    }
}

/// A conversation with an assistant.
pub(super) struct Chat {
    pub(super) id: u64,
    pub(super) ctrl: ChatController,
    /// Made when the chat is shown for the first time.
    pub(super) view: Option<Entity<zn_chat_ui::ChatSidebarView>>,
    /// The view does not show the latest state yet.
    pub(super) dirty: bool,
    pub(super) prompts: crate::chat_context::OfferedPrompts,
    /// Its assistant was ended because the chat is closed.
    pub(super) closed: bool,
}

/// Wider lines are hard to read.
const CHAT_TAB_MAX_W: f32 = 900.0;

/// The PDF the user looks at: in the active tab, or beside the chat in a split view.
pub(super) fn reading_tab(st: &AppState) -> Option<&str> {
    let of = |tab: &'_ ActiveTab| matches!(tab, ActiveTab::Reader(_));
    let tab = match (&st.active_tab, &st.tab_split) {
        (ActiveTab::Chat(_), Some(split)) if of(&split.primary) => &split.primary,
        (ActiveTab::Chat(_), Some(split)) if of(&split.secondary) => &split.secondary,
        (active, _) => active,
    };
    match tab {
        ActiveTab::Reader(id) => Some(id),
        _ => None,
    }
}

impl ZincApp {
    pub(super) fn chat(&self, id: u64) -> Option<&Chat> {
        self.chats.iter().find(|chat| chat.id == id)
    }

    pub(super) fn chat_mut(&mut self, id: u64) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|chat| chat.id == id)
    }

    /// The chats on screen: the one of the sidebar and those in visible tabs.
    pub(super) fn visible_chats(&self, cx: &App) -> Vec<u64> {
        let st = self.state.read(cx);
        let in_sidebar = self.chat_sidebar.open.then_some(st.chats.shown).flatten();
        let tabs = self.chats.iter().map(|chat| chat.id);
        let tabs = tabs.filter(|id| st.chats.is_tab(*id) && st.is_tab_visible(&ActiveTab::Chat(*id)));
        in_sidebar.into_iter().chain(tabs).collect()
    }

    /// The chat that gets what the user adds to "the chat": the active tab or the sidebar's.
    pub(super) fn front_chat(&self, cx: &App) -> Option<u64> {
        let st = self.state.read(cx);
        match st.active_tab {
            ActiveTab::Chat(id) => Some(id),
            _ if self.chat_sidebar.open => st.chats.shown,
            _ => None,
        }
    }

    pub(super) fn redraw_chats(&mut self) {
        self.chats.iter_mut().for_each(|chat| chat.dirty = true);
    }

    /// A new chat, in the sidebar or in a tab. It connects at once when it is on screen.
    pub(super) fn add_chat(&mut self, in_tab: bool, cx: &mut Context<Self>) -> u64 {
        let id = self.state.update(cx, |st, cx| st.new_chat(in_tab, cx));
        let ctrl = self.new_chat_controller(id, cx);
        self.chats.push(Chat {
            id,
            ctrl,
            view: None,
            dirty: true,
            prompts: Default::default(),
            closed: false,
        });
        if in_tab || self.chat_sidebar.open {
            self.sync_chat_context(cx);
            self.resume_chat(id);
        }
        self.ensure_chat_pump(cx);
        cx.notify();
        id
    }

    /// Connects the assistant that was used last. Only when the chat is shown, so that nothing
    /// starts before.
    pub(super) fn resume_chat(&mut self, id: u64) {
        if let Some(chat) = self.chat_mut(id) {
            chat.ctrl.resume_last_assistant();
        }
    }

    /// Follows [`AppState::chats`]: ends the assistants of closed chats, drops those that cannot
    /// come back, and opens or closes the sidebar.
    pub(super) fn follow_chat_places(&mut self, cx: &mut Context<Self>) {
        let places: Vec<(u64, ChatPlace)> =
            self.state.read(cx).chats.list.iter().map(|chat| (chat.id, chat.place)).collect();
        let place = |id: u64| places.iter().find(|(other, _)| *other == id).map(|(_, place)| *place);
        // Dropping a controller ends its assistant without waiting for it.
        self.chats.retain(|chat| place(chat.id).is_some());
        for chat in &mut self.chats {
            let closed = matches!(place(chat.id), Some(ChatPlace::Closed { .. }));
            if closed != chat.closed {
                chat.closed = closed;
                if closed {
                    chat.ctrl.close();
                } else {
                    chat.ctrl.resume_last_assistant();
                }
                chat.dirty = true;
            }
        }
        if self.state.update(cx, |st, _| st.take_chat_sidebar_request()) {
            self.set_chat_sidebar_open(true, cx);
        }
        if self.chat_sidebar.open && self.state.read(cx).chats.shown.is_none() {
            self.set_chat_sidebar_open(false, cx);
        }
        // Plugins ask the chat in front.
        let asked = self.front_chat(cx).or(self.state.read(cx).chats.shown).or(places.first().map(|p| p.0));
        if asked != self.research_chat {
            self.research_chat = asked;
            let bridge = asked.and_then(|id| self.chat(id)).map(|chat| chat.ctrl.research_bridge());
            self.state.update(cx, |st, _| st.set_research_workflow_bridge(bridge));
        }
    }

    /// Acts on what a chat asks about the chats themselves. `false` for every other event.
    pub(super) fn take_chats_event(
        &mut self,
        id: u64,
        event: &zn_chat_ui::ChatSidebarEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        use zn_chat_ui::ChatSidebarEvent as Event;
        let in_tab = self.state.read(cx).chats.is_tab(id);
        match event {
            // An empty chat is a new chat already, and only starts again.
            Event::NewChat if self.chat(id).is_some_and(|chat| chat.ctrl.title().is_some()) => {
                self.add_chat(in_tab, cx);
            }
            Event::ShowChat { id } => {
                self.state.update(cx, |st, cx| st.show_chat_in_sidebar(*id, cx));
                self.sync_chat_context(cx);
                self.resume_chat(*id);
            }
            Event::OpenPastChat { id: session, title } => {
                let open = self.chats.iter().find(|chat| !chat.closed && chat.ctrl.is_past_chat(session));
                if let Some(open) = open.map(|chat| chat.id) {
                    self.state.update(cx, |st, cx| match st.chats.is_tab(open) {
                        true => st.select_tab(ActiveTab::Chat(open), cx),
                        false => st.show_chat_in_sidebar(open, cx),
                    });
                } else {
                    let Some(asked) = self.chat(id) else {
                        return true;
                    };
                    let Some(agent) = asked.ctrl.selected_agent().map(str::to_owned) else {
                        return true;
                    };
                    // An empty chat makes room for it.
                    let target = match asked.ctrl.title() {
                        None => id,
                        Some(_) => self.add_chat(in_tab, cx),
                    };
                    if let Some(chat) = self.chat_mut(target) {
                        chat.ctrl.open_past_chat(agent, session.clone(), title.clone());
                    }
                }
            }
            Event::CloseChat { id } => self.state.update(cx, |st, cx| st.close_chat(*id, cx)),
            Event::MoveChat if in_tab => self.state.update(cx, |st, cx| st.show_chat_in_sidebar(id, cx)),
            Event::MoveChat => self.state.update(cx, |st, cx| st.select_tab(ActiveTab::Chat(id), cx)),
            _ => return false,
        }
        self.follow_chat_places(cx);
        true
    }

    /// Tells each chat on screen which chats its header shows.
    pub(super) fn show_chat_tabs(&mut self, cx: &mut Context<Self>) {
        for id in self.visible_chats(cx) {
            let Some(view) = self.chat(id).and_then(|chat| chat.view.clone()) else {
                continue;
            };
            let st = self.state.read(cx);
            let in_tab = st.chats.is_tab(id);
            let shown = st.chats.list.iter().filter(|chat| match in_tab {
                true => chat.id == id,
                false => chat.place == ChatPlace::Sidebar,
            });
            let tabs = shown
                .map(|chat| zn_chat_ui::ChatTabView {
                    id: chat.id,
                    title: chat.label(),
                    shown: chat.id == id,
                    asks: chat.asks,
                })
                .collect();
            view.update(cx, |view, cx| view.set_chat_tabs(tabs, in_tab, cx));
        }
    }

    /// Makes a part of a chat's header draggable like a tab of the window.
    pub(super) fn chat_dragging(&self) -> zn_chat_ui::DragChat {
        let state = self.state.clone();
        Rc::new(move |el, id| {
            let state = state.clone();
            let payload = DragTabPayload {
                tab: ActiveTab::Chat(id),
                title: Default::default(),
                icon: "message-square-sparkle",
                index: usize::MAX,
            };
            el.on_drag(payload, move |payload, _, _, cx| {
                let title = state.read(cx).chats.get(id).map(|chat| chat.label()).unwrap_or_default();
                cx.new(|_| DragTabGhost { title, icon: payload.icon })
            })
        })
    }

    /// A chat with its drop zone: papers dragged from the list or the cards are attached to the
    /// next question.
    fn chat_panel(&self, id: u64, theme: &ThemeTokens, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let drop_color = theme.primary;
        div()
            .id(("zinc-chat-drop", id))
            .debug_selector(|| "zinc-chat-drop".into())
            .flex()
            .h_full()
            .min_h_0()
            .border_1()
            .border_color(gpui::transparent_black())
            .drag_over::<DragItemsPayload>(move |style, _, _, _| style.border_color(drop_color))
            .on_drop::<DragItemsPayload>(cx.listener(
                move |this, payload: &DragItemsPayload, _window, cx| {
                    this.attach_to_chat(&payload.keys, Some(id), cx);
                },
            ))
    }

    /// The chat of the sidebar. A chat tab dropped on it moves there.
    pub(super) fn render_chat_sidebar(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.state.read(cx).chats.shown;
        let view = shown.and_then(|id| self.chat(id)).and_then(|chat| chat.view.clone());
        let drop_color = theme.primary;
        self.chat_panel(shown.unwrap_or_default(), theme, cx)
            .flex_none()
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _, _| match payload.tab {
                ActiveTab::Chat(_) => style.border_color(drop_color),
                _ => style,
            })
            .on_drop::<DragTabPayload>(cx.listener(|this, payload: &DragTabPayload, _, cx| {
                this.drop_chat_in_sidebar(payload, cx);
            }))
            .child(
                div()
                    .id("zinc-chat-sidebar-mounted")
                    .debug_selector(|| "zinc-chat-sidebar-mounted".into())
                    .flex()
                    .flex_col()
                    .flex_none()
                    .h_full()
                    .min_h_0()
                    .w(px(clamp_chat_sidebar_width(self.chat_sidebar.width)))
                    .bg(theme.card)
                    .border_l_1()
                    .border_color(theme.border)
                    .children(view),
            )
            .into_any_element()
    }

    pub(super) fn drop_chat_in_sidebar(&mut self, payload: &DragTabPayload, cx: &mut Context<Self>) {
        if let ActiveTab::Chat(id) = payload.tab {
            self.state.update(cx, |st, cx| st.show_chat_in_sidebar(id, cx));
            self.follow_chat_places(cx);
        }
    }

    /// A chat in a tab of its own.
    pub(super) fn render_chat_tab(&self, id: u64, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let view = self.chat(id).and_then(|chat| chat.view.clone());
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .justify_center()
            .bg(theme.card)
            .child(
                self.chat_panel(id, theme, cx)
                    .flex_1()
                    .min_w_0()
                    .max_w(px(CHAT_TAB_MAX_W))
                    .child(div().flex_1().min_w_0().h_full().children(view)),
            )
            .into_any_element()
    }

    /// Gives the keys to a chat whose tab was just opened.
    pub(super) fn focus_new_chat_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = match self.state.read(cx).active_tab {
            ActiveTab::Chat(id) => Some(id),
            _ => None,
        };
        if active == self.last_focused_chat {
            return;
        }
        self.last_focused_chat = active;
        if let Some(view) = active.and_then(|id| self.chat(id)).and_then(|chat| chat.view.clone()) {
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_clamp_and_citation_validators_fail_closed() {
        assert_eq!(clamp_chat_sidebar_width(120.0), CHAT_SIDEBAR_MIN_W);
        assert_eq!(clamp_chat_sidebar_width(420.0), 420.0);
        assert_eq!(clamp_chat_sidebar_width(999.0), CHAT_SIDEBAR_MAX_W);
        assert_eq!(clamp_chat_sidebar_width(f32::NAN), CHAT_SIDEBAR_DEFAULT_W);

        assert!(is_valid_zinc_item_key("ABCD1234"));
        assert!(!is_valid_zinc_item_key("abcd1234"));
        assert!(!is_valid_zinc_item_key("https://x"));
        assert!(!is_valid_zinc_item_key("SHORT"));

        assert_eq!(parse_page_locator(None), Ok(None));
        assert_eq!(parse_page_locator(Some("p=1")), Ok(Some(0)));
        assert_eq!(parse_page_locator(Some("p=12")), Ok(Some(11)));
        assert_eq!(parse_page_locator(Some("p=0")), Err(()));
        assert_eq!(parse_page_locator(Some("p=../1")), Err(()));
        assert_eq!(parse_page_locator(Some("javascript:1")), Err(()));
    }
}
