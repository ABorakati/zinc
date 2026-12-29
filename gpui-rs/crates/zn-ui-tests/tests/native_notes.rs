//! Headless end-to-end tests for the native note editor inside the item pane.
//!
//! Each test builds a real `AppState` over a throwaway SQLite library, mounts the real
//! `ItemPaneView` in a GPUI test window, opens a note with "Edit notes natively" on or off, drives
//! the editor and the toolbar's command path, and reads the saved note HTML back from the library.

use std::time::Duration;

use gpui::{
    AppContext as _,
    Entity, EntityInputHandler, IntoElement, TestAppContext, VisualTestContext,
    point, px, size,
};
use serde_json::{Map, Value, json};
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_richtext::editor::core::{Pos, Selection};
use zn_richtext::html::{parse_note, serialize_note};
use zn_ui_itempane::ItemPaneView;
use zn_ui_richtext::{RichTextEditor, RichTextEvent};
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::TextInputEvent;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../core/native/crates/zn-richtext/tests/fixtures/html"
);

fn fixture_html(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{name}.html")).expect("fixture").trim_end().to_owned()
}

fn golden_html(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/expected/{name}.html")).expect("golden")
}

/// What the editor writes for a note that was opened and saved without changing anything.
fn normalised(html: &str) -> String {
    let (doc, meta) = parse_note(html).expect("parse");
    serialize_note(&doc, &meta)
}

fn wrap(body: &str) -> String {
    format!("<div data-schema-version=\"10\">{body}</div>")
}

/// Every value of `name="..."` in the HTML, in order.
fn attr_values(html: &str, name: &str) -> Vec<String> {
    let pat = format!("{name}=\"");
    let mut out = vec![];
    let mut rest = html;
    while let Some(i) = rest.find(&pat) {
        rest = &rest[i + pat.len()..];
        let end = rest.find('"').unwrap();
        out.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    out
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    keys: Vec<String>,
    _env: EnvIsolationGuard,
}

/// Open a library holding the given notes (keys N0000001, N0000002, ...), select the first one,
/// and mount the item pane.
fn rig<'a>(cx: &'a mut TestAppContext, native: bool, notes: &[String]) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty("native-notes").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut keys = vec![];
    {
        let db = fixture.open_db().expect("db");
        for (i, html) in notes.iter().enumerate() {
            let key = format!("N000000{}", i + 1);
            let mut map = Map::new();
            map.insert("itemType".into(), json!("note"));
            map.insert("note".into(), json!(html));
            create_item(&db, &map, Some(1), CreateItemOptions { key: Some(key.clone()), now_iso: None })
                .map_err(|e| e.to_string())
                .expect("create note");
            keys.push(key);
        }
    }
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.native_note_editor = native;
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    let mut r = Rig { cx: vcx, view, state, fixture, keys, _env: env };
    r.select(0);
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(520.), px(700.)), move |_, _| v.into_element());
    }

    /// Let timers and effects run, then draw (so the pane builds or drops its editor).
    fn settle(&mut self, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
        self.cx.run_until_parked();
        self.redraw();
    }

    /// Wait past the 800 ms save debounce.
    fn wait_for_save(&mut self) {
        self.settle(1000);
    }

    fn select(&mut self, i: usize) {
        let key = self.keys[i].clone();
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == key).unwrap_or(0);
            s.select_item(key, idx, false, false, cx);
        });
        self.cx.run_until_parked();
        self.redraw();
    }

    fn edit(&mut self, i: usize) {
        let key = self.keys[i].clone();
        let v = self.view.clone();
        self.cx.update(|window, cx| v.update(cx, |v, cx| v.test_edit_note(&key, window, cx)));
        self.settle(0);
    }

    fn click_close(&mut self) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_click_close(cx)));
        self.settle(0);
    }

    fn click_save(&mut self) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_click_save(cx)));
        self.settle(0);
    }

    fn editor(&self) -> Entity<RichTextEditor> {
        self.cx.read(|cx| self.view.read(cx).test_native_editor()).expect("native editor is open")
    }

    /// The stored note HTML, read back through a fresh connection to the library file.
    fn stored(&self, i: usize) -> String {
        let db = self.fixture.open_db().expect("db");
        get_item_detail(&db as &dyn SqlBackend, &self.keys[i])
            .expect("detail")
            .expect("note exists")
            .data
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn modified(&self, i: usize) -> String {
        let db = self.fixture.open_db().expect("db");
        let d = get_item_detail(&db as &dyn SqlBackend, &self.keys[i]).unwrap().unwrap();
        format!("{}|{}", d.data["dateModified"], d.data.get("version").cloned().unwrap_or(Value::Null))
    }

    fn with_editor<R>(&mut self, f: impl FnOnce(&mut RichTextEditor, &mut gpui::Context<RichTextEditor>) -> R) -> R {
        let ed = self.editor();
        self.cx.update(|_, cx| ed.update(cx, f))
    }

    /// Put the caret at the end of the n-th text block.
    fn caret_end(&mut self, n: usize) {
        self.with_editor(|ed, _| {
            let id = ed.core.units().into_iter().filter(|u| u.text).nth(n).unwrap().id;
            ed.core.caret_to_end_of(id);
        });
    }

    /// Select `word` inside the n-th text block.
    fn select_word(&mut self, n: usize, word: &str) {
        self.with_editor(|ed, _| {
            let id = ed.core.units().into_iter().filter(|u| u.text).nth(n).unwrap().id;
            let text = ed.core.text_of(id).unwrap().plain_text();
            let start = text.find(word).unwrap_or_else(|| panic!("{word:?} not in {text:?}"));
            ed.core.sel = Selection { anchor: Pos::new(id, start), head: Pos::new(id, start + word.len()) };
        });
    }

    fn type_text(&mut self, s: &str) {
        let ed = self.editor();
        let s = s.to_owned();
        self.cx.update(|window, cx| ed.update(cx, |ed, cx| ed.replace_text_in_range(None, &s, window, cx)));
        self.cx.run_until_parked();
    }

    /// The call every toolbar button makes.
    fn toolbar(&mut self, name: &str, args: Value) {
        let v = self.view.clone();
        let name = name.to_owned();
        self.cx.update(|window, cx| v.update(cx, |v, cx| v.test_toolbar_command(&name, args, window, cx)));
        self.cx.run_until_parked();
    }

    fn has_native_editor(&self) -> bool {
        self.cx.read(|cx| self.view.read(cx).test_native_editor().is_some())
    }

    fn toast_titles(&self) -> Vec<String> {
        self.cx.read(|cx| self.state.read(cx).toasts.iter().map(|t| t.title.clone()).collect())
    }
}

