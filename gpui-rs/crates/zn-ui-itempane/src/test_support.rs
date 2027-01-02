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
        self.note_session.editor.clone()
    }

    /// True when the open note could not be read by the rich editor and fell back to Markdown.
    pub fn test_native_failed(&self) -> bool {
        self.note_session.parse_failed.is_some()
    }

    /// True when the rich editor holds edits that are not saved yet.
    pub fn test_native_dirty(&self) -> bool {
        self.note_session.dirty
    }

    /// The note the rich editor currently holds.
    pub fn test_native_note_key(&self) -> Option<String> {
        self.note_session.note_key.clone()
    }

    /// The Markdown source box's text.
    pub fn test_markdown_text(&self, cx: &gpui::App) -> String {
        self.note_input.read(cx).text().to_owned()
    }

    /// Make the next opened note count as unreadable by the rich editor.
    pub fn test_force_parse_error(&mut self, on: bool) {
        self.note_session.force_parse_error = on;
    }

    pub fn test_is_editing(&self) -> bool {
        self.is_note_editing()
    }

    pub fn test_open_note_key(&self) -> Option<String> {
        self.open_note_key.clone()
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

    /// The size on the file card of attachment `att_key`, in bytes.
    pub fn test_card_size(&self, att_key: &str) -> Option<u64> {
        match self.attachment_previews.state(att_key)? {
            crate::previews::PreviewState::Card { size, .. } => *size,
            _ => None,
        }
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

    /// Lock or unlock scrolling in the PDF previews, as their button does.
    pub fn test_set_lock_preview_scrolling(&mut self, on: bool, cx: &mut Context<Self>) {
        self.set_lock_preview_scrolling(on, cx);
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

    /// Scroll the item pane body, as the reader does, so `y` pixels are above the top of the viewport.
    pub fn test_scroll_body(&self, y: f32) {
        self.section_anchor.borrow_mut().take();
        self.body_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(-y)));
    }

    /// How far down the item pane body is currently scrolled, in pixels.
    pub fn test_body_scroll_y(&self) -> f32 {
        f32::from(-self.body_scroll.offset().y)
    }

    /// How far down a section in a panel of its own is scrolled, in pixels.
    pub fn test_panel_scroll_y(&self) -> f32 {
        f32::from(-self.panel_scroll.offset().y)
    }

    /// The keys of the files that a section shows for the selected item.
    pub fn test_files_of(&self, section: zn_ui_state::ItemSection, cx: &gpui::App) -> Vec<String> {
        let Some(detail) = self.state.read(cx).selected_detail.clone() else { return Vec::new() };
        crate::sections::files_of(self, &detail, section, cx).into_iter().map(|c| c.key).collect()
    }

    /// The attachment held at the top.
    pub fn test_held_attachment(&self) -> Option<String> {
        self.held_attachment.borrow().clone()
    }

    /// How far down the item pane body can be scrolled, in pixels.
    pub fn test_body_max_scroll_y(&self) -> f32 {
        f32::from(self.body_scroll.max_offset().y)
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
        self.click_section_tab(id, cx);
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

    /// How far down the top header PDF preview is currently scrolled, in pixels.
    pub fn test_header_preview_scroll_y(&self) -> f32 {
        f32::from(-self.header_preview_scroll.offset().y)
    }

    /// Maximum scrollable vertical offset of the top header PDF preview, in pixels.
    pub fn test_header_preview_max_scroll_y(&self) -> f32 {
        f32::from(self.header_preview_scroll.max_offset().y).max(0.0)
    }

    /// The drawn pages of an attachment, which the preview at the top shares with those under Files.
    #[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
    pub fn test_header_preview_pages(&self, att_key: &str) -> Vec<usize> {
        self.attachment_previews.cached_pages(att_key)
    }

    /// The attachments whose preview was made ahead.
    #[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
    pub fn test_prepared_previews(&self) -> Vec<String> {
        self.attachment_previews.prepared.keys()
    }

    /// The 0-based row of pages in view in the top header PDF preview.
    pub fn test_header_preview_row(&self) -> usize {
        self.header_preview_row
    }

    /// Expected scroll offset `y` for the top of `row` (0-based) in the top header PDF preview.
    pub fn test_header_preview_row_top(&self, row: usize, cx: &gpui::App) -> Option<f32> {
        let detail = self.state.read(cx).selected_detail.as_ref()?;
        let (_, lay) = self.header_preview_pdf_layout(detail, cx)?;
        Some(lay.row_top(row))
    }

    /// Painted bounds of the top header PDF preview's right-edge scrollbar strip, if scrollable.
    pub fn test_header_preview_scrollbar_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
        *self.header_preview_scrollbar_bounds.borrow()
    }

    /// Painted bounds of the bottom item-pane body's right-edge scrollbar strip, if scrollable.
    pub fn test_body_scrollbar_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
        *self.body_scrollbar_bounds.borrow()
    }

    /// Painted bounds of the top item-pane header's right-edge scrollbar strip, if scrollable.
    pub fn test_header_scrollbar_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
        *self.header_scrollbar_bounds.borrow()
    }

    /// How far down the top item-pane header is currently scrolled, in pixels.
    pub fn test_header_scroll_y(&self) -> f32 {
        f32::from(-self.header_scroll.offset().y)
    }

    /// Maximum scrollable vertical offset of the top item-pane header, in pixels.
    pub fn test_header_max_scroll_y(&self) -> f32 {
        f32::from(self.header_scroll.max_offset().y).max(0.0)
    }

    /// Step the top header PDF preview by `delta` pages (`-1` previous, `+1` next).
    pub fn test_header_preview_step_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.step_header_preview_page(delta, cx);
    }

    /// Current height of the vertically resizable top header, in logical pixels.
    pub fn test_header_height(&self) -> f32 {
        self.header_height
    }

    /// Whether the top header is currently in expanded preview mode (`>= HEADER_STAGE_THRESHOLD_H`
    /// for tall previews, or unclamped for non-tall previews).
    pub fn test_is_header_expanded(&self) -> bool {
        self.header_preview_expanded
    }

    /// Whether the user has customized/expanded the top header height away from default compact.
    pub fn test_header_height_custom(&self) -> bool {
        self.header_height_custom
    }

    /// Last measured `(width, height)` of the item pane root.
    pub fn test_pane_size(&self) -> (f32, f32) {
        self.pane_size.get()
    }

    /// Section tab ids and rendered text labels (`Some(label)` when wide, `None` when narrow)
    /// from the last draw.
    pub fn test_rendered_tab_labels(&self) -> Vec<(String, Option<String>)> {
        self.rendered_tab_labels.borrow().clone()
    }

    /// Expand the top header pane, as clicking or editing the top pane does.
    pub fn test_expand_top_pane(&mut self, cx: &mut Context<Self>) {
        self.click_top_pane(cx);
    }

    /// Press the expand button on the preview.
    pub fn test_expand_preview(&mut self, cx: &mut Context<Self>) {
        self.expand_preview(cx);
    }

    /// Return the top header pane to default compact (`240px`), as clicking/editing below does.
    pub fn test_compact_top_pane(&mut self, cx: &mut Context<Self>) {
        self.click_compact_top_pane(cx);
    }

    /// Reset the header height to default compact (`240px`), as double-clicking the splitter does.
    pub fn test_reset_header_height(&mut self, cx: &mut Context<Self>) {
        self.reset_header_height(cx);
    }
}

