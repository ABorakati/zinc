mod header;
mod sections;
mod util;
mod views;

use gpui::{
    Context, Entity, Focusable, IntoElement, Render, ScrollHandle, Subscription, Window, div,
    prelude::*, px,
};
use serde_json::Value;
use zn_ui_state::AppState;
use zn_ui_theme::{TextInputEvent, ThemeTokens, ZnTextInput, card_surface, hot_call};

use crate::header::{render_header, render_section_tabs, section_index};
use crate::sections::{
    render_abstract_section, render_attachments_section, render_collections_section,
    render_info_section, render_notes_section, render_related_section, render_tags_section,
};
use crate::util::data_str;
use crate::views::{render_empty_state, render_multi_select, render_note_pane};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteViewMode {
    Preview,
    Edit,
    SplitPreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteFormatAction {
    H1,
    H2,
    Bold,
    Italic,
    List,
    Quote,
    Code,
    Cite,
}

pub struct ItemPaneView {
    pub(crate) state: Entity<AppState>,
    pub(crate) field_input: Entity<ZnTextInput>,
    pub(crate) tag_input: Entity<ZnTextInput>,
    pub(crate) note_input: Entity<ZnTextInput>,
    pub(crate) body_scroll: ScrollHandle,
    pub(crate) open_note_key: Option<String>,
    pub(crate) note_view_mode: NoteViewMode,
    pub(crate) note_draft_key: Option<String>,
    pub(crate) expanded_creators: bool,
    last_item_key: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl ItemPaneView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let field_input = cx.new(|cx| ZnTextInput::new("", cx).with_transparent_bg());
        let tag_input = cx.new(|cx| {
            ZnTextInput::new("Add tag…", cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let note_input = cx.new(|cx| {
            ZnTextInput::new("Write a note in Markdown…", cx)
                .with_transparent_bg()
                .with_font_size(13.0)
        });

        let sub_state = cx.observe(&state, Self::on_state_changed);
        let sub_field = cx.subscribe(&field_input, Self::on_field_input_event);
        let sub_tag = cx.subscribe(&tag_input, Self::on_tag_input_event);
        let sub_note = cx.subscribe(&note_input, Self::on_note_input_event);

        let initial_key = state.read(cx).primary_selected.clone();

        Self {
            state,
            field_input,
            tag_input,
            note_input,
            body_scroll: ScrollHandle::new(),
            open_note_key: None,
            note_view_mode: NoteViewMode::Preview,
            note_draft_key: None,
            expanded_creators: false,
            last_item_key: initial_key,
            _subscriptions: vec![sub_state, sub_field, sub_tag, sub_note],
        }
    }

    pub(crate) fn is_note_editing(&self) -> bool {
        !matches!(self.note_view_mode, NoteViewMode::Preview)
    }

    fn on_state_changed(&mut self, state: Entity<AppState>, cx: &mut Context<Self>) {
        let (cur_key, editing_note) = {
            let s = state.read(cx);
            (s.primary_selected.clone(), s.editing_note_key.clone())
        };

        if cur_key != self.last_item_key {
            self.last_item_key = cur_key;
            self.open_note_key = None;
            self.note_view_mode = NoteViewMode::Preview;
            self.note_draft_key = None;
            self.expanded_creators = false;
        }

        // If `create_child_note` set `editing_note_key`, automatically open that note in Edit mode.
        if let Some(nk) = editing_note {
            if self.open_note_key.as_deref() != Some(nk.as_str()) {
                let html = self.load_note_html(&nk, cx);
                let md = zn_notes::html_to_markdown(&html);
                self.open_note_key = Some(nk.clone());
                self.note_view_mode = NoteViewMode::Edit;
                self.sync_note_input_text(&nk, &md, cx);
            }
        }

        cx.notify();
    }

    fn on_field_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.commit_field_edit(cx),
            TextInputEvent::Cancel => self.cancel_field_edit(cx),
            TextInputEvent::Changed(_) => {}
        }
    }

    fn on_tag_input_event(
        &mut self,
        input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(raw) => {
                let tag = raw.trim().to_owned();
                if tag.is_empty() {
                    return;
                }
                let item_key = self.state.read(cx).primary_selected.clone();
                if let Some(key) = item_key {
                    self.state.update(cx, |s, cx| {
                        s.add_tag_to_item(&key, &tag, cx);
                    });
                }
                input.update(cx, |inp, cx| inp.set_text("", cx));
            }
            TextInputEvent::Cancel => {
                input.update(cx, |inp, cx| inp.set_text("", cx));
            }
            TextInputEvent::Changed(_) => {}
        }
    }

    fn on_note_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => {
                self.save_active_note(cx);
                self.note_view_mode = NoteViewMode::Preview;
                cx.notify();
            }
            TextInputEvent::Cancel => {
                self.note_view_mode = NoteViewMode::Preview;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {
                // Re-render live Split Preview on every keystroke.
                if self.note_view_mode == NoteViewMode::SplitPreview {
                    cx.notify();
                }
            }
        }
    }

    pub(crate) fn begin_field_edit(
        &mut self,
        field: &str,
        initial: String,
        font_size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.field_input.update(cx, |inp, cx| {
            inp.font_size = font_size;
            inp.set_text(initial, cx);
        });
        let fh = self.field_input.read(cx).focus_handle(cx);
        window.focus(&fh);
        self.state.update(cx, |s, cx| {
            s.editing_field = Some(field.to_owned());
            cx.notify();
        });
    }

    pub(crate) fn commit_field_edit(&mut self, cx: &mut Context<Self>) {
        let (item_key, field) = {
            let s = self.state.read(cx);
            (s.primary_selected.clone(), s.editing_field.clone())
        };
        let value = self.field_input.read(cx).text().to_owned();
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            if let (Some(key), Some(field_name)) = (item_key, field) {
                let api_field = field_name.strip_prefix("header:").unwrap_or(&field_name);
                s.patch_item_field(&key, api_field, Value::String(value), cx);
            } else {
                cx.notify();
            }
        });
    }

    pub(crate) fn cancel_field_edit(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
    }

    pub(crate) fn jump_to_section(&mut self, id: &str, cx: &mut Context<Self>) {
        let idx = section_index(id);
        self.state.update(cx, |s, cx| {
            s.active_itempane_section = id.to_owned();
            s.collapsed_itempane_sections.remove(id);
            cx.notify();
        });
        self.body_scroll.scroll_to_item(idx);
    }

    pub(crate) fn load_note_html(&self, note_key: &str, cx: &Context<Self>) -> String {
        let s = self.state.read(cx);
        zn_db::db::items::get_item_detail(s.db(), note_key)
            .ok()
            .flatten()
            .and_then(|d| {
                d.data
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }

    pub(crate) fn sync_note_input_text(
        &mut self,
        note_key: &str,
        markdown: &str,
        cx: &mut Context<Self>,
    ) {
        self.note_draft_key = Some(note_key.to_owned());
        let md = markdown.to_owned();
        self.note_input.update(cx, |inp, cx| {
            inp.set_text(md, cx);
        });
    }

    pub(crate) fn open_note_with_mode(
        &mut self,
        note_key: &str,
        markdown: &str,
        mode: NoteViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entering = !self.is_note_editing() || self.note_draft_key.as_deref() != Some(note_key);
        self.open_note_key = Some(note_key.to_owned());
        self.note_view_mode = mode;
        if entering {
            self.sync_note_input_text(note_key, markdown, cx);
        }
        if mode != NoteViewMode::Preview {
            let fh = self.note_input.read(cx).focus_handle(cx);
            window.focus(&fh);
        }
        cx.notify();
    }

    pub(crate) fn open_note_for_editing(
        &mut self,
        note_key: &str,
        markdown: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note_with_mode(note_key, markdown, NoteViewMode::Edit, window, cx);
    }

    pub(crate) fn apply_note_format(
        &mut self,
        action: NoteFormatAction,
        cite_token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.note_input.read(cx).text().to_owned();
        let updated = match action {
            NoteFormatAction::H1 => toggle_line_prefix(&current, "# ", "Heading"),
            NoteFormatAction::H2 => toggle_line_prefix(&current, "## ", "Subheading"),
            NoteFormatAction::List => toggle_line_prefix(&current, "- ", "List item"),
            NoteFormatAction::Quote => toggle_line_prefix(&current, "> ", "Quoted text"),
            NoteFormatAction::Bold => wrap_last_segment(&current, "**", "**", "bold"),
            NoteFormatAction::Italic => wrap_last_segment(&current, "*", "*", "italic"),
            NoteFormatAction::Code => wrap_last_segment(&current, "`", "`", "code"),
            NoteFormatAction::Cite => {
                let token = cite_token.unwrap_or_else(|| "[@citekey]".to_owned());
                if current.trim().is_empty() {
                    token
                } else if current.ends_with(char::is_whitespace) {
                    format!("{current}{token}")
                } else {
                    format!("{current} {token}")
                }
            }
        };
        self.note_input.update(cx, |inp, cx| inp.set_text(updated, cx));
        let fh = self.note_input.read(cx).focus_handle(cx);
        window.focus(&fh);
        cx.notify();
    }

    pub(crate) fn save_active_note(&mut self, cx: &mut Context<Self>) {
        let target_key = self.open_note_key.clone().or_else(|| {
            let s = self.state.read(cx);
            s.selected_detail.as_ref().and_then(|d| {
                if data_str(d, "itemType") == "note" {
                    Some(data_str(d, "key").to_owned())
                } else {
                    None
                }
            })
        });
        if let Some(nk) = target_key {
            let md = self.note_input.read(cx).text().to_owned();
            self.state.update(cx, |s, cx| {
                s.save_note_markdown(&nk, &md, cx);
                s.editing_note_key = None;
            });
        }
    }

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let (multi_count, detail_opt) = {
            let s = self.state.read(cx);
            (s.selected_keys.len(), s.selected_detail.clone())
        };

        let content = if multi_count > 1 {
            render_multi_select(self, &theme, cx)
        } else if let Some(detail) = detail_opt {
            if data_str(&detail, "itemType") == "note" {
                render_note_pane(self, &detail, &theme, cx)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_h_0()
                    .overflow_hidden()
                    .child(render_header(self, &detail, &theme, cx))
                    .child(render_section_tabs(self, &detail, &theme, cx))
                    .child(
                        div()
                            .id("ip-scroll-body")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.body_scroll)
                            .child(render_info_section(self, &detail, &theme, cx))
                            .child(render_abstract_section(self, &detail, &theme, cx))
                            .child(render_notes_section(self, &detail, &theme, cx))
                            .child(render_attachments_section(self, &detail, &theme, cx))
                            .child(render_collections_section(self, &detail, &theme, cx))
                            .child(render_tags_section(self, &detail, &theme, cx))
                            .child(render_related_section(self, &detail, &theme, cx))
                            .child(div().h(px(48.)).w_full().flex_none()),
                    )
            }
        } else {
            render_empty_state(&theme)
        };

        card_surface(&theme)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            .child(content)
    }
}

impl Render for ItemPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn toggle_line_prefix(src: &str, prefix: &str, placeholder: &str) -> String {
    if src.trim().is_empty() {
        return format!("{prefix}{placeholder}");
    }
    let (head, tail) = match src.rfind('\n') {
        Some(pos) => (&src[..=pos], &src[pos + 1..]),
        None => ("", src),
    };
    if let Some(stripped) = tail.strip_prefix(prefix) {
        format!("{head}{stripped}")
    } else if tail.trim().is_empty() {
        format!("{head}{prefix}{placeholder}")
    } else {
        format!("{head}{prefix}{tail}")
    }
}

fn wrap_last_segment(src: &str, open: &str, close: &str, placeholder: &str) -> String {
    if src.trim().is_empty() {
        return format!("{open}{placeholder}{close}");
    }
    if src.ends_with(char::is_whitespace) {
        return format!("{src}{open}{placeholder}{close}");
    }
    let split_idx = src
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    let (before, token) = src.split_at(split_idx);
    if token.starts_with(open) && token.ends_with(close) && token.len() > open.len() + close.len() {
        let inner = &token[open.len()..token.len() - close.len()];
        format!("{before}{inner}")
    } else {
        format!("{before}{open}{token}{close}")
    }
}
