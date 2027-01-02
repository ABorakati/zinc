//! Where the chats with assistants are: in the sidebar, in a tab of their own, or closed and ready
//! to be opened again. The window has the conversations themselves and follows this list.

use gpui::{Context, SharedString};

use super::*;

/// Closed chats that can be opened again.
const MAX_CLOSED: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatPlace {
    Sidebar,
    Tab,
    Closed {
        /// It was in a tab.
        tab: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatInfo {
    pub id: u64,
    /// The first question, empty before there is one.
    pub title: String,
    pub place: ChatPlace,
    /// The assistant waits for an answer of the user.
    pub asks: bool,
}

impl ChatInfo {
    pub fn label(&self) -> SharedString {
        match self.title.as_str() {
            "" => zn_ui_theme::tr(zn_i18n::MsgId::ChatNewChat),
            title => title.to_owned().into(),
        }
    }

    pub fn icon(&self) -> &'static str {
        if self.asks { "circle-help" } else { "message-square-sparkle" }
    }
}

/// In the order of the sidebar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chats {
    pub list: Vec<ChatInfo>,
    /// The one the sidebar shows.
    pub shown: Option<u64>,
    /// A chat was put there, so the sidebar has to open.
    wants_sidebar: bool,
    last_id: u64,
}

impl Chats {
    pub fn get(&self, id: u64) -> Option<&ChatInfo> {
        self.list.iter().find(|chat| chat.id == id)
    }

    fn get_mut(&mut self, id: u64) -> Option<&mut ChatInfo> {
        self.list.iter_mut().find(|chat| chat.id == id)
    }

    pub fn in_sidebar(&self) -> impl Iterator<Item = &ChatInfo> {
        self.list.iter().filter(|chat| chat.place == ChatPlace::Sidebar)
    }

    pub fn is_tab(&self, id: u64) -> bool {
        self.get(id).is_some_and(|chat| chat.place == ChatPlace::Tab)
    }

    /// Takes a chat out of the sidebar, which then shows its neighbour.
    fn leave_sidebar(&mut self, id: u64, place: ChatPlace) {
        let at = self.in_sidebar().position(|chat| chat.id == id);
        if let Some(chat) = self.get_mut(id) {
            chat.place = place;
        }
        if let (Some(at), true) = (at, self.shown == Some(id)) {
            let rest: Vec<u64> = self.in_sidebar().map(|chat| chat.id).collect();
            self.shown = rest.get(at).or(rest.last()).copied();
        }
    }
}

impl AppState {
    /// Adds an empty chat and shows it.
    pub fn new_chat(&mut self, in_tab: bool, cx: &mut Context<Self>) -> u64 {
        self.chats.last_id += 1;
        let id = self.chats.last_id;
        self.chats.list.push(ChatInfo {
            id,
            title: String::new(),
            place: ChatPlace::Sidebar,
            asks: false,
        });
        if in_tab {
            self.select_tab(ActiveTab::Chat(id), cx);
        } else {
            self.chats.shown = Some(id);
            cx.notify();
        }
        id
    }

    /// Shows a chat in the sidebar, and moves it there when it is in a tab.
    pub fn show_chat_in_sidebar(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.chats.is_tab(id) {
            self.drop_chat_tab(id, cx);
            self.maybe_load_deferred_library_tab(cx);
        }
        let Some(chat) = self.chats.get_mut(id) else {
            return;
        };
        chat.place = ChatPlace::Sidebar;
        self.chats.shown = Some(id);
        self.chats.wants_sidebar = true;
        cx.notify();
    }

    pub fn take_chat_sidebar_request(&mut self) -> bool {
        std::mem::take(&mut self.chats.wants_sidebar)
    }

    /// Makes a tab of a chat that is used as one, for example after it was dragged there.
    pub(super) fn take_chat_as_tab(&mut self, tab: &ActiveTab) {
        if let ActiveTab::Chat(id) = tab
            && !self.chats.is_tab(*id)
        {
            self.chats.leave_sidebar(*id, ChatPlace::Tab);
            self.sync_tab_strip_order();
        }
    }

    fn drop_chat_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let tab = ActiveTab::Chat(id);
        let was_active = self.active_tab == tab;
        self.pinned_tabs.remove(&tab);
        self.tab_strip_order.retain(|t| *t != tab);
        if !self.reconcile_tab_split_after_close(&tab) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        self.sync_reader_page_registry(cx);
    }

    /// Closes a chat. One with a question in it can be opened again like a closed tab.
    pub fn close_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.get(id).cloned() else {
            return;
        };
        let tab = match chat.place {
            ChatPlace::Closed { .. } => return,
            ChatPlace::Tab => true,
            ChatPlace::Sidebar => false,
        };
        if tab {
            self.drop_chat_tab(id, cx);
            self.maybe_load_deferred_library_tab(cx);
        }
        self.chats.leave_sidebar(id, ChatPlace::Closed { tab });
        if chat.title.is_empty() {
            self.chats.list.retain(|c| c.id != id);
        } else {
            self.push_closed_tab(ClosedTabEntry {
                tab: ActiveTab::Chat(id),
                title: chat.title,
                reader_info: None,
                note_info: None,
                library_info: None,
                closed_at: 0,
            });
            let is_closed = |c: &ChatInfo| matches!(c.place, ChatPlace::Closed { .. });
            let mut closed = self.chats.list.iter().filter(|c| is_closed(c)).count();
            self.closed_tab_history.retain(|entry| {
                let oldest = closed > MAX_CLOSED && matches!(entry.tab, ActiveTab::Chat(_));
                closed -= usize::from(oldest);
                !oldest
            });
            let history = &self.closed_tab_history;
            self.chats.list.retain(|c| !is_closed(c) || history.iter().any(|e| e.tab == ActiveTab::Chat(c.id)));
        }
        cx.notify();
    }

    pub(super) fn reopen_chat(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        match self.chats.get(id).map(|chat| chat.place) {
            Some(ChatPlace::Closed { tab: false }) => self.show_chat_in_sidebar(id, cx),
            Some(ChatPlace::Closed { tab: true } | ChatPlace::Tab) => {
                self.select_tab(ActiveTab::Chat(id), cx);
            }
            _ => return false,
        }
        true
    }

    /// Keeps the title and the state of a chat in step with the conversation.
    pub fn set_chat_state(&mut self, id: u64, title: Option<String>, asks: bool, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.get_mut(id) else {
            return;
        };
        let title = title.unwrap_or_default();
        if chat.title != title || chat.asks != asks {
            (chat.title, chat.asks) = (title, asks);
            cx.notify();
        }
    }

    /// AI Chat was turned off.
    pub fn close_all_chats(&mut self, cx: &mut Context<Self>) {
        if self.chats.list.is_empty() {
            return;
        }
        for id in self.chats.list.iter().map(|chat| chat.id).collect::<Vec<_>>() {
            self.drop_chat_tab(id, cx);
        }
        self.maybe_load_deferred_library_tab(cx);
        self.chats.list.clear();
        self.chats.shown = None;
        self.closed_tab_history.retain(|entry| !matches!(entry.tab, ActiveTab::Chat(_)));
        cx.notify();
    }
}
