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
fn a_click_opens_a_pasted_link_and_a_drag_selects_it(cx: &mut TestAppContext) {
    let editor_cell: Rc<RefCell<Option<Entity<RichTextEditor>>>> = Rc::new(RefCell::new(None));
    let cell = editor_cell.clone();
    let (_boxed, vcx) = cx.add_window_view(move |window, cx| {
        let editor = cx.new(|cx| RichTextEditor::new(doc(&[""]), window, cx));
        *cell.borrow_mut() = Some(editor.clone());
        Boxed(editor)
    });
    let editor = editor_cell.borrow().clone().unwrap();
    let link = "zinc://select/library/items/ABCD1234";
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string(link.into()));
    vcx.update(|window, cx| editor.read(cx).focus.clone().focus(window, cx));
    vcx.run_until_parked();
    vcx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" });
    let opened = Rc::new(RefCell::new(vec![]));
    let sink = opened.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&editor, move |_, e: &RichTextEvent, _| {
            if let RichTextEvent::LinkClicked(href) = e {
                sink.borrow_mut().push(href.clone());
            }
        })
        .detach();
    });
    vcx.run_until_parked();
    let line = editor.read_with(vcx, |ed, _| ed.cache.borrow().values().next().expect("a drawn line").bounds);
    let (a, b) = (point(line.left() + px(12.), line.top() + px(6.)), point(line.left() + px(60.), line.top() + px(6.)));
    vcx.simulate_click(a, gpui::Modifiers::default());
    assert_eq!(*opened.borrow(), [link]);
    vcx.simulate_mouse_down(a, MouseButton::Left, gpui::Modifiers::default());
    vcx.simulate_mouse_move(b, MouseButton::Left, gpui::Modifiers::default());
    vcx.simulate_mouse_up(b, MouseButton::Left, gpui::Modifiers::default());
    assert_eq!(opened.borrow().len(), 1, "a drag selects the text of the link");
    assert!(!editor.read_with(vcx, |ed, _| ed.core.sel.is_collapsed()));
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

/// Hosts the editor in a narrow column so long paragraphs wrap.
struct Narrow(Entity<RichTextEditor>);

impl Render for Narrow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(260.)).h(px(600.)).child(self.0.clone())
    }
}

/// Real wrapping through the element, with a text system that returns
/// right-to-left lines in visual order as the platforms do.
#[test]
fn rtl_paragraphs_wrap_in_reading_order() {
    use crate::test_shaping::VisualOrderTextSystem;
    let arabic = ["مرحبا"; 14].join(" ");
    let mixed = "مرحبا بالعالم hello world 2026 كتاب جديد عن العلوم والتاريخ في المكتبة الكبيرة اليوم";
    let mut app = gpui::TestApp::with_text_system(std::sync::Arc::new(VisualOrderTextSystem(gpui::NoopTextSystem::new())));
    let editor_cell: Rc<RefCell<Option<Entity<RichTextEditor>>>> = Rc::new(RefCell::new(None));
    let cell = editor_cell.clone();
    let (a, m) = (arabic.clone(), mixed.to_string());
    let mut win = app.open_window(move |window, cx| {
        let editor = cx.new(|cx| RichTextEditor::new(doc(&[&a, &m, "plain left to right text that is long enough to wrap twice over"]), window, cx));
        *cell.borrow_mut() = Some(editor.clone());
        Narrow(editor)
    });
    win.draw();
    let editor = editor_cell.borrow().clone().unwrap();
    win.read(|_, cx| {
        let ed = editor.read(cx);
        let ids: Vec<_> = ed.core.units().iter().map(|u| u.id).collect();
        let cache = ed.cache.borrow();
        for (id, text) in ids.iter().zip([arabic.as_str(), mixed, "plain left to right text that is long enough to wrap twice over"]) {
            let l = cache.get(id).expect("laid out");
            assert!(l.rows.len() > 1, "{text:?} wraps");
            assert_eq!(l.rows[0].range.start, 0, "the first row holds the start of {text:?}");
            assert_eq!(l.rows.last().unwrap().range.end, text.len());
            for w in l.rows.windows(2) {
                assert_eq!(w[0].range.end, w[1].range.start, "rows are consecutive");
            }
            let rtl = crate::bidi::rtl_line(text);
            for (ri, r) in l.rows.iter().enumerate() {
                // Every caret stop of the row is found again by a click there.
                let stops: Vec<usize> = (r.range.start..r.range.end).filter(|&i| text.is_char_boundary(i) && !text[i..].starts_with(' ')).collect();
                for &i in &stops {
                    let x = l.position_in_row(ri, i).x;
                    assert!(x >= l.bounds.left() - px(0.5) && x <= l.bounds.right() + px(0.5), "caret {i} inside the box");
                    // Just inside the glyph that starts at the caret; GPUI's own
                    // left-to-right lookup takes the exact x.
                    let nudge = match (rtl, text[i..].starts_with(|c: char| c.is_ascii_alphanumeric())) {
                        (false, _) => px(0.),
                        (true, false) => px(-1.),
                        (true, true) => px(1.),
                    };
                    assert_eq!(l.caret_in_row(ri, x + nudge).0, i, "click finds caret {i} of {text:?}");
                }
                if rtl && text[r.range.start..].starts_with(crate::bidi::is_rtl) {
                    // A row that opens with a right-to-left letter starts at its right edge.
                    let x = l.position_in_row(ri, r.range.start).x;
                    assert!((x - l.bounds.right()).abs() < px(0.5), "row {ri} of {text:?} starts at the right edge");
                } else if !rtl {
                    assert_eq!(l.position_in_row(ri, r.range.start).x, l.bounds.left());
                }
            }
            if text == arabic {
                // Within a row of Arabic the carets run right to left.
                for (ri, r) in l.rows.iter().enumerate() {
                    let xs: Vec<f32> = (r.range.start..r.range.end).filter(|&i| text.is_char_boundary(i)).map(|i| f32::from(l.position_in_row(ri, i).x)).collect();
                    assert!(xs.windows(2).all(|w| w[0] >= w[1]), "row {ri}: {xs:?}");
                }
            }
        }
    });
}