// Schema-driven Info rows, the item type list, collections, tag suggestions and related items.
impl ItemPaneView {
    /// The Info rows the last draw showed (field names, top to bottom).
    pub fn test_rendered_info_fields(&self) -> Vec<String> {
        self.rendered_info_fields.borrow().clone()
    }

    /// The tag suggestions the last draw showed under the tag box, each with whether it got a color dot.
    pub fn test_rendered_tag_suggestions(&self) -> Vec<(String, bool)> {
        self.rendered_tag_suggestions.borrow().clone()
    }

    /// The collections the last draw listed in the "Add to collection" picker (keys).
    pub fn test_rendered_collection_choices(&self) -> Vec<String> {
        self.rendered_collection_choices.borrow().clone()
    }

    /// Click the Item Type button.
    pub fn test_toggle_type_picker(&mut self, cx: &mut Context<Self>) {
        self.toggle_type_picker(cx);
    }

    pub fn test_type_picker_open(&self) -> bool {
        self.type_picker_open
    }

    /// How far down the item type dropdown list is currently scrolled, in pixels.
    pub fn test_type_picker_scroll_y(&self) -> f32 {
        f32::from(-self.type_picker_scroll.offset().y)
    }

    pub fn test_type_picker_bounds(&self) -> gpui::Bounds<gpui::Pixels> {
        self.type_picker_scroll.bounds()
    }

    /// Choose an item type in the list under the Item Type row.
    pub fn test_choose_item_type(&mut self, item_key: &str, to: &str, cx: &mut Context<Self>) {
        self.request_item_type_change(item_key, to, cx);
    }

    /// The item type change waiting for the user: the new type and the names of the fields it removes.
    pub fn test_pending_type_change(&self) -> Option<(String, Vec<String>)> {
        self.pending_type_change
            .as_ref()
            .map(|p| (p.plan.to.clone(), p.plan.lost.clone()))
    }

    /// Click "Change Item Type" in the warning.
    pub fn test_confirm_item_type_change(&mut self, cx: &mut Context<Self>) {
        self.confirm_item_type_change(cx);
    }

    /// Click "Cancel" in the warning.
    pub fn test_cancel_item_type_change(&mut self, cx: &mut Context<Self>) {
        self.cancel_item_type_change(cx);
    }

    /// Open an Info field for editing (a click on its value) and leave it open.
    pub fn test_begin_field_edit(
        &mut self,
        field: &str,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_field_edit(field, initial.to_owned(), 13.0, window, cx);
    }

    /// Edit an Info field as the user does: open it, type `value`, press Enter.
    pub fn test_edit_field(
        &mut self,
        field: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_field_edit(field, String::new(), 13.0, window, cx);
        self.field_input.update(cx, |i, cx| i.set_text(value, cx));
        self.commit_field_edit(cx);
    }

