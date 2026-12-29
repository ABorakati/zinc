// Ported from Quiet.md (editor/view.rs), MIT, (c) 2026 s1dashu, via the GPUIX fork.
//! `RichTextEditor`: the GPUI view of the note editor. It owns the editing
//! [`Core`], the caret and IME state, the clipboard, mouse handling, the caret
//! blink and the scroll position, and implements `EntityInputHandler`
//! (UTF-16 offsets are relative to the head block).
//!
//! Everything that does not need a window is a free function or a small type
//! at the top of this file so it can be unit tested.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    canvas, div, point, prelude::*, px, size, AnyElement, Bounds, ClipboardEntry, ClipboardItem,
    Context, CursorStyle, DispatchPhase, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, ScrollHandle, SharedString, Task, UTF16Selection, Window,
};
use serde_json::{json, Value};
use web_time::Instant;
use zn_richtext::editor::core::{self as rc, Core, EditKind, Pos, Selection};
use zn_richtext::model::{Block, BlockId, BlockKind, Document, InlineKind, RichText, ATOM};
use zn_richtext::{commands, pm};
use zn_ui_theme::{with_alpha, ThemeTokens};

use crate::images::{ImageResolver, ImageStore};
use crate::keymap as k;
use crate::table_ui::{self, CellBoundsMap};
use crate::text::{hit_test, CitationLabels, LayoutCache};
use crate::RichTextEvent;

pub type BoundsMap = Rc<RefCell<HashMap<BlockId, Bounds<Pixels>>>>;

const CARET_BLINK_MS: u64 = 500;
/// How many frames a caret reveal keeps retrying: the layout it needs is the
/// one painted after the edit, which is a frame behind.
const REVEAL_FRAMES: u8 = 3;
const REVEAL_MARGIN: f32 = 24.0;

// ---------------------------------------------------------------- pure helpers

/// Whether a command may run: a read-only note only focuses and selects.
pub fn command_allowed(name: &str, read_only: bool) -> bool {
    !read_only || matches!(name, "focus" | "selectAll")
}

pub fn to16(s: &str, o: usize) -> usize {
    s[..o.min(s.len())].encode_utf16().count()
}

pub fn from16(s: &str, o16: usize) -> usize {
    let mut n = 0;
    for (i, ch) in s.char_indices() {
        if n >= o16 {
            return i;
        }
        n += ch.len_utf16();
    }
    s.len()
}

/// Typing into the core as the input handler does: the text, then Markdown
/// shortcuts (`# `, `- `, `---`, `**x**`, autolinks).
pub fn type_into(core: &mut Core, s: &str) {
    core.cell_sel = None;
    if s.is_empty() {
        core.delete_selection();
        return;
    }
    let s = s.replace('\r', "\n");
    if s == "\n" {
        return;
    }
    core.insert_text(&s);
    if s == " " {
        let _ = core.markdown_block_shortcut() || core.markdown_divider() || core.autolink();
    } else if s == "-" {
        core.markdown_divider();
    }
    core.markdown_inline_shortcut();
}

/// What `copy` puts on the clipboard next to the plain text.
pub fn clipboard_slice(blocks: Vec<Block>) -> Value {
    json!({ "zincRichtext": pm::to_pm(&Document { blocks }) })
}

/// The blocks of a slice written by [`clipboard_slice`].
pub fn blocks_from_clipboard(metadata: &Value) -> Option<Vec<Block>> {
    let doc = pm::from_pm(metadata.get("zincRichtext")?).ok()?;
    let empty = doc.blocks.len() == 1 && doc.blocks[0].kind == BlockKind::Text && doc.blocks[0].text.is_empty();
    (!empty).then_some(doc.blocks)
}

/// Scroll speed while a drag is held above or below the viewport.
pub fn drag_scroll_delta(pointer_y: f32, top: f32, bottom: f32) -> f32 {
    let distance = if pointer_y < top {
        pointer_y - top
    } else if pointer_y > bottom {
        pointer_y - bottom
    } else {
        return 0.0;
    };
    distance.signum() * (distance.abs() * 0.2).clamp(2.0, 24.0)
}

/// Colours and type sizes of the editor, read from the app's `ThemeTokens`.
#[derive(Clone, Debug, PartialEq)]
pub struct RichTheme {
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    pub code_bg: Hsla,
    pub link: Hsla,
    pub border: Hsla,
    pub font_sans: SharedString,
    pub font_mono: SharedString,
    pub font_size: f32,
    pub line_height: f32,
    pub radius_sm: f32,
    pub radius_md: f32,
}

impl RichTheme {
    pub fn from_tokens(t: &ThemeTokens) -> Self {
        RichTheme {
            text: t.foreground,
            muted: t.muted_foreground,
            accent: t.primary,
            caret: t.foreground,
            selection: with_alpha(t.primary, 0.3),
            code_bg: t.muted,
            link: t.primary,
            border: t.border,
            font_sans: t.font_sans.clone(),
            font_mono: t.font_mono.clone(),
            // Notes read a little larger than the 13 px interface text.
            font_size: (t.base_size + 2.0) * t.scale,
            line_height: (t.base_size + 2.0) * 1.5 * t.scale,
            radius_sm: t.radius_sm,
            radius_md: t.radius_md,
        }
    }
}

impl Default for RichTheme {
    fn default() -> Self {
        Self::from_tokens(&ThemeTokens::default())
    }
}

fn caret_visible(ms_since_activity: u64) -> bool {
    (ms_since_activity / CARET_BLINK_MS) % 2 == 0
}

// ---------------------------------------------------------------------- state

