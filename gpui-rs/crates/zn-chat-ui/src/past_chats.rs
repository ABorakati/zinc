//! The page with the chats the assistant kept: search by title, open one again, delete one.

use super::*;
use crate::contract::PastChatView;
use gpui::AnyElement;
use zn_i18n::MsgId;
use zn_ui_theme::{tr, tr_args};

impl ChatSidebarView {
    pub(super) fn set_past_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.proposals_open = false;
        self.scope_menu_open = false;
        self.past_open = open;
        self.past_deleting = None;
        if open {
            self.emit_event(ChatSidebarEvent::ListPastChats);
            self.past_search.update(cx, |input, cx| input.set_text("", cx));
            let search = self.past_search.read(cx).focus().clone();
            window.focus(&search, cx);
        } else {
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    /// Takes over the list. It is the same one for most snapshots, and then nothing is searched.
    pub(super) fn take_past_chats(&mut self, past: PastChatsView, cx: &mut Context<Self>) {
        let same = match (&self.past_chats, &past) {
            (PastChatsView::Ready { chats: old, .. }, PastChatsView::Ready { chats: new, .. }) => {
                std::sync::Arc::ptr_eq(old, new)
            }
            _ => false,
        };
        self.past_chats = past;
        if !same {
            self.past_titles = match &self.past_chats {
                PastChatsView::Ready { chats, .. } => {
                    chats.iter().map(|chat| chat.title.to_lowercase()).collect()
                }
                _ => Vec::new(),
            };
            self.search_past_chats(cx);
        }
    }

    /// The search changed.
    pub(super) fn find_past_chats(&mut self, cx: &mut Context<Self>) {
        self.search_past_chats(cx);
        self.past_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    fn search_past_chats(&mut self, cx: &gpui::App) {
        let query = self.past_search.read(cx).text().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let found = |title: &String| words.iter().all(|word| title.contains(word));
        let titles = self.past_titles.iter().enumerate();
        self.past_found = titles.filter(|(_, title)| found(title)).map(|(ix, _)| ix).collect();
    }

    pub(super) fn render_past_chats(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, text_xs) = {
            let theme = cx.theme();
            (theme.colors.clone(), theme.text_size(TextSize::Xs))
        };
        let agent = self
            .selected_agent()
            .map(|agent| sanitize_display_text(&agent.display_name, 48, false))
            .unwrap_or_default();
        let named = |id: MsgId| tr_args(id, &[("agent", agent.as_str())]);
        let note = |text: SharedString, color: gpui::Hsla| {
            div().px(px(16.)).py(px(14.)).text_size(text_xs).text_color(color).child(text)
        };
        let body = match &self.past_chats {
            PastChatsView::NotConnected => note(tr(MsgId::ChatPastConnect), colors.fg_muted).into_any_element(),
            PastChatsView::Unsupported => note(named(MsgId::ChatPastUnsupported), colors.fg_muted).into_any_element(),
            PastChatsView::Failed(message) => {
                note(sanitize_display_text(message, 400, true).into(), colors.danger).into_any_element()
            }
            PastChatsView::Loading => div()
                .flex()
                .justify_center()
                .p(px(24.))
                .child(
                    Spinner::new("past-chats-spinner")
                        .style(SpinnerStyle::Ring)
                        .size(IconSize::Md)
                        .color(colors.accent),
                )
                .into_any_element(),
            PastChatsView::Ready { chats, can_delete } => {
                let can_delete = *can_delete;
                if chats.is_empty() {
                    note(named(MsgId::ChatPastNone), colors.fg_muted).into_any_element()
                } else if self.past_found.is_empty() {
                    let query = self.past_search.read(cx).text().trim().to_owned();
                    let query = sanitize_display_text(&query, 64, false);
                    let text = tr_args(MsgId::ChatPastNoMatch, &[("query", query.as_str())]);
                    note(text, colors.fg_muted).into_any_element()
                } else {
                    let handle = self.past_scroll.0.borrow().base_handle.clone();
                    let scrollbar =
                        render_list_scrollbar("past-chats-sb", ScrollTarget::from(&handle), window, cx);
                    let rows = cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let PastChatsView::Ready { chats, .. } = this.past_chats.clone() else {
                            return Vec::new();
                        };
                        let found = this.past_found.get(range).unwrap_or_default().to_vec();
                        found.into_iter().map(|ix| this.render_past_chat(&chats[ix], can_delete, cx)).collect()
                    });
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.))
                        .child(
                            div()
                                .relative()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h(px(0.))
                                .group(LIST_GROUP)
                                .child(
                                    // Only the rows on screen are made.
                                    gpui::uniform_list("past-chats-list", self.past_found.len(), rows)
                                        .track_scroll(&self.past_scroll)
                                        .flex_1()
                                        .px(px(8.)),
                                )
                                .child(scrollbar),
                        )
                        .child(note(named(MsgId::ChatPastKept), colors.fg_subtle).flex_none().py(px(8.)))
                        .into_any_element()
                }
            }
        };
        let back = cx.entity().downgrade();
        div()
            .id("past-chats")
            .debug_selector(|| "past-chats".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .flex_col()
            .bg(colors.bg)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(36.))
                    .px(px(8.))
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        Button::new("past-chats-back", tr(MsgId::ReaderBack))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .icon(IconName::ArrowLeft)
                            .on_click(move |_, window, cx| {
                                let _ = back.update(cx, |this, cx| this.set_past_open(false, window, cx));
                            }),
                    )
                    .child(
                        div()
                            .text_size(text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg)
                            .child(tr(MsgId::ChatPast)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(6.))
                    .child(Input::new(&self.past_search).size(ControlSize::Sm)),
            )
            .child(body)
    }

    fn render_past_chat(&self, chat: &PastChatView, can_delete: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (colors, radius) = (theme.colors.clone(), theme.radius(Radius::Md));
        let (text_sm, text_xs) = (theme.text_size(TextSize::Sm), theme.text_size(TextSize::Xs));
        let title = match sanitize_display_text(&chat.title, 200, false) {
            title if title.trim().is_empty() => tr(MsgId::ChatPastUntitled),
            title => title.into(),
        };
        let sure = self.past_deleting.as_deref() == Some(chat.id.as_str());
        let (open, opened) = (cx.entity().downgrade(), (chat.id.clone(), title.to_string()));
        let (delete, id) = (cx.entity().downgrade(), chat.id.clone());
        let group = SharedString::from(format!("past-chat-{}", chat.id));
        let name = group.to_string();
        let hover = colors.sunken;
        div()
            .id(group.clone())
            .debug_selector(move || name)
            .group(group.clone())
            .role(gpui::Role::Button)
            .aria_label(title.clone())
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .h(px(44.))
            .px(px(8.))
            .rounded(radius)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(move |_, window, cx| {
                let (id, title) = opened.clone();
                let _ = open.update(cx, |this, cx| {
                    this.emit_event(ChatSidebarEvent::OpenPastChat { id, title });
                    this.set_past_open(false, window, cx);
                });
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(text_sm).text_color(colors.fg).child(title))
                    .when(!chat.when.is_empty(), |el| {
                        el.child(div().text_size(text_xs).text_color(colors.fg_muted).child(chat.when.clone()))
                    }),
            )
            .when(can_delete, |row| {
                let button = div()
                    .id(SharedString::from(format!("past-delete-{id}")))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("past-delete-{id}")
                    })
                    .flex_none()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation());
                let press = move |click: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                    cx.stop_propagation();
                    // A double click is not a yes to the question it brings up.
                    if click.click_count() > 1 {
                        return;
                    }
                    let id = id.clone();
                    let _ = delete.update(cx, |this, cx| {
                        if this.past_deleting.take().as_deref() == Some(id.as_str()) {
                            this.emit_event(ChatSidebarEvent::DeletePastChat { id });
                        } else {
                            this.past_deleting = Some(id);
                        }
                        cx.notify();
                    });
                };
                row.child(match sure {
                    true => button.child(
                        Button::new("past-delete-sure", tr(MsgId::ChatPastDeleteSure))
                            .variant(ButtonVariant::Danger)
                            .size(ControlSize::Sm)
                            .on_click(press),
                    ),
                    false => button.opacity(0.).group_hover(group, |style| style.opacity(1.)).child(
                        IconButton::new("past-delete", IconName::Trash2)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(tr(MsgId::ChatPastDelete))
                            .on_click(press),
                    ),
                })
            })
            .into_any_element()
    }
}