    /// Whether the box of the field being edited takes several lines.
    pub fn test_field_input_multiline(&self, cx: &gpui::App) -> bool {
        self.field_input.read(cx).is_multiline()
    }

    /// The text in the box of the field being edited.
    pub fn test_field_input_text(&self, cx: &gpui::App) -> String {
        self.field_input.read(cx).text().to_owned()
    }

    /// Click the "Add" button of the Libraries and Collections section.
    pub fn test_toggle_collection_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_collection_picker(window, cx);
    }

    pub fn test_collection_picker_open(&self) -> bool {
        self.adding_collection
    }

    /// Type into the "Add to collection" picker.
    pub fn test_type_collection_query(&mut self, text: &str, cx: &mut Context<Self>) {
        self.collection_search_input.update(cx, |inp, cx| {
            inp.set_text(text, cx);
            cx.emit(zn_ui_theme::TextInputEvent::Changed(text.to_owned()));
        });
    }

    /// Press Enter in the "Add to collection" picker.
    pub fn test_submit_collection_picker(&mut self, cx: &mut Context<Self>) {
        let text = self.collection_search_input.read(cx).text().to_owned();
        self.collection_search_input
            .update(cx, |_, cx| cx.emit(zn_ui_theme::TextInputEvent::Submit(text)));
    }

    /// What the picker lists now, as full names (`Parent › Child`) in listed order.
    pub fn test_collection_choices(&self, cx: &gpui::App) -> Vec<String> {
        self.collection_choices_now(cx)
            .into_iter()
            .map(|c| c.label())
            .collect()
    }

    /// Click a collection in the picker.
    pub fn test_add_to_collection(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.add_collection_choice(item_key, collection_key, cx);
    }

    /// Click the remove button on a collection row.
    pub fn test_remove_from_collection(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.remove_from_collection(item_key, collection_key, cx);
    }

    /// Type into the tag box.
    pub fn test_type_tag(&mut self, text: &str, cx: &mut Context<Self>) {
        self.tag_input.update(cx, |inp, cx| {
            inp.set_text(text, cx);
            cx.emit(zn_ui_theme::TextInputEvent::Changed(text.to_owned()));
        });
    }

    /// Press Enter in the tag box.
    pub fn test_submit_tag_box(&mut self, cx: &mut Context<Self>) {
        let text = self.tag_input.read(cx).text().to_owned();
        self.tag_input
            .update(cx, |_, cx| cx.emit(zn_ui_theme::TextInputEvent::Submit(text)));
    }

    /// The journals, publishers or places under the field being edited, best first.
    pub fn test_field_suggestions(&self, field: &str, cx: &gpui::App) -> Vec<String> {
        self.field_suggestions(field, cx).iter().map(|s| s.value.clone()).collect()
    }

    /// The names under the creator row being edited, best first.
    pub fn test_creator_suggestions(&self, cx: &gpui::App) -> Vec<String> {
        self.creator_suggestions(cx).iter().map(|c| c.last_name.clone()).collect()
    }

    /// The suggestions under the tag box now, best first.
    pub fn test_tag_suggestions(&self, cx: &gpui::App) -> Vec<String> {
        self.tag_suggestions(cx).into_iter().map(|t| t.tag).collect()
    }

    /// Press `down`, `up` or `tab` in the tag box.
    pub fn test_press_tag_key(&mut self, key: &str, cx: &mut Context<Self>) {
        match key {
            "down" => self.move_tag_suggestion(true, cx),
            "up" => self.move_tag_suggestion(false, cx),
            "tab" => {
                self.accept_tag_suggestion(cx);
            }
            _ => {}
        }
    }

    /// Click suggestion number `index` under the tag box.
    pub fn test_click_tag_suggestion(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tag) = self.tag_suggestions(cx).into_iter().nth(index) {
            self.add_tag_to_open_item(&tag.tag, cx);
        }
    }

    /// Click "Add Related" so its search box shows.
    pub fn test_open_related_picker(&mut self, cx: &mut Context<Self>) {
        self.adding_related = true;
        cx.notify();
    }

    /// Type into the "Add Related" search box.
    pub fn test_type_related_query(&mut self, text: &str, cx: &mut Context<Self>) {
        self.related_search_input.update(cx, |inp, cx| {
            inp.set_text(text, cx);
            cx.emit(zn_ui_theme::TextInputEvent::Changed(text.to_owned()));
        });
    }

    /// Keys of the items the "Add Related" search found.
    pub fn test_related_results(&self) -> Vec<String> {
        self.related_results_now().iter().map(|r| r.key.clone()).collect()
    }

    /// Click an item in the "Add Related" list.
    pub fn test_add_related(&mut self, parent_key: &str, target_key: &str, cx: &mut Context<Self>) {
        self.add_related_item(parent_key, target_key, cx);
    }

    /// Click the remove button on a related item.
    pub fn test_remove_related(&mut self, parent_key: &str, related_key: &str, cx: &mut Context<Self>) {
        self.remove_related_item(parent_key, related_key, cx);
    }
}
