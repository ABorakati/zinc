//! GPUI tests: the editor as a view in a test window.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AppContext, Entity, Render, Window, Context, ParentElement, Styled, MouseButton, div, IntoElement, EntityInputHandler, TestAppContext, VisualTestContext, WindowHandle, point, px, size};
use serde_json::json;
use zn_richtext::model::{Block, Document};

use crate::{RichTextEditor, RichTextEvent};

fn doc(lines: &[&str]) -> Document {
    Document { blocks: lines.iter().map(|l| Block::text(l)).collect() }
}

struct Harness {
    window: WindowHandle<RichTextEditor>,
    events: Rc<RefCell<Vec<RichTextEvent>>>,
}

fn open(cx: &mut TestAppContext, lines: &[&str]) -> Harness {
    let d = doc(lines);
    let window = cx.add_window(move |window, cx| RichTextEditor::new(d, window, cx));
    let events = Rc::new(RefCell::new(vec![]));
    let entity: Entity<RichTextEditor> = window.entity(cx).unwrap();
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(&entity, move |_, e: &RichTextEvent, _| sink.borrow_mut().push(e.clone())).detach();
    });
    Harness { window, events }
}

impl Harness {
    fn type_text(&self, cx: &mut TestAppContext, s: &str) {
        self.window.update(cx, |ed, window, cx| ed.replace_text_in_range(None, s, window, cx)).unwrap();
    }
    fn command(&self, cx: &mut TestAppContext, name: &str, args: serde_json::Value) -> bool {
        self.window.update(cx, |ed, window, cx| ed.run_command(name, &args, window, cx)).unwrap()
    }
    fn text(&self, cx: &mut TestAppContext) -> String {
        self.window.read_with(cx, |ed, _| ed.document().plain_text()).unwrap()
    }
    fn state(&self, cx: &mut TestAppContext) -> serde_json::Value {
        self.window.read_with(cx, |ed, _| ed.selection_state()).unwrap()
    }
}

#[gpui::test]
fn typing_edits_the_document_and_emits_events(cx: &mut TestAppContext) {
    let h = open(cx, &["hello"]);
    h.command(cx, "focus", json!({}));
    h.window.update(cx, |ed, _, _| {
        let id = ed.core.units()[0].id;
        ed.core.sel = zn_richtext::editor::core::Selection::caret(zn_richtext::editor::core::Pos::new(id, 5));
    }).unwrap();
    h.type_text(cx, " world");
    assert_eq!(h.text(cx), "hello world");
    let events = h.events.borrow();
    assert!(events.contains(&RichTextEvent::Changed));
    assert!(events.iter().any(|e| matches!(e, RichTextEvent::SelectionChanged(_))));
}

#[gpui::test]
fn undo_and_redo_restore_the_text(cx: &mut TestAppContext) {
    let h = open(cx, &["abc"]);
    h.type_text(cx, "X");
    assert_eq!(h.text(cx), "Xabc");
    assert_eq!(h.state(cx)["canUndo"], true);
    assert!(h.command(cx, "undo", json!({})));
    assert_eq!(h.text(cx), "abc");
    assert_eq!(h.state(cx)["canRedo"], true);
    assert!(h.command(cx, "redo", json!({})));
    assert_eq!(h.text(cx), "Xabc");
}

#[gpui::test]
fn commands_change_the_selection_state(cx: &mut TestAppContext) {
    let h = open(cx, &["hello world"]);
    assert!(h.command(cx, "selectAll", json!({})));
    assert_eq!(h.state(cx)["collapsed"], false);
    assert!(h.command(cx, "toggleBold", json!({})));
    assert_eq!(h.state(cx)["marks"]["bold"], true);
    assert!(h.command(cx, "setBlock", json!({ "type": "heading2" })));
    assert_eq!(h.state(cx)["block"], "heading2");
    assert!(!h.command(cx, "noSuchCommand", json!({})));
    let events = h.events.borrow();
    assert!(events.iter().filter(|e| matches!(e, RichTextEvent::SelectionChanged(_))).count() >= 2);
}

