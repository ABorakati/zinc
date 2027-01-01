//! AI Chat in the real app view: it is gone while off, and once the keyboard is in the chat no
//! key reaches the list, the PDF or the undo history.

use std::fs;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point,
    px, size,
};
use serde_json::json;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_state::item_sections::{ItemSection, SectionDestination};
use zn_engine_ctl::{PendingLibraryChange, PendingPrompt};
use zn_ui_state::backend::plugin_host_ui::dispatch_test_ui_import;
use zn_ui_state::{ActiveDialog, ActiveTab, AppState, PopupMenuItem, ReaderTabInfo};

#[gpui::test]
fn an_answer_is_read_aloud_with_pause_and_stop_and_only_one_voice(cx: &mut TestAppContext) {
    use zn_chat_ui::AnswerSpeech;

    let fixture = TempLibraryFixture::empty("chat-read").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (app, state, vcx) = open_app(cx, &fixture, true);
    // A server that takes the request and never answers: the voice stays on its way, silently.
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("http://{}/v1", server.local_addr().expect("its address"));
    state.update(vcx, |st, _| {
        let own = &mut st.read_aloud.providers.compatible;
        own.enabled = true;
        own.address = address;
        own.voices = "test".to_owned();
        st.read_aloud.voice = "compatible:test".to_owned();
    });
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);
    let view = vcx
        .read(|cx| app.read(cx).chat_view_for_test())
        .expect("the chat");
    app.update(vcx, |app, cx| app.push_chat_answer_for_test("answer-1", "Water boils.", cx));
    draw(vcx);
    let speech = |vcx: &mut VisualTestContext| {
        view.read_with(vcx, |v, _| v.answer_speech().map(|(id, s)| (id.to_owned(), s.clone())))
    };
    let playing = Some(("answer-1".to_owned(), AnswerSpeech::Playing));
    let click = |vcx: &mut VisualTestContext, selector: &'static str| {
        let at = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        draw(vcx);
    };
    let speaker = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| zn_ui_state::read_aloud::player(cx).owner)
    };

    click(vcx, "answer-read-answer-1");
    assert_eq!(speech(vcx), playing);
    assert!(speaker(vcx).is_some(), "the app's one speaker reads it");
    click(vcx, "answer-pause-answer-1");
    assert_eq!(speech(vcx), Some(("answer-1".to_owned(), AnswerSpeech::Paused)));
    click(vcx, "answer-resume-answer-1");
    assert_eq!(speech(vcx), playing);
    click(vcx, "answer-stop-answer-1");
    assert_eq!(speech(vcx), None);
    assert_eq!(speaker(vcx), None);

    // Only an answer with a table, a formula or code offers explanations.
    assert!(vcx.debug_bounds("answer-explain-answer-1").is_none());
    app.update(vcx, |app, cx| {
        app.push_chat_answer_for_test("answer-2", "| a | b |\n|---|---|\n| 1 | 2 |", cx)
    });
    draw(vcx);
    assert!(vcx.debug_bounds("answer-explain-answer-2").is_some());

    // Something else that speaks takes over.
    click(vcx, "answer-read-answer-1");
    let other = state.entity_id();
    vcx.update(|_, cx| zn_ui_state::read_aloud::player(cx).claim(other));
    draw(vcx);
    assert_eq!(speech(vcx), None);
    assert_eq!(speaker(vcx), Some(other), "the other one is not silenced");

    // Closing the chat takes its Stop button away, so the reading ends; so does turning it off.
    click(vcx, "answer-read-answer-1");
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(false, cx));
    draw(vcx);
    assert_eq!(speaker(vcx), None);
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);
    click(vcx, "answer-read-answer-1");
    assert!(speaker(vcx).is_some());
    state.update(vcx, |st, cx| {
        st.ai_chat.enabled = false;
        cx.notify();
    });
    draw(vcx);
    assert_eq!(speaker(vcx), None);
    drop(server);
}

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
fn several_chats_move_between_the_sidebar_and_the_tabs(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-tabs").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (app, state, vcx) = open_app(cx, &fixture, true);
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);
    let at = |vcx: &mut VisualTestContext, selector: &'static str| {
        vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} should be drawn")).center()
    };
    let click = |vcx: &mut VisualTestContext, selector: &'static str| {
        let at = at(vcx, selector);
        vcx.simulate_click(at, Modifiers::default());
        draw(vcx);
    };
    let drag = |vcx: &mut VisualTestContext, from: &'static str, to: &'static str| {
        let from = at(vcx, from);
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(from + point(px(9.), px(3.)), MouseButton::Left, Modifiers::default());
        draw(vcx);
        // Places to drop a tab are only there during a drag.
        let to = at(vcx, to);
        for _ in 0..2 {
            vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            draw(vcx);
        }
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(vcx);
    };
    // (the sidebar's chats, the one shown, the active tab)
    let places = |vcx: &mut VisualTestContext| {
        state.read_with(vcx, |st, _| {
            let side: Vec<u64> = st.chats.in_sidebar().map(|chat| chat.id).collect();
            (side, st.chats.shown, st.active_tab.clone())
        })
    };
    let ask = |vcx: &mut VisualTestContext, text: &str| {
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| app.focus_chat_composer_for_test(window, cx));
        });
        vcx.simulate_input(text);
        vcx.simulate_keystrokes("enter");
        draw(vcx);
    };

    // An empty chat only starts again.
    click(vcx, "chat-new");
    assert_eq!(places(vcx), (vec![1], Some(1), ActiveTab::Library));
    ask(vcx, "sleep and memory");
    app.update(vcx, |app, cx| app.push_chat_answer_for_test("first", "Sleep helps.", cx));
    draw(vcx);
    assert_eq!(state.read_with(vcx, |st, _| st.chats.list[0].title.clone()), "sleep and memory");
    click(vcx, "chat-new");
    assert_eq!(places(vcx), (vec![1, 2], Some(2), ActiveTab::Library));
    assert!(vcx.debug_bounds("answer-read-first").is_none(), "the new chat is empty");
    click(vcx, "chat-tab-1");
    assert!(vcx.debug_bounds("answer-read-first").is_some());

    // Dragged behind the tabs, and back.
    drag(vcx, "chat-tab-1", "topbar-new-tab");
    assert_eq!(places(vcx), (vec![2], Some(2), ActiveTab::Chat(1)));
    assert!(vcx.debug_bounds("answer-read-first").is_some(), "it is shown in its tab");
    drag(vcx, "topbar-tab-chat-1", "zinc-chat-sidebar-mounted");
    assert_eq!(places(vcx), (vec![1, 2], Some(1), ActiveTab::Library));

    // Dropped beside the library, or in the middle of the window.
    drag(vcx, "chat-tab-1", "split-drop-right");
    let split = state.read_with(vcx, |st, _| st.tab_split.clone()).expect("two tabs side by side");
    assert_eq!((split.primary, split.secondary), (ActiveTab::Library, ActiveTab::Chat(1)));
    assert!(vcx.debug_bounds("answer-read-first").is_some());
    drag(vcx, "topbar-tab-chat-1", "zinc-chat-sidebar-mounted");
    assert_eq!(places(vcx), (vec![1, 2], Some(1), ActiveTab::Library));
    assert!(state.read_with(vcx, |st, _| st.tab_split.is_none()));
    drag(vcx, "chat-tab-1", "zinc-tab-area");
    assert_eq!(places(vcx), (vec![2], Some(2), ActiveTab::Chat(1)));
    drag(vcx, "topbar-tab-chat-1", "zinc-chat-sidebar-mounted");

    // The sidebar closes with its last chat, and opens for one that comes back.
    click(vcx, "chat-tab-close-2");
    assert_eq!(places(vcx), (vec![1], Some(1), ActiveTab::Library));
    click(vcx, "chat-move");
    assert_eq!(places(vcx), (vec![], None, ActiveTab::Chat(1)));
    assert!(!app.read_with(vcx, |app, _| app.is_chat_sidebar_open()));
    click(vcx, "chat-move");
    assert_eq!(places(vcx), (vec![1], Some(1), ActiveTab::Library));
    assert!(app.read_with(vcx, |app, _| app.is_chat_sidebar_open()));

    // Closed like a tab, and opened again with what was said.
    click(vcx, "chat-move");
    state.update(vcx, |st, cx| st.close_active_tab(cx));
    draw(vcx);
    assert!(vcx.debug_bounds("answer-read-first").is_none());
    state.update(vcx, |st, cx| st.reopen_closed_tab(cx));
    draw(vcx);
    assert_eq!(places(vcx).2, ActiveTab::Chat(1));
    assert!(vcx.debug_bounds("answer-read-first").is_some());

    // Off closes them all.
    state.update(vcx, |st, cx| st.set_ai_chat_enabled(false, cx));
    draw(vcx);
    assert_eq!(places(vcx), (vec![], None, ActiveTab::Library));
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
fn what_plugins_show_waits_while_the_chat_asks_the_user(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("chat-guard").expect("temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (app, state, vcx) = open_app(cx, &fixture, true);
    // No assistant may start here: when it ends, the chat takes its questions back. Without a choice
    // the chat takes the first one it finds, and starts it if its notice is read.
    state.update(vcx, |st, _| {
        st.ai_chat.selected_agent_id = None;
        st.ai_chat.acknowledged_agents.clear();
    });
    app.update(vcx, |app, cx| app.set_chat_sidebar_open(true, cx));
    draw(vcx);
    let host = state.read_with(vcx, |st, _| st.plugin_ui_host()).expect("plugin UI host");
    let plain = |text: &str| json!({ "tag": "plain", "val": text });
    let import = |func: &str, args: &[serde_json::Value]| {
        dispatch_test_ui_import(&host, "test@zinc.example", func, args).expect("import")
    };
    let ask = |vcx: &mut VisualTestContext, asks: bool| {
        app.update(vcx, |app, cx| app.ask_in_chat_for_test(asks, cx));
        draw(vcx);
    };
    let toasts = |vcx: &mut VisualTestContext| -> Vec<String> {
        state.read_with(vcx, |st, _| {
            st.visible_toasts().iter().map(|toast| toast.title.clone()).collect()
        })
    };
    let toast = |title: &str| {
        json!({ "title": plain(title), "lines": [], "tone": "neutral", "durationMs": 5000, "actions": [] })
    };

    // A dialog the user types into, and a toast.
    let form = json!({ "type": "form", "children": [{ "type": "text-input", "name": "tags", "autoFocus": true }] });
    let dialog = json!({
        "title": plain("Allow"), "content": form.to_string(), "buttons": [
            { "id": "ok", "label": plain("Allow"), "role": "accept", "disabled": false, "closes": true, "isDefault": true },
        ],
        "resizable": false, "modal": true, "dismissOnEscape": true,
    });
    let open = import("open-dialog", &[dialog]).expect("a dialog");
    import("show-toast", &[toast("Early")]);
    draw(vcx);
    vcx.simulate_input("half");
    draw(vcx);
    assert!(vcx.debug_bounds("plugin-host-card").is_some());
    assert_eq!(toasts(vcx), ["Early"]);

    ask(vcx, true);
    assert!(vcx.debug_bounds("change-allow").is_some());
    assert!(vcx.debug_bounds("plugin-host-card").is_none(), "the open dialog makes way");
    assert!(toasts(vcx).is_empty());
    // Neither the keys nor Escape reach what is hidden.
    vcx.simulate_input("lost");
    vcx.simulate_keystrokes("escape enter");
    // A menu and a second toast come later. The menu's call waits for an answer.
    let menu = std::thread::spawn({
        let host = host.clone();
        let at = json!({ "tag": "point", "val": { "x": 10.0, "y": 20.0 } });
        let entry = json!({ "kind": "item", "id": "a", "label": plain("Allow"), "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [] });
        let entries = json!({ "roots": [0], "items": [entry] });
        move || {
            let plugin = "test@zinc.example";
            host.interactive(plugin, || {
                dispatch_test_ui_import(&host, plugin, "popup-menu", &[at, entries])
            })
        }
    });
    import("show-toast", &[toast("Late")]);
    while host.surface_since(0).is_none_or(|surface| surface.request.is_none()) {
        assert!(!menu.is_finished(), "the call waits for the user");
        std::thread::yield_now();
    }
    // Also after a time in which toasts go away.
    vcx.executor().advance_clock(Duration::from_secs(30));
    draw(vcx);
    assert!(vcx.debug_bounds("plugin-menu").is_none());
    assert!(toasts(vcx).is_empty());

    ask(vcx, false);
    assert!(vcx.debug_bounds("plugin-menu").is_some());
    assert_eq!(toasts(vcx), ["Early", "Late"]);
    state.update(vcx, |st, cx| assert!(st.dismiss_plugin_ui(cx)));
    assert_eq!(menu.join().unwrap().unwrap(), Some(serde_json::Value::Null));
    draw(vcx);
    assert!(vcx.debug_bounds("plugin-host-card").is_some());
    let typed = host.dialog_form(open["$big"].as_str().and_then(|id| id.parse().ok()).expect("an instance"));
    assert_eq!(typed[0].to_wit()["value"]["val"], "half", "what was typed is still there");
    vcx.executor().advance_clock(Duration::from_secs(6));
    draw(vcx);
    assert!(toasts(vcx).is_empty());

    // The question of a program outside the chat has the same protection.
    state.update(vcx, |st, cx| {
        st.open_dialog = Some(ActiveDialog::Question(PendingPrompt::LibraryChange(
            PendingLibraryChange {
                id: "prompt-1".to_owned(),
                program: "Notes Tool".to_owned(),
                origin: None,
                changes: Vec::new(),
            },
        )));
        cx.notify();
    });
    import("show-toast", &[toast("Over it")]);
    draw(vcx);
    assert!(vcx.debug_bounds("question-approve").is_some());
    assert!(vcx.debug_bounds("plugin-host-card").is_none());
    assert!(toasts(vcx).is_empty());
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
