//! Headless UI tests for the reader's annotation tools, with real mouse events.

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, ClipboardItem, Entity, Modifiers, MouseButton, MouseDownEvent, Pixels,
    Point, TestAppContext, VisualTestContext, point, px, size,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};
use zn_ui_reader::ReaderView;
use zn_ui_state::AppState;

const ATT: &str = seed_keys::ATT_LANCET_PDF;

/// The GPUI test window defaults to a pixel density of 2.0, which makes every page raster ~4x
/// larger. These tests work in logical pixels and page fractions, so the rig runs at 1.0.
const TEST_SCALE_FACTOR: f32 = 1.0;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    reader: Entity<ReaderView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    open_with_pdf(cx, label, None)
}

fn open_with_pdf<'a>(cx: &'a mut TestAppContext, label: &str, bytes: Option<&[u8]>) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let pdf = if let Some(bytes) = bytes {
        let path = fixture.dir.join("test.pdf");
        std::fs::write(&path, bytes).expect("write test PDF");
        Some(path.to_string_lossy().into_owned())
    } else {
        find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned())
    };
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(ATT.into(), "Sample Article".into(), pdf, st, cx)
    });
    vcx.simulate_scale_factor_change(TEST_SCALE_FACTOR);
    vcx.simulate_resize(size(px(1300.), px(900.)));
    let mut rig = Rig {
        cx: vcx,
        state,
        reader,
        _fixture: fixture,
        _env: env,
    };
    rig.wait_ready();
    rig.reader.update(rig.cx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(false, cx);
    });
    rig.draw();
    rig
}

impl Rig<'_> {
    fn wait_ready(&mut self) {
        for _ in 0..50 {
            self.cx.run_until_parked();
            if self.cx.read(|cx| self.reader.read(cx).is_ready_for_test()) {
                return;
            }
            self.cx.executor().advance_clock(Duration::from_millis(100));
        }
        panic!("the PDF should finish loading");
    }

    fn draw(&mut self) {
        for _ in 0..2 {
            self.cx.update(|window, cx| {
                window.refresh();
                let clear = window.draw(cx);
                clear.clear(cx);
            });
            self.cx.run_until_parked();
        }
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is shown"))
    }

    fn press(&mut self, position: Point<Pixels>, button: MouseButton) {
        self.cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button,
            click_count: 1,
            first_mouse: false,
        });
        self.draw();
    }

    fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.draw();
    }

    fn click(&mut self, at: Point<Pixels>) {
        self.press(at, MouseButton::Left);
        self.release(at);
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.press(from, MouseButton::Left);
        self.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        self.draw();
        self.release(to);
    }

    /// The window position of a point of the first page (page fractions).
    fn on_page(&mut self, x: f32, y: f32) -> Point<Pixels> {
        let page = self
            .cx
            .read(|cx| self.reader.read(cx).page_bounds_for_test(0))
            .expect("the first page is shown");
        point(
            page.left() + page.size.width * x,
            page.top() + page.size.height * y,
        )
    }

    fn color(&self) -> &'static str {
        self.cx.read(|cx| self.reader.read(cx).tool_color_for_test())
    }

    fn open_card(&self) -> Option<(String, bool)> {
        self.cx.read(|cx| self.reader.read(cx).annotation_card_for_test())
    }
}