// 1. Setting off keeps today's Markdown editor.
#[gpui::test]
fn setting_off_uses_the_markdown_editor(cx: &mut TestAppContext) {
    let html = wrap("<p>Plain <strong>bold</strong> note</p>");
    let mut r = rig(cx, false, &[html.clone()]);
    r.edit(0);
    assert!(!r.has_native_editor(), "no rich editor when the setting is off");
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_editing()));
    let md = r.cx.read(|cx| r.view.read(cx).test_markdown_text(cx));
    assert!(md.contains("Plain") && md.contains("bold"), "{md}");
    assert!(!r.cx.read(|cx| r.view.read(cx).test_native_failed()));
    r.settle(1000);
    assert_eq!(r.stored(0), html, "opening for edit writes nothing");
}

// 2. Opening and closing without changes writes nothing.
#[gpui::test]
fn open_and_close_without_changes_writes_nothing(cx: &mut TestAppContext) {
    for name in ["02-inline-marks", "11-citations", "12-annotations"] {
        let input = fixture_html(name);
        let mut r = rig(cx, true, &[input.clone()]);
        assert_eq!(r.stored(0), input);
        let before = r.modified(0);
        r.edit(0);
        assert!(r.has_native_editor(), "{name}: rich editor opens");
        r.wait_for_save();
        r.click_close();
        r.wait_for_save();
        assert_eq!(r.stored(0), input, "{name}: stored HTML is byte-identical");
        assert_eq!(r.modified(0), before, "{name}: nothing was written");
        drop(r);
    }
}

