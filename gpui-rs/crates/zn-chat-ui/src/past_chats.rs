//! The page with the chats the assistant kept: search by title, open one again, delete one.

use super::*;
use crate::contract::{OtherPastChats, OwnPastChats, PastChatView};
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
        let same = std::sync::Arc::ptr_eq(&self.past_chats.chats, &past.chats);
        self.past_chats = past;
        if !same {
            let chats = &self.past_chats.chats;
            self.past_titles = chats.iter().map(|chat| chat.title.to_lowercase()).collect();
            self.past_mixed = chats.windows(2).any(|two| two[0].agent_id != two[1].agent_id);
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
        let (colors, text_sm, text_xs) = {
            let theme = cx.theme();
            (theme.colors.clone(), theme.text_size(TextSize::Sm), theme.text_size(TextSize::Xs))
        };
        let agent = self
            .selected_agent()
            .map(|agent| sanitize_display_text(&agent.display_name, 48, false))
            .unwrap_or_default();
        let named = |id: MsgId| tr_args(id, &[("agent", agent.as_str())]);
        let note = |text: SharedString, color: gpui::Hsla| {
            div().px(px(16.)).py(px(14.)).text_size(text_xs).text_color(color).child(text)
        };
        let spinner = |id: &'static str, size| {
            Spinner::new(id).style(SpinnerStyle::Ring).size(size).color(colors.accent)
        };
        let PastChatsView { chats, own, others } = &self.past_chats;
        // What the connected assistant says instead of its chats.
        let own_note = match own {
            OwnPastChats::NotConnected => Some((tr(MsgId::ChatPastConnect), colors.fg_muted)),
            OwnPastChats::Unsupported => Some((named(MsgId::ChatPastUnsupported), colors.fg_muted)),
            OwnPastChats::Failed(why) => {
                Some((sanitize_display_text(why, 400, true).into(), colors.danger))
            }
            OwnPastChats::Listed if chats.is_empty() => {
                Some((named(MsgId::ChatPastNone), colors.fg_muted))
            }
            OwnPastChats::Loading | OwnPastChats::Listed => None,
        };
        let list = if chats.is_empty() {
            None
        } else if self.past_found.is_empty() {
            let query = self.past_search.read(cx).text().trim().to_owned();
            let query = sanitize_display_text(&query, 64, false);
            let text = tr_args(MsgId::ChatPastNoMatch, &[("query", query.as_str())]);
            Some(note(text, colors.fg_muted).flex_1().into_any_element())
        } else {
            let handle = self.past_scroll.0.borrow().base_handle.clone();
            let scrollbar =
                render_list_scrollbar("past-chats-sb", ScrollTarget::from(&handle), window, cx);
            let rows = cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let chats = this.past_chats.chats.clone();
                let found = this.past_found.get(range).unwrap_or_default().to_vec();
                found.into_iter().map(|ix| this.render_past_chat(&chats[ix], cx)).collect()
            });
            Some(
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
                    .child(scrollbar)
                    .into_any_element(),
            )
        };
        let all = cx.entity().downgrade();
        let others = match others {
            OtherPastChats::None => None,
            OtherPastChats::Offered => Some(
                div()
                    .debug_selector(|| "past-chats-all".into())
                    .px(px(10.))
                    .pt(px(8.))
                    .child(
                        Button::new("past-chats-all", tr(MsgId::ChatPastAll))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = all.update(cx, |this, _| {
                                    this.emit_event(ChatSidebarEvent::ListAllPastChats)
                                });
                            }),
                    ),
            ),
            OtherPastChats::Loading => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(16.))
                    .pt(px(8.))
                    .text_size(text_xs)
                    .text_color(colors.fg_muted)
                    .child(spinner("past-others-spinner", IconSize::Sm))
                    .child(tr(MsgId::ChatPastAsking)),
            ),
            OtherPastChats::Listed { silent } => (!silent.is_empty()).then(|| {
                let agents = sanitize_display_text(&silent.join(", "), 200, false);
                let text = tr_args(MsgId::ChatPastSilent, &[("agents", agents.as_str())]);
                note(text, colors.fg_muted).py(px(0.)).pt(px(8.))
            }),
        };
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .when(*own == OwnPastChats::Loading, |el| {
                let spinner = spinner("past-chats-spinner", IconSize::Md);
                el.child(div().flex_none().flex().justify_center().p(px(16.)).child(spinner))
            })
            .when_some(own_note, |el, (text, color)| el.child(note(text, color).flex_none()))
            .when(list.is_some(), |el| el.children(list))
            .children(others.map(|el| el.flex_none()))
            .when(!chats.is_empty(), |el| {
                el.child(note(tr(MsgId::ChatPastKept), colors.fg_subtle).flex_none().py(px(8.)))
            });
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
                            .text_size(text_sm)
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

    fn render_past_chat(&self, chat: &PastChatView, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (colors, radius) = (theme.colors.clone(), theme.radius(Radius::Md));
        let (text_sm, text_xs) = (theme.text_size(TextSize::Sm), theme.text_size(TextSize::Xs));
        let title = match sanitize_display_text(&chat.title, 200, false) {
            title if title.trim().is_empty() => tr(MsgId::ChatPastUntitled),
            title => title.into(),
        };
        let sure = self.past_deleting.as_deref() == Some(chat.id.as_str());
        let (open, opened) =
            (cx.entity().downgrade(), (chat.agent_id.clone(), chat.id.clone(), title.to_string()));
        let (delete, id) = (cx.entity().downgrade(), chat.id.clone());
        let agent_id = chat.agent_id.clone();
        let agent = self.agents.iter().find(|agent| agent.id == chat.agent_id);
        let agent_name = agent.map(|agent| sanitize_display_text(&agent.display_name, 48, false));
        let logo = assistant_icon(agent.map(|agent| agent.kind));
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
            .gap(px(8.))
            .w_full()
            .h(px(44.))
            .px(px(8.))
            .rounded(radius)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(move |_, window, cx| {
                let (agent_id, id, title) = opened.clone();
                let _ = open.update(cx, |this, cx| {
                    this.emit_event(ChatSidebarEvent::OpenPastChat { agent_id, id, title });
                    this.set_past_open(false, window, cx);
                });
            })
            .when(self.past_mixed, |row| {
                row.child(
                    div()
                        .id("past-chat-agent")
                        .flex_none()
                        .when_some(agent_name, |el, name| el.tooltip(Tooltip::text(name)))
                        .child(logo.size(IconSize::Sm).color(colors.fg_muted)),
                )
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
            .when(chat.can_delete, |row| {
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
                    let (agent_id, id) = (agent_id.clone(), id.clone());
                    let _ = delete.update(cx, |this, cx| {
                        if this.past_deleting.take().as_deref() == Some(id.as_str()) {
                            this.emit_event(ChatSidebarEvent::DeletePastChat { agent_id, id });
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