#[gpui::test]
fn plugin_reads_completed_pdf_selection_and_not_stale_text(cx: &mut TestAppContext) {
    use serde_json::{Value, json};
    use zn_wasm_runtime::dispatch_reader_import;

    let mut rig = open(cx, "reader-plugin-selection");
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });
    let host = rig
        .cx
        .read(|cx| rig.state.read(cx).plugin_reader_host())
        .expect("reader host");
    let selection = |id: &str| {
        dispatch_reader_import(
            &host,
            "reader-probe",
            "get-selection",
            &[json!(id)],
            &|cap| cap == "reader.read",
        )
        .expect("reader selection")
        .expect("reader import")
    };
    let original = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test());
    assert_eq!(selection(ATT), Value::Null);

    // A genuine drag across the first two words of the bundled demo article's title.
    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));
    rig.press(a, MouseButton::Left);
    rig.cx
        .simulate_mouse_move(b, MouseButton::Left, Modifiers::default());
    rig.draw();
    assert_eq!(
        selection(ATT),
        Value::Null,
        "only a finished selection is published"
    );
    rig.release(b);
    let selected = selection(ATT);
    assert_eq!(selected["text"], "Deep learning");
    assert_eq!(selected["draft"]["text"], selected["text"]);
    assert_eq!(selected["draft"]["kind"], "highlight");
    assert_eq!(selected["draft"]["position"]["pageIndex"], 0);
    assert_eq!(selected["draft"]["pageLabel"], "1");
    assert!(selected["draft"]["key"].is_null(), "not a saved annotation");
    let rects = selected["draft"]["position"]["rects"]
        .as_array()
        .expect("PDF rectangles");
    assert_eq!(rects.len(), 1);
    let rect = rects[0].as_array().expect("rectangle");
    assert_eq!(rect.len(), 4);
    // Coordinates are PDF points with a bottom-left origin, not normalized UI fractions.
    let x0 = rect[0].as_f64().unwrap();
    let y0 = rect[1].as_f64().unwrap();
    let x1 = rect[2].as_f64().unwrap();
    let y1 = rect[3].as_f64().unwrap();
    assert!(40.0 < x0 && x0 < x1 && x1 < 220.0, "{rect:?}");
    assert!(700.0 < y0 && y0 < y1 && y1 < 810.0, "{rect:?}");
    assert_eq!(
        rig.cx
            .read(|cx| rig.reader.read(cx).annotations_for_test())
            .len(),
        original.len(),
        "reading a selection creates no annotation"
    );
    assert!(
        dispatch_reader_import(
            &host,
            "reader-probe",
            "get-selection",
            &[json!(ATT)],
            &|_| false
        )
        .is_err()
    );

    // Snapshot refresh and a second open tab cannot replace or inherit this selection.
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(
            seed_keys::ATT_ARABIC_PDF,
            "Other PDF",
            seed_keys::ITEM_LANCET,
            cx,
        );
        st.sync_plugin_reader_state();
    });
    assert_eq!(selection(ATT), selected);
    assert_eq!(selection(seed_keys::ATT_ARABIC_PDF), Value::Null);
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });

    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    assert_eq!(
        selection(ATT),
        Value::Null,
        "Escape clears the plugin's view"
    );
    rig.drag(b, a);
    assert_eq!(
        selection(ATT),
        selected,
        "reverse drag selects the same words"
    );
    rig.reader
        .update(rig.cx, |view, cx| view.set_reading_view(true, cx));
    rig.reader
        .update(rig.cx, |view, cx| view.set_reading_view(false, cx));
    rig.draw();
    assert_eq!(
        selection(ATT),
        Value::Null,
        "switching reader mode clears the selection"
    );
    assert!(
        !rig.cx
            .read(|cx| rig.reader.read(cx).reading_probe_for_test().has_selection)
    );
    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));
    rig.drag(a, b);
    assert_eq!(selection(ATT), selected);

    let note_tool = rig.bounds("reader-tool-note").center();
    rig.click(note_tool);
    let note = rig.on_page(0.04, 0.12);
    rig.click(note);
    assert_eq!(
        selection(ATT),
        Value::Null,
        "a note pin is not selected text"
    );
    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    rig.click(note_tool);
    rig.drag(a, b);
    assert_eq!(selection(ATT), selected);
    rig.state.update(rig.cx, |st, cx| {
        st.close_reader_tab(ATT, cx);
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });
    assert_eq!(
        selection(ATT),
        Value::Null,
        "close/reopen must not retain old text"
    );
}