// 2b. An edit that ends where it began serialises to the stored text, so the write is skipped.
#[gpui::test]
fn an_edit_undone_is_not_written(cx: &mut TestAppContext) {
    let golden = golden_html("11-citations");
    let mut r = rig(cx, true, &[golden.clone()]);
    assert_eq!(normalised(&golden), golden, "the Zotero golden is stable under parse and save");
    let before = r.modified(0);
    r.edit(0);
    r.caret_end(0);
    r.type_text("x");
    r.toolbar("undo", json!({}));
    r.wait_for_save();
    assert_eq!(r.stored(0), golden);
    assert_eq!(r.modified(0), before, "no write for an unchanged serialisation");
}

// 2c. First save normalises to exactly what Zotero writes.
#[gpui::test]
fn first_save_matches_the_zotero_golden(cx: &mut TestAppContext) {
    for name in ["02-inline-marks", "11-citations", "12-annotations", "05-lists", "04-links"] {
        let mut r = rig(cx, true, &[fixture_html(name)]);
        r.edit(0);
        r.caret_end(0);
        r.type_text("x");
        r.toolbar("undo", json!({}));
        r.click_save();
        assert_eq!(r.stored(0), golden_html(name).trim_end_matches('\n').to_owned(), "{name}");
        drop(r);
    }
}

// 3. Typing saves, and citation / annotation attributes survive byte for byte.
#[gpui::test]
fn typing_saves_after_the_debounce_and_keeps_citations_and_annotations(cx: &mut TestAppContext) {
    for name in ["11-citations", "12-annotations", "02-inline-marks"] {
        let input = fixture_html(name);
        let mut r = rig(cx, true, &[input.clone()]);
        r.edit(0);
        r.caret_end(0);
        r.type_text(" Added words.");
        // Not saved yet, inside the debounce window.
        r.settle(300);
        assert_eq!(r.stored(0), input, "{name}: not saved before the debounce");
        r.wait_for_save();
        let saved = r.stored(0);
        assert_ne!(saved, input);
        assert!(saved.contains("Added words."), "{name}: {saved}");
        assert!(parse_note(&saved).is_ok(), "{name}: saved note still parses");
        for attr in ["data-citation", "data-annotation"] {
            assert_eq!(attr_values(&saved, attr), attr_values(&input, attr), "{name}: {attr} unchanged");
        }
        // Zotero drops cited items nothing refers to any more; the list must match its golden.
        assert_eq!(
            attr_values(&saved, "data-citation-items"),
            attr_values(&golden_html(name), "data-citation-items"),
            "{name}: data-citation-items"
        );
        drop(r);
    }
}

// 4. Inline formatting through the toolbar's command path.
#[gpui::test]
fn toolbar_inline_formatting_is_saved_in_zotero_form(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>alpha beta gamma delta epsilon zeta eta</p>")]);
    r.edit(0);
    let steps: [(&str, &str, Value); 6] = [
        ("alpha", "toggleBold", json!({})),
        ("beta", "toggleItalic", json!({})),
        ("gamma", "toggleSub", json!({})),
        ("delta", "toggleSup", json!({})),
        ("epsilon", "setTextColor", json!({ "color": "#ff2020" })),
        ("zeta", "setBgColor", json!({ "color": "#ffd40080" })),
    ];
    for (word, cmd, args) in steps {
        r.select_word(0, word);
        r.toolbar(cmd, args);
    }
    r.wait_for_save();
    let saved = r.stored(0);
    for want in ["<strong>alpha</strong>", "<em>beta</em>", "<sub>gamma</sub>", "<sup>delta</sup>"] {
        assert!(saved.contains(want), "missing {want}: {saved}");
    }
    assert!(saved.contains("<span style=\"color: rgb(255, 32, 32);\">epsilon</span>"), "{saved}");
    assert!(saved.contains("<span style=\"background-color: rgba(255, 212, 0, 0.5);\">zeta</span>"), "{saved}");
    // The saved note reads back to the same text and re-saves identically.
    assert_eq!(normalised(&saved), saved);
}

// 5. Block commands, then undo back to the original.
#[gpui::test]
fn lists_headings_quotes_and_undo(cx: &mut TestAppContext) {
    let original = normalised(&wrap("<p>one</p><p>two</p><p>three</p>"));
    let mut r = rig(cx, true, &[original.clone()]);
    r.edit(0);
    r.caret_end(0);
    r.toolbar("toggleBulletList", json!({}));
    r.caret_end(1);
    r.toolbar("setBlock", json!({ "type": "heading2" }));
    r.caret_end(2);
    r.toolbar("toggleQuote", json!({}));
    r.wait_for_save();
    let saved = r.stored(0);
    assert!(saved.contains("<ul>") && saved.contains("<li>"), "{saved}");
    assert!(saved.contains("<h2>two</h2>"), "{saved}");
    assert!(saved.contains("<blockquote>") && saved.contains("three"), "{saved}");
    for _ in 0..10 {
        r.toolbar("undo", json!({}));
    }
    r.wait_for_save();
    assert_eq!(r.stored(0), original, "undo returns the saved HTML to the original");
}

