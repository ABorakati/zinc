use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ShapedLine, SharedString,
    Style, Styled, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, point,
    prelude::*, px, relative, size,
};

use crate::tokens::{ThemeTokens, with_alpha};

actions!(
    zn_text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Up,
        Down,
        InsertNewline,
        Paste,
        Cut,
        Copy,
        Enter,
        Escape,
    ]
);

pub fn bind_text_input_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("ZnTextInput")),
        KeyBinding::new("delete", Delete, Some("ZnTextInput")),
        KeyBinding::new("left", Left, Some("ZnTextInput")),
        KeyBinding::new("right", Right, Some("ZnTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("ZnTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("ZnTextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("ZnTextInput")),
        KeyBinding::new("cmd-a", SelectAll, Some("ZnTextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("ZnTextInput")),
        KeyBinding::new("cmd-v", Paste, Some("ZnTextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("ZnTextInput")),
        KeyBinding::new("cmd-c", Copy, Some("ZnTextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("ZnTextInput")),
        KeyBinding::new("cmd-x", Cut, Some("ZnTextInput")),
        KeyBinding::new("home", Home, Some("ZnTextInput")),
        KeyBinding::new("end", End, Some("ZnTextInput")),
        KeyBinding::new("enter", Enter, Some("ZnTextInput")),
        KeyBinding::new("shift-enter", InsertNewline, Some("ZnTextInput")),
        KeyBinding::new("up", Up, Some("ZnTextInput")),
        KeyBinding::new("down", Down, Some("ZnTextInput")),
        KeyBinding::new("escape", Escape, Some("ZnTextInput")),
    ]);
}

#[derive(Debug, Clone)]
pub enum TextInputEvent {
    Changed(String),
    Submit(String),
    Cancel,
}

/// Reusable single-line text input entity built directly on GPUI's `EntityInputHandler`.
pub struct ZnTextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    /// Shaped lines as painted: (byte offset of the line start, line).
    last_lines: Vec<(usize, ShapedLine)>,
    last_first_line: usize,
    last_line_h: Pixels,
    multiline: bool,
    last_bounds: Option<Bounds<Pixels>>,
    last_x_offset: Pixels,
    is_selecting: bool,
    pub font_size: f32,
    pub transparent_bg: bool,
    pub custom_bg: Option<Hsla>,
    pub bordered: bool,
    aria_label: Option<SharedString>,
    search_role: bool,
    password: bool,
}

impl EventEmitter<TextInputEvent> for ZnTextInput {}

impl ZnTextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            content: String::new(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_lines: Vec::new(),
            last_first_line: 0,
            last_line_h: px(18.),
            multiline: false,
            last_bounds: None,
            last_x_offset: px(0.),
            is_selecting: false,
            font_size: 13.0,
            transparent_bg: false,
            custom_bg: None,
            bordered: false,
            aria_label: None,
            search_role: false,
            password: false,
        }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.content = value.into();
        let len = self.content.len();
        self.selected_range = len..len;
        self
    }

    /// Opt in to several lines: Shift+Enter inserts a newline, Enter still submits,
    /// pasted line breaks are kept, and Up/Down move between lines.
    pub fn with_multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Switch between one line and several lines at run time (see [`Self::with_multiline`]), for
    /// an input that edits a one-line field now and a many-line field next.
    pub fn set_multiline(&mut self, multiline: bool, cx: &mut Context<Self>) {
        if self.multiline != multiline {
            self.multiline = multiline;
            cx.notify();
        }
    }

    /// Whether the input currently holds several lines (see [`Self::set_multiline`]).
    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub fn with_transparent_bg(mut self) -> Self {
        self.transparent_bg = true;
        self
    }

    pub fn with_bordered(mut self) -> Self {
        self.bordered = true;
        self
    }

    pub fn with_font_size(mut self, px_size: f32) -> Self {
        self.font_size = px_size;
        self
    }

    pub fn with_aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn set_aria_label(&mut self, label: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.aria_label = Some(label.into());
        cx.notify();
    }

    pub fn with_search_role(mut self) -> Self {
        self.search_role = true;
        self
    }

    /// Hides what is typed: on screen, from screen readers and from the clipboard.
    pub fn with_password(mut self) -> Self {
        self.password = true;
        self
    }

    /// The text as it may be shown.
    fn shown(&self) -> String {
        if self.password {
            mask(&self.content)
        } else {
            self.content.clone()
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Returns `true` when the current input text has right-to-left base direction.
    pub fn is_rtl(&self) -> bool {
        !self.content.is_empty() && crate::bidi::is_rtl(&self.content)
    }

    fn clamp_char_boundary(&self, offset: usize) -> usize {
        clamp_str_char_boundary(&self.content, offset)
    }

    pub fn set_text(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        let v = value.into();
        if self.content == v {
            return;
        }
        self.content = v;
        let len = self.content.len();
        self.selected_range = len..len;
        self.marked_range = None;
        cx.notify();
    }

    /// Select all the text, so typing replaces it (as when Find opens again on its last search).
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        let clamped = self.clamp_char_boundary(offset);
        self.content[..clamped]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let clamped = self.clamp_char_boundary(offset);
        self.content[clamped..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| clamped + i)
            .unwrap_or(self.content.len())
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_char_boundary(offset);
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_char_boundary(offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn line_start(&self, offset: usize) -> usize {
        let o = self.clamp_char_boundary(offset);
        self.content[..o].rfind('\n').map(|i| i + 1).unwrap_or(0)
    }

    fn line_end(&self, offset: usize) -> usize {
        let o = self.clamp_char_boundary(offset);
        self.content[o..].find('\n').map(|i| o + i).unwrap_or(self.content.len())
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let Some(bounds) = self.last_bounds.as_ref() else {
            return 0;
        };
        if self.last_lines.is_empty() {
            return 0;
        }
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        let row = (((position.y - bounds.top()) / self.last_line_h).floor().max(0.) as usize)
            + self.last_first_line;
        let (start, line) = &self.last_lines[row.min(self.last_lines.len() - 1)];
        let idx = start + line.closest_index_for_x(position.x - bounds.left() - self.last_x_offset);
        self.clamp_char_boundary(idx).min(self.line_end(*start))
    }

    fn vertical_move(&mut self, up: bool, cx: &mut Context<Self>) {
        let cursor = self.cursor_offset();
        let ls = self.line_start(cursor);
        let col = self.content[ls..cursor].chars().count();
        let target_start = if up {
            if ls == 0 {
                return self.move_to(0, cx);
            }
            self.line_start(ls - 1)
        } else {
            let le = self.line_end(cursor);
            if le >= self.content.len() {
                return self.move_to(self.content.len(), cx);
            }
            le + 1
        };
        let target_end = self.line_end(target_start);
        let off = self.content[target_start..target_end]
            .char_indices()
            .nth(col)
            .map(|(i, _)| target_start + i)
            .unwrap_or(target_end);
        self.move_to(off, cx);
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.vertical_move(true, cx);
        } else {
            cx.propagate();
        }
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.vertical_move(false, cx);
        } else {
            cx.propagate();
        }
    }

    fn insert_newline(&mut self, _: &InsertNewline, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        } else {
            cx.propagate();
        }
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_start(self.cursor_offset()), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_end(self.cursor_offset()), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = if self.multiline {
                text.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                text.replace(['\r', '\n'], " ")
            };
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.password && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.password && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Submit(self.content.clone()));
    }

    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Cancel);
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }
}

