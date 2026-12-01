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

impl ItemPaneView {
    /// What the last draw showed: the sections of this view, top to bottom.
    pub fn test_rendered_sections(&self) -> Vec<zn_ui_state::ItemSection> {
        self.rendered_sections.clone()
    }

    /// The abstract text the last draw showed, when the Abstract section was drawn.
    pub fn test_rendered_abstract(&self) -> Option<String> {
        self.rendered_abstract.clone()
    }

    /// Drop `dragged` on the section `before` (the end of the list for `None`), as a drag does.
    pub fn test_drop_section_before(
        &mut self,
        dragged: zn_ui_state::ItemSection,
        before: Option<zn_ui_state::ItemSection>,
        cx: &mut Context<Self>,
    ) {
        self.drop_section_before(dragged, before, cx);
    }

    /// The preview shown for attachment `att_key`: `pdf`, `image`, `card`, `missing` or
    /// `loading` (`None` before it was asked for).
    pub fn test_preview_kind(&self, att_key: &str) -> Option<&'static str> {
        self.attachment_previews.state(att_key).map(|s| s.name())
    }
}

impl ItemPaneView {
    /// The shared app state this view shows.
    pub fn test_state(&self) -> Entity<zn_ui_state::AppState> {
        self.state.clone()
    }
}

impl ItemPaneView {
    /// PDF preview of `att_key`: `(page width in px, first page drawn in the strip, last page
    /// drawn + 1, number of pages)` as of the last draw.
    pub fn test_pdf_preview_layout(&self, att_key: &str) -> Option<(f32, usize, usize, usize)> {
        self.attachment_previews
            .layout_note(att_key)
            .map(|n| (n.page_w, n.first, n.last, n.pages))
    }

    /// Width the preview area measured at the last draw.
    pub fn test_pdf_preview_pane_width(&self) -> Option<f32> {
        self.attachment_previews.measured_width()
    }

    /// Pages of `att_key` that have been drawn and kept, in order.
    pub fn test_pdf_preview_cached_pages(&self, att_key: &str) -> Vec<usize> {
        self.attachment_previews.cached_pages(att_key)
    }

    /// Width in pixels of the drawn bitmap of page `page` (0-based).
    pub fn test_pdf_preview_bitmap_width(&self, att_key: &str, page: usize) -> Option<i32> {
        self.attachment_previews.cached_page_width(att_key, page)
    }

    /// Scroll the PDF preview of `att_key` so `y` pixels of its pages are above the strip.
    pub fn test_scroll_pdf_preview(&self, att_key: &str, y: f32) {
        if let Some(h) = self.attachment_previews.scroll_handle(att_key) {
            h.set_offset(gpui::point(gpui::px(0.), gpui::px(-y)));
        }
    }

    /// How far down the PDF preview of `att_key` is scrolled, in pixels.
    pub fn test_pdf_preview_scroll(&self, att_key: &str) -> f32 {
        self.attachment_previews
            .scroll_handle(att_key)
            .map_or(0.0, |h| f32::from(-h.offset().y))
    }

    /// Choose "Fit to width" on or off, as clicking it does.
    pub fn test_set_fit_width(&mut self, on: bool, cx: &mut Context<Self>) {
        self.set_fit_width(on, cx);
    }

    pub fn test_fit_width(&self) -> bool {
        crate::previews::fit_width()
    }
}

impl ItemPaneView {
    /// Drop creator row `from` onto row `to`, as dragging its grip handle does.
    pub fn test_drop_creator(
        &mut self,
        item_key: &str,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        self.move_creator_row(item_key, from, to, cx);
    }

    /// Scroll the item pane body so `y` pixels are above the top of the viewport.
    pub fn test_scroll_body(&self, y: f32) {
        self.body_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(-y)));
    }

    /// How far down the item pane body is currently scrolled, in pixels.
    pub fn test_body_scroll_y(&self) -> f32 {
        f32::from(-self.body_scroll.offset().y)
    }

    /// Measured vertical offset (relative to the top of the body viewport) of section child `index`.
    pub fn test_section_top_offset(&self, index: usize) -> Option<f32> {
        let viewport_top = f32::from(self.body_scroll.bounds().top());
        self.body_scroll
            .bounds_for_item(index)
            .map(|b| f32::from(b.top()) - viewport_top)
    }

    /// Active section id shown in the section tab strip.
    pub fn test_active_section(&self, cx: &gpui::App) -> String {
        self.state.read(cx).active_itempane_section.clone()
    }

    /// Click a section tab by id.
    pub fn test_jump_to_section(&mut self, id: &str, cx: &mut Context<Self>) {
        self.jump_to_section(id, cx);
    }

    /// Layout bounds of each child in the header's action button row from the last draw.
    pub fn test_action_row_bounds(&self) -> Vec<gpui::Bounds<gpui::Pixels>> {
        self.action_row_bounds.borrow().clone()
    }

    /// Click the header's "+N more" / "Show fewer" pill.
    pub fn test_toggle_header_authors(&mut self, cx: &mut Context<Self>) {
        self.header_authors_expanded = !self.header_authors_expanded;
        cx.notify();
    }

    pub fn test_header_authors_expanded(&self) -> bool {
        self.header_authors_expanded
    }

    /// The author list text rendered in the header on the last draw.
    pub fn test_rendered_header_authors(&self) -> Option<String> {
        self.rendered_header_authors.borrow().clone()
    }

    /// The label on the header's "+N more" / "Show fewer" pill on the last draw, if shown.
    pub fn test_rendered_header_more_label(&self) -> Option<String> {
        self.rendered_header_more_label.borrow().clone()
    }
}