// 6. Link field.
#[gpui::test]
fn link_field_applies_an_https_link(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>visit our site today</p>")]);
    r.edit(0);
    r.select_word(0, "site");
    let ed = r.editor();
    r.cx.update(|_, cx| ed.update(cx, |_, cx| cx.emit(RichTextEvent::LinkRequested)));
    r.settle(0);
    assert!(r.cx.read(|cx| r.view.read(cx).test_link_panel_open()), "link field opens");
    let input = r.cx.read(|cx| r.view.read(cx).test_link_input());
    r.cx.update(|_, cx| {
        input.update(cx, |inp, cx| {
            inp.set_text("example.org", cx);
            cx.emit(TextInputEvent::Submit("example.org".into()));
        })
    });
    r.settle(0);
    assert!(!r.cx.read(|cx| r.view.read(cx).test_link_panel_open()), "link field closes");
    r.wait_for_save();
    let saved = r.stored(0);
    assert!(saved.contains("href=\"https://example.org\""), "{saved}");
    assert!(saved.contains(">site</a>"), "{saved}");
}

// 7. Switching items flushes a pending edit.
#[gpui::test]
fn switching_items_saves_the_pending_edit(cx: &mut TestAppContext) {
    let a = wrap("<p>first note</p>");
    let b = wrap("<p>second note</p>");
    let mut r = rig(cx, true, &[a.clone(), b.clone()]);
    r.edit(0);
    r.caret_end(0);
    r.type_text(" edited");
    r.settle(100);
    assert_eq!(r.stored(0), a, "still inside the debounce window");
    r.select(1);
    assert!(r.stored(0).contains("first note edited"), "{}", r.stored(0));
    assert_eq!(r.stored(1), b, "the other note is untouched");
    r.wait_for_save();
    assert_eq!(r.stored(1), b);
}

// 7b. Save and Close flush too.
#[gpui::test]
fn save_and_close_flush_pending_edits(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>hello</p>")]);
    r.edit(0);
    r.caret_end(0);
    r.type_text(" saved");
    r.click_save();
    assert!(r.stored(0).contains("hello saved"));
    r.edit(0);
    r.caret_end(0);
    r.type_text(" closed");
    r.click_close();
    assert!(r.stored(0).contains("hello saved closed"), "{}", r.stored(0));
    assert!(r.with_editor(|ed, _| ed.read_only), "back in View the editor is read-only");
}

// 8. A note the rich editor cannot read opens as text.
#[gpui::test]
fn unreadable_note_opens_as_text(cx: &mut TestAppContext) {
    // `parse_note` accepts every input we tried (scripts, broken tables, bad JSON attributes), so the
    // failure is forced through a test-only switch on the pane.
    let bad = wrap("<p>cannot be shown</p>");
    let mut r = rig(cx, true, &[bad.clone(), wrap("<p>other</p>")]);
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, _| v.test_force_parse_error(true)));
    r.select(1);
    r.select(0);
    assert!(r.toast_titles().is_empty(), "View falls back quietly");
    r.edit(0);
    assert!(!r.has_native_editor());
    assert!(r.cx.read(|cx| r.view.read(cx).test_native_failed()));
    assert!(r.toast_titles().iter().any(|t| t == "Opened as text"), "{:?}", r.toast_titles());
    assert!(!r.cx.read(|cx| r.view.read(cx).test_markdown_text(cx)).is_empty());
    r.wait_for_save();
    assert_eq!(r.stored(0), bad);
}