impl EntityInputHandler for ZnTextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.shown()[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content = format!(
            "{}{}{}",
            &self.content[0..range.start],
            new_text,
            &self.content[range.end..]
        );
        let new_pos = range.start + new_text.len();
        self.selected_range = new_pos..new_pos;
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.content.clone()));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content = format!(
            "{}{}{}",
            &self.content[0..range.start],
            new_text,
            &self.content[range.end..]
        );
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .map(|nr| (nr.start + range.start)..(nr.end + range.start))
            .unwrap_or_else(|| (range.start + new_text.len())..(range.start + new_text.len()));
        cx.emit(TextInputEvent::Changed(self.content.clone()));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let row = self
            .last_lines
            .iter()
            .rposition(|(st, _)| *st <= range.start)?;
        let (st, line) = &self.last_lines[row];
        let end = range.end.min(self.line_end(*st)).max(range.start);
        let x0 = line.x_for_index(range.start - st);
        let x1 = line.x_for_index(end - st);
        let top = bounds.top() + self.last_line_h * (row.saturating_sub(self.last_first_line) as f32);
        let left_x = bounds.left() + self.last_x_offset + x0.min(x1);
        let right_x = bounds.left() + self.last_x_offset + x0.max(x1);
        Some(Bounds::from_corners(
            point(left_x, top),
            point(right_x, top + self.last_line_h),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let local = bounds.localize(&point)?;
        let row = ((local.y / self.last_line_h).floor().max(0.) as usize) + self.last_first_line;
        let (st, line) = self.last_lines.get(row.min(self.last_lines.len().checked_sub(1)?))?;
        let utf8_index = st + line.index_for_x(local.x - self.last_x_offset)?;
        Some(self.offset_to_utf16(self.clamp_char_boundary(utf8_index)))
    }
}