#[gpui::test]
fn read_only_refuses_edits_but_allows_selecting(cx: &mut TestAppContext) {
    let h = open(cx, &["fixed"]);
    h.window.update(cx, |ed, _, cx| ed.set_read_only(true, cx)).unwrap();
    h.type_text(cx, "nope");
    assert!(!h.command(cx, "toggleBold", json!({})));
    assert!(h.command(cx, "selectAll", json!({})));
    assert_eq!(h.text(cx), "fixed");
    h.window.update(cx, |ed, _, cx| ed.set_read_only(false, cx)).unwrap();
    assert!(h.command(cx, "toggleItalic", json!({})));
}

#[gpui::test]
fn set_document_replaces_the_note_and_resets_undo(cx: &mut TestAppContext) {
    let h = open(cx, &["one"]);
    h.type_text(cx, "x");
    h.window.update(cx, |ed, _, cx| ed.set_document(doc(&["two", "three"]), cx)).unwrap();
    assert_eq!(h.text(cx), "two\nthree");
    assert_eq!(h.state(cx)["canUndo"], false);
}

#[gpui::test]
fn ime_composition_replaces_the_marked_text(cx: &mut TestAppContext) {
    let h = open(cx, &["a"]);
    h.window.update(cx, |ed, window, cx| {
        ed.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        assert_eq!(ed.marked_text_range(window, cx), Some(0..2));
        ed.replace_and_mark_text_in_range(None, "\u{4f60}", None, window, cx);
        ed.replace_text_in_range(None, "\u{4f60}", window, cx);
        assert_eq!(ed.marked_text_range(window, cx), None);
    }).unwrap();
    assert_eq!(h.text(cx), "\u{4f60}a");
}

#[gpui::test]
fn drawing_lays_out_every_block(cx: &mut TestAppContext) {
    let h = open(cx, &["first line", "second line"]);
    let entity = h.window.entity(cx).unwrap();
    let any: gpui::AnyWindowHandle = h.window.into();
    let mut vcx = VisualTestContext::from_window(any, cx);
    let view = entity.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(400.), px(300.)), move |_, _| view.into_element());
    let n = entity.read_with(&vcx, |ed, _| ed.cache.borrow().len());
    assert_eq!(n, 2);
}

/// Hosts the editor the way the note pane does: a plain fixed-height box with padding.
struct Boxed(Entity<RichTextEditor>);

impl Render for Boxed {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w_full().h(px(320.)).p(px(10.)).child(self.0.clone())
    }
}

#[gpui::test]
fn clicking_empty_space_focuses_the_editor_and_puts_the_caret_at_the_end(cx: &mut TestAppContext) {
    let editor_cell: Rc<RefCell<Option<Entity<RichTextEditor>>>> = Rc::new(RefCell::new(None));
    let cell = editor_cell.clone();
    let (_boxed, vcx) = cx.add_window_view(move |window, cx| {
        let editor = cx.new(|cx| RichTextEditor::new(doc(&["first", "second"]), window, cx));
        *cell.borrow_mut() = Some(editor.clone());
        Boxed(editor)
    });
    let editor = editor_cell.borrow().clone().unwrap();
    vcx.run_until_parked();
    vcx.update(|window, cx| assert!(!editor.read(cx).focus.is_focused(window)));
    // Well below both lines, but inside the 320px box.
    vcx.simulate_click(point(px(60.), px(250.)), gpui::Modifiers::default());
    vcx.update(|window, cx| assert!(editor.read(cx).focus.is_focused(window), "editor took focus"));
    let (head, last_len) = editor.read_with(vcx, |ed, _| {
        let last = ed.core.units().last().unwrap().id;
        (ed.core.sel.head, ed.core.len_of(last))
    });
    assert_eq!(head.offset, last_len, "caret at the end of the last line");
    let _ = MouseButton::Left;
}

#[gpui::test]
fn clicking_an_empty_editor_below_its_first_line_focuses_it(cx: &mut TestAppContext) {
    let editor_cell: Rc<RefCell<Option<Entity<RichTextEditor>>>> = Rc::new(RefCell::new(None));
    let cell = editor_cell.clone();
    let (_boxed, vcx) = cx.add_window_view(move |window, cx| {
        let editor = cx.new(|cx| RichTextEditor::new(doc(&[""]), window, cx));
        *cell.borrow_mut() = Some(editor.clone());
        Boxed(editor)
    });
    let editor = editor_cell.borrow().clone().unwrap();
    vcx.run_until_parked();
    vcx.simulate_click(point(px(150.), px(280.)), gpui::Modifiers::default());
    vcx.update(|window, cx| assert!(editor.read(cx).focus.is_focused(window)));
}