// 9. Read-only editor refuses formatting and saves nothing.
#[gpui::test]
fn read_only_view_refuses_commands_and_saves_nothing(cx: &mut TestAppContext) {
    let html = wrap("<p>do not touch</p>");
    let mut r = rig(cx, true, &[html.clone()]);
    assert!(r.with_editor(|ed, _| ed.read_only));
    r.select_word(0, "touch");
    let ed = r.editor();
    for cmd in ["toggleBold", "toggleItalic", "setBlock", "toggleBulletList", "undo"] {
        let ok = r.cx.update(|window, cx| ed.update(cx, |ed, cx| ed.run_command(cmd, &json!({ "type": "heading1" }), window, cx)));
        assert!(!ok, "{cmd} must be refused");
    }
    r.type_text("nope");
    r.wait_for_save();
    assert_eq!(r.stored(0), html);
    assert_eq!(r.with_editor(|ed, _| ed.document().plain_text()), "do not touch");
}

// 10. Right-to-left paragraphs.
#[gpui::test]
fn rtl_paragraph_round_trips_and_accepts_arabic(cx: &mut TestAppContext) {
    let original = normalised(&wrap("<p dir=\"rtl\">مرحبا بالعالم</p><p>Left to right</p>"));
    assert!(original.contains("<p dir=\"rtl\">مرحبا بالعالم</p>"), "{original}");
    let mut r = rig(cx, true, &[original.clone()]);
    let before = r.modified(0);
    r.edit(0);
    r.wait_for_save();
    r.click_close();
    assert_eq!(r.stored(0), original, "RTL note round-trips unchanged");
    assert_eq!(r.modified(0), before);

    r.edit(0);
    r.caret_end(0);
    r.type_text(" جديد");
    r.wait_for_save();
    let saved = r.stored(0);
    assert!(saved.contains("<p dir=\"rtl\">مرحبا بالعالم جديد</p>"), "{saved}");
    assert!(saved.contains("<p>Left to right</p>"), "{saved}");
    assert!(parse_note(&saved).is_ok());
}

// 11. View shows the same editor, read-only, built from the parsed note.
#[gpui::test]
fn view_uses_the_read_only_editor_with_the_parsed_document(cx: &mut TestAppContext) {
    let html = wrap("<p>H<sub>2</sub>O and x<sup>2</sup></p><ul><li><p>item text</p></li></ul>");
    let mut r = rig(cx, true, &[html.clone()]);
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_editing()), "starts in View");
    assert!(r.has_native_editor(), "View builds the rich editor");
    let (expected, meta) = parse_note(&html).expect("parse");
    assert!(r.with_editor(|ed, _| ed.read_only));
    assert_eq!(r.with_editor(|ed, _| ed.document().plain_text()), expected.plain_text());
    assert_eq!(r.with_editor(|ed, _| serialize_note(ed.document(), &meta)), serialize_note(&expected, &meta));
    let ed = r.editor();
    for cmd in ["toggleBold", "toggleSubscript", "setBlock", "toggleBulletList", "undo"] {
        let ok = r.cx.update(|window, cx| ed.update(cx, |ed, cx| ed.run_command(cmd, &json!({ "type": "heading1" }), window, cx)));
        assert!(!ok, "{cmd} must be refused in View");
    }
    r.type_text("nope");
    r.wait_for_save();
    assert_eq!(r.stored(0), html);
    assert!(r.toast_titles().iter().all(|t| t != "Opened as text"));
}

// 12. View -> Edit -> View keeps one editor and its content.
#[gpui::test]
fn view_edit_view_keeps_the_same_editor(cx: &mut TestAppContext) {
    let html = wrap("<p>first</p><p>second</p>");
    let mut r = rig(cx, true, &[html.clone()]);
    let view_ed = r.editor();
    r.edit(0);
    assert_eq!(r.editor(), view_ed, "Edit reuses the View editor");
    assert!(!r.with_editor(|ed, _| ed.read_only));
    r.caret_end(1);
    r.type_text(" words");
    r.click_save();
    assert_eq!(r.editor(), view_ed, "back in View, still the same editor");
    assert!(r.with_editor(|ed, _| ed.read_only));
    assert_eq!(r.with_editor(|ed, _| ed.document().plain_text()), "first\nsecond words");
    assert!(r.stored(0).contains("<p>second words</p>"), "{}", r.stored(0));
    r.edit(0);
    assert_eq!(r.editor(), view_ed);
}