#[gpui::test]
fn plugin_selection_events_follow_completed_native_pdf_gestures(cx: &mut TestAppContext) {
    use serde_json::{Value, json};
    use zn_wasm_runtime::{PluginEvent, dispatch_reader_import};

    let mut rig = open(cx, "reader-plugin-selection-events");
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });
    let (host, bus) = rig.cx.read(|cx| {
        let state = rig.state.read(cx);
        (state.plugin_reader_host().expect("reader host"),
         state.plugin_event_bus().expect("event bus"))
    });
    // The real app pump is not wired in this reader fixture: inspect the same queued events
    // that the off-thread dispatcher will use, with no guest code or timers involved.
    bus.lock().unwrap().subscribe_reader("probe", vec!["selection-changed".into()]);
    bus.lock().unwrap().subscribe_reader("other", vec!["page-changed".into()]);
    let observed = || bus.lock().unwrap().take_queued();
    let selection = || {
        dispatch_reader_import(
            &host,
            "probe",
            "get-selection",
            &[json!(ATT)],
            &|cap| cap == "reader.read",
        )
        .expect("reader selection")
        .expect("reader import")
    };
    let event = |selection| PluginEvent::ReaderEvent {
        kind: "selection-changed".into(),
        event: json!({"tag": "selection-changed", "val": {
            "reader": ATT,
            "selection": selection,
        }}),
    };
    assert!(observed().is_empty());
    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));
    rig.press(a, MouseButton::Left);
    rig.cx.simulate_mouse_move(b, MouseButton::Left, Modifiers::default());
    rig.draw();
    assert!(observed().is_empty(), "no event while the pointer moves");
    assert_eq!(selection(), Value::Null);
    rig.release(b);
    let selected = selection();
    assert_eq!(selected["text"], "Deep learning");
    let completed = observed();
    assert_eq!(completed, vec![event(selected.clone())]);
    let deliveries = bus.lock().unwrap().deliveries(&completed[0]);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].plugin, "probe");
    assert_eq!(deliveries[0].callback(), "reader-events.on-reader-event");
    assert_eq!(deliveries[0].args, vec![json!({
        "tag": "selection-changed", "val": {"reader": ATT, "selection": selected.clone()}
    })]);

    // The old selection is unreadable during a replacement gesture. Releasing over exactly
    // the same words must not dispatch a transient clear followed by a duplicate selection.
    rig.press(b, MouseButton::Left);
    rig.cx.simulate_mouse_move(a, MouseButton::Left, Modifiers::default());
    rig.draw();
    assert_eq!(selection(), Value::Null);
    assert!(observed().is_empty(), "no transient clear during drag");
    rig.release(a);
    assert_eq!(selection(), selected);
    assert!(observed().is_empty(), "same completed selection is not a change");

    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    assert_eq!(observed(), vec![event(Value::Null)]);
    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    assert!(observed().is_empty(), "duplicate clear is not a change");

    // The upstream keyboard-copy action must also clear the plugin selection once.
    rig.drag(a, b);
    assert_eq!(observed(), vec![event(selected.clone())]);
    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "Deep learning");
    assert_eq!(selection(), Value::Null);
    assert_eq!(observed(), vec![event(Value::Null)]);

    // Highlight also dispatches completed native text, without saving an annotation.
    let highlight = rig.bounds("reader-tool-hl").center();
    rig.click(highlight);
    let original_annotations = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test()).len();
    rig.drag(a, b);
    let highlighted = selection();
    assert_eq!(highlighted["text"], "Deep learning");
    assert_eq!(observed(), vec![event(highlighted)]);
    assert_eq!(rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test()).len(), original_annotations);
    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    assert_eq!(observed(), vec![event(Value::Null)]);
    rig.click(highlight);

    rig.drag(a, b);
    assert_eq!(observed(), vec![event(selected.clone())]);
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(seed_keys::ATT_ARABIC_PDF, "Other PDF", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });
    assert_eq!(selection(), selected);
    assert!(observed().is_empty(), "switching tabs preserves their own selections");

    rig.reader.update(rig.cx, |view, cx| view.set_reading_view(true, cx));
    assert_eq!(observed(), vec![event(Value::Null)]);
    rig.reader.update(rig.cx, |view, cx| view.set_reading_view(false, cx));
    rig.draw();
    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));
    rig.drag(a, b);
    assert_eq!(observed(), vec![event(selection())]);
    // Closing a reader drops the cached selection even if a replacement drag was interrupted.
    rig.press(a, MouseButton::Left);
    assert!(observed().is_empty());
    rig.state.update(rig.cx, |st, cx| {
        st.close_reader_tab(ATT, cx);
        st.sync_plugin_reader_state();
    });
    assert_eq!(observed(), vec![event(Value::Null)]);
    assert!(observed().is_empty());
}

#[gpui::test]
fn plugin_never_receives_synthetic_text_for_a_blank_pdf(cx: &mut TestAppContext) {
    use serde_json::{Value, json};
    use zn_wasm_runtime::dispatch_reader_import;

    let blank = super::reader_zoom_and_thumbs_ui::make_multi_page_pdf(1);
    let mut rig = open_with_pdf(cx, "reader-plugin-blank-selection", Some(&blank));
    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(ATT, "Blank PDF", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
    });
    let host = rig
        .cx
        .read(|cx| rig.state.read(cx).plugin_reader_host())
        .expect("reader host");
    let selection = || {
        dispatch_reader_import(
            &host,
            "reader-probe",
            "get-selection",
            &[json!(ATT)],
            &|cap| cap == "reader.read",
        )
        .expect("reader selection")
        .expect("reader import")
    };
    let bus = rig.cx.read(|cx| rig.state.read(cx).plugin_event_bus().expect("event bus"));
    bus.lock().unwrap().subscribe_reader("probe", vec!["selection-changed".into()]);
    let (a, b) = (rig.on_page(0.20, 0.30), rig.on_page(0.50, 0.50));
    rig.drag(a, b);
    assert_eq!(selection(), Value::Null, "Selected region is not PDF text");
    let highlight = rig.bounds("reader-tool-hl").center();
    rig.click(highlight);
    rig.click(b);
    assert_eq!(selection(), Value::Null, "Passage on page is not PDF text");
    assert!(bus.lock().unwrap().take_queued().is_empty(), "no synthetic text events");
}

