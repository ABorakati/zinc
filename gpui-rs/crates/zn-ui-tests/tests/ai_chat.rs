//! AI Chat in the real app view: it is gone while off, and once the keyboard is in the chat no
//! key reaches the list, the PDF or the undo history.

use std::fs;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point,
    px, size,
};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_state::item_sections::{ItemSection, SectionDestination};
use zn_ui_state::{ActiveTab, AppState, PopupMenuItem, ReaderTabInfo};

/// A PDF of `pages` letter pages with a few lines of text each.
fn text_pdf(pages: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut bodies = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {pages} >>",
            kids.join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for i in 0..pages {
        let mut content = "BT /F1 12 Tf 72 720 Td ".to_owned();
        for line in 0..30 {
            content.push_str(&format!(
                "(Page {} line {line} is about water and its many uses.) Tj 0 -20 Td ",
                i + 1
            ));
        }
        content.push_str("ET");
        bodies.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        bodies.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (k, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", k + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn draw(vcx: &mut VisualTestContext) {
    for _ in 0..3 {
        vcx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(50));
    }
}

fn open_app<'a>(
    cx: &'a mut TestAppContext,
    fixture: &TempLibraryFixture,
    chat_on: bool,
) -> (Entity<ZincApp>, Entity<AppState>, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    app_state.ai_chat.enabled = chat_on;
    // An assistant of the user's own whose notice is read, so that the message box takes text
    // whatever is installed on this computer. Opening the chat starts it: with these arguments this
    // test program runs no test and ends. Without them it would run every test, this one included.
    app_state.ai_chat.custom_name = Some("Test assistant".to_owned());
    app_state.ai_chat.custom_executable = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    app_state.ai_chat.custom_args = vec!["--exact".to_owned(), "no-such-test".to_owned()];
    app_state.ai_chat.selected_agent_id = Some("custom-3".to_owned());
    app_state.ai_chat.acknowledged_agents = vec!["custom-3".to_owned()];
    cx.update(|cx| {
        cx.set_global(app_state.build_theme_tokens());
        ZincApp::init_chat_theme_for_test(cx);
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let for_app = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(for_app, cx));
    vcx.simulate_resize(size(px(1400.0), px(800.0)));
    draw(vcx);
    (app, state, vcx)
}

#[gpui::test]
fn ai_chat_is_gone_while_it_is_off(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-off").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    fixture
        .open_db()
        .expect("open fixture")
        .execute(
            "INSERT INTO items(key, item_type, title, creators_summary, data, date_added, date_modified, library_id, deleted)
             VALUES('CHATA001', 'journalArticle', 'Alpha', '', ?, '2024-01-01', '2024-01-01', 1, 0)",
            &[SqlValue::Text(r#"{"itemType":"journalArticle","title":"Alpha"}"#.to_owned())],
        )
        .expect("seed item");
    let (app, state, vcx) = open_app(cx, &fixture, false);

    let has_entry = |vcx: &mut VisualTestContext| {
        state.update(vcx, |st, _| {
            st.reload_all_sync();
            let item = st.items.first().cloned().expect("the item is listed");
            zn_ui_list::item_context_menu(st, &item).iter().any(
                |e| matches!(e, PopupMenuItem::Action { label, .. } if label == "Add to AI Chat"),
            )
        })
    };
    assert!(!has_entry(vcx));
    assert!(vcx.debug_bounds("status-chat-toggle").is_none());
    app.update(vcx, |app, cx| app.toggle_chat_sidebar(cx));
    draw(vcx);
    assert!(!app.read_with(vcx, |app, _| app.is_chat_sidebar_open()));

    state.update(vcx, |st, cx| st.set_ai_chat_enabled(true, cx));
    draw(vcx);
    assert!(has_entry(vcx));
    assert!(vcx.debug_bounds("status-chat-toggle").is_some());
    app.update(vcx, |app, cx| app.toggle_chat_sidebar(cx));
    draw(vcx);
    assert!(app.read_with(vcx, |app, _| app.is_chat_sidebar_open()));
    assert!(vcx.debug_bounds("zinc-chat-drop").is_some());

    state.update(vcx, |st, cx| st.set_ai_chat_enabled(false, cx));
    draw(vcx);
    assert!(!app.read_with(vcx, |app, _| app.is_chat_sidebar_open()));
    assert!(vcx.debug_bounds("zinc-chat-drop").is_none());
}

#[gpui::test]
fn prompts_of_a_plugin_come_and_go_with_it(cx: &mut TestAppContext) {
    const PLUGIN: &str = "prompts@zinc.test";
    let fixture = TempLibraryFixture::empty("chat-prompts").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    seed_item(&fixture, "CHATA001", "Alpha");
    let (app, state, vcx) = open_app(cx, &fixture, true);
    let package = fixture.dir.join("prompts-plugin");
    fs::create_dir_all(&package).expect("plugin folder");
    fs::write(
        package.join("manifest.json"),
        r#"{"manifest_version":1,"id":"prompts@zinc.test","name":"Prompts","version":"1.0.0",
            "zinc":{"api_version":"0.1"},"main":{"wasm":"plugin.wasm","world":"plugin"},
            "permissions":{"capabilities":[]}}"#,
    )
    .expect("manifest");
    fs::write(package.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("wasm");
    state.update(vcx, |st, cx| {
        st.reload_all_sync();
        st.selected_keys = vec!["CHATA001".to_owned()];
        st.install_plugin_from_path(&package, cx).expect("install");
        // The message about it lies over the chat.
        st.toasts.clear();
    });
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);
    let menus = ["sidebar-prompts", "sidebar-attach-menu"];
    let menu = |vcx: &mut VisualTestContext| menus.iter().find_map(|id| vcx.debug_bounds(id));
    assert!(menu(vcx).is_none());

    // The plugin sets them while Zinc runs, after the window was drawn.
    let offer = |vcx: &mut VisualTestContext| {
        let host = state.read_with(vcx, |st, _| st.plugin_popup_runtime());
        let plain = |text: &str| serde_json::json!({ "tag": "plain", "val": text });
        let prompt = serde_json::json!({
            "id": "sum", "title": plain("Summary"), "text": plain("Summarise {title}."),
        });
        host.lock()
            .unwrap()
            .call_host_import(PLUGIN, "chat", "set-prompts", &[serde_json::json!([prompt])])
            .expect("set prompts");
        state.update(vcx, |st, cx| st.poll_service_events(cx));
        draw(vcx);
    };
    offer(vcx);
    let button = menu(vcx).expect("the menu of prompts").center();
    // The test window draws the first menu of the chat only from the second press on.
    for _ in 0..2 {
        if vcx.debug_bounds("option-menu").is_none() {
            vcx.simulate_click(button, Modifiers::default());
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();
        }
    }
    let row = vcx.debug_bounds("choice-prompts@zinc.test-sum").expect("the prompt").center();
    vcx.simulate_click(row, Modifiers::default());
    draw(vcx);
    let written = vcx.read(|cx| app.read(cx).chat_composer_text_for_test(cx));
    assert_eq!(written.as_deref(), Some("Summarise \u{201c}Alpha\u{201d}."));

    state.update(vcx, |st, cx| st.toggle_plugin_enabled(PLUGIN, cx));
    draw(vcx);
    assert!(menu(vcx).is_none(), "a disabled plugin offers nothing");
    // A call that was under way while the plugin was disabled brings nothing back.
    offer(vcx);
    assert!(menu(vcx).is_none());
}

fn seed_item(fixture: &TempLibraryFixture, key: &str, title: &str) {
    fixture
        .open_db()
        .expect("open fixture")
        .execute(
            "INSERT INTO items(key, item_type, title, creators_summary, data, date_added, date_modified, library_id, deleted)
             VALUES(?, 'journalArticle', ?, '', ?, '2024-01-01', '2024-01-01', 1, 0)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(format!(r#"{{"itemType":"journalArticle","title":"{title}"}}"#)),
            ],
        )
        .expect("seed item");
}

#[gpui::test]
fn keys_in_the_chat_reach_nothing_behind_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-keys").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    seed_item(&fixture, "CHATA001", "Alpha");
    seed_item(&fixture, "CHATB002", "Beta");
    let pdf = fixture.dir.join("chat.pdf");
    fs::write(&pdf, text_pdf(8)).expect("write PDF");
    let (app, state, vcx) = open_app(cx, &fixture, true);
    vcx.update(|_, cx| {
        let shortcuts = state.read(cx).shortcuts.clone();
        zn_gpui_app::apply_app_shortcuts(cx, &shortcuts);
    });
    state.update(vcx, |st, cx| {
        st.reload_all_sync();
        // A selected paper and something to undo.
        st.selected_keys = vec!["CHATA001".to_owned()];
        st.add_tag_to_item("CHATB002", "kept", cx);
    });
    state.update(vcx, |st, cx| {
        st.reader_tabs.push(ReaderTabInfo {
            id: "TAB_CHAT_TYPING".to_owned(),
            item_key: "CHATPDF1".to_owned(),
            title: "Water".to_owned(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            content_type: "application/pdf".to_owned(),
        });
        st.active_tab = ActiveTab::Reader("TAB_CHAT_TYPING".to_owned());
        cx.notify();
    });
    draw(vcx);
    let reader = vcx
        .read(|cx| app.read(cx).active_reader_for_test(cx))
        .expect("a reader for the tab");
    for _ in 0..50 {
        if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        draw(vcx);
    }
    assert!(vcx.read(|cx| reader.read(cx).is_ready_for_test()));
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);

    // What must not change: the selection, the trash, the undo history, the panes and the tabs.
    let behind = |vcx: &mut VisualTestContext| {
        state.read_with(vcx, |st, _| {
            let trashed = st
                .db()
                .query_rows("SELECT key FROM items WHERE deleted != 0", &[])
                .expect("trash")
                .len();
            (
                st.selected_keys.clone(),
                trashed,
                st.undo_stack.undo_len(),
                (st.left_open, st.right_open),
                st.active_tab.clone(),
                st.reader_tabs.len(),
                st.open_dialog.is_some(),
            )
        })
    };
    let typed = |vcx: &mut VisualTestContext| {
        vcx.read(|cx| app.read(cx).chat_composer_text_for_test(cx))
            .expect("the message box")
    };
    let has_keys = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| app.read(cx).chat_has_keys_for_test(window, cx))
    };
    let press = |vcx: &mut VisualTestContext, keys: &str| {
        vcx.simulate_keystrokes(keys);
        draw(vcx);
    };
    let focus_box = |vcx: &mut VisualTestContext| {
        let focused = vcx.update(|window, cx| {
            app.update(cx, |app, cx| app.focus_chat_composer_for_test(window, cx))
        });
        assert!(focused);
        draw(vcx);
    };
    let focus_app = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
        draw(vcx);
    };

    for reading in [false, true] {
        reader.update(vcx, |r, cx| r.set_reading_view(reading, cx));
        draw(vcx);
        // Away from the start, so that Home would move it too.
        reader.update(vcx, |r, cx| {
            if reading {
                r.set_reading_scroll_y_for_test(300.0, cx);
            } else {
                r.set_canvas_scroll_y_for_test(900.0, cx);
            }
        });
        draw(vcx);
        let view = |vcx: &mut VisualTestContext| {
            vcx.read(|cx| {
                let r = reader.read(cx);
                let y = if reading {
                    r.reading_scroll_y_for_test()
                } else {
                    r.canvas_scroll_offset_for_test().1
                };
                (y, r.effective_zoom_for_test())
            })
        };
        let pdf_before = view(vcx);
        assert!(
            pdf_before.0 > 0.0,
            "the view can scroll (reading view: {reading})"
        );
        let before = behind(vcx);
        let unchanged = |vcx: &mut VisualTestContext, what: &str| {
            assert_eq!(view(vcx), pdf_before, "{what}, reading view: {reading}");
            assert_eq!(behind(vcx), before, "{what}, reading view: {reading}");
        };

        focus_box(vcx);
        assert!(has_keys(vcx));
        press(vcx, "secondary-a delete");
        // Each key, and what the box holds after it.
        for (keys, expected) in [
            ("a b", "ab"),
            ("space 1 / + - m", "ab 1/+-m"),
            ("left backspace", "ab 1/+m"),
            ("home delete", "b 1/+m"),
            ("end x", "b 1/+mx"),
            ("up down pageup pagedown", "b 1/+mx"),
            ("end", "b 1/+mx"),
            ("secondary-a secondary-c end secondary-v", "b 1/+mxb 1/+mx"),
            ("secondary-z", "b 1/+mx"),
            ("secondary-a secondary-x", ""),
            ("secondary-v", "b 1/+mx"),
            (
                "secondary-f secondary-= secondary-- secondary-0 secondary-b",
                "b 1/+mx",
            ),
        ] {
            press(vcx, keys);
            assert_eq!(typed(vcx), expected, "{keys}, reading view: {reading}");
            unchanged(vcx, keys);
        }
        press(vcx, "shift-enter");
        assert!(typed(vcx).contains('\n'), "{:?}", typed(vcx));
        press(vcx, "secondary-y enter");
        unchanged(vcx, "enter");
        // Escape leaves the box for the pane: the keys stay with the chat.
        press(vcx, "escape");
        assert!(has_keys(vcx), "escape keeps the keys in the chat");
        unchanged(vcx, "escape");

        // Beside the box, still in the pane.
        focus_app(vcx);
        let pane = vcx.debug_bounds("zinc-chat-drop").expect("the chat pane");
        vcx.simulate_click(
            point(pane.origin.x + px(4.), pane.origin.y + px(160.)),
            Modifiers::default(),
        );
        draw(vcx);
        assert!(has_keys(vcx), "a click in the pane takes the keys");
        for keys in [
            "delete",
            "backspace",
            "secondary-a",
            "secondary-z",
            "secondary-f",
            "secondary-=",
            "secondary-b",
            "space",
            "pagedown",
            "pageup",
            "home",
            "end",
            "up",
            "down",
            "escape",
            "secondary-v",
        ] {
            press(vcx, keys);
            unchanged(vcx, keys);
        }

        // Tabs still switch from the chat.
        focus_box(vcx);
        press(vcx, "ctrl-tab");
        assert_ne!(behind(vcx).4, before.4, "ctrl-tab switches tabs");
        state.update(vcx, |st, cx| {
            st.active_tab = before.4.clone();
            cx.notify();
        });
        draw(vcx);

        // The same keys act again once the keyboard has left the chat.
        focus_app(vcx);
        assert!(!has_keys(vcx));
        press(vcx, "pagedown");
        assert_ne!(view(vcx).0, pdf_before.0, "reading view: {reading}");
        press(vcx, "secondary-b");
        assert_ne!(behind(vcx).3, before.3, "secondary-b toggles the sidebar");
        press(vcx, "secondary-b");
    }
}