struct TextElement {
    input: Entity<ZnTextInput>,
    placeholder_color: Hsla,
    caret_color: Hsla,
    selection_color: Hsla,
}

struct PrepaintState {
    lines: Vec<(usize, ShapedLine)>,
    first_line: usize,
    x_offset: Pixels,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
}

const MULTILINE_MIN_ROWS: usize = 3;
const MULTILINE_MAX_ROWS: usize = 7;

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.read(cx);
        let rows = if input.multiline {
            (input.content.matches('\n').count() + 1)
                .clamp(MULTILINE_MIN_ROWS, MULTILINE_MAX_ROWS)
        } else {
            1
        };
        style.size.height = (window.line_height() * rows as f32).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content: SharedString = input.shown().into();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), self.placeholder_color)
        } else {
            (content, style.color)
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let lh = window.line_height();
        let is_rtl = !input.multiline && !input.password && !input.content.is_empty() && crate::bidi::is_rtl(&input.content);
        let marked = input.marked_range.clone();

        let mut lines: Vec<(usize, ShapedLine)> = Vec::new();
        let mut start = 0usize;
        let text: &str = display_text.as_ref();
        let segments: Vec<&str> = if input.multiline && !input.content.is_empty() {
            text.split('\n').collect()
        } else {
            vec![text]
        };
        for seg in segments {
            let end = start + seg.len();
            let base = TextRun {
                len: 0,
                font: style.font(),
                color: text_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut runs: Vec<TextRun> = Vec::new();
            match marked.as_ref().filter(|m| m.start < end && m.end > start && !input.content.is_empty()) {
                Some(m) => {
                    let ms = m.start.max(start) - start;
                    let me = m.end.min(end) - start;
                    runs.push(TextRun { len: ms, ..base.clone() });
                    runs.push(TextRun {
                        len: me - ms,
                        underline: Some(UnderlineStyle {
                            color: Some(base.color),
                            thickness: px(1.0),
                            wavy: false,
                        }),
                        ..base.clone()
                    });
                    runs.push(TextRun { len: seg.len() - me, ..base.clone() });
                    runs.retain(|r| r.len > 0);
                }
                None => {
                    if !seg.is_empty() {
                        runs.push(TextRun { len: seg.len(), ..base });
                    }
                }
            }
            let line = window
                .text_system()
                .shape_line(SharedString::from(seg.to_string()), font_size, &runs, None);
            lines.push((start, line));
            start = end + 1;
        }

        let empty = input.content.is_empty();
        let cursor_row = if empty {
            0
        } else {
            lines
                .iter()
                .rposition(|(st, _)| *st <= cursor)
                .unwrap_or(0)
        };
        let first_line = if lines.len() > MULTILINE_MAX_ROWS {
            (cursor_row + 1).saturating_sub(MULTILINE_MAX_ROWS)
        } else {
            0
        };

        let x_offset = if is_rtl && lines[0].1.width < bounds.size.width {
            bounds.size.width - lines[0].1.width
        } else {
            px(0.)
        };

        let row_top = |row: usize| bounds.top() + lh * (row.saturating_sub(first_line) as f32);
        let mut selections = Vec::new();
        let mut cursor_quad = None;
        if selected_range.is_empty() || empty {
            let (st, line) = &lines[cursor_row];
            let cx_pos = if empty { px(0.) } else { line.x_for_index(cursor - st) };
            cursor_quad = Some(fill(
                Bounds::new(
                    point(bounds.left() + x_offset + cx_pos, row_top(cursor_row) + px(1.)),
                    size(px(1.5), (lh - px(2.)).max(px(12.))),
                ),
                self.caret_color,
            ));
        } else {
            for (row, (st, line)) in lines.iter().enumerate() {
                let end = input.line_end(*st);
                let a = selected_range.start.max(*st);
                let b = selected_range.end.min(end);
                if a > b || (a == b && !(selected_range.start <= *st && selected_range.end > end)) {
                    continue;
                }
                let x0 = line.x_for_index(a - st);
                let x1 = line.x_for_index(b - st);
                // A selected line break shows as a small extra block after the line.
                let extra = if selected_range.end > end && selected_range.start <= end {
                    px(4.)
                } else {
                    px(0.)
                };
                selections.push((
                    row,
                    fill(
                        Bounds::from_corners(
                            point(bounds.left() + x_offset + x0.min(x1), row_top(row)),
                            point(bounds.left() + x_offset + x0.max(x1) + extra, row_top(row) + lh),
                        ),
                        self.selection_color,
                    ),
                ));
            }
        }

        PrepaintState {
            lines,
            first_line,
            x_offset,
            cursor: cursor_quad,
            selections: selections
                .into_iter()
                .filter(|(r, _)| *r >= first_line && *r < first_line + MULTILINE_MAX_ROWS)
                .map(|(_, q)| q)
                .collect(),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        for selection in prepaint.selections.drain(..) {
            window.paint_quad(selection);
        }
        let lh = window.line_height();
        let first = prepaint.first_line;
        for (i, (_, line)) in prepaint.lines.iter().enumerate().skip(first).take(MULTILINE_MAX_ROWS) {
            let _ = line.paint(
                point(
                    bounds.origin.x + prepaint.x_offset,
                    bounds.origin.y + lh * ((i - first) as f32),
                ),
                lh,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if focus_handle.is_focused(window) {
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        }
        let lines = std::mem::take(&mut prepaint.lines);
        let x_offset = prepaint.x_offset;
        self.input.update(cx, |input, _cx| {
            input.last_lines = lines;
            input.last_first_line = first;
            input.last_line_h = lh;
            input.last_bounds = Some(bounds);
            input.last_x_offset = x_offset;
        });
    }
}

impl Focusable for ZnTextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ZnTextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let focused = self.focus_handle.is_focused(window);
        let line_h = (self.font_size * 1.4).round().max(18.0);
        let ring = crate::primitives::focus_ring_shadows(&theme);
        let a11y_role = if self.search_role {
            gpui::Role::SearchInput
        } else if self.multiline {
            gpui::Role::MultilineTextInput
        } else {
            gpui::Role::TextInput
        };
        let a11y_label = self
            .aria_label
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| (!self.placeholder.is_empty()).then(|| self.placeholder.clone()));

        let mut root = div()
            .id(ElementId::NamedInteger(
                SharedString::from("zn-text-input"),
                cx.entity_id().as_non_zero_u64().get(),
            ))
            .role(a11y_role)
            .aria_value(self.shown())
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .key_context("ZnTextInput")
            .track_focus(&self.focus_handle)
            // Without a background of its own it sits in a box that belongs to its parent: there
            // the caret shows the focus, and a ring would cut through that box.
            .when(!self.transparent_bg, |d| d.focus_visible(move |s| s.shadow(ring)))
            .cursor(CursorStyle::IBeam)
            .font_family(theme.font_sans.clone())
            .text_size(px(self.font_size * theme.scale))
            .line_height(px(line_h * theme.scale))
            .text_color(theme.foreground)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::insert_newline))
            .on_action(cx.listener(Self::escape))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move));

        if let Some(label) = a11y_label {
            root = root.aria_label(label);
        }
        if !self.placeholder.is_empty() {
            root = root.aria_placeholder(self.placeholder.clone());
        }

        if let Some(bg) = self.custom_bg {
            root = root.bg(bg);
        } else if !self.transparent_bg {
            root = root.bg(theme.background);
        }

        if self.bordered {
            root = if self.multiline {
                root.items_start().py(px(5.0))
            } else {
                root.h(px(30.0))
            };
            root = root
                .px(px(8.0))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(if focused { theme.primary } else { theme.input });
        }

        root.child(TextElement {
            input: cx.entity(),
                placeholder_color: theme.muted_foreground,
            caret_color: theme.primary,
            selection_color: with_alpha(theme.primary, 0.22),
        })
    }
}

fn clamp_str_char_boundary(s: &str, offset: usize) -> usize {
    let mut i = offset.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// One star for each byte, so that every position in the text is also one in the stars. An accented
/// letter therefore shows as two.
fn mask(s: &str) -> String {
    "*".repeat(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_is_shown_as_stars() {
        assert_eq!(mask("a\u{e9}z"), "****");
        assert_eq!(mask(""), "");
    }

    #[test]
    fn clamp_char_boundary_handles_rtl_and_multibyte_utf8() {
        let arabic = "العربية 2026";
        assert!(crate::bidi::is_rtl(arabic));
        for i in 0..=arabic.len() + 4 {
            let clamped = clamp_str_char_boundary(arabic, i);
            assert!(arabic.is_char_boundary(clamped));
            assert!(clamped <= arabic.len());
        }

        let ltr = "Hello world";
        assert!(!crate::bidi::is_rtl(ltr));
        assert_eq!(clamp_str_char_boundary(ltr, 5), 5);
        assert_eq!(clamp_str_char_boundary(ltr, 99), ltr.len());
    }
}