#[gpui::test]
fn right_click_on_the_color_button_lists_all_colors(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-tool-colors");
    assert_eq!(rig.color(), "Yellow");
    let button = rig.bounds("reader-tool-color").center();
    rig.press(button, MouseButton::Right);
    assert_eq!(rig.color(), "Yellow", "opening the list changes nothing");
    let blue = rig.bounds("reader-tool-color-Blue").center();
    rig.click(blue);
    assert_eq!(rig.color(), "Blue", "the button behind the list does not step on");
    assert!(rig.cx.debug_bounds("reader-tool-color-Blue").is_none(), "the list closed");

    rig.click(button);
    assert_eq!(rig.color(), "Purple", "a left click still takes the next color, once");

    rig.press(button, MouseButton::Right);
    let page = rig.on_page(0.03, 0.12);
    rig.click(page);
    assert!(
        rig.cx.debug_bounds("reader-tool-color-Blue").is_none(),
        "a click elsewhere closes the list"
    );
}

#[gpui::test]
fn a_drawn_area_opens_its_comment_on_click_with_the_tool_on_or_off(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-area-click");
    let tool = rig.bounds("reader-tool-area").center();
    rig.click(tool);
    let (a, b) = (rig.on_page(0.02, 0.10), rig.on_page(0.30, 0.25));
    rig.drag(a, b);
    let areas = rig
        .cx
        .read(|cx| rig.reader.read(cx).annotations_for_test())
        .into_iter()
        .filter(|a| a.annotation_type == "image")
        .collect::<Vec<_>>();
    assert_eq!(areas.len(), 1);
    assert_eq!(rig.open_card(), None);

    // The tool stays on after drawing.
    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));

    // A comment typed there is kept when a click elsewhere closes the card.
    rig.cx.simulate_input("axis is wrong");
    let outside = rig.on_page(0.97, 0.06);
    rig.click(outside);
    assert_eq!(rig.open_card(), None);
    let saved = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test());
    let area = saved.iter().find(|a| a.id == areas[0].id).expect("area");
    assert_eq!(area.comment, "axis is wrong");

    rig.click(tool);
    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));
    let all = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test());
    assert_eq!(all.len(), saved.len(), "clicking draws nothing");

    // The card's own button and closing the document keep what was typed too.
    let comment = |rig: &Rig| {
        let rows = rig.cx.read(|cx| rig.state.read(cx).reader_annotations(ATT));
        rows.expect("annotations")
            .iter()
            .find(|row| row["id"] == areas[0].id.as_str())
            .map(|row| row["comment"].as_str().unwrap_or_default().to_owned())
    };
    rig.cx.simulate_input(" indeed");
    let close = rig.bounds("ann-pop-close").center();
    rig.click(close);
    assert_eq!(rig.open_card(), None);
    let by_button = comment(&rig).expect("area is saved");
    assert!(by_button.contains("indeed"), "{by_button}");

    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));
    rig.cx.simulate_input(" at last");
    let reader = rig.reader.downgrade();
    rig.cx.update(|window, _| window.remove_window());
    let Rig { cx, state, reader: open, _fixture, _env } = rig;
    drop(open);
    state.update(cx, |_, cx| cx.notify()); // closed views are released with the next update
    cx.run_until_parked();
    assert!(reader.upgrade().is_none(), "the document is closed");
    let rows = cx.read(|cx| state.read(cx).reader_annotations(ATT)).expect("annotations");
    assert!(
        rows.iter().any(|row| row["comment"].as_str().is_some_and(|c| c.contains("at last"))),
        "{rows:?}"
    );
}

/// Put `text` on the clipboard, press `keys`, and return what the clipboard holds then.
fn clipboard_after(rig: &mut Rig, text: &str, keys: &str) -> String {
    rig.cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
    rig.cx.simulate_keystrokes(keys);
    rig.draw();
    rig.cx.read_from_clipboard().and_then(|c| c.text()).expect("clipboard text")
}