pub struct RichTextEditor {
    pub focus: FocusHandle,
    pub core: Core,
    pub read_only: bool,
    pub placeholder: SharedString,
    pub theme: RichTheme,
    pub citation_labels: CitationLabels,
    pub cache: LayoutCache,
    pub block_bounds: BoundsMap,
    pub scroll: ScrollHandle,
    /// IME composition: the block and byte range.
    pub marked: Option<(BlockId, Range<usize>)>,
    /// The caret sits at the end of a wrapped row (same offset as the next
    /// row's start).
    pub caret_row_end: Option<(BlockId, usize)>,
    goal_x: Option<Pixels>,
    dragging: bool,
    drag_at: Option<Point<Pixels>>,
    /// The link under the button that was pressed; it opens unless a drag selects text.
    pressed_link: Option<String>,
    over_link: bool,
    reveal: u8,
    blink_anchor: Instant,
    blink_task: Option<Task<()>>,
    last_selection: Option<Value>,
    /// Decoded pictures of image nodes.
    pub images: ImageStore,
    /// Painted box of every table cell (for dragging across cells).
    pub cell_bounds: CellBoundsMap,
}

impl EventEmitter<RichTextEvent> for RichTextEditor {}

impl Focusable for RichTextEditor {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RichTextEditor {
    pub fn new(doc: Document, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        k::ensure_bound(cx);
        RichTextEditor {
            focus: cx.focus_handle(),
            core: Core::new(doc),
            read_only: false,
            placeholder: SharedString::default(),
            theme: cx.try_global::<ThemeTokens>().map(RichTheme::from_tokens).unwrap_or_default(),
            citation_labels: Default::default(),
            cache: Default::default(),
            block_bounds: Default::default(),
            scroll: ScrollHandle::new(),
            marked: None,
            caret_row_end: None,
            goal_x: None,
            dragging: false,
            drag_at: None,
            pressed_link: None,
            over_link: false,
            reveal: 0,
            blink_anchor: Instant::now(),
            blink_task: None,
            last_selection: None,
            images: Default::default(),
            cell_bounds: Default::default(),
        }
    }

    // ------------------------------------------------------------ public API

    /// Replaces the note. Caret, selection and undo history reset; no event is emitted.
    pub fn set_document(&mut self, doc: Document, cx: &mut Context<Self>) {
        self.core = Core::new(doc);
        self.marked = None;
        self.caret_row_end = None;
        self.goal_x = None;
        self.cache.borrow_mut().clear();
        self.images.borrow_mut().clear();
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.emit_selection(cx);
        cx.notify();
    }

    pub fn document(&self) -> &Document {
        &self.core.doc
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.read_only != read_only {
            self.read_only = read_only;
            self.marked = None;
            cx.notify();
        }
    }

    /// Text shown while the note is one empty paragraph.
    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }

    /// Installs the host callback that supplies the bytes of attachment-backed images (those
    /// with an `attachmentKey`). Pictures already decoded or laid out are dropped so they are
    /// looked up again.
    pub fn set_image_resolver(&mut self, resolver: Option<ImageResolver>, cx: &mut Context<Self>) {
        self.images.borrow_mut().set_resolver(resolver);
        self.cache.borrow_mut().clear();
        cx.notify();
    }

    /// Labels of citation chips, by the citation node's `nodeID`.
    pub fn set_citation_labels(&mut self, labels: HashMap<String, String>, cx: &mut Context<Self>) {
        self.citation_labels = std::rc::Rc::new(labels);
        cx.notify();
    }

    pub fn selection_state(&self) -> Value {
        commands::selection_state(&self.core)
    }

    fn emit_selection(&mut self, cx: &mut Context<Self>) {
        let state = commands::selection_state(&self.core);
        if self.last_selection.as_ref() != Some(&state) {
            self.last_selection = Some(state.clone());
            cx.emit(RichTextEvent::SelectionChanged(state));
        }
    }

    /// Call after every command: emits the events, reveals the caret and
    /// restarts the blink.
    pub fn changed(&mut self, cx: &mut Context<Self>) {
        self.reveal = REVEAL_FRAMES;
        if self.core.dirty {
            self.core.dirty = false;
            self.caret_row_end = None;
            cx.emit(RichTextEvent::Changed);
        }
        self.emit_selection(cx);
        self.blink_anchor = Instant::now();
        cx.notify();
    }

