mod header;
mod native_note;
mod note_toolbar;
pub mod plugin_view;
pub mod rich_note;
mod sections;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
mod util;
mod views;

pub use native_note::NoteSaveOutcome;

use std::path::Path;

use gpui::{
    Context, Entity, Focusable, IntoElement, Render, ScrollHandle, Subscription, Window, div,
    prelude::*, px,
};
use serde_json::{Map, Value, json};
use zn_db::db::items::{CreateItemOptions, add_related, create_item, remove_related};
use zn_ui_state::{AppState, MenuAction, ToastKind};
use zn_ui_theme::{TextInputEvent, ThemeTokens, ZnTextInput, card_surface, hot_call};

use crate::note_toolbar::NotePanel;
use crate::header::{render_header, render_section_tabs, section_index};
use crate::rich_note::{is_rich_zotero_html, parse_note_source, serialize_zotero_note_html};
use crate::sections::{
    render_abstract_section, render_attachments_section, render_collections_section,
    render_info_section, render_notes_section, render_plugin_sections, render_related_section,
    render_tags_section,
};
use crate::util::{data_str, infer_content_type_from_path};
use crate::views::{render_empty_state, render_multi_select, render_note_pane};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteViewMode {
    Rich,
    Split,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteColorPanel {
    None,
    Highlight,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteFormatAction {
    H1,
    H2,
    Bold,
    Italic,
    Underline,
    Strike,
    HighlightColor(&'static str),
    TextColor(&'static str),
    BulletList,
    OrderedList,
    Quote,
    Code,
    Table,
    Math,
    Link,
    Citation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachFormMode {
    None,
    LocalFile,
    LinkedUrl,
}

pub struct ItemPaneView {
    pub(crate) state: Entity<AppState>,
    pub(crate) field_input: Entity<ZnTextInput>,
    pub(crate) tag_input: Entity<ZnTextInput>,
    pub(crate) note_input: Entity<ZnTextInput>,
    pub(crate) attach_path_input: Entity<ZnTextInput>,
    pub(crate) attach_title_input: Entity<ZnTextInput>,
    pub(crate) related_search_input: Entity<ZnTextInput>,
    pub(crate) bulk_tag_input: Entity<ZnTextInput>,
    pub(crate) body_scroll: ScrollHandle,
    pub(crate) open_note_key: Option<String>,
    pub(crate) note_view_mode: NoteViewMode,
    pub(crate) note_color_panel: NoteColorPanel,
    pub(crate) note_draft_key: Option<String>,
    pub(crate) expanded_creators: bool,
    pub(crate) locate_menu_open: bool,
    pub(crate) attach_form_mode: AttachFormMode,
    pub(crate) adding_related: bool,
    pub(crate) bulk_collection_picker_open: bool,
    /// Built-in rich editor state (only used when "Edit notes natively" is on); see `native_note.rs`.
    pub(crate) native: native_note::NativeNote,
    pub(crate) native_panel: NotePanel,
    pub(crate) link_input: Entity<ZnTextInput>,
    active_edit: Option<(String, String, String)>,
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
            ZnTextInput::new("Write a note (Markdown or Zotero HTML)…", cx)
                .with_transparent_bg()
                .with_font_size(13.0)
        });
        let attach_path_input = cx.new(|cx| {
            ZnTextInput::new("Path or URL…", cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let attach_title_input = cx.new(|cx| {
            ZnTextInput::new("Optional title…", cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let related_search_input = cx.new(|cx| {
            ZnTextInput::new("Search library items to relate…", cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let bulk_tag_input = cx.new(|cx| {
            ZnTextInput::new("Add tag to all selected…", cx)
                .with_bordered()
                .with_font_size(12.0)
        });

        let link_input = cx.new(|cx| {
            ZnTextInput::new("Paste or type a web address…", cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });
        let sub_link = cx.subscribe(&link_input, Self::on_link_input_event);

        let sub_state = cx.observe(&state, Self::on_state_changed);
        let sub_field = cx.subscribe(&field_input, Self::on_field_input_event);
        let sub_tag = cx.subscribe(&tag_input, Self::on_tag_input_event);
        let sub_note = cx.subscribe(&note_input, Self::on_note_input_event);
        let sub_att_path = cx.subscribe(&attach_path_input, Self::on_attach_input_event);
        let sub_att_title = cx.subscribe(&attach_title_input, Self::on_attach_input_event);
        let sub_rel = cx.subscribe(&related_search_input, Self::on_related_input_event);
        let sub_bulk_tag = cx.subscribe(&bulk_tag_input, Self::on_bulk_tag_input_event);

        let initial_key = state.read(cx).primary_selected.clone();
        // Edits made within the save delay are written before Zinc quits.
        let sub_quit = cx.on_app_quit(|this: &mut Self, cx| {
            this.flush_pending_note_edits(cx);
            async {}
        });

        Self {
            state,
            field_input,
            tag_input,
            note_input,
            attach_path_input,
            attach_title_input,
            related_search_input,
            bulk_tag_input,
            body_scroll: ScrollHandle::new(),
            open_note_key: None,
            note_view_mode: NoteViewMode::Rich,
            note_color_panel: NoteColorPanel::None,
            note_draft_key: None,
            expanded_creators: false,
            locate_menu_open: false,
            attach_form_mode: AttachFormMode::None,
            adding_related: false,
            bulk_collection_picker_open: false,
            native: native_note::NativeNote::default(),
            native_panel: NotePanel::None,
            link_input,
            active_edit: None,
            last_item_key: initial_key,
            _subscriptions: vec![
                sub_state,
                sub_field,
                sub_tag,
                sub_note,
                sub_att_path,
                sub_att_title,
                sub_rel,
                sub_bulk_tag,
                sub_link,
                sub_quit,
            ],
        }
    }

    pub(crate) fn is_note_editing(&self) -> bool {
        !matches!(self.note_view_mode, NoteViewMode::Rich)
    }

    fn on_state_changed(&mut self, state: Entity<AppState>, cx: &mut Context<Self>) {
        let (cur_key, cur_editing_field, editing_note, multi_select) = {
            let s = state.read(cx);
            (
                s.primary_selected.clone(),
                s.editing_field.clone(),
                s.editing_note_key.clone(),
                s.selected_keys.len() > 1,
            )
        };

        let switching_item = cur_key != self.last_item_key || multi_select;
        if switching_item {
            let prev_key = self.last_item_key.clone();
            // Auto-save any pending field or creator edit for `self.last_item_key` BEFORE switching items.
            let pending = self.active_edit.take().or_else(|| {
                match (prev_key.clone(), cur_editing_field.clone()) {
                    (Some(k), Some(f)) => Some((k, f, String::new())),
                    _ => None,
                }
            });
            // Save the rich editor's pending edits before the pane moves to another item.
            self.drop_native_editor(cx);
            self.last_item_key = cur_key;
            self.open_note_key = None;
            self.note_view_mode = NoteViewMode::Rich;
            self.note_color_panel = NoteColorPanel::None;
            self.note_draft_key = None;
            self.expanded_creators = false;
            self.locate_menu_open = false;
            self.attach_form_mode = AttachFormMode::None;
            self.adding_related = false;

            if let Some((edit_item_key, edit_field, initial_val)) = pending {
                if prev_key.as_deref() == Some(edit_item_key.as_str()) {
                    let typed = self.field_input.read(cx).text().to_owned();
                    if should_autosave_edit(&typed, &initial_val) {
                        self.apply_field_or_creator_patch(&edit_item_key, &edit_field, typed, cx);
                    }
                }
            }
        } else if cur_editing_field.is_none() && self.active_edit.is_some() {
            if let Some((edit_item_key, edit_field, initial_val)) = self.active_edit.take() {
                let typed = self.field_input.read(cx).text().to_owned();
                if should_autosave_edit(&typed, &initial_val) {
                    self.apply_field_or_creator_patch(&edit_item_key, &edit_field, typed, cx);
                }
            }
        }

        // If `create_child_note` set `editing_note_key`, automatically open that note in Split mode.
        if let Some(nk) = editing_note {
            if self.open_note_key.as_deref() != Some(nk.as_str()) {
                let html = self.load_note_html(&nk, cx);
                let src = Self::note_editable_source(&html);
                self.open_note_key = Some(nk.clone());
                self.note_view_mode = NoteViewMode::Split;
                self.sync_note_input_text(&nk, &src, cx);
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
                self.note_view_mode = NoteViewMode::Rich;
                self.note_color_panel = NoteColorPanel::None;
                cx.notify();
            }
            TextInputEvent::Cancel => {
                self.note_view_mode = NoteViewMode::Rich;
                self.note_color_panel = NoteColorPanel::None;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {
                if self.note_view_mode == NoteViewMode::Split {
                    cx.notify();
                }
            }
        }
    }

    fn on_attach_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.submit_attach_form(cx),
            TextInputEvent::Cancel => {
                self.attach_form_mode = AttachFormMode::None;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {}
        }
    }

    fn on_related_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Changed(_) => cx.notify(),
            TextInputEvent::Cancel => {
                self.adding_related = false;
                cx.notify();
            }
            TextInputEvent::Submit(_) => cx.notify(),
        }
    }

    fn on_bulk_tag_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.submit_bulk_tag(cx),
            TextInputEvent::Cancel => {
                self.bulk_tag_input.update(cx, |inp, cx| inp.set_text("", cx));
            }
            TextInputEvent::Changed(_) => {}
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
        // Auto-save any previously open inline edit before switching to another field.
        if let Some((prev_key, prev_field, prev_initial)) = self.active_edit.take() {
            if prev_field != field {
                let typed = self.field_input.read(cx).text().to_owned();
                if should_autosave_edit(&typed, &prev_initial) {
                    self.apply_field_or_creator_patch(&prev_key, &prev_field, typed, cx);
                }
            }
        }

        let placeholder = match field {
            "date" => "e.g. 2024-05, Spring 2020, c. 1890…",
            "creator:new" => "First Last or Last, First…",
            f if f.starts_with("creator:") => "Creator name…",
            _ => "",
        };

        let item_key = self
            .last_item_key
            .clone()
            .or_else(|| self.state.read(cx).primary_selected.clone());
        self.active_edit = item_key.map(|k| (k, field.to_owned(), initial.clone()));

        self.field_input.update(cx, |inp, cx| {
            inp.font_size = font_size;
            inp.set_placeholder(placeholder, cx);
            inp.set_text(initial, cx);
        });
        let fh = self.field_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        self.state.update(cx, |s, cx| {
            s.editing_field = Some(field.to_owned());
            cx.notify();
        });
    }

    pub(crate) fn commit_field_edit(&mut self, cx: &mut Context<Self>) {
        let active = self.active_edit.take();
        let (item_key, field) = {
            let s = self.state.read(cx);
            (
                active
                    .as_ref()
                    .map(|(k, _, _)| k.clone())
                    .or_else(|| s.primary_selected.clone()),
                active
                    .as_ref()
                    .map(|(_, f, _)| f.clone())
                    .or_else(|| s.editing_field.clone()),
            )
        };
        let value = self.field_input.read(cx).text().to_owned();
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
        if let (Some(key), Some(field_name)) = (item_key, field) {
            self.apply_field_or_creator_patch(&key, &field_name, value, cx);
        }
    }

    pub(crate) fn cancel_field_edit(&mut self, cx: &mut Context<Self>) {
        self.active_edit = None;
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
    }

    fn load_creators_array(&self, item_key: &str, cx: &Context<Self>) -> Vec<Value> {
        let s = self.state.read(cx);
        if let Some(det) = s.selected_detail.as_ref() {
            if data_str(det, "key") == item_key {
                if let Some(arr) = det.data.get("creators").and_then(Value::as_array) {
                    return arr.clone();
                }
            }
        }
        zn_db::db::items::get_item_detail(s.db(), item_key)
            .ok()
            .flatten()
            .and_then(|d| d.data.get("creators").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    }

    fn apply_field_or_creator_patch(
        &mut self,
        item_key: &str,
        field_name: &str,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if field_name == "creator:new" {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return;
            }
            let mut creators = self.load_creators_array(item_key, cx);
            creators.push(parse_creator_name_to_json(trimmed, "author"));
            self.state.update(cx, |s, cx| {
                s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
            });
            return;
        }
        if let Some(idx_str) = field_name.strip_prefix("creator:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                let mut creators = self.load_creators_array(item_key, cx);
                let trimmed = value.trim();
                if idx < creators.len() {
                    if trimmed.is_empty() {
                        creators.remove(idx);
                    } else {
                        let role = creators[idx]
                            .get("creatorType")
                            .and_then(Value::as_str)
                            .unwrap_or("author")
                            .to_owned();
                        creators[idx] = parse_creator_name_to_json(trimmed, &role);
                    }
                    self.state.update(cx, |s, cx| {
                        s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
                    });
                }
                return;
            }
        }

        let api_field = field_name.strip_prefix("header:").unwrap_or(field_name);
        // Free-text scholarly dates ("Spring 2020", "c. 1890", "Feb 2026", "2024-05") and all
        // metadata fields are persisted verbatim as plain strings.
        self.state.update(cx, |s, cx| {
            s.patch_item_field(item_key, api_field, Value::String(value), cx);
        });
    }

    pub(crate) fn cycle_creator_role(
        &mut self,
        item_key: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut creators = self.load_creators_array(item_key, cx);
        let Some(entry) = creators.get_mut(index) else {
            return;
        };
        if let Some(obj) = entry.as_object_mut() {
            let cur = obj
                .get("creatorType")
                .and_then(Value::as_str)
                .unwrap_or("author");
            let next = next_creator_role(cur);
            obj.insert("creatorType".into(), Value::String(next.to_owned()));
        }
        self.state.update(cx, |s, cx| {
            s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
        });
    }

    pub(crate) fn remove_creator(
        &mut self,
        item_key: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut creators = self.load_creators_array(item_key, cx);
        if index >= creators.len() {
            return;
        }
        creators.remove(index);
        if self
            .active_edit
            .as_ref()
            .is_some_and(|(_, f, _)| f.starts_with("creator:"))
        {
            self.active_edit = None;
        }
        self.state.update(cx, |s, cx| {
            if s.editing_field
                .as_deref()
                .is_some_and(|f| f.starts_with("creator:"))
            {
                s.editing_field = None;
            }
            s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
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

    pub(crate) fn note_editable_source(html: &str) -> String {
        if is_rich_zotero_html(html) {
            html.trim().to_owned()
        } else {
            zn_notes::html_to_markdown(html)
        }
    }

    pub(crate) fn sync_note_input_text(
        &mut self,
        note_key: &str,
        source: &str,
        cx: &mut Context<Self>,
    ) {
        self.note_draft_key = Some(note_key.to_owned());
        let src = source.to_owned();
        self.note_input.update(cx, |inp, cx| {
            inp.set_text(src, cx);
        });
    }

    pub(crate) fn open_note_with_mode(
        &mut self,
        note_key: &str,
        raw_html: &str,
        mode: NoteViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entering = !self.is_note_editing() || self.note_draft_key.as_deref() != Some(note_key);
        self.open_note_key = Some(note_key.to_owned());
        self.note_view_mode = mode;
        if entering {
            let src = Self::note_editable_source(raw_html);
            self.sync_note_input_text(note_key, &src, cx);
        }
        if mode != NoteViewMode::Rich {
            let fh = self.note_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_note_for_editing(
        &mut self,
        note_key: &str,
        raw_html: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note_with_mode(note_key, raw_html, NoteViewMode::Split, window, cx);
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
            NoteFormatAction::BulletList => toggle_line_prefix(&current, "- ", "List item"),
            NoteFormatAction::OrderedList => toggle_line_prefix(&current, "1. ", "Step one"),
            NoteFormatAction::Quote => toggle_line_prefix(&current, "> ", "Quoted text"),
            NoteFormatAction::Bold => wrap_last_segment(&current, "**", "**", "bold"),
            NoteFormatAction::Italic => wrap_last_segment(&current, "*", "*", "italic"),
            NoteFormatAction::Underline => wrap_last_segment(&current, "<u>", "</u>", "underlined"),
            NoteFormatAction::Strike => wrap_last_segment(&current, "~~", "~~", "strikethrough"),
            NoteFormatAction::Code => wrap_last_segment(&current, "`", "`", "code"),
            NoteFormatAction::Math => wrap_last_segment(&current, "$", "$", "E = mc^2"),
            NoteFormatAction::HighlightColor(hex) => {
                let open = format!("<span style=\"background-color: {hex}\">");
                wrap_last_segment(&current, &open, "</span>", "highlighted")
            }
            NoteFormatAction::TextColor(hex) => {
                let open = format!("<span style=\"color: {hex}\">");
                wrap_last_segment(&current, &open, "</span>", "colored")
            }
            NoteFormatAction::Table => {
                let tbl = "| Column A | Column B |\n| --- | --- |\n| Value 1 | Value 2 |";
                append_block(&current, tbl)
            }
            NoteFormatAction::Link => {
                append_inline(&current, "[Link text](https://example.org)")
            }
            NoteFormatAction::Citation => {
                let token = cite_token.unwrap_or_else(|| "[@citekey]".to_owned());
                append_inline(&current, &token)
            }
        };
        self.note_input.update(cx, |inp, cx| inp.set_text(updated, cx));
        let fh = self.note_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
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
            if self.native_editing(&nk) {
                match self.flush_native_note(cx) {
                    // The edits stay in the editor, and the failure has been reported.
                    native_note::NoteSaveOutcome::Failed => {}
                    // Already explained by its own message.
                    native_note::NoteSaveOutcome::SavedAsCopy => {
                        self.state.update(cx, |s, _| s.editing_note_key = None);
                    }
                    // A note that can only be viewed: nothing to save, so say nothing.
                    native_note::NoteSaveOutcome::Nothing if self.native.newer_schema => {
                        self.state.update(cx, |s, _| s.editing_note_key = None);
                    }
                    native_note::NoteSaveOutcome::Nothing | native_note::NoteSaveOutcome::Saved => {
                        self.state.update(cx, |s, cx| {
                            s.editing_note_key = None;
                            s.toast("Note saved", None, ToastKind::Success, cx);
                        });
                    }
                }
                return;
            }
            let source = self.note_input.read(cx).text().to_owned();
            let blocks = parse_note_source(&source);
            let html = serialize_zotero_note_html(&blocks);
            self.state.update(cx, |s, cx| {
                s.patch_item_field(&nk, "note", Value::String(html), cx);
                s.editing_note_key = None;
                s.toast("Note saved", None, ToastKind::Success, cx);
            });
        }
    }

    pub(crate) fn open_attach_form(
        &mut self,
        mode: AttachFormMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.attach_form_mode == mode {
            self.attach_form_mode = AttachFormMode::None;
            cx.notify();
            return;
        }
        self.attach_form_mode = mode;
        let path_ph = match mode {
            AttachFormMode::LocalFile => "Full path to local file (e.g. C:\\Papers\\study.pdf)…",
            AttachFormMode::LinkedUrl => "https://example.org/paper.pdf",
            AttachFormMode::None => "",
        };
        self.attach_path_input.update(cx, |inp, cx| {
            inp.set_placeholder(path_ph, cx);
            inp.set_text("", cx);
        });
        self.attach_title_input.update(cx, |inp, cx| {
            inp.set_text("", cx);
        });
        let fh = self.attach_path_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn submit_attach_form(&mut self, cx: &mut Context<Self>) {
        let mode = self.attach_form_mode;
        let raw_target = self.attach_path_input.read(cx).text().trim().to_owned();
        let raw_title = self.attach_title_input.read(cx).text().trim().to_owned();
        if raw_target.is_empty() {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Enter a file path or URL",
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        let Some(parent_key) = self.state.read(cx).primary_selected.clone() else {
            return;
        };

        match mode {
            AttachFormMode::LocalFile => {
                let p = Path::new(&raw_target);
                #[cfg(not(target_arch = "wasm32"))]
                let exists = p.is_file();
                #[cfg(target_arch = "wasm32")]
                let exists = false;
                let title = if !raw_title.is_empty() {
                    raw_title
                } else {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&raw_target)
                        .to_owned()
                };
                let ct = infer_content_type_from_path(&raw_target);
                let mut map = Map::new();
                map.insert("itemType".into(), json!("attachment"));
                map.insert("parentItem".into(), json!(parent_key));
                map.insert("linkMode".into(), json!("linked_file"));
                map.insert("title".into(), json!(title.clone()));
                map.insert("contentType".into(), json!(ct));
                map.insert("path".into(), json!(raw_target.clone()));

                self.state.update(cx, |s, cx| {
                    let is_demo = s.is_demo;
                    match create_item(
                        s.db(),
                        &map,
                        Some(s.library_id),
                        CreateItemOptions::default(),
                    ) {
                        Ok(_) => {
                            s.reload_items_sync();
                            s.load_selected_detail_sync();
                            let desc = if exists {
                                raw_target.clone()
                            } else if is_demo {
                                format!("Attached in demo mode: {raw_target}")
                            } else {
                                format!("Linked (file not yet found on disk): {raw_target}")
                            };
                            s.toast(
                                format!("Attached \"{title}\""),
                                Some(desc),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.toast(
                                "Could not attach file",
                                Some(e.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                });
            }
            AttachFormMode::LinkedUrl => {
                let url = if raw_target.starts_with("http://") || raw_target.starts_with("https://")
                {
                    raw_target
                } else {
                    format!("https://{raw_target}")
                };
                let title = if !raw_title.is_empty() {
                    raw_title
                } else {
                    url.clone()
                };
                let mut map = Map::new();
                map.insert("itemType".into(), json!("attachment"));
                map.insert("parentItem".into(), json!(parent_key));
                map.insert("linkMode".into(), json!("linked_url"));
                map.insert("title".into(), json!(title.clone()));
                map.insert("url".into(), json!(url.clone()));

                self.state.update(cx, |s, cx| {
                    match create_item(
                        s.db(),
                        &map,
                        Some(s.library_id),
                        CreateItemOptions::default(),
                    ) {
                        Ok(_) => {
                            s.reload_items_sync();
                            s.load_selected_detail_sync();
                            s.toast(
                                format!("Attached link \"{title}\""),
                                Some(url),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.toast(
                                "Could not attach link",
                                Some(e.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                });
            }
            AttachFormMode::None => {}
        }

        self.attach_form_mode = AttachFormMode::None;
        self.attach_path_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        self.attach_title_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    pub(crate) fn add_related_item(
        &mut self,
        parent_key: &str,
        target_key: &str,
        target_title: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            match add_related(s.db(), parent_key, &[target_key.to_owned()]) {
                Ok(_) => {
                    s.load_selected_detail_sync();
                    s.toast(
                        "Linked related item",
                        Some(target_title.to_owned()),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    s.toast(
                        "Could not link related item",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        });
        self.adding_related = false;
        self.related_search_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    pub(crate) fn remove_related_item(
        &mut self,
        parent_key: &str,
        rel_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            match remove_related(s.db(), parent_key, &[rel_key.to_owned()]) {
                Ok(_) => {
                    s.load_selected_detail_sync();
                    s.toast("Removed related link", None, ToastKind::Info, cx);
                }
                Err(e) => {
                    s.toast(
                        "Could not unlink related item",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        });
    }

    pub(crate) fn jump_to_annotation_backlink(
        &mut self,
        item_key: &str,
        attachment_key: Option<&str>,
        page_index: usize,
        page_label: Option<&str>,
        quote_snippet: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let target_item = item_key.to_owned();
        let explicit_att = attachment_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let page_lbl = page_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| (page_index + 1).to_string());

        self.state.update(cx, |st, cx| {
            st.pending_reader_jump = Some((target_item.clone(), page_index, quote_snippet));
            let resolved_att = explicit_att.or_else(|| {
                st.selected_detail.as_ref().and_then(|d| {
                    d.children
                        .iter()
                        .find(|c| {
                            c.item_type == "attachment"
                                && c.link_mode.as_deref() != Some("linked_url")
                        })
                        .map(|c| c.key.clone())
                })
            });
            if let Some(ak) = resolved_att {
                let tab_title = st
                    .selected_detail
                    .as_ref()
                    .and_then(|d| d.data.get("title").and_then(Value::as_str))
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or("PDF Reader")
                    .to_owned();
                st.open_attachment_tab(&ak, &tab_title, &target_item, cx);
                st.toast(
                    format!("Opened PDF at page {page_lbl}"),
                    Some(tab_title),
                    ToastKind::Info,
                    cx,
                );
            } else {
                st.run_menu_action(MenuAction::OpenItemPrimary(target_item.clone()), cx);
                st.toast(
                    format!("Opened PDF at page {page_lbl}"),
                    None,
                    ToastKind::Info,
                    cx,
                );
            }
        });
    }

    pub(crate) fn submit_bulk_tag(&mut self, cx: &mut Context<Self>) {
        let tag = self.bulk_tag_input.read(cx).text().trim().to_owned();
        if tag.is_empty() {
            return;
        }
        let keys = self.state.read(cx).selected_keys.clone();
        if keys.is_empty() {
            return;
        }
        self.state.update(cx, |s, cx| {
            s.add_tag_to_items(&keys, &tag, cx);
        });
        self.bulk_tag_input
            .update(cx, |inp, cx| inp.set_text("", cx));
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.ensure_native_editor(window, cx);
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
                            .child(render_plugin_sections(self, &detail, &theme, cx))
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
    if token.starts_with(open)
        && token.ends_with(close)
        && token.len() > open.len() + close.len()
    {
        let inner = &token[open.len()..token.len() - close.len()];
        format!("{before}{inner}")
    } else {
        format!("{before}{open}{token}{close}")
    }
}

fn append_inline(src: &str, snippet: &str) -> String {
    if src.trim().is_empty() {
        snippet.to_owned()
    } else if src.ends_with(char::is_whitespace) {
        format!("{src}{snippet}")
    } else {
        format!("{src} {snippet}")
    }
}

fn append_block(src: &str, block: &str) -> String {
    if src.trim().is_empty() {
        block.to_owned()
    } else {
        format!("{}\n\n{block}", src.trim_end())
    }
}

pub(crate) fn should_autosave_edit(typed: &str, initial: &str) -> bool {
    !typed.trim().is_empty() && typed != initial
}

pub(crate) fn next_creator_role(current: &str) -> &'static str {
    match current {
        "author" => "editor",
        "editor" => "translator",
        "translator" => "contributor",
        _ => "author",
    }
}

/// Parse a free-text creator string into a Zotero creator JSON object:
/// - `"Last, First"` -> `{ creatorType, firstName: "First", lastName: "Last" }`
/// - `"First Last"` -> `{ creatorType, firstName: "First", lastName: "Last" }`
/// - Single token (`"Aristotle"`, `"WHO"`) -> `{ creatorType, name: "..." }`
pub(crate) fn parse_creator_name_to_json(raw: &str, creator_type: &str) -> Value {
    let trimmed = raw.trim();
    if let Some((last, first)) = trimmed.split_once(',') {
        let l = last.trim();
        let f = first.trim();
        if !l.is_empty() && !f.is_empty() {
            return json!({
                "creatorType": creator_type,
                "firstName": f,
                "lastName": l,
            });
        }
    }
    if let Some(split_pos) = trimmed.rfind(char::is_whitespace) {
        let first = trimmed[..split_pos].trim();
        let last = trimmed[split_pos..].trim();
        if !first.is_empty() && !last.is_empty() {
            return json!({
                "creatorType": creator_type,
                "firstName": first,
                "lastName": last,
            });
        }
    }
    json!({
        "creatorType": creator_type,
        "name": trimmed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autosave_guard_skips_empty_or_unchanged_and_saves_edits() {
        assert!(!should_autosave_edit("", "Old Title"));
        assert!(!should_autosave_edit("   ", "Old Title"));
        assert!(!should_autosave_edit("Old Title", "Old Title"));
        assert!(should_autosave_edit("New Title", "Old Title"));
        assert!(should_autosave_edit("Spring 2020", ""));
        assert!(should_autosave_edit("c. 1890", "1890"));
        assert!(should_autosave_edit("Feb 2026", "2026"));
        assert!(should_autosave_edit("2024-05", ""));
    }

    #[test]
    fn creator_role_cycles_and_name_parses_cleanly() {
        assert_eq!(next_creator_role("author"), "editor");
        assert_eq!(next_creator_role("editor"), "translator");
        assert_eq!(next_creator_role("translator"), "contributor");
        assert_eq!(next_creator_role("contributor"), "author");
        assert_eq!(next_creator_role("bookAuthor"), "author");

        assert_eq!(
            parse_creator_name_to_json("Ada Lovelace", "author"),
            json!({ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" })
        );
        assert_eq!(
            parse_creator_name_to_json("Curie, Marie", "editor"),
            json!({ "creatorType": "editor", "firstName": "Marie", "lastName": "Curie" })
        );
        assert_eq!(
            parse_creator_name_to_json("Aristotle", "translator"),
            json!({ "creatorType": "translator", "name": "Aristotle" })
        );
    }
}