#[gpui::test]
fn copy_key_copies_the_selected_text_with_every_tool(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-copy-key");
    // The first two words of the demo article's title.
    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));

    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "before", "nothing is selected");
    for keys in ["ctrl-c", "cmd-c"] {
        rig.drag(a, b);
        assert_eq!(clipboard_after(&mut rig, "before", keys), "Deep learning", "{keys}");
    }

    // Selected while a marking tool is on.
    for tool in ["reader-tool-hl", "reader-tool-ul"] {
        let button = rig.bounds(tool).center();
        rig.click(button);
        rig.drag(a, b);
        assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "Deep learning", "{tool}");
        rig.click(button);
    }

    // The other tools draw or place something with a drag, but keep an earlier selection.
    for tool in ["reader-tool-note", "reader-tool-area", "reader-tool-ink", "reader-tool-eraser"] {
        rig.drag(a, b);
        let button = rig.bounds(tool).center();
        rig.click(button);
        assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "Deep learning", "{tool}");
        rig.click(button);
    }

    // Copy Bibliography has this shortcut.
    rig.drag(a, b);
    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-shift-c"), "before");
}

#[gpui::test]
fn copy_key_copies_the_selected_text_of_the_reading_view(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-copy-key-reading-view");
    rig.reader.update(rig.cx, |view, cx| view.set_reading_view(true, cx));
    rig.draw();
    let pane = rig.bounds("reader-reading-pane");
    // Drag from the first line of text under the middle of the pane.
    let x = pane.center().x;
    let selected = (1..40)
        .find_map(|step| {
            let y = pane.top() + px(20. * step as f32);
            rig.drag(point(x, y), point(x + px(120.), y + px(30.)));
            rig.cx.read(|cx| rig.reader.read(cx).reading_probe_for_test().selected_text)
        })
        .expect("a drag selects text");
    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), selected.trim());
}

#[gpui::test]
fn copy_key_leaves_the_clipboard_alone_on_a_page_without_text(cx: &mut TestAppContext) {
    let blank = super::reader_zoom_and_thumbs_ui::make_multi_page_pdf(1);
    let mut rig = open_with_pdf(cx, "reader-copy-key-blank", Some(&blank));
    let (a, b) = (rig.on_page(0.20, 0.30), rig.on_page(0.50, 0.50));
    rig.drag(a, b);
    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "before");
    let highlight = rig.bounds("reader-tool-hl").center();
    rig.click(highlight);
    rig.click(b);
    assert_eq!(clipboard_after(&mut rig, "before", "ctrl-c"), "before");
}