    /// Whether the caret is in the "on" phase; also (re)starts the blink task
    /// while the editor is focused.
    pub fn caret_shown(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if !self.focus.is_focused(window) || !window.is_window_active() {
            self.blink_task = None;
            return false;
        }
        if self.blink_task.is_none() {
            self.blink_anchor = Instant::now();
            self.blink_task = Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(CARET_BLINK_MS)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }));
        }
        caret_visible(self.blink_anchor.elapsed().as_millis() as u64)
    }

    // ------------------------------------------------------------ commands

    /// Runs a toolbar command (the `zn_richtext::commands` names, plus
    /// `undo`, `redo`, `focus` and `selectAll`). False when the name is unknown
    /// or the note is read-only.
    pub fn run_command(&mut self, name: &str, args: &Value, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !command_allowed(name, self.read_only) {
            return false;
        }
        match name {
            "focus" => {
                window.focus(&self.focus, cx);
            }
            "selectAll" => {
                self.core.select_all();
                self.marked = None;
            }
            "undo" => {
                self.marked = None;
                self.core.undo();
            }
            "redo" => {
                self.marked = None;
                self.core.redo();
            }
            n if n.starts_with("table") => {
                let Some(action) = table_ui::action_for(n, args) else { return false };
                if !table_ui::apply(&mut self.core, &action) {
                    return false;
                }
                self.marked = None;
            }
            "editMath" => {
                if !self.edit_math_at_caret() {
                    return false;
                }
            }
            _ => {
                if !commands::run(&mut self.core, name, args) {
                    return false;
                }
            }
        }
        self.changed(cx);
        true
    }

    // ------------------------------------------------------------ movement

    fn set_caret(&mut self, p: Pos, extend: bool) {
        self.core.cell_sel = None;
        self.caret_row_end = None;
        if extend {
            self.core.sel.head = p;
        } else {
            self.core.sel = Selection::caret(p);
        }
        self.core.pending_marks = None;
        self.core.break_coalescing();
        self.marked = None;
    }

    fn scope_of(&self, id: BlockId) -> Option<Option<BlockId>> {
        self.core.units().iter().find(|u| u.id == id).map(|u| u.scope)
    }

    fn move_h(&mut self, right: bool, word: bool, extend: bool) {
        let s = self.core.sel;
        // In a right-to-left line the arrows follow the reading direction.
        // The paragraph's `dir` attr wins; otherwise its first strong letter.
        let dir = self
            .core
            .block(s.head.block)
            .and_then(|b| b.attrs.as_ref())
            .and_then(|a| a["dir"].as_str())
            .and_then(crate::bidi::Dir::parse)
            .unwrap_or_default();
        let rtl = self.core.text_of(s.head.block).is_some_and(|t| {
            let o = s.head.offset.min(t.text.len());
            let start = t.text[..o].rfind('\n').map_or(0, |i| i + 1);
            dir.is_rtl(t.text[start..].split('\n').next().unwrap_or(""))
        });
        let right = crate::bidi::moves_forward(right, rtl);
        if !extend && !s.is_collapsed() {
            let (a, b) = self.core.ordered();
            self.set_caret(if right { b } else { a }, false);
            return;
        }
        let h = s.head;
        let us = self.core.units();
        let Some(i) = us.iter().position(|u| u.id == h.block) else { return };
        if us[i].text {
            let text = self.core.text_of(h.block).map(|t| t.text.clone()).unwrap_or_default();
            // A wrap boundary is two caret stops: the end of the row above and
            // the start of the row below, at the same offset.
            let at_row_end = self.caret_row_end == Some((h.block, h.offset));
            let starts_row = self.cache.borrow().get(&h.block).is_some_and(|l| l.starts_row(h.offset));
            if !word && right && at_row_end {
                return self.set_caret(Pos::new(h.block, h.offset), extend);
            }
            if !word && !right && starts_row && !at_row_end && h.offset > 0 {
                self.set_caret(Pos::new(h.block, h.offset), extend);
                self.caret_row_end = Some((h.block, h.offset));
                return;
            }
            if right && h.offset < text.len() {
                let o = if word { rc::next_word(&text, h.offset) } else { rc::next_grapheme(&text, h.offset) };
                return self.set_caret(Pos::new(h.block, o), extend);
            }
            if !right && h.offset > 0 {
                let o = if word { rc::prev_word(&text, h.offset) } else { rc::prev_grapheme(&text, h.offset) };
                return self.set_caret(Pos::new(h.block, o), extend);
            }
        }
        let target = if right {
            us.get(i + 1).map(|n| Pos::new(n.id, 0))
        } else if i > 0 {
            let p = us[i - 1].id;
            Some(Pos::new(p, self.core.len_of(p)))
        } else {
            None
        };
        if let Some(t) = target {
            // A selection never crosses a table boundary.
            if extend && us.iter().find(|u| u.id == t.block).map(|u| u.scope) != Some(us[i].scope) {
                return;
            }
            self.set_caret(t, extend);
        }
    }

    fn move_v(&mut self, down: bool, extend: bool) {
        let h = self.core.sel.head;
        let us = self.core.units();
        let Some(i) = us.iter().position(|u| u.id == h.block) else { return };
        let cache = self.cache.clone();
        let cache = cache.borrow();
        let goal = self
            .goal_x
            .or_else(|| {
                cache.get(&h.block).map(|l| {
                    if self.caret_row_end == Some((h.block, h.offset)) {
                        l.position_at_row_end(h.offset).x
                    } else {
                        l.position_for(h.offset).x
                    }
                })
            })
            .unwrap_or_default();
        if let Some(l) = cache.get(&h.block).filter(|l| us[i].text && !l.rows.is_empty()) {
            let ri = l.row_index_for_caret(h.offset, self.caret_row_end == Some((h.block, h.offset)));
            let target = if down { (ri + 1 < l.rows.len()).then_some(ri + 1) } else { ri.checked_sub(1) };
            if let Some(t) = target {
                let (o, at_row_end) = l.caret_in_row(t, goal);
                drop(cache);
                self.set_caret(Pos::new(h.block, o), extend);
                self.caret_row_end = at_row_end.then_some((h.block, o));
                self.goal_x = Some(goal);
                return;
            }
        }
        if extend {
            drop(cache);
            let len = self.core.len_of(h.block);
            // At the edge of a block Shift+Up/Down goes to the block edge first, then into block selection.
            if us[i].text && !down && h.offset > 0 {
                self.set_caret(Pos::new(h.block, 0), true);
            } else if us[i].text && down && h.offset < len {
                self.set_caret(Pos::new(h.block, len), true);
            } else {
                self.core.extend_into_blocks(down);
            }
            return;
        }
        // In a table, Up/Down out of a cell keep the column.
        let next = match self.core.cell_vertical(&us, i, down) {
            Some(k) => k.map(|k| &us[k]),
            None if down => us.get(i + 1),
            None => i.checked_sub(1).map(|k| &us[k]),
        };
        let p = match next {
            Some(u) if u.text => {
                let o = cache
                    .get(&u.id)
                    .filter(|l| !l.rows.is_empty())
                    .map(|l| l.index_in_row(if down { 0 } else { l.rows.len() - 1 }, goal))
                    .unwrap_or(0);
                Pos::new(u.id, o.min(self.core.len_of(u.id)))
            }
            Some(u) => Pos::new(u.id, 0),
            None if down && !self.read_only => {
                drop(cache);
                let id = self.core.trailing_line();
                self.set_caret(Pos::new(id, 0), false);
                self.goal_x = None;
                return;
            }
            None if down => Pos::new(h.block, self.core.len_of(h.block)),
            None => Pos::new(h.block, 0),
        };
        drop(cache);
        self.set_caret(p, extend);
        self.goal_x = Some(goal);
    }

    fn line_edge(&mut self, end: bool, extend: bool) {
        let h = self.core.sel.head;
        let (o, at_row_end) = {
            let cache = self.cache.borrow();
            match cache.get(&h.block) {
                Some(l) if !l.rows.is_empty() => {
                    let ri = l.row_index_for_caret(h.offset, self.caret_row_end == Some((h.block, h.offset)));
                    let r = &l.rows[ri];
                    // The end of a wrapped row is a caret stop of its own.
                    if end { (r.range.end, l.row_wraps(ri)) } else { (r.range.start, false) }
                }
                _ => (if end { self.core.len_of(h.block) } else { 0 }, false),
            }
        };
        self.set_caret(Pos::new(h.block, o), extend);
        self.caret_row_end = at_row_end.then_some((h.block, o));
    }

    // ------------------------------------------------------------- actions

    /// Plain horizontal / vertical movement, leaving block mode first.
    fn nav(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self)) {
        self.core.clear_block_sel();
        f(self);
        self.changed(cx);
    }

    fn move_left(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_horizontal(false);
            return self.changed(cx);
        }
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(false, false, false));
    }
    fn move_right(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_horizontal(true);
            return self.changed(cx);
        }
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(true, false, false));
    }
    fn move_up(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_move(false, false);
            return self.changed(cx);
        }
        self.nav(cx, |s| s.move_v(false, false));
    }
    fn move_down(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_move(true, false);
            return self.changed(cx);
        }
        self.nav(cx, |s| s.move_v(true, false));
    }
    fn select_left(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(false, false, true));
    }
    fn select_right(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(true, false, true));
    }
    fn select_up(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_move(false, true);
            return self.changed(cx);
        }
        self.nav(cx, |s| s.move_v(false, true));
    }
    fn select_down(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.core.in_block_mode() {
            self.core.block_sel_move(true, true);
            return self.changed(cx);
        }
        self.nav(cx, |s| s.move_v(true, true));
    }
    fn word_left(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(false, true, false));
    }
    fn word_right(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(true, true, false));
    }
    fn select_word_left(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(false, true, true));
    }
    fn select_word_right(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.move_h(true, true, true));
    }
    fn line_start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.line_edge(false, false));
    }
    fn line_end(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.line_edge(true, false));
    }
    fn select_line_start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.line_edge(false, true));
    }
    fn select_line_end(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| s.line_edge(true, true));
    }
    fn doc_start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| {
            if let Some(u) = s.core.units().first() {
                s.set_caret(Pos::new(u.id, 0), false);
            }
        });
    }
    fn doc_end(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.nav(cx, |s| {
            if let Some(u) = s.core.units().last() {
                let len = s.core.len_of(u.id);
                s.set_caret(Pos::new(u.id, len), false);
            }
        });
    }
    fn select_to_doc_start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.core.block_sel_to_edge(false);
        self.changed(cx);
    }
    fn select_to_doc_end(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.core.block_sel_to_edge(true);
        self.changed(cx);
    }

    fn backspace(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.cell_sel.is_some() {
            self.core.table_clear_cells();
        } else if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else {
            self.core.backspace();
        }
        self.changed(cx);
    }
    fn delete(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.cell_sel.is_some() {
            self.core.table_clear_cells();
        } else if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else {
            self.core.delete_forward();
        }
        self.changed(cx);
    }
    fn delete_word_back(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else {
            self.core.delete_word_back();
        }
        self.changed(cx);
    }
    fn delete_word_forward(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else if self.core.sel.is_collapsed() {
            let h = self.core.sel.head;
            let text = self.core.text_of(h.block).map(|t| t.text.clone()).unwrap_or_default();
            if h.offset < text.len() {
                let e = rc::next_word(&text, h.offset);
                self.core.sel = Selection { anchor: h, head: Pos::new(h.block, e) };
                self.core.delete_selection();
            } else {
                self.core.delete_forward();
            }
        } else {
            self.core.delete_selection();
        }
        self.changed(cx);
    }
    fn delete_to_line_start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else {
            self.core.delete_to_start();
        }
        self.changed(cx);
    }

    fn enter(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.core.in_block_mode() {
            self.core.enter_from_block_sel();
        } else if self.core.is_code(self.core.sel.head.block) && self.core.sel.is_collapsed() {
            // A newline keeps the current line's indentation.
            let h = self.core.sel.head;
            let text = self.core.text_of(h.block).map(|t| t.text.clone()).unwrap_or_default();
            let line_start = text[..h.offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let indent: String = text[line_start..h.offset].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            self.core.break_coalescing();
            self.core.insert_text(&format!("\n{indent}"));
            self.core.break_coalescing();
        } else if !self.core.markdown_enter_shortcut() {
            self.core.autolink_at_caret();
            self.core.enter();
        }
        self.changed(cx);
    }
    fn soft_break(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || self.core.in_block_mode() {
            return;
        }
        self.core.break_coalescing();
        self.core.insert_text("\n");
        self.core.break_coalescing();
        self.changed(cx);
    }
    fn tab(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if !self.core.in_block_mode() && self.core.is_code(self.core.sel.head.block) {
            self.core.insert_text("    ");
        } else if self.core.in_block_mode() || !self.core.cell_step(true) {
            self.core.indent();
        }
        self.changed(cx);
    }
    fn shift_tab(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if !self.core.in_block_mode() && self.core.is_code(self.core.sel.head.block) {
            // Remove up to 4 leading spaces of the current line.
            let h = self.core.sel.head;
            let text = self.core.text_of(h.block).map(|t| t.text.clone()).unwrap_or_default();
            let ls = text[..h.offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let n = text[ls..].chars().take(4).take_while(|c| *c == ' ').count();
            if n > 0 {
                self.core.checkpoint(EditKind::Other);
                if let Some(t) = self.core.text_mut(h.block) {
                    t.replace(ls..ls + n, &RichText::default());
                }
                self.core.sel = Selection::caret(Pos::new(h.block, h.offset.saturating_sub(n).max(ls)));
            }
        } else if self.core.in_block_mode() || !self.core.cell_step(false) {
            self.core.outdent();
        }
        self.changed(cx);
    }
    fn escape(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            self.core.sel = Selection::caret(self.core.sel.head);
        } else if self.core.cell_sel.is_some() {
            self.core.cell_sel = None;
        } else if self.core.in_block_mode() {
            self.core.clear_block_sel();
        } else {
            let h = self.core.sel.head.block;
            self.core.select_block(h);
        }
        self.changed(cx);
    }
    fn select_all(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.core.select_all();
        self.changed(cx);
    }

    fn toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        commands::run(&mut self.core, name, &json!({}));
        self.changed(cx);
    }
    fn bold(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle("toggleBold", cx);
    }
    fn italic(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle("toggleItalic", cx);
    }
    fn underline(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle("toggleUnderline", cx);
    }
    /// Ctrl/Cmd-K: the host opens its link field.
    fn link(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.read_only {
            cx.emit(RichTextEvent::LinkRequested);
        }
    }

    /// The byte offset of the inline maths atom painted under `p`.
    fn math_at(&self, p: Point<Pixels>, block: BlockId) -> Option<usize> {
        let hit = self.cache.borrow().get(&block)?.atom_at(p)?;
        self.core.math_source(Pos::new(block, hit.offset)).map(|_| hit.offset)
    }

    /// Turns the maths atom at `offset` back into its LaTeX source as text
    /// (`$source`, caret at the end): edit it, then type the closing `$` and
    /// the Markdown shortcut makes it an equation again.
    fn edit_math_source(&mut self, block: BlockId, offset: usize) {
        let Some(src) = self.core.math_source(Pos::new(block, offset)).map(String::from) else { return };
        self.core.break_coalescing();
        self.core.replace_in_block(block, offset..offset + ATOM.len(), &format!("${src}"));
        self.core.break_coalescing();
    }

    /// The inline equation just before or at the caret, as editable source.
    fn edit_math_at_caret(&mut self) -> bool {
        let h = self.core.sel.head;
        let before = h.offset.checked_sub(ATOM.len());
        let at = [before, Some(h.offset)].into_iter().flatten().find(|o| self.core.math_source(Pos::new(h.block, *o)).is_some());
        let Some(o) = at else { return false };
        self.edit_math_source(h.block, o);
        true
    }

    fn set_block(&mut self, ty: &str, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        // The same shortcut again turns the block back into a paragraph.
        let current = commands::selection_state(&self.core)["block"].as_str().map(str::to_owned);
        let ty = if ty != "paragraph" && current.as_deref() == Some(ty) { "paragraph" } else { ty };
        commands::run(&mut self.core, "setBlock", &json!({ "type": ty }));
        self.changed(cx);
    }
    fn paragraph(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("paragraph", cx);
    }
    fn heading1(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading1", cx);
    }
    fn heading2(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading2", cx);
    }
    fn heading3(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading3", cx);
    }
    fn heading4(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading4", cx);
    }
    fn heading5(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading5", cx);
    }
    fn heading6(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("heading6", cx);
    }
    fn code_block(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.set_block("code", cx);
    }
    fn insert_math(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || self.core.in_block_mode() {
            return;
        }
        let s = self.core.sel;
        let seed = if !s.is_collapsed() && s.anchor.block == s.head.block { self.core.selected_text() } else { String::new() };
        if let Some(p) = self.core.insert_math(&seed) {
            if seed.is_empty() {
                self.edit_math_source(p.block, p.offset);
            }
        }
        self.changed(cx);
    }
    fn insert_rule(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle("insertHorizontalRule", cx);
    }
    fn insert_table(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        commands::run(&mut self.core, "insertTable", &json!({ "rows": 3, "cols": 3 }));
        self.changed(cx);
    }
    fn strike(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle("toggleStrike", cx);
    }

    fn undo(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.marked = None;
        self.core.undo();
        self.changed(cx);
    }
    fn redo(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.marked = None;
        self.core.redo();
        self.changed(cx);
    }

    // ----------------------------------------------------------- clipboard

    fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let cells = self.core.cell_sel.is_some();
        let blocks = if cells { self.core.selected_cells_content() } else { self.core.selected_blocks_content() };
        let text = if self.core.in_block_mode() || cells {
            Document { blocks: blocks.clone() }.plain_text()
        } else {
            if self.core.sel.is_collapsed() {
                return false;
            }
            self.core.selected_text()
        };
        cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(text, clipboard_slice(blocks)));
        true
    }
    fn copy(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }
    fn cut(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.copy_selection(cx) {
            return;
        }
        if self.core.cell_sel.is_some() {
            self.core.table_clear_cells();
        } else if self.core.in_block_mode() {
            self.core.delete_selected_blocks();
        } else {
            self.core.delete_selection();
        }
        self.changed(cx);
    }
    fn paste_action(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.paste(false, cx);
    }
    fn paste_plain(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.paste(true, cx);
    }
    /// Our own copies paste as blocks (marks, lists, tables, citations intact);
    /// anything else pastes as plain text.
    fn paste(&mut self, plain: bool, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else { return };
        let Some(string) = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::String(s) => Some(s.clone()),
            _ => None,
        }) else {
            return;
        };
        if self.core.in_block_mode() {
            if let Some(last) = self.core.block_sel_ids().last().copied() {
                self.core.clear_block_sel();
                self.core.caret_to_end_of(last);
            }
        }
        let internal = (!plain)
            .then(|| string.metadata_json::<Value>())
            .flatten()
            .and_then(|m| blocks_from_clipboard(&m));
        match internal {
            Some(blocks) => self.core.paste_blocks(blocks),
            None if !string.text().is_empty() => self.core.paste_text(string.text()),
            None => return,
        }
        self.marked = None;
        self.changed(cx);
    }

    // --------------------------------------------------------------- mouse

    /// The caret position under a window point, and whether it is a row end.
    fn pos_at(&self, p: Point<Pixels>) -> Option<(Pos, bool)> {
        let us = self.core.units();
        let atomic = {
            let bb = self.block_bounds.borrow();
            us.iter().filter(|u| !u.text).find(|u| bb.get(&u.id).is_some_and(|b| b.contains(&p))).map(|u| u.id)
        };
        if let Some(id) = atomic {
            return Some((Pos::new(id, 0), false));
        }
        let ids: Vec<BlockId> = us.iter().filter(|u| u.text).map(|u| u.id).collect();
        // Below everything that was drawn: the end of the document, not the nearest column of the
        // last line.
        if let Some(last) = us.last().filter(|u| u.text) {
            let bottom = {
                let cache = self.cache.borrow();
                let bb = self.block_bounds.borrow();
                cache.values().map(|l| l.bounds.bottom()).chain(bb.values().map(|b| b.bottom())).max()
            };
            if bottom.is_some_and(|b| p.y > b) {
                return Some((Pos::new(last.id, self.core.len_of(last.id)), false));
            }
        }
        let (pos, at_row_end) = hit_test(&self.cache, p, &ids)?;
        Some((Pos::new(pos.block, pos.offset.min(self.core.len_of(pos.block))), at_row_end))
    }

    /// The `href` of the link painted under `p`.
    fn link_at(&self, p: Point<Pixels>, block: BlockId) -> Option<String> {
        let t = self.core.text_of(block)?;
        let cache = self.cache.borrow();
        let layout = cache.get(&block)?;
        t.spans()
            .filter(|(_, m)| m.link.is_some())
            .find(|(r, _)| layout.rects_for(r.clone()).iter().any(|b| b.contains(&p)))
            .and_then(|(_, m)| m.link.clone())
    }

    /// The attrs JSON of the citation atom painted under `p`.
    fn citation_at(&self, p: Point<Pixels>, block: BlockId) -> Option<Value> {
        let hit = self.cache.borrow().get(&block)?.atom_at(p)?;
        match self.core.object_at(Pos::new(block, hit.offset))? {
            InlineKind::Citation(attrs) => Some((**attrs).clone()),
            _ => None,
        }
    }

    pub fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some((pos, at_row_end)) = self.pos_at(ev.position) else { return };
        let plain_click = ev.click_count == 1 && !ev.modifiers.shift;
        self.pressed_link = None;
        if plain_click {
            if let Some(attrs) = self.citation_at(ev.position, pos.block) {
                cx.emit(RichTextEvent::CitationClicked(attrs));
                return;
            }
            if !self.read_only {
                if let Some(offset) = self.math_at(ev.position, pos.block) {
                    self.core.clear_block_sel();
                    self.edit_math_source(pos.block, offset);
                    self.changed(cx);
                    return;
                }
            }
            if let Some(href) = self.link_at(ev.position, pos.block) {
                if self.read_only {
                    cx.emit(RichTextEvent::LinkClicked(href));
                    return;
                }
                self.pressed_link = Some(href);
            }
        }
        self.core.clear_block_sel();
        self.goal_x = None;
        let text = self.core.text_of(pos.block).map(|t| t.text.clone()).unwrap_or_default();
        if ev.modifiers.shift {
            if !self.extend_cells_to(ev.position) && self.scope_of(pos.block) == self.scope_of(self.core.sel.anchor.block) {
                self.set_caret(pos, true);
            }
        } else if ev.click_count == 2 && !text.is_empty() {
            let r = rc::word_at(&text, pos.offset);
            self.set_caret(Pos::new(pos.block, r.start), false);
            self.core.sel.head = Pos::new(pos.block, r.end);
        } else if ev.click_count >= 3 {
            self.set_caret(Pos::new(pos.block, 0), false);
            self.core.sel.head = Pos::new(pos.block, text.len());
        } else {
            self.set_caret(pos, false);
            self.caret_row_end = at_row_end.then_some((pos.block, pos.offset));
        }
        self.dragging = ev.click_count == 1;
        self.drag_at = Some(ev.position);
        self.emit_selection(cx);
        self.blink_anchor = Instant::now();
        cx.notify();
    }

    fn drag_to(&mut self, p: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_at = Some(p);
        if self.extend_cells_to(p) {
            self.emit_selection(cx);
            cx.notify();
            return;
        }
        let Some((pos, at_row_end)) = self.pos_at(p) else { return };
        // A drag stays inside the anchor's table cell, or out of tables.
        if pos != self.core.sel.head && self.scope_of(pos.block) == self.scope_of(self.core.sel.anchor.block) {
            self.core.sel.head = pos;
            self.caret_row_end = at_row_end.then_some((pos.block, pos.offset));
            self.emit_selection(cx);
            cx.notify();
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging {
            self.dragging = false;
            self.drag_at = None;
            if let Some(href) = self.pressed_link.take()
                && self.core.sel.is_collapsed()
            {
                cx.emit(RichTextEvent::LinkClicked(href));
            }
            cx.notify();
        }
    }

    /// A drag held above or below the viewport scrolls it, and the selection
    /// follows. Runs every frame while dragging.
    fn text_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.drag_at.filter(|_| self.dragging) else { return };
        let view = self.scroll.bounds();
        let d = drag_scroll_delta(f32::from(at.y), f32::from(view.top()), f32::from(view.bottom()));
        if d == 0.0 {
            return;
        }
        self.drag_to(at, cx);
        self.scroll_by(px(d));
        window.request_animation_frame();
    }

    /// Scroll down by `dy` (negative scrolls up), within the content.
    fn scroll_by(&self, dy: Pixels) {
        let off = self.scroll.offset();
        let max = self.scroll.max_offset().y;
        let y = (off.y - dy).clamp(-max, px(0.));
        self.scroll.set_offset(point(off.x, y));
    }

    // -------------------------------------------------------------- reveal

    /// Scroll the caret into view against the layout of the previous frame.
    fn apply_reveal(&mut self, window: &mut Window) {
        if self.reveal == 0 {
            return;
        }
        self.reveal -= 1;
        let view = self.scroll.bounds();
        let head = self.core.sel.head;
        let target = match self.core.block_sel {
            Some(b) => self.block_bounds.borrow().get(&b.head).copied(),
            None => self.cache.borrow().get(&head.block).map(|l| {
                let at = if self.caret_row_end == Some((head.block, head.offset)) {
                    l.position_at_row_end(head.offset)
                } else {
                    l.position_for(head.offset)
                };
                Bounds::new(at, size(px(2.), l.line_height))
            }).or_else(|| self.block_bounds.borrow().get(&head.block).copied()),
        };
        if let Some(t) = target {
            let margin = px(REVEAL_MARGIN);
            let d = if t.top() < view.top() + margin {
                t.top() - (view.top() + margin)
            } else if t.bottom() > view.bottom() - margin {
                (t.bottom() - (view.bottom() - margin)).min(t.top() - view.top() - margin)
            } else {
                px(0.)
            };
            if d != px(0.) {
                self.scroll_by(d);
            }
        }
        if self.reveal > 0 || target.is_none() {
            window.request_animation_frame();
        }
    }

    // ---------------------------------------------------------- input paths

    fn head_text(&self) -> Option<String> {
        if self.core.in_block_mode() {
            return None;
        }
        self.core.text_of(self.core.sel.head.block).map(|t| t.text.clone())
    }

    /// Selection reported to the platform: within the head block only.
    fn reported_range(&self, text: &str) -> (Range<usize>, bool) {
        let s = self.core.sel;
        let h = s.head.offset.min(text.len());
        if s.anchor.block == s.head.block {
            let a = s.anchor.offset.min(text.len());
            (a.min(h)..a.max(h), h < a)
        } else {
            (h..h, false)
        }
    }

    // --------------------------------------------------------------- render

    fn root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.focus.is_focused(window);
        let caret_on = self.caret_shown(window, cx);
        let content = super::render::content(self, focused, caret_on);
        let entity = cx.entity();

        macro_rules! on {
            ($d:expr, $(($a:ty, $f:ident)),* $(,)?) => {{
                let mut d = $d;
                $( d = d.on_action(cx.listener(|this: &mut Self, _: &$a, w, cx| this.$f(w, cx))); )*
                d
            }};
        }

        let root = div()
            .id("zn-richtext-editor")
            .key_context(k::KEY_CONTEXT)
            .track_focus(&self.focus)
            .debug_selector(|| "rich-editor".into())
            .cursor(if self.over_link { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let over = !this.dragging
                    && this.pos_at(ev.position).is_some_and(|(pos, _)| this.link_at(ev.position, pos.block).is_some());
                if std::mem::replace(&mut this.over_link, over) != over {
                    cx.notify();
                }
            }))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            // Fill a fixed-height box too (`flex_1` only does so inside a flex parent), so a click
            // on the empty space below the text lands on the editor and focuses it.
            .h_full()
            .overflow_hidden();
        let root = on!(
            root,
            (k::MoveLeft, move_left),
            (k::MoveRight, move_right),
            (k::MoveUp, move_up),
            (k::MoveDown, move_down),
            (k::SelectLeft, select_left),
            (k::SelectRight, select_right),
            (k::SelectUp, select_up),
            (k::SelectDown, select_down),
            (k::WordLeft, word_left),
            (k::WordRight, word_right),
            (k::SelectWordLeft, select_word_left),
            (k::SelectWordRight, select_word_right),
            (k::LineStart, line_start),
            (k::LineEnd, line_end),
            (k::SelectLineStart, select_line_start),
            (k::SelectLineEnd, select_line_end),
            (k::DocStart, doc_start),
            (k::DocEnd, doc_end),
            (k::SelectToDocStart, select_to_doc_start),
            (k::SelectToDocEnd, select_to_doc_end),
            (k::Backspace, backspace),
            (k::Delete, delete),
            (k::DeleteWordBack, delete_word_back),
            (k::DeleteWordForward, delete_word_forward),
            (k::DeleteToLineStart, delete_to_line_start),
            (k::Enter, enter),
            (k::SoftBreak, soft_break),
            (k::Tab, tab),
            (k::ShiftTab, shift_tab),
            (k::Escape, escape),
            (k::SelectAll, select_all),
            (k::Copy, copy),
            (k::Cut, cut),
            (k::Paste, paste_action),
            (k::PastePlain, paste_plain),
            (k::Undo, undo),
            (k::Redo, redo),
            (k::Bold, bold),
            (k::Italic, italic),
            (k::Underline, underline),
            (k::Link, link),
            (k::Paragraph, paragraph),
            (k::Heading1, heading1),
            (k::Heading2, heading2),
            (k::Heading3, heading3),
            (k::Heading4, heading4),
            (k::Heading5, heading5),
            (k::Heading6, heading6),
            (k::CodeBlock, code_block),
            (k::InsertMath, insert_math),
            (k::InsertRule, insert_rule),
            (k::InsertTable, insert_table),
            (k::Strike, strike),
        );
        root.on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(
                div()
                    .id("zn-richtext-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            // Registers the IME handler and the window-level drag listeners.
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |bounds, _, window, cx| {
                        let focus = entity.read(cx).focus.clone();
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                        let moving = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                moving.update(cx, |s, cx| match event.pressed_button {
                                    Some(MouseButton::Left) if s.dragging => s.drag_to(event.position, cx),
                                    None => s.end_drag(cx),
                                    _ => {}
                                });
                            }
                        });
                        let up = entity.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                up.update(cx, |s, cx| s.end_drag(cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }
}