// 13. A link clicked in View reaches the pane (the same event Edit uses). The pane refuses this kind of link, so
// the test opens no browser.
#[gpui::test]
fn link_click_in_view_emits_link_clicked(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>see <a href=\"ftp://example.org/x\">here</a></p>")]);
    let ed = r.editor();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let log = seen.clone();
    let _sub = r.cx.update(|_, cx| {
        cx.subscribe(&ed, move |_, ev: &RichTextEvent, _| {
            if let RichTextEvent::LinkClicked(u) = ev {
                log.borrow_mut().push(u.clone());
            }
        })
    });
    r.cx.update(|_, cx| ed.update(cx, |_, cx| cx.emit(RichTextEvent::LinkClicked("ftp://example.org/x".into()))));
    r.settle(0);
    assert_eq!(*seen.borrow(), vec!["ftp://example.org/x".to_owned()]);
    let titles = r.toast_titles();
    assert!(titles.iter().any(|t| t == "Could not open link"), "the pane handled the click: {titles:?}");
}

// 14. A note that fails to parse is still shown in View (old renderer), with no empty view.
#[gpui::test]
fn unreadable_note_in_view_falls_back_to_the_old_renderer(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>cannot be shown</p>"), wrap("<p>other</p>")]);
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, _| v.test_force_parse_error(true)));
    r.select(1);
    r.select(0);
    assert!(!r.has_native_editor());
    assert!(r.cx.read(|cx| r.view.read(cx).test_native_failed()));
    assert!(!r.cx.read(|cx| r.view.read(cx).test_is_editing()));
}

/// Make the open library read-only (a group where this user may not edit), or writable again.
fn set_read_only_library(r: &mut Rig<'_>, read_only: bool) {
    r.state.update(r.cx, |s, _| {
        s.library_read_only = read_only;
        if read_only {
            s.libraries.push(zn_db::db::libraries::Library {
                id: 99,
                library_type: zn_db::db::libraries::LibraryType::Group,
                group_id: Some(99),
                name: "Shared".into(),
                editable: false,
                files_editable: false,
                removed: false,
            });
            s.library_id = 99;
        } else {
            s.libraries.retain(|l| l.id != 99);
            s.library_id = 1;
        }
    });
}

// 15. A refused save keeps the edit: not marked saved, kept in View, written once saving works again.
#[gpui::test]
fn refused_save_keeps_the_edit_until_it_can_be_written(cx: &mut TestAppContext) {
    let html = wrap("<p>hello</p>");
    let mut r = rig(cx, true, &[html.clone()]);
    r.edit(0);
    r.caret_end(0);
    r.type_text(" kept");
    set_read_only_library(&mut r, true);
    r.wait_for_save();
    assert_eq!(r.stored(0), html, "nothing written to a read-only library");
    assert!(r.cx.read(|cx| r.view.read(cx).test_native_dirty()), "the edit is still unsaved");
    assert!(
        r.toast_titles().iter().any(|t| t == "Your note could not be saved"),
        "{:?}",
        r.toast_titles()
    );
    // Save (back to View) fails too; the editor keeps the edit instead of reloading the stored note.
    r.click_save();
    assert!(r.toast_titles().iter().all(|t| t != "Note saved"), "{:?}", r.toast_titles());
    r.settle(0);
    assert_eq!(r.with_editor(|ed, _| ed.document().plain_text()), "hello kept");
    assert_eq!(r.stored(0), html);
    // Once the library is writable again, the next save writes the kept edit.
    set_read_only_library(&mut r, false);
    r.edit(0);
    r.click_save();
    assert!(r.stored(0).contains("hello kept"), "{}", r.stored(0));
    assert!(!r.cx.read(|cx| r.view.read(cx).test_native_dirty()));
}

// 16. Quitting inside the save delay writes the pending edit.
//
// The pane's quit handler (`on_app_quit` in `ItemPaneView::new`) calls `flush_pending_edits`;
// this runs that same call. `TestAppContext::quit` is the test harness's own teardown: calling it
// here shut the app down mid-test (windows cleared) with the rig's window-bound entities still
// alive, and the harness then tore down again, which crashed the test process on macOS.
#[gpui::test]
fn quitting_saves_the_pending_edit(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>before quit</p>")]);
    r.edit(0);
    r.caret_end(0);
    r.type_text(" typed");
    r.settle(100);
    assert!(!r.stored(0).contains("typed"), "still inside the debounce window");
    let v = r.view.clone();
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.flush_pending_edits(cx)));
    assert!(r.stored(0).contains("before quit typed"), "{}", r.stored(0));
}

