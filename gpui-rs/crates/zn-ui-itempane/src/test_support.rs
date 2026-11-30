//! Accessors for the headless UI tests (`zn-ui-tests`). Not compiled into the app.

use gpui::{Context, Entity, Window};
use serde_json::Value;
use zn_ui_richtext::RichTextEditor;
use zn_ui_theme::ZnTextInput;

use crate::{ItemPaneView, NoteViewMode, note_toolbar::NotePanel};

impl ItemPaneView {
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