impl gpui::Render for RichTextEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(tokens) = cx.try_global::<ThemeTokens>() {
            let theme = RichTheme::from_tokens(tokens);
            if theme != self.theme {
                self.theme = theme;
                self.cache.borrow_mut().clear();
            }
        }
        self.apply_reveal(window);
        self.text_autoscroll(window, cx);
        self.root(window, cx)
    }
}

impl EntityInputHandler for RichTextEditor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let t = self.head_text()?;
        let r = from16(&t, range.start)..from16(&t, range.end);
        actual.replace(to16(&t, r.start)..to16(&t, r.end));
        Some(t[r].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let t = self.head_text()?;
        let (r, reversed) = self.reported_range(&t);
        Some(UTF16Selection { range: to16(&t, r.start)..to16(&t, r.end), reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let (b, r) = self.marked.as_ref()?;
        if *b != self.core.sel.head.block {
            return None;
        }
        let t = self.core.text_of(*b)?;
        Some(to16(&t.text, r.start)..to16(&t.text, r.end))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || self.core.in_block_mode() {
            return;
        }
        let head = self.core.sel.head.block;
        if let Some((b, r)) = self.marked.take() {
            self.core.sel = Selection { anchor: Pos::new(b, r.start), head: Pos::new(b, r.end) };
        } else if let (Some(r16), Some(t)) = (range, self.head_text()) {
            let (rep, _) = self.reported_range(&t);
            let r = from16(&t, r16.start)..from16(&t, r16.end);
            if r != rep {
                self.core.sel = Selection { anchor: Pos::new(head, r.start), head: Pos::new(head, r.end) };
            }
        }
        type_into(&mut self.core, text);
        self.goal_x = None;
        self.changed(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        new_sel: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || self.core.in_block_mode() {
            return;
        }
        if self.core.text_of(self.core.sel.head.block).is_none() || self.core.sel.head.block != self.core.sel.anchor.block {
            // An atomic caret or a cross-block selection: clear it first.
            if !self.core.sel.is_collapsed() {
                self.core.delete_selection();
            }
            if self.core.text_of(self.core.sel.head.block).is_none() {
                self.core.insert_text("");
            }
        }
        let head = self.core.sel.head.block;
        let t = self.core.text_of(head).map(|t| t.text.clone()).unwrap_or_default();
        let r = match (&self.marked, range) {
            (Some((b, r)), _) if *b == head => r.clone(),
            (_, Some(r16)) => from16(&t, r16.start)..from16(&t, r16.end),
            _ => self.reported_range(&t).0,
        };
        self.core.replace_in_block(head, r.clone(), text);
        self.marked = (!text.is_empty()).then(|| (head, r.start..r.start + text.len()));
        if let Some(ns) = new_sel {
            let t2 = self.core.text_of(head).map(|t| t.text.clone()).unwrap_or_default();
            let base = to16(&t2, r.start);
            let a = from16(&t2, base + ns.start);
            let b = from16(&t2, base + ns.end);
            self.core.sel = Selection { anchor: Pos::new(head, a), head: Pos::new(head, b) };
        }
        self.changed(cx);
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let head = self.core.sel.head.block;
        let t = self.core.text_of(head)?.text.clone();
        let cache = self.cache.borrow();
        let l = cache.get(&head)?;
        let at = |ix: usize| {
            if self.caret_row_end == Some((head, ix)) { l.position_at_row_end(ix) } else { l.position_for(ix) }
        };
        let a = at(from16(&t, range.start));
        let b = at(from16(&t, range.end));
        Some(Bounds::from_corners(a, point(b.x.max(a.x), b.y + l.line_height)))
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let head = self.core.sel.head.block;
        let t = self.core.text_of(head)?.text.clone();
        let cache = self.cache.borrow();
        let l = cache.get(&head)?;
        Some(to16(&t, l.index_for(p).min(t.len())))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        !self.read_only
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(src: &str) -> Core {
        let blocks = src.lines().map(|l| Block::text(l.strip_prefix('p').unwrap_or(l).trim_start())).collect();
        let mut c = Core::new(Document { blocks });
        let first = c.units()[0].id;
        c.sel = Selection::caret(Pos::new(first, 0));
        c
    }

    #[test]
    fn utf16_mapping_round_trips() {
        let s = "a\u{1F600}b\u{e9}\u{4e2d}";
        assert_eq!(to16(s, 0), 0);
        assert_eq!(to16(s, 1), 1);
        // The emoji is two UTF-16 units, four bytes.
        assert_eq!(to16(s, 5), 3);
        assert_eq!(from16(s, 3), 5);
        assert_eq!(from16(s, 1), 1);
        for (i, _) in s.char_indices() {
            assert_eq!(from16(s, to16(s, i)), i);
        }
        assert_eq!(from16(s, 99), s.len());
        assert_eq!(to16(s, 99), s.encode_utf16().count());
    }

    #[test]
    fn typing_applies_markdown_shortcuts() {
        let mut c = doc("p");
        type_into(&mut c, "#");
        type_into(&mut c, " ");
        let id = c.sel.head.block;
        assert!(matches!(c.kind_of(id), Some(BlockKind::Heading { level: 1 })));
        type_into(&mut c, "hi");
        assert_eq!(c.text_of(id).unwrap().text, "hi");
        // A bare newline is the Enter action's job.
        type_into(&mut c, "\n");
        assert_eq!(c.text_of(id).unwrap().text, "hi");
    }

    #[test]
    fn clipboard_slice_round_trips_marks() {
        let mut c = doc("p hello world");
        let id = c.sel.head.block;
        c.sel = Selection { anchor: Pos::new(id, 0), head: Pos::new(id, 5) };
        commands::run(&mut c, "toggleBold", &json!({}));
        let slice = clipboard_slice(c.selected_blocks_content());
        let blocks = blocks_from_clipboard(&slice).expect("slice");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text.text, "hello");
        assert!(blocks[0].text.marks_at(0).bold);
        assert!(blocks_from_clipboard(&json!({ "other": 1 })).is_none());
    }

    #[test]
    fn paste_of_own_slice_into_a_document() {
        let mut c = doc("p one\np two");
        let slice = clipboard_slice(vec![Block::text("X")]);
        let blocks = blocks_from_clipboard(&slice).unwrap();
        let first = c.units()[0].id;
        c.sel = Selection::caret(Pos::new(first, 3));
        c.paste_blocks(blocks);
        assert_eq!(c.text_of(first).unwrap().text, "oneX");
    }

    #[test]
    fn drag_scroll_only_outside_the_viewport() {
        assert_eq!(drag_scroll_delta(50.0, 0.0, 100.0), 0.0);
        assert!(drag_scroll_delta(-30.0, 0.0, 100.0) < 0.0);
        assert!(drag_scroll_delta(150.0, 0.0, 100.0) > 0.0);
        assert!(drag_scroll_delta(100000.0, 0.0, 100.0) <= 24.0);
    }

}
