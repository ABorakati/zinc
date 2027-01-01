use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ShapedLine, SharedString,
    Style, Styled, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, point,
    prelude::*, px, relative, size,
};

use zn_richtext::editor::core::{next_grapheme, next_word, prev_grapheme, prev_word, word_at};

use crate::tokens::{ThemeTokens, is_macos_platform, with_alpha};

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
        SelectHome,
        SelectEnd,
        TextStart,
        TextEnd,
        SelectTextStart,
        SelectTextEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordBack,
        DeleteWordForward,
        DeleteToLineStart,
        DeleteToLineEnd,
        Undo,
        Redo,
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

/// The keys of every text field. On macOS they are those of the system's own text fields, as in the note editor.
/// Whether the keyboard is in a text field: one of Zinc's, the note editor, or one of the Ely
/// library that AI Chat uses. A key that also means something to the view behind it, such as the
/// space bar in the PDF reader, then belongs to the field.
pub fn is_typing(window: &Window) -> bool {
    window.context_stack().iter().any(|context| {
        ["ZnTextInput", "RichText", "ElyInput", "ElyEditor"]
            .iter()
            .any(|field| context.contains(field))
    })
}

pub fn bind_text_input_keys(cx: &mut App) {
    cx.bind_keys(bindings(is_macos_platform()));
}