// 17. Closing the window inside the save delay writes the pending edit.
#[gpui::test]
fn closing_the_window_saves_the_pending_edit(cx: &mut TestAppContext) {
    let mut r = rig(cx, true, &[wrap("<p>before close</p>")]);
    let pane = r.view.downgrade();
    r.cx.update(|window, cx| ItemPaneView::save_note_edits_before_window_closes(pane, window, cx));
    r.edit(0);
    r.caret_end(0);
    r.type_text(" typed");
    r.settle(100);
    assert!(!r.stored(0).contains("typed"), "still inside the debounce window");
    assert!(r.cx.simulate_close(), "the window may close");
    assert!(r.stored(0).contains("before close typed"), "{}", r.stored(0));
}

// 18. A note saved by a newer Zotero opens read-only, says why, and is never written.
#[gpui::test]
fn newer_schema_note_opens_read_only(cx: &mut TestAppContext) {
    let newer = format!(
        "<div data-schema-version=\"{}\"><p>from the future</p><future-block>kept</future-block></div>",
        zn_richtext::html::SCHEMA_VERSION + 1
    );
    let mut r = rig(cx, true, &[newer.clone()]);
    assert!(r.with_editor(|ed, _| ed.read_only));
    r.edit(0);
    r.settle(0);
    assert!(r.cx.read(|cx| r.view.read(cx).test_is_editing()), "Edit was entered");
    assert!(r.with_editor(|ed, _| ed.read_only), "but the editor stays read-only");
    assert!(
        r.toast_titles().iter().any(|t| t == "This note can only be viewed"),
        "{:?}",
        r.toast_titles()
    );
    r.caret_end(0);
    r.type_text(" nope");
    let ed = r.editor();
    let ok = r.cx.update(|window, cx| ed.update(cx, |ed, cx| ed.run_command("toggleBold", &json!({}), window, cx)));
    assert!(!ok, "formatting is refused");
    r.wait_for_save();
    r.click_save();
    r.click_close();
    assert_eq!(r.stored(0), newer, "stored note is untouched");
    drop(r);
    // A current note is still editable.
    let mut r2 = rig(cx, true, &[wrap("<p>today</p>")]);
    r2.edit(0);
    assert!(!r2.with_editor(|ed, _| ed.read_only));
}

// 19. A note changed elsewhere while being edited is not overwritten: the edit becomes a second note.
#[gpui::test]
fn note_changed_elsewhere_keeps_both_versions(cx: &mut TestAppContext) {
    let original = wrap("<p>original text</p>");
    let mut r = rig(cx, true, &[original.clone()]);
    r.edit(0);
    r.caret_end(0);
    r.type_text(" mine");
    // Sync (another connection) changes the note inside the save delay.
    let theirs = wrap("<p>their text</p>");
    {
        let db = r.fixture.open_db().expect("db");
        let mut patch = Map::new();
        patch.insert("note".into(), json!(theirs));
        zn_db::db::items::patch_item(&db as &dyn SqlBackend, &r.keys[0], &patch).expect("external change");
    }
    r.wait_for_save();
    assert_eq!(r.stored(0), theirs, "the other change is not overwritten");
    assert!(
        r.toast_titles().iter().any(|t| t == "This note was changed somewhere else"),
        "{:?}",
        r.toast_titles()
    );
    let copy_key = r
        .cx
        .read(|cx| r.state.read(cx).items.iter().map(|i| i.key.clone()).find(|k| k != &r.keys[0]))
        .expect("a second note holds the edit");
    let db = r.fixture.open_db().expect("db");
    let copy = get_item_detail(&db as &dyn SqlBackend, &copy_key).unwrap().unwrap();
    let copy_html = copy.data["note"].as_str().unwrap_or_default().to_owned();
    assert!(copy_html.contains("original text mine"), "{copy_html}");
    // The pane now shows the note as stored, and nothing more is written to it.
    r.settle(0);
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_native_note_key()).as_deref(), Some(r.keys[0].as_str()));
    assert_eq!(r.with_editor(|ed, _| ed.document().plain_text()), "their text");
    r.click_save();
    assert_eq!(r.stored(0), theirs);
}