#[gpui::test]
fn a_wide_item_pane_and_the_list_fit_beside_the_chat(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-wide-pane").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    seed_item(&fixture, "CHATA001", "Alpha");
    let (app, state, vcx) = open_app(cx, &fixture, true);
    state.update(vcx, |st, cx| {
        st.reload_all_sync();
        st.selected_keys = vec!["CHATA001".to_owned()];
        st.itempane_width = 1800.0;
        cx.notify();
    });
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    for window_w in [1280.0, 1400.0, 2000.0, 3000.0] {
        vcx.simulate_resize(size(px(window_w), px(800.0)));
        draw(vcx);
        let chat = vcx.debug_bounds("zinc-chat-drop").expect("the chat");
        let pane = vcx.debug_bounds("ip-scroll-body").expect("the item pane");
        let (sidebar, item_pane) = state
            .read_with(vcx, |st, _| st.drawn_side_widths)
            .expect("the panes were drawn");
        assert!(
            pane.right() <= chat.left() + px(0.5),
            "window {window_w}: the chat covers the item pane"
        );
        assert!(chat.right() <= px(window_w + 0.5), "window {window_w}: the chat is cut off");
        // Without the gaps between the columns.
        let list = f32::from(pane.left()) - sidebar - 24.0;
        assert!(list >= 280.0, "window {window_w}: {list} for the list");
        assert!(item_pane >= 260.0 && item_pane <= window_w * 0.6 + 0.5, "{item_pane}");
        assert_eq!(state.read_with(vcx, |st, _| st.itempane_width), 1800.0);
    }
    // The divider stops where the chat leaves no more room, so closing the chat changes nothing.
    state.update(vcx, |st, _| st.itempane_width = 390.0);
    vcx.simulate_resize(size(px(2000.0), px(800.0)));
    draw(vcx);
    let pane = vcx.debug_bounds("ip-scroll-body").expect("the item pane");
    let divider = point(pane.left() - px(7.0), pane.center().y);
    let far = point(px(10.0), divider.y);
    vcx.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(far, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(far, MouseButton::Left, Modifiers::default());
    draw(vcx);
    let (chosen, drawn) = state.read_with(vcx, |st, _| {
        (st.itempane_width, st.drawn_side_widths.expect("the panes were drawn").1)
    });
    assert!(drawn > 900.0 && (chosen - drawn).abs() < 0.5, "chosen {chosen}, drawn {drawn}");
    // Here, there is no room for all of them.
    vcx.simulate_resize(size(px(1100.0), px(800.0)));
    draw(vcx);
    assert!(vcx.debug_bounds("ip-scroll-body").is_none());
    assert!(vcx.debug_bounds("zinc-chat-drop").is_some());
}

#[gpui::test]
fn the_list_keeps_its_room_beside_the_chat_and_a_section_in_its_own_column(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-section-column").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    seed_item(&fixture, "CHATA001", "Alpha");
    let (app, state, vcx) = open_app(cx, &fixture, true);
    state.update(vcx, |st, cx| {
        st.reload_all_sync();
        st.selected_keys = vec!["CHATA001".to_owned()];
        cx.notify();
    });
    app.update(vcx, |app, cx| {
        app.test_menu_move_section(ItemSection::Tags, SectionDestination::OwnColumn, cx);
    });
    let widths = |vcx: &mut VisualTestContext| {
        let list = vcx.debug_bounds("items-toolbar").expect("the item list");
        let (sidebar, item_pane) = state.read_with(vcx, |st, _| st.drawn_side_widths).expect("the panes were drawn");
        (f32::from(list.size.width), sidebar, item_pane)
    };
    let mut wrong = Vec::new();
    for chosen in [390.0, 600.0, 1800.0] {
        state.update(vcx, |st, cx| {
            (st.sidebar_width, st.itempane_width) = (244.0, chosen);
            cx.notify();
        });
        for window_w in [1280.0, 1400.0, 1600.0, 2000.0, 3000.0] {
            vcx.simulate_resize(size(px(window_w), px(800.0)));
            draw(vcx);
            let without_chat = widths(vcx);
            app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
            draw(vcx);
            let (list, _, item_pane) = widths(vcx);
            let chat = vcx.debug_bounds("zinc-chat-drop").expect("the chat");
            let pane = vcx.debug_bounds("ip-scroll-body");
            let list_right = vcx.debug_bounds("items-toolbar").expect("the item list").right();
            // The separate section is the last column before the chat.
            let columns = 1.0 + f32::from(u8::from(pane.is_some()));
            let end = f32::from(list_right) + columns * (12.0 + item_pane);
            if list < 270.0 || end > f32::from(chat.left()) + 0.5 || chat.right() > px(window_w + 0.5) {
                wrong.push(format!("window {window_w}, chosen {chosen}: list {list}, columns end at {end}, chat {chat:?}"));
            }
            assert_eq!(state.read_with(vcx, |st, _| (st.sidebar_width, st.itempane_width)), (244.0, chosen));
            app.update(vcx, |app, cx| app.set_chat_sidebar_open(false, cx));
            draw(vcx);
            assert_eq!(widths(vcx), without_chat, "window {window_w}: closing the chat brings the widths back");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