fn bindings(mac: bool) -> Vec<KeyBinding> {
    let c = Some("ZnTextInput");
    let mut b = vec![
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("cmd-a", SelectAll, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("cmd-v", Paste, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("cmd-c", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("cmd-x", Cut, c),
        KeyBinding::new("cmd-z", Undo, c),
        KeyBinding::new("cmd-shift-z", Redo, c),
        KeyBinding::new("cmd-y", Redo, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("ctrl-home", TextStart, c),
        KeyBinding::new("ctrl-end", TextEnd, c),
        KeyBinding::new("ctrl-shift-home", SelectTextStart, c),
        KeyBinding::new("ctrl-shift-end", SelectTextEnd, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("shift-enter", InsertNewline, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("escape", Escape, c),
    ];
    if mac {
        b.extend([
            KeyBinding::new("alt-left", WordLeft, c),
            KeyBinding::new("alt-right", WordRight, c),
            KeyBinding::new("alt-shift-left", SelectWordLeft, c),
            KeyBinding::new("alt-shift-right", SelectWordRight, c),
            KeyBinding::new("alt-backspace", DeleteWordBack, c),
            KeyBinding::new("alt-delete", DeleteWordForward, c),
            KeyBinding::new("cmd-left", Home, c),
            KeyBinding::new("cmd-right", End, c),
            KeyBinding::new("cmd-shift-left", SelectHome, c),
            KeyBinding::new("cmd-shift-right", SelectEnd, c),
            KeyBinding::new("cmd-up", TextStart, c),
            KeyBinding::new("cmd-down", TextEnd, c),
            KeyBinding::new("cmd-shift-up", SelectTextStart, c),
            KeyBinding::new("cmd-shift-down", SelectTextEnd, c),
            KeyBinding::new("cmd-backspace", DeleteToLineStart, c),
            KeyBinding::new("ctrl-a", Home, c),
            KeyBinding::new("ctrl-e", End, c),
            KeyBinding::new("ctrl-b", Left, c),
            KeyBinding::new("ctrl-f", Right, c),
            KeyBinding::new("ctrl-p", Up, c),
            KeyBinding::new("ctrl-n", Down, c),
            KeyBinding::new("ctrl-h", Backspace, c),
            KeyBinding::new("ctrl-d", Delete, c),
            KeyBinding::new("ctrl-k", DeleteToLineEnd, c),
        ]);
    } else {
        b.extend([
            KeyBinding::new("ctrl-a", SelectAll, c),
            KeyBinding::new("ctrl-z", Undo, c),
            KeyBinding::new("ctrl-y", Redo, c),
            KeyBinding::new("ctrl-shift-z", Redo, c),
            KeyBinding::new("ctrl-left", WordLeft, c),
            KeyBinding::new("ctrl-right", WordRight, c),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
            KeyBinding::new("ctrl-backspace", DeleteWordBack, c),
            KeyBinding::new("ctrl-delete", DeleteWordForward, c),
            KeyBinding::new("ctrl-shift-backspace", DeleteToLineStart, c),
        ]);
    }
    b
}

#[derive(Debug, Clone)]
pub enum TextInputEvent {
    Changed(String),
    Submit(String),
    Cancel,
}

/// The text and the selection at one moment, for Undo and Redo.
#[derive(Clone)]
struct Snapshot {
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

/// The last change, when the next one can belong to the same Undo step.
#[derive(Clone, Copy, PartialEq)]
enum LastEdit {
    /// Letters were typed up to here.
    Typed(usize),
    /// Letters were deleted, and the cursor is here.
    Deleted(usize),
}

const UNDO_STEPS: usize = 100;
/// Every step is a copy of the text: a long note gets fewer of them.
const UNDO_BYTES: usize = 4 * 1024 * 1024;

/// Reusable single-line text input entity built directly on GPUI's `EntityInputHandler`.
pub struct ZnTextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    undo_steps: Vec<Snapshot>,
    redo_steps: Vec<Snapshot>,
    last_edit: Option<LastEdit>,
    /// The text before an input method began to compose.
    before_composing: Option<Snapshot>,
    /// "Select all" leaves the text where it is, unlike a selection that ends at the cursor.
    selected_all: bool,
    /// Shaped lines as painted: (byte offset of the line start, line).
    last_lines: Vec<(usize, ShapedLine)>,
    last_first_line: usize,
    last_line_h: Pixels,
    multiline: bool,
    last_bounds: Option<Bounds<Pixels>>,
    last_x_offset: Pixels,
    /// Horizontal offset at click 1, so click 2 still targets the clicked word if click 1 scrolled.
    last_click_x_offset: Option<(Point<Pixels>, Pixels)>,
    is_selecting: bool,
    pub font_size: f32,
    pub transparent_bg: bool,
    pub custom_bg: Option<Hsla>,
    pub bordered: bool,
    aria_label: Option<SharedString>,
    search_role: bool,
    password: bool,
    read_only: bool,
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
            undo_steps: Vec::new(),
            redo_steps: Vec::new(),
            last_edit: None,
            before_composing: None,
            selected_all: false,
            last_lines: Vec::new(),
            last_first_line: 0,
            last_line_h: px(18.),
            multiline: false,
            last_bounds: None,
            last_x_offset: px(0.),
            last_click_x_offset: None,
            is_selecting: false,
            font_size: 13.0,
            transparent_bg: false,
            custom_bg: None,
            bordered: false,
            aria_label: None,
            search_role: false,
            password: false,
            read_only: false,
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

    /// Text to select and copy, which cannot be changed.
    pub fn with_read_only(mut self) -> Self {
        self.read_only = true;
        self.transparent_bg = true;
        self.focus_handle = self.focus_handle.tab_stop(false);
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
        // Also for the same text: the field can show another item now.
        self.forget_edits();
        self.put_text(value.into(), cx);
    }

    /// Change the whole text for the person who edits it, who can undo it.
    pub fn replace_text(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        let v = value.into();
        self.marked_range = None;
        // While composing, the step goes back to the text before the composition.
        match self.before_composing.take() {
            Some(before) if before.content != v => self.add_undo_step(before),
            Some(_) => {}
            None => self.remember_edit(&(0..self.content.len()), &v),
        }
        self.last_edit = None;
        self.put_text(v, cx);
    }

    fn put_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.content = text;
        let len = self.content.len();
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    /// Undo goes back no further than the text of now: the field may edit something else from here on.
    fn forget_edits(&mut self) {
        self.undo_steps.clear();
        self.redo_steps.clear();
        self.last_edit = None;
        self.before_composing = None;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    fn add_undo_step(&mut self, step: Snapshot) {
        self.redo_steps.clear();
        self.undo_steps.push(step);
        let mut bytes: usize = self.undo_steps.iter().map(|s| s.content.len()).sum();
        let mut old = 0;
        while old + 1 < self.undo_steps.len() && (self.undo_steps.len() - old > UNDO_STEPS || bytes > UNDO_BYTES) {
            bytes -= self.undo_steps[old].content.len();
            old += 1;
        }
        self.undo_steps.drain(..old);
    }

    /// What an input method composed is one step, unless it was given up.
    fn finish_composing(&mut self) {
        self.marked_range = None;
        if let Some(before) = self.before_composing.take().filter(|b| b.content != self.content) {
            self.add_undo_step(before);
            self.last_edit = None;
        }
    }

    /// Remember the text before `new_text` replaces `range`. Typing a word is one step, and so is deleting letter by
    /// letter.
    fn remember_edit(&mut self, range: &Range<usize>, new_text: &str) {
        // A password is kept nowhere but in the field.
        if self.password || self.content[range.clone()] == *new_text {
            return;
        }
        let mut letters = new_text.chars();
        let one_letter = letters.next().is_some_and(|c| !c.is_whitespace()) && letters.next().is_none();
        let edit = if one_letter {
            Some(LastEdit::Typed(range.start + new_text.len()))
        } else if new_text.is_empty() && next_grapheme(&self.content, range.start) == range.end {
            Some(LastEdit::Deleted(range.start))
        } else {
            None
        };
        let goes_on = match (self.last_edit, edit) {
            (Some(LastEdit::Typed(at)), Some(LastEdit::Typed(_))) => range.is_empty() && at == range.start,
            (Some(LastEdit::Deleted(at)), Some(LastEdit::Deleted(_))) => at == range.start || at == range.end,
            _ => false,
        };
        self.last_edit = edit;
        if !goes_on {
            self.add_undo_step(self.snapshot());
        }
    }

    fn restore(&mut self, step: Snapshot, cx: &mut Context<Self>) {
        self.content = step.content;
        self.selected_range = step.selected_range;
        self.selection_reversed = step.selection_reversed;
        self.marked_range = None;
        self.last_edit = None;
        cx.emit(TextInputEvent::Changed(self.content.clone()));
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if self.password {
            return;
        }
        self.finish_composing();
        if let Some(step) = self.undo_steps.pop() {
            self.redo_steps.push(self.snapshot());
            self.restore(step, cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.password {
            return;
        }
        self.finish_composing();
        if let Some(step) = self.redo_steps.pop() {
            self.undo_steps.push(self.snapshot());
            self.restore(step, cx);
        }
    }

    /// Select all the text, so typing replaces it (as when Find opens again on its last search).
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selected_all = true;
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
        prev_grapheme(&self.content, self.clamp_char_boundary(offset))
    }

    fn next_boundary(&self, offset: usize) -> usize {
        next_grapheme(&self.content, self.clamp_char_boundary(offset))
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_char_boundary(offset);
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        cx.notify();
    }

    fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let full = !self.content.is_empty() && range == (0..self.content.len());
        self.move_to(range.start, cx);
        self.select_to(range.end, cx);
        if full {
            self.selected_all = true;
        }
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_all = false;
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

    fn x_offset_for_click(&self, position: Point<Pixels>) -> Pixels {
        self.last_click_x_offset
            .filter(|(p, _)| (p.x - position.x).abs() <= px(4.) && (p.y - position.y).abs() <= px(4.))
            .map_or(self.last_x_offset, |(_, offset)| offset)
    }

    /// The word under the mouse. Outside a line's text it picks the word at that edge.
    fn word_at_mouse_position(&self, position: Point<Pixels>, x_offset: Pixels) -> Range<usize> {
        // A password does not show where its words are.
        if self.password {
            return 0..self.content.len();
        }
        let line = if self.multiline {
            let nearest = self.index_for_mouse_position(position);
            self.line_start(nearest)..self.line_end(nearest)
        } else {
            0..self.content.len()
        };
        if line.is_empty() {
            return line;
        }
        let is_rtl = !self.multiline && crate::bidi::is_rtl(&self.content[line.clone()]);
        let end_word = || self.previous_boundary(line.end).max(line.start);
        let x = self.last_bounds.map(|b| position.x - b.left() - x_offset);
        // The letter under the mouse, not the nearest gap between two letters: at the right half
        // of a word's last letter that gap already belongs to what follows.
        let under = self
            .last_lines
            .iter()
            .find(|(start, _)| *start == line.start)
            .zip(x)
            .map(|((start, shaped), x)| {
                if x <= px(0.) {
                    if is_rtl { end_word() } else { line.start }
                } else if x >= shaped.width {
                    if is_rtl { line.start } else { end_word() }
                } else {
                    shaped
                        .index_for_x(x)
                        .map(|i| start + i)
                        .unwrap_or_else(|| if is_rtl { line.start } else { end_word() })
                }
            })
            .unwrap_or_else(end_word);
        let word = word_at(&self.content[line.clone()], under.saturating_sub(line.start));
        line.start + word.start..line.start + word.end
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
        self.selected_all = true;
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_start(self.cursor_offset()), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_end(self.cursor_offset()), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_start(self.cursor_offset()), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_end(self.cursor_offset()), cx);
    }

    fn text_start(&mut self, _: &TextStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn text_end(&mut self, _: &TextEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_text_start(&mut self, _: &SelectTextStart, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_text_end(&mut self, _: &SelectTextEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    /// The start of the word before the cursor. A password does not show where its words are.
    fn word_before(&self) -> usize {
        if self.password { 0 } else { prev_word(&self.content, self.cursor_offset()) }
    }

    /// The end of the word after the cursor.
    fn word_after(&self) -> usize {
        if self.password { self.content.len() } else { next_word(&self.content, self.cursor_offset()) }
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word_before(), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word_after(), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word_before(), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word_after(), cx);
    }

    /// Delete the selection, or the text between the cursor and `to` when nothing is selected.
    fn delete_to(&mut self, to: usize, cx: &mut Context<Self>) {
        let cursor = self.cursor_offset();
        let range = if self.selected_range.is_empty() {
            to.min(cursor)..to.max(cursor)
        } else {
            self.selected_range.clone()
        };
        if !range.is_empty() || self.marked_range.is_some() {
            self.replace(self.marked_range.clone().unwrap_or(range), "", cx);
        }
    }

    fn replace(&mut self, range: Range<usize>, new_text: &str, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.marked_range.is_none() {
            self.remember_edit(&range, new_text);
        }
        self.content.replace_range(range.clone(), new_text);
        let new_pos = range.start + new_text.len();
        self.selected_range = new_pos..new_pos;
        self.finish_composing();
        cx.emit(TextInputEvent::Changed(self.content.clone()));
        cx.notify();
    }

    fn delete_word_back(&mut self, _: &DeleteWordBack, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.word_before(), cx);
    }

    fn delete_word_forward(&mut self, _: &DeleteWordForward, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.word_after(), cx);
    }

    fn delete_to_line_start(&mut self, _: &DeleteToLineStart, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.line_start(self.cursor_offset()), cx);
    }

    fn delete_to_line_end(&mut self, _: &DeleteToLineEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.line_end(self.cursor_offset()), cx);
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.next_boundary(self.cursor_offset()), cx);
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
        self.finish_composing();
        // Moving the mouse a little during a double or triple click keeps what it selected.
        self.is_selecting = event.click_count < 2 || event.modifiers.shift;
        if event.modifiers.shift {
            self.last_click_x_offset = None;
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else if event.click_count == 2 {
            let x_offset = self.x_offset_for_click(event.position);
            self.select_range(self.word_at_mouse_position(event.position, x_offset), cx);
        } else if event.click_count > 2 {
            let at = self.index_for_mouse_position(event.position);
            let range = if self.multiline {
                self.line_start(at)..self.line_end(at)
            } else {
                0..self.content.len()
            };
            self.select_range(range, cx);
        } else {
            self.last_click_x_offset = Some((event.position, self.last_x_offset));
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
        self.finish_composing();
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

        self.replace(range, new_text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        if self.marked_range.is_none() && !self.password {
            self.before_composing = Some(self.snapshot());
        }
        self.content = format!(
            "{}{}{}",
            &self.content[0..range.start],
            new_text,
            &self.content[range.end..]
        );
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.finish_composing();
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

const CARET_WIDTH: Pixels = px(1.5);

/// What a text that is wider than its field shows.
#[derive(Clone, Copy)]
enum Follow {
    /// Its start: the field does not have the focus.
    Start,
    /// The part around the caret, which is here in the text.
    Caret(Pixels),
    /// The part it showed before: all of the text is selected.
    Nothing,
}

/// Where a text of `width` starts in a field of width `view`, when it started at `before` until now.
fn text_offset(before: Pixels, width: Pixels, view: Pixels, rtl: bool, follow: Follow) -> Pixels {
    // The caret needs room behind the last letter.
    let last = view - width - CARET_WIDTH;
    if last >= px(0.) {
        return if rtl { last } else { px(0.) };
    }
    let offset = match follow {
        Follow::Start => if rtl { last } else { px(0.) },
        Follow::Caret(x) => before.max(-x).min(view - CARET_WIDTH - x),
        Follow::Nothing => before,
    };
    offset.clamp(last, px(0.))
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

        let width = lines.iter().map(|(_, line)| line.width).fold(px(0.), Pixels::max);
        let caret = if empty {
            px(0.)
        } else {
            let (st, line) = &lines[cursor_row];
            line.x_for_index(cursor - st)
        };
        let follow = if !input.focus_handle.is_focused(window) {
            Follow::Start
        } else if !empty && input.selected_all && selected_range == (0..input.content.len()) {
            Follow::Nothing
        } else {
            Follow::Caret(caret)
        };
        let x_offset = text_offset(input.last_x_offset, width, bounds.size.width, is_rtl, follow);

        let row_top = |row: usize| bounds.top() + lh * (row.saturating_sub(first_line) as f32);
        let mut selections = Vec::new();
        let mut cursor_quad = None;
        if selected_range.is_empty() || empty {
            cursor_quad = Some(fill(
                Bounds::new(
                    point(bounds.left() + x_offset + caret, row_top(cursor_row) + px(1.)),
                    size(CARET_WIDTH, (lh - px(2.)).max(px(12.))),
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
        let lh = window.line_height();
        let first = prepaint.first_line;
        // A long text goes on beyond both ends of the field.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for selection in prepaint.selections.drain(..) {
                window.paint_quad(selection);
            }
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
        });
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
            // Tests click a text box by its name.
            .debug_selector({
                let name = a11y_label.clone();
                move || format!("text-input {}", name.unwrap_or_default())
            })
            // Without a background of its own it sits in a box that belongs to its parent: there
            // the caret shows the focus, and a ring would cut through that box.
            .when(!self.transparent_bg, |d| d.focus_visible(move |s| s.shadow(ring)))
            .cursor(CursorStyle::IBeam)
            .font_family(theme.font_sans.clone())
            .text_size(px(self.font_size * theme.scale))
            .line_height(px(line_h * theme.scale))
            .text_color(if self.read_only { theme.muted_foreground } else { theme.foreground })
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::text_start))
            .on_action(cx.listener(Self::text_end))
            .on_action(cx.listener(Self::select_text_start))
            .on_action(cx.listener(Self::select_text_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_back))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::delete_to_line_end))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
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
            caret_color: if self.read_only { gpui::transparent_black() } else { theme.primary },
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

    #[test]
    fn a_long_text_moves_so_that_the_caret_is_in_the_field() {
        let at = |before: f32, rtl: bool, follow: Follow| {
            f32::from(text_offset(px(before), px(500.), px(100.), rtl, follow))
        };
        assert_eq!(at(0., false, Follow::Caret(px(50.))), 0.);
        // To the right until the caret is at the edge, and to the left only when it leaves the field there.
        assert_eq!(at(0., false, Follow::Caret(px(300.))), -201.5);
        assert_eq!(at(-201.5, false, Follow::Caret(px(250.))), -201.5);
        assert_eq!(at(-201.5, false, Follow::Caret(px(150.))), -150.);
        assert_eq!(at(0., false, Follow::Caret(px(500.))), -401.5);
        // "Select all" does not move the text, and without the focus the start is back.
        assert_eq!(at(-150., false, Follow::Nothing), -150.);
        assert_eq!(at(-150., false, Follow::Start), 0.);
        assert_eq!(at(0., true, Follow::Start), -401.5);
        // A text that got shorter leaves no gap at the end, and one that fits does not move.
        assert_eq!(f32::from(text_offset(px(-401.5), px(120.), px(100.), false, Follow::Caret(px(120.)))), -21.5);
        assert_eq!(f32::from(text_offset(px(-401.5), px(80.), px(100.), false, Follow::Caret(px(80.)))), 0.);
        assert_eq!(f32::from(text_offset(px(0.), px(80.), px(100.), true, Follow::Caret(px(0.)))), 18.5);
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod keys {
        use gpui::{Modifiers, TestAppContext, VisualTestContext};

        use super::super::*;

        /// A field with `text`, 100 pixels wide and focused, with the keys of macOS or those of the other systems.
        fn field<'a>(cx: &'a mut TestAppContext, text: &str, mac: bool) -> (Entity<ZnTextInput>, &'a mut VisualTestContext) {
            cx.update(|cx| {
                cx.set_global(ThemeTokens::default());
                cx.bind_keys(bindings(mac));
            });
            let text = text.to_owned();
            let (input, cx) = cx.add_window_view(move |_, cx| {
                let several_lines = text.contains('\n');
                let input = ZnTextInput::new("", cx).with_value(text);
                if several_lines { input.with_multiline() } else { input }
            });
            cx.simulate_resize(size(px(100.), px(40.)));
            cx.update(|window, cx| {
                let focus = input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            });
            cx.run_until_parked();
            (input, cx)
        }

        /// The text with `|` at the cursor, or with `[` and `]` around the selection.
        fn shown(input: &Entity<ZnTextInput>, cx: &VisualTestContext) -> String {
            cx.read(|cx| {
                let i = input.read(cx);
                let (text, r) = (&i.content, &i.selected_range);
                if r.is_empty() {
                    format!("{}|{}", &text[..r.start], &text[r.start..])
                } else {
                    format!("{}[{}]{}", &text[..r.start], &text[r.clone()], &text[r.end..])
                }
            })
        }

        fn press(input: &Entity<ZnTextInput>, cx: &mut VisualTestContext, steps: &[(&str, &str)]) {
            for (keys, expected) in steps {
                cx.simulate_keystrokes(keys);
                assert_eq!(shown(input, cx), *expected, "after {keys}");
            }
        }

        #[gpui::test]
        fn the_keys_of_macos(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one two three", true);
            press(&input, cx, &[
                ("ctrl-a", "|one two three"),
                ("ctrl-f", "o|ne two three"),
                ("ctrl-b", "|one two three"),
                ("ctrl-e", "one two three|"),
                ("cmd-left", "|one two three"),
                ("cmd-right", "one two three|"),
                ("cmd-up", "|one two three"),
                ("cmd-down", "one two three|"),
                ("alt-left", "one two |three"),
                ("alt-left", "one |two three"),
                ("alt-right", "one two| three"),
                ("alt-shift-left", "one [two] three"),
                ("alt-shift-left", "[one two] three"),
                ("cmd-right", "one two three|"),
                ("cmd-shift-left", "[one two three]"),
                ("left", "|one two three"),
                ("cmd-shift-right", "[one two three]"),
                ("ctrl-a", "|one two three"),
                ("ctrl-d", "|ne two three"),
                ("alt-delete", "| two three"),
                ("ctrl-e", " two three|"),
                ("ctrl-h", " two thre|"),
                ("alt-backspace", " two |"),
                ("alt-left", " |two "),
                ("ctrl-k", " |"),
                ("cmd-backspace", "|"),
                // Nothing is left to delete.
                ("ctrl-k", "|"),
                ("alt-backspace", "|"),
            ]);
            press(&input, cx, &[("a b", "ab|"), ("cmd-a", "[ab]"), ("cmd-backspace", "|")]);
        }

        #[gpui::test]
        fn the_keys_of_windows_and_linux(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one two three", false);
            press(&input, cx, &[
                ("ctrl-left", "one two |three"),
                ("ctrl-shift-left", "one [two ]three"),
                ("home", "|one two three"),
                ("ctrl-right", "one| two three"),
                ("ctrl-shift-right", "one[ two] three"),
                ("shift-end", "one[ two three]"),
                ("end", "one two three|"),
                ("shift-home", "[one two three]"),
                ("end", "one two three|"),
                ("ctrl-backspace", "one two |"),
                ("ctrl-home", "|one two "),
                ("ctrl-delete", "| two "),
                ("ctrl-a", "[ two ]"),
                ("end", " two |"),
                ("ctrl-shift-backspace", "|"),
            ]);
        }

        #[gpui::test]
        fn undo_and_redo(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one", true);
            press(&input, cx, &[
                // There is nothing to undo yet.
                ("cmd-z", "one|"),
                ("space t w o", "one two|"),
                ("alt-backspace", "one |"),
                ("cmd-z", "one two|"),
                // A word is one step.
                ("cmd-z", "one |"),
                ("cmd-z", "one|"),
                ("cmd-shift-z", "one |"),
                ("cmd-shift-z", "one two|"),
                ("backspace backspace", "one t|"),
                ("cmd-z", "one two|"),
                ("cmd-a", "[one two]"),
                ("x", "x|"),
                ("cmd-z", "[one two]"),
                // A word that replaces a selection is one step too.
                ("h i", "hi|"),
                ("cmd-z", "[one two]"),
                // The same text again is no step.
                ("cmd-shift-z", "hi|"),
                ("cmd-z", "[one two]"),
                // A new change ends the redo.
                ("home", "|one two"),
                ("a", "a|one two"),
                ("cmd-shift-z", "a|one two"),
                // Typing somewhere else is a new step.
                ("end", "aone two|"),
                ("b", "aone twob|"),
                ("cmd-z", "aone two|"),
                ("cmd-z", "|one two"),
            ]);
            // The next text of the field does not go back to this one.
            press(&input, cx, &[("c", "c|one two")]);
            input.update(cx, |i, cx| i.set_text("three", cx));
            press(&input, cx, &[("cmd-z", "three|"), ("d", "threed|"), ("home", "|threed")]);
            // Also when the next item has the same text.
            input.update(cx, |i, cx| i.set_text("threed", cx));
            press(&input, cx, &[("cmd-z", "threed|"), ("cmd-shift-z", "threed|")]);
            // A button that changes the text can be undone.
            input.update(cx, |i, cx| i.replace_text("**threed**", cx));
            press(&input, cx, &[("cmd-z", "threed|"), ("cmd-shift-z", "**threed**|")]);
        }

        #[gpui::test]
        fn undo_keeps_the_side_from_which_a_text_was_selected(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one two", true);
            press(&input, cx, &[
                ("alt-shift-left", "one [two]"),
                ("x", "one x|"),
                ("cmd-z", "one [two]"),
                ("shift-left", "one[ two]"),
            ]);
        }

        #[gpui::test]
        fn a_long_text_gets_fewer_undo_steps(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "", true);
            input.update(cx, |i, cx| {
                for letter in ["a", "b", "c", "d", "e", "f"] {
                    i.replace_text(letter.repeat(UNDO_BYTES / 4), cx);
                }
                assert_eq!(i.undo_steps.len(), 4);
                i.replace_text("g".repeat(UNDO_BYTES * 2), cx);
                i.replace_text("", cx);
                assert_eq!(i.undo_steps.len(), 1);
                i.set_text("", cx);
                for n in 0..UNDO_STEPS * 2 {
                    i.replace_text(n.to_string(), cx);
                }
                assert_eq!(i.undo_steps.len(), UNDO_STEPS);
                i.set_text("", cx);
            });
        }

        #[gpui::test]
        fn a_letter_of_several_characters_is_one_letter(cx: &mut TestAppContext) {
            // A family of three, and an "e" with a separate accent.
            let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
            let (input, cx) = field(cx, &format!("a{family}e\u{301}"), true);
            press(&input, cx, &[
                ("left", &format!("a{family}|e\u{301}")),
                ("left", &format!("a|{family}e\u{301}")),
                ("delete", "a|e\u{301}"),
                ("end", "ae\u{301}|"),
                ("backspace", "a|"),
            ]);
        }

        #[gpui::test]
        fn a_composed_letter_is_one_undo_step(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "a", true);
            cx.update(|window, cx| {
                input.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "´", None, window, cx);
                    i.replace_and_mark_text_in_range(None, "é", None, window, cx);
                    i.replace_text_in_range(None, "é", window, cx);
                });
            });
            press(&input, cx, &[("cmd-z", "a|"), ("cmd-shift-z", "aé|"), ("cmd-z", "a|")]);
            // One that is given up is no step, and leaves the redo.
            cx.update(|window, cx| {
                input.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "´", None, window, cx);
                    i.replace_and_mark_text_in_range(None, "", None, window, cx);
                });
            });
            press(&input, cx, &[("cmd-shift-z", "aé|"), ("cmd-z", "a|"), ("cmd-z", "a|")]);
        }

        #[gpui::test]
        fn in_several_lines_the_keys_stay_in_the_line(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one\ntwo", true);
            press(&input, cx, &[
                ("ctrl-a", "one\n|two"),
                ("cmd-up", "|one\ntwo"),
                ("ctrl-e", "one|\ntwo"),
                ("ctrl-n", "one\ntwo|"),
                ("cmd-backspace", "one\n|"),
                ("ctrl-p", "|one\n"),
                ("ctrl-k", "|\n"),
            ]);
        }

        #[gpui::test]
        fn a_password_keeps_no_undo_history(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "", true);
            input.update(cx, |i, _| i.password = true);
            press(&input, cx, &[("a space b", "a b|"), ("cmd-z", "a b|"), ("cmd-shift-z", "a b|")]);
            cx.update(|window, cx| {
                input.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "é", None, window, cx);
                    assert!(i.before_composing.is_none());
                    i.replace_text_in_range(None, "é", window, cx);
                    i.replace_text("secret", cx);
                    assert!(i.undo_steps.is_empty() && i.redo_steps.is_empty());
                });
            });
        }

        #[gpui::test]
        fn a_password_does_not_show_where_its_words_are(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one two", true);
            input.update(cx, |i, _| i.password = true);
            press(&input, cx, &[("alt-left", "|one two"), ("alt-right", "one two|"), ("alt-backspace", "|")]);
        }

        #[gpui::test]
        fn the_caret_and_a_click_stay_on_the_text_of_a_long_field(cx: &mut TestAppContext) {
            let text = "https://example.org/a/very/long/address/of/a/paper";
            let (input, cx) = field(cx, text, true);
            // Where the caret is in the field, and how far the text has moved.
            let caret = |cx: &VisualTestContext| {
                cx.read(|cx| {
                    let i = input.read(cx);
                    let x = i.last_lines[0].1.x_for_index(i.cursor_offset()) + i.last_x_offset;
                    (f32::from(x), f32::from(i.last_x_offset), f32::from(i.last_bounds.unwrap().size.width))
                })
            };
            let (x, offset, width) = caret(cx);
            assert!(offset < 0. && (0.0..=width).contains(&x), "at the end: {x} {offset} {width}");
            for key in ["left", "right"] {
                for _ in 0..text.len() {
                    cx.simulate_keystrokes(key);
                    let (x, offset, width) = caret(cx);
                    assert!((0.0..=width).contains(&x), "{key}: {x} {offset} {width}");
                }
            }
            // A click puts the cursor on the letter below the pointer, not on the one of the unmoved text.
            let index = cx.read(|cx| {
                let i = input.read(cx);
                i.last_lines[0].1.closest_index_for_x(px(20.) - i.last_x_offset)
            });
            assert!(index > 10);
            let at = cx.read(|cx| input.read(cx).last_bounds.unwrap().origin) + point(px(20.), px(5.));
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            assert_eq!(cx.read(|cx| input.read(cx).cursor_offset()), index);
            // "Select all" does not move the text; a selection up to the end shows the end.
            cx.simulate_keystrokes("home cmd-a");
            assert_eq!(caret(cx).1, 0.);
            cx.simulate_keystrokes("home shift-end");
            let (x, offset, width) = caret(cx);
            assert!(offset < 0. && (0.0..=width).contains(&x), "shift-end: {x} {offset} {width}");
            // Without the focus, the field shows the start of its text.
            cx.update(|window, cx| window.blur(cx));
            cx.run_until_parked();
            assert_eq!(caret(cx).1, 0.);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod clicks {
        use gpui::{Modifiers, TestAppContext, VisualTestContext};

        use super::super::*;

        fn field<'a>(
            cx: &'a mut TestAppContext,
            text: &str,
            setup: impl FnOnce(ZnTextInput) -> ZnTextInput + 'static,
        ) -> (Entity<ZnTextInput>, &'a mut VisualTestContext) {
            let text = text.to_owned();
            let (input, cx) = cx.add_window_view(|window, cx| {
                cx.set_global(ThemeTokens::default());
                let input = setup(ZnTextInput::new("", cx)).with_value(text);
                window.focus(&input.focus_handle, cx);
                input
            });
            cx.run_until_parked();
            (input, cx)
        }

        /// Clicks `count` times at `fraction` of the letter that starts at `offset`, and gives what
        /// is selected then.
        fn click(
            input: &Entity<ZnTextInput>,
            cx: &mut VisualTestContext,
            (offset, fraction): (usize, f32),
            count: usize,
        ) -> String {
            let position = input.read_with(cx, |i, _| {
                let row = i.last_lines.iter().rposition(|(start, _)| *start <= offset).unwrap();
                let (start, line) = &i.last_lines[row];
                let left = line.x_for_index(offset - start);
                let right = line.x_for_index((i.next_boundary(offset) - start).min(line.len()));
                let bounds = i.last_bounds.unwrap();
                point(
                    bounds.left() + i.last_x_offset + left + (right - left) * fraction,
                    bounds.top() + i.last_line_h * (row as f32 + 0.5),
                )
            });
            for click_count in 1..=count {
                let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
                // A hand is never quite still.
                let position = position + point(px(1.), px(0.));
                cx.simulate_event(MouseMoveEvent { position, modifiers, pressed_button: Some(button) });
                cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
            }
            input.read_with(cx, |i, _| i.content[i.selected_range.clone()].to_owned())
        }

        #[gpui::test]
        fn a_double_click_selects_the_word_under_the_mouse(cx: &mut TestAppContext) {
            let text = "dendritic plateau Größe";
            let (input, cx) = field(cx, text, |i| i);
            assert_eq!(click(&input, cx, (12, 0.1), 1), "");
            for at in [(10, 0.1), (13, 0.5), (16, 0.9)] {
                assert_eq!(click(&input, cx, at, 2), "plateau", "{at:?}");
            }
            assert_eq!(click(&input, cx, (0, 0.1), 2), "dendritic");
            assert_eq!(click(&input, cx, (text.len() - 1, 0.9), 2), "Größe");
            // Right of the text.
            assert_eq!(click(&input, cx, (text.len() - 1, 6.), 2), "Größe");
            assert_eq!(click(&input, cx, (13, 0.5), 3), text);

            // Typing replaces the word.
            click(&input, cx, (13, 0.5), 2);
            cx.simulate_input("spike");
            assert_eq!(input.read_with(cx, |i, _| i.content.clone()), "dendritic spike Größe");
        }

        #[gpui::test]
        fn a_double_click_stays_on_its_line(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "one two\nthree four", ZnTextInput::with_multiline);
            assert_eq!(click(&input, cx, (4, 0.5), 2), "two");
            assert_eq!(click(&input, cx, (6, 5.), 2), "two");
            assert_eq!(click(&input, cx, (8, 0.2), 2), "three");
            assert_eq!(click(&input, cx, (10, 0.5), 3), "three four");
        }

        #[gpui::test]
        fn a_double_click_does_not_show_the_words_of_a_password(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "my secret", ZnTextInput::with_password);
            assert_eq!(click(&input, cx, (4, 0.5), 2), "my secret");
        }

        #[gpui::test]
        fn a_double_click_in_an_empty_field_selects_nothing(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "", |i| i);
            let position = input.read_with(cx, |i, _| i.last_bounds.unwrap().center());
            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
            cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count: 2, first_mouse: false });
            assert!(input.read_with(cx, |i, _| i.selected_range.is_empty()));
        }

        #[gpui::test]
        fn rtl_margin_double_clicks_select_the_nearest_edge_word(cx: &mut TestAppContext) {
            let (input, cx) = field(cx, "مقدمة في البحث", |i| i);
            let (left_margin, right_margin) = input.read_with(cx, |i, _| {
                let bounds = i.last_bounds.unwrap();
                let y = bounds.top() + i.last_line_h * 0.5;
                (point(bounds.left() + px(2.), y), point(bounds.right() - px(1.), y))
            });
            let dbl = |position, cx: &mut VisualTestContext| {
                let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                for click_count in 1..=2 {
                    cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
                    cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
                }
                input.read_with(cx, |i, _| i.content[i.selected_range.clone()].to_owned())
            };
            assert_eq!(dbl(right_margin, cx), "مقدمة");
            assert_eq!(dbl(left_margin, cx), "البحث");
        }

        #[gpui::test]
        fn triple_click_and_edge_double_click_keep_scroll_stable_in_a_long_field(cx: &mut TestAppContext) {
            let text = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
            let (input, cx) = cx.add_window_view(|window, cx| {
                cx.set_global(ThemeTokens::default());
                let input = ZnTextInput::new("", cx).with_value(text);
                window.focus(&input.focus_handle, cx);
                input
            });
            // Narrow window so the single-line field scrolls horizontally.
            cx.update(|window, _| window.resize(size(px(140.), px(60.))));
            cx.run_until_parked();
            // Scroll to the start, then triple-click: viewport must not jump to the right end.
            cx.simulate_keystrokes("home");
            cx.run_until_parked();
            assert_eq!(input.read_with(cx, |i, _| f32::from(i.last_x_offset)), 0.);
            let pos = input.read_with(cx, |i, _| i.last_bounds.unwrap().origin + point(px(12.), px(6.)));
            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
            for click_count in 1..=3 {
                cx.simulate_event(MouseDownEvent { button, position: pos, modifiers, click_count, first_mouse: false });
                cx.simulate_event(MouseUpEvent { button, position: pos, modifiers, click_count });
                cx.run_until_parked();
            }
            assert_eq!(input.read_with(cx, |i, _| i.content[i.selected_range.clone()].to_owned()), text);
            assert_eq!(input.read_with(cx, |i, _| f32::from(i.last_x_offset)), 0.);

            // Double-click near the right edge of the viewport where click 1 shifts last_x_offset.
            cx.simulate_keystrokes("home");
            cx.run_until_parked();
            let edge = input.read_with(cx, |i, _| {
                let b = i.last_bounds.unwrap();
                point(b.right() - px(4.), b.top() + i.last_line_h * 0.5)
            });
            let expected = input.read_with(cx, |i, _| {
                let r = i.word_at_mouse_position(edge, i.last_x_offset);
                i.content[r].to_owned()
            });
            cx.simulate_event(MouseDownEvent { button, position: edge, modifiers, click_count: 1, first_mouse: false });
            cx.simulate_event(MouseUpEvent { button, position: edge, modifiers, click_count: 1 });
            cx.run_until_parked();
            cx.simulate_event(MouseDownEvent { button, position: edge, modifiers, click_count: 2, first_mouse: false });
            cx.simulate_event(MouseUpEvent { button, position: edge, modifiers, click_count: 2 });
            cx.run_until_parked();
            assert_eq!(input.read_with(cx, |i, _| i.content[i.selected_range.clone()].to_owned()), expected);
        }
    }
}