#[gpui::test]
fn pdf_selection_popup_mounts_and_dispatches_plugin_action(cx: &mut TestAppContext) {
    use serde_json::json;
    use zn_wasm_runtime::mock_reader_popup::{LISTENER, PLUGIN_ID, component};

    let mut rig = open(cx, "reader-plugin-popup");
    let path = rig._fixture.dir.join("popup-probe");
    std::fs::create_dir_all(&path).expect("create test plugin");
    std::fs::write(
        path.join("plugin.wasm"),
        component().expect("actual WIT component"),
    )
    .expect("write component");
    std::fs::write(
        path.join("manifest.json"),
        json!({
            "manifest_version": 1, "id": PLUGIN_ID, "name": "Popup Probe", "version": "0.1.0",
            "zinc": {"api_version": "0.1"},
            "main": {"wasm": "plugin.wasm", "world": "plugin-reader", "language": "rust"},
            "activation_events": ["onStartup"],
            "permissions": {"capabilities": ["reader.ui", "reader.read"]}
        })
        .to_string(),
    )
    .expect("write manifest");

    rig.state.update(rig.cx, |st, cx| {
        st.open_attachment_tab(ATT, "Sample Article", seed_keys::ITEM_LANCET, cx);
        st.sync_plugin_reader_state();
        st.approve_plugin_install(&path, &["reader.ui".into(), "reader.read".into()], cx)
            .expect("install probe");
    });
    // This test uses a real component, compiled in the test's temporary plugin directory.
    for _ in 0..100 {
        rig.draw();
        if rig.cx.read(|cx| {
            rig.state
                .read(cx)
                .plugins
                .plugins
                .iter()
                .any(|p| p.id == PLUGIN_ID && p.enabled)
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        rig.cx.read(|cx| rig
            .state
            .read(cx)
            .plugins
            .plugins
            .iter()
            .any(|p| p.id == PLUGIN_ID && p.enabled)),
        "probe installed and enabled"
    );

    let ids = rig.cx.read(|cx| {
        rig.state
            .read(cx)
            .plugins
            .selection_popup_listeners
            .iter()
            .filter(|(plugin, _, _)| plugin == PLUGIN_ID)
            .map(|(_, listener, _)| listener.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        ids,
        vec![LISTENER.to_owned()],
        "later registration replaces the first"
    );

    let (a, b) = (rig.on_page(0.145, 0.095), rig.on_page(0.255, 0.095));
    rig.press(a, MouseButton::Left);
    rig.cx
        .simulate_mouse_move(b, MouseButton::Left, Modifiers::default());
    rig.draw();
    assert!(
        rig.cx.debug_bounds("reader-float-plugin-actions").is_none(),
        "do not mount while dragging"
    );
    // A different plugin callback may hold the runtime during the first render.
    // Creating the view must not depend on getting that lock on the UI thread.
    let runtime = rig.cx.read(|cx| rig.state.read(cx).plugin_popup_runtime());
    std::thread::scope(|scope| {
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        let runtime_for_lock = runtime.clone();
        scope.spawn(move || {
            let _guard = runtime_for_lock.lock().expect("runtime lock");
            entered_tx.send(()).expect("signal held");
            let _ = release.recv_timeout(Duration::from_secs(10));
        });
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("runtime held");
        rig.release(b);
        assert!(runtime.try_lock().is_err(), "runtime still busy");
        assert_eq!(
            rig.cx
                .read(|cx| rig.reader.read(cx).plugin_popup_view_count_for_test()),
            1,
            "the first completed selection queues exactly one mount while runtime is busy"
        );
        release_tx.send(()).expect("release runtime");
    });
    let wait_for = |rig: &mut Rig<'_>, selector: &'static str| {
        for _ in 0..100 {
            rig.draw();
            if let Some(bounds) = rig.cx.debug_bounds(selector) {
                return bounds;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("expected {selector}");
    };
    let button = wait_for(&mut rig, "reader-float-plugin-probe");
    rig.draw();
    let native_toolbar = rig.cx
        .debug_bounds("reader-float-native-toolbar")
        .expect("native selection toolbar");
    let plugin_strip = rig.cx
        .debug_bounds("reader-float-plugin-actions")
        .expect("plugin action strip");
    assert_eq!(
        plugin_strip.size.width,
        native_toolbar.size.width,
        "plugin strip follows the native toolbar width"
    );
    assert!(
        rig.cx
            .debug_bounds("reader-float-plugin-duplicate")
            .is_none(),
        "redraw does not remount"
    );
    rig.click(button.center());
    wait_for(&mut rig, "reader-float-plugin-pressed");
    assert!(
        rig.cx.debug_bounds("reader-float-plugin-probe").is_none(),
        "press updates mounted view"
    );

    // Reload the actual component under the same plugin/listener id, without rendering
    // the intermediate stopped state or changing the native text selection.
    rig.state.update(rig.cx, |st, cx| {
        {
            let runtime = st.plugin_popup_runtime();
            let mut host = runtime.lock().expect("plugin runtime");
            host.stop_plugin_lifecycle(PLUGIN_ID).expect("stop probe");
            host.start_plugin_lifecycle(PLUGIN_ID).expect("restart probe");
        }
        st.sync_plugins_ui();
        cx.notify();
    });
    wait_for(&mut rig, "reader-float-plugin-probe");
    assert!(
        rig.cx.debug_bounds("reader-float-plugin-pressed").is_none(),
        "reload must not retain the old component's view"
    );

    rig.cx.simulate_keystrokes("escape");
    rig.draw();
    assert!(
        rig.cx.debug_bounds("reader-float-plugin-actions").is_none(),
        "dismissal removes popup actions"
    );
    rig.drag(a, b);
    wait_for(&mut rig, "reader-float-plugin-probe"); // unmounted old instance, even when selection text matches
    rig.state.update(rig.cx, |st, cx| {
        st.set_plugin_permission(PLUGIN_ID, "reader.read", false, cx)
            .expect("revoke reader permission");
    });
    for _ in 0..100 {
        rig.draw();
        if rig.cx.debug_bounds("reader-float-plugin-actions").is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        rig.cx.debug_bounds("reader-float-plugin-actions").is_none(),
        "revoked reader access removes popup actions"
    );
}
