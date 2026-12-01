//! Accessors for the headless UI tests (`zn-ui-tests`). Not compiled into the app.

use gpui::{Context, Entity, Window};
use serde_json::Value;
use zn_ui_richtext::RichTextEditor;
use zn_ui_theme::ZnTextInput;

use crate::{ItemPaneView, NoteViewMode, note_toolbar::NotePanel};

impl ItemPaneView {
    /// Start editing creator row `index` (or the new-creator row for `None`), as a click on its
    /// last-name box (or first-name box when `focus_first_name`) does.
    pub fn test_begin_creator_edit(
        &mut self,
        index: Option<usize>,
        focus_first_name: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = index.map_or_else(|| "creator:new".to_owned(), |i| format!("creator:{i}"));
        self.begin_creator_edit(&field, focus_first_name, window, cx);
    }

    /// What the open creator row shows: `(last name or full name, first name, two boxes?)`.
    pub fn test_creator_inputs(&self, cx: &gpui::App) -> (String, String, bool) {
        (
            self.field_input.read(cx).text().to_owned(),
            self.creator_first_input.read(cx).text().to_owned(),
            self.creator_two_field,
        )
    }

    /// Type into the open creator row's boxes.
    pub fn test_set_creator_inputs(&mut self, last: &str, first: &str, cx: &mut Context<Self>) {
        self.field_input.update(cx, |i, cx| i.set_text(last, cx));
        self.creator_first_input.update(cx, |i, cx| i.set_text(first, cx));
    }

    /// Press the mode switch on creator row `index` (`None` for the new-creator row).
    pub fn test_toggle_creator_mode(
        &mut self,
        item_key: &str,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.toggle_creator_mode(item_key, index, cx);
    }

    /// Press Enter in the open creator row.
    pub fn test_commit_creator(&mut self, cx: &mut Context<Self>) {
        self.commit_field_edit(cx);
    }

    /// Press Tab (or Shift-Tab) in the open creator row.
    pub fn test_creator_tab(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.creator_tab(shift, window, cx);
    }

    /// Press the creator-type button on row `index`; the menu opens in the app's pop-up menu.
    pub fn test_click_creator_type(&mut self, item_key: &str, index: usize, cx: &mut Context<Self>) {
        self.open_creator_menu(item_key, index, gpui::point(gpui::px(300.), gpui::px(200.)), cx);
    }

    /// The row being edited (`creator:N` / `creator:new`), if any.
    pub fn test_editing_creator_field(&self, cx: &gpui::App) -> Option<String> {
        self.state
            .read(cx)
            .editing_field
            .clone()
            .filter(|f| f.starts_with("creator:"))
    }

    /// The rich editor, when the open note is being edited with it.
    pub fn test_native_editor(&self) -> Option<Entity<RichTextEditor>> {
        self.native.editor.clone()
    }

    /// True when the open note could not be read by the rich editor and fell back to Markdown.
    pub fn test_native_failed(&self) -> bool {
        self.native.failed.is_some()
    }

    /// True when the rich editor holds edits that are not saved yet.
    pub fn test_native_dirty(&self) -> bool {
        self.native.dirty
    }

    /// The note the rich editor currently holds.
    pub fn test_native_note_key(&self) -> Option<String> {
        self.native.note_key.clone()
    }

    /// The Markdown source box's text.
    pub fn test_markdown_text(&self, cx: &gpui::App) -> String {
        self.note_input.read(cx).text().to_owned()
    }

    /// Make the next opened note count as unreadable by the rich editor.
    pub fn test_force_parse_error(&mut self, on: bool) {
        self.native.force_parse_error = on;
    }

    pub fn test_is_editing(&self) -> bool {
        self.is_note_editing()
    }

    pub fn test_link_panel_open(&self) -> bool {
        self.native_panel == NotePanel::Link
    }

    pub fn test_link_input(&self) -> Entity<ZnTextInput> {
        self.link_input.clone()
    }

    /// Same as clicking "Edit" on a note.
    pub fn test_edit_note(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let html = self.load_note_html(key, cx);
        self.open_note_for_editing(key, &html, window, cx);
    }

    /// The call every toolbar button makes.
    pub fn test_toolbar_command(
        &mut self,
        name: &str,
        args: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.native_command(name, args, window, cx);
    }

    /// Same as clicking the "Save" button (the "View" switch does the same).
    pub fn test_click_save(&mut self, cx: &mut Context<Self>) {
        self.save_active_note(cx);
        self.note_view_mode = NoteViewMode::Rich;
        cx.notify();
    }

    /// Same as clicking "Close" on the note.
    pub fn test_click_close(&mut self, cx: &mut Context<Self>) {
        if self.is_note_editing() {
            self.save_active_note(cx);
        }
        self.open_note_key = None;
        self.note_view_mode = NoteViewMode::Rich;
        self.state.update(cx, |s, cx| {
            s.editing_note_key = None;
            cx.notify();
        });
    }
}
