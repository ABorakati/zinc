//! Headless GPUI UI tests for tab hover/layout stability, drag-to-reorder across all closable
//! tabs, the `+` New Tab button & `Ctrl+T` shortcut, the ChatGPT-style New Tab start page, and
//! the Full-Screen Note Editor / Reader tab.

use gpui::{
    AppContext as _, Entity, Focusable, Keystroke, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, px, size,
};
use serde_json::{Map, json};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_gpui_app::ZincApp;
use zn_ui_state::{ActiveTab, AppState, ReaderTabInfo};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};

const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;

struct TabsRig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_tabs_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> TabsRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let app_state_for_view = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(app_state_for_view, cx));
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));
    let mut rig = TabsRig {
        cx: vcx,
        app,
        state,
        _fixture: fixture,
        _env: env,
    };
    rig.focus_app();
    rig.draw_frame();
    rig
}

impl TabsRig<'_> {
    fn draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn focus_app(&mut self) {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
    }

    fn click_selector(&mut self, selector: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing debug selector `{selector}`"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
        self.draw_frame();
    }
}

fn dummy_reader(id: &str, title: &str) -> ReaderTabInfo {
    ReaderTabInfo {
        id: id.to_owned(),
        item_key: format!("PARENT-{id}"),
        title: title.to_owned(),
        file_path: None,
        content_type: "application/pdf".to_owned(),
    }
}

#[gpui::test]
fn tab_reordering_preserves_pinned_library_and_updates_cycle_order(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "tabs-reorder-state");

    let nt_id = r.state.update(r.cx, |st, cx| {
        st.reader_tabs.push(dummy_reader("DOC1", "First PDF"));
        st.reader_tabs.push(dummy_reader("DOC2", "Second PDF"));
        st.open_note_tab("NOTE1", "Research Note", None, None, cx);
        let nt = st.open_new_tab(cx);
        st.open_settings(None, cx);
        nt
    });

    let initial = r.state.read_with(r.cx, |st, _| st.tab_order());
    assert_eq!(
        initial,
        vec![
            ActiveTab::Library,
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::NewTab(nt_id.clone()),
            ActiveTab::Settings,
        ]
    );

    // Move Settings before DOC1.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(
            &ActiveTab::Settings,
            &ActiveTab::Reader("DOC1".into()),
            false,
            cx,
        );
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Settings,
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Move DOC1 after NOTE1.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(
            &ActiveTab::Reader("DOC1".into()),
            &ActiveTab::Note("NOTE1".into()),
            true,
            cx,
        );
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Settings,
            ActiveTab::Reader("DOC2".into()),
            ActiveTab::Note("NOTE1".into()),
            ActiveTab::Reader("DOC1".into()),
            ActiveTab::NewTab(nt_id.clone()),
        ]
    );

    // Library stays pinned first and cannot be dragged or targeted.
    r.state.update(r.cx, |st, cx| {
        st.reorder_tab(&ActiveTab::Library, &ActiveTab::Settings, true, cx);
        st.reorder_tab(&ActiveTab::Settings, &ActiveTab::Library, false, cx);
    });
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()[0].clone()),
        ActiveTab::Library
    );

    // Ctrl+1..9 and Ctrl+Tab follow the new reordered order.
    r.state.update(r.cx, |st, cx| {
        st.go_to_tab(2, cx);
        assert_eq!(st.active_tab, ActiveTab::Settings);
        st.step_tab(1, cx);
        assert_eq!(st.active_tab, ActiveTab::Reader("DOC2".into()));
        st.step_tab(1, cx);
        assert_eq!(st.active_tab, ActiveTab::Note("NOTE1".into()));
    });

    r.draw_frame();
}

#[gpui::test]
fn new_tab_button_and_shortcut_open_launcher_and_create_fullscreen_note(cx: &mut TestAppContext) {
    let mut r = open_tabs_rig(cx, "tabs-new-tab-and-note");

    // Seed one parent item + PDF attachment and one standalone note in the temp DB.
    let (parent_key, att_key, existing_note_key) = r.state.update(r.cx, |st, _| {
        let mut parent = Map::new();
        parent.insert("itemType".into(), json!("journalArticle"));
        parent.insert("title".into(), json!("Cardiac MRI Biomarkers"));
        let p = create_item(
            &*st.db(),
            &parent,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create parent");
        let p_key = p.data["key"].as_str().unwrap().to_owned();

        let mut att = Map::new();
        att.insert("itemType".into(), json!("attachment"));
        att.insert("parentItem".into(), json!(p_key));
        att.insert("linkMode".into(), json!("imported_file"));
        att.insert("title".into(), json!("Cardiac MRI PDF"));
        att.insert("contentType".into(), json!("application/pdf"));
        let a = create_item(
            &*st.db(),
            &att,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create pdf attachment");
        let a_key = a.data["key"].as_str().unwrap().to_owned();
        let pdf_dir = std::path::Path::new(&st.db_path)
            .parent()
            .unwrap()
            .join("storage")
            .join(&a_key);
        std::fs::create_dir_all(&pdf_dir).expect("create attachment storage dir");
        let pdf_path = pdf_dir.join("cardiac.pdf");
        std::fs::write(&pdf_path, b"%PDF-1.4\n%%EOF\n").expect("write dummy pdf");
        st.db()
            .execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[
                    zn_base::traits::SqlValue::Text(pdf_path.to_string_lossy().into_owned()),
                    zn_base::traits::SqlValue::Text(a_key.clone()),
                ],
            )
            .expect("set attachment path");

        let mut note = Map::new();
        note.insert("itemType".into(), json!("note"));
        note.insert(
            "note".into(),
            json!("<div data-schema-version=\"9\"><h1>Methods Scratchpad</h1><p>Draft protocol.</p></div>"),
        );
        let n = create_item(
            &*st.db(),
            &note,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create standalone note");
        let n_key = n.data["key"].as_str().unwrap().to_owned();
        st.reload_items_sync();
        (p_key, a_key, n_key)
    });

    // Verify DB listing helper finds both PDF and note and filters accurately.
    let (pdfs, notes) = r
        .state
        .read_with(r.cx, |st, _| st.list_recent_pdfs_and_notes("", 20));
    assert!(pdfs.iter().any(|p| p.att_key == att_key));
    assert!(notes.iter().any(|n| n.note_key == existing_note_key));

    let (filtered_pdfs, filtered_notes) = r
        .state
        .read_with(r.cx, |st, _| st.list_recent_pdfs_and_notes("Cardiac", 20));
    assert_eq!(filtered_pdfs.len(), 1);
    assert!(filtered_notes.is_empty());

    // 1. Click the `+` New Tab button in the top bar.
    let plus_bounds = r
        .cx
        .debug_bounds("topbar-new-tab")
        .expect("topbar-new-tab button should render");
    let right_controls = r
        .cx
        .debug_bounds("topbar-right-controls")
        .expect("topbar-right-controls should render");
    assert!(
        plus_bounds.right() <= right_controls.left(),
        "`+` button must stay clear of right controls"
    );
    r.click_selector("topbar-new-tab");

    let first_nt_id = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::NewTab(id) => id,
        other => panic!("expected ActiveTab::NewTab after clicking `+`, got {other:?}"),
    };
    assert!(r.cx.debug_bounds("new-tab-page").is_some());
    assert!(r.cx.debug_bounds("new-tab-card-pdf").is_some());
    assert!(r.cx.debug_bounds("new-tab-card-note").is_some());
    assert!(r.cx.debug_bounds("new-tab-create-note").is_some());

    // 2. Click "New Note" on the New Tab page -> replaces NewTab slot with a full-screen Note tab.
    r.click_selector("new-tab-create-note");
    let created_note_key = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::Note(k) => k,
        other => panic!("expected ActiveTab::Note after creating note, got {other:?}"),
    };
    assert!(
        !r.state
            .read_with(r.cx, |st, _| st.new_tabs.contains(&first_nt_id)),
        "New Tab slot should be replaced in place"
    );
    assert!(r.cx.debug_bounds("note-tab-header").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-edit").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-read").is_some());
    assert!(r.cx.debug_bounds("note-tab-mode-source").is_some());

    // Switch through Read -> Source -> Edit modes cleanly.
    r.click_selector("note-tab-mode-read");
    r.click_selector("note-tab-mode-source");
    r.click_selector("note-tab-mode-edit");

    // 3. Ctrl+T / Cmd+T shortcut opens another New Tab, then opening a PDF replaces it in place.
    let shortcut = if cfg!(target_os = "macos") {
        Keystroke::parse("cmd-t").unwrap()
    } else {
        Keystroke::parse("ctrl-t").unwrap()
    };
    r.state.update(r.cx, |st, cx| {
        st.handle_global_key(&shortcut, cx);
    });
    r.draw_frame();
    let second_nt_id = match r.state.read_with(r.cx, |st, _| st.active_tab.clone()) {
        ActiveTab::NewTab(id) => id,
        other => panic!("expected Ctrl+T to open NewTab, got {other:?}"),
    };
    r.state.update(r.cx, |st, cx| {
        st.open_attachment_replacing_new_tab(
            &att_key,
            "Cardiac MRI Biomarkers",
            &parent_key,
            &second_nt_id,
            cx,
        );
    });
    r.draw_frame();
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.active_tab.clone()),
        ActiveTab::Reader(att_key.clone())
    );
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.tab_order()),
        vec![
            ActiveTab::Library,
            ActiveTab::Note(created_note_key.clone()),
            ActiveTab::Reader(att_key.clone()),
        ]
    );

    // 4. Drag-reorder in the rendered tab strip: simulate dragging Settings/Reader over Note.
    let strip_bounds = r
        .cx
        .debug_bounds("topbar-tab-strip")
        .expect("topbar-tab-strip bounds");
    let lib_bounds = r
        .cx
        .debug_bounds("topbar-tab-library")
        .expect("topbar-tab-library bounds");
    assert!(lib_bounds.size.height >= px(28.0));
    assert!(strip_bounds.contains(&lib_bounds.center()));

    // Hover across Library tab -> click -> returns to Library cleanly.
    r.cx.simulate_mouse_move(lib_bounds.center(), None, Modifiers::default());
    r.draw_frame();
    r.cx.simulate_mouse_down(lib_bounds.center(), MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_up(lib_bounds.center(), MouseButton::Left, Modifiers::default());
    r.cx.run_until_parked();
    r.draw_frame();
    assert_eq!(
        r.state.read_with(r.cx, |st, _| st.active_tab.clone()),
        ActiveTab::Library
    );

    // Close note tab cleanly via Ctrl+W.
    r.state.update(r.cx, |st, cx| {
        st.active_tab = ActiveTab::Note(created_note_key.clone());
        assert!(st.close_active_tab(cx));
        assert!(st.note_tabs.is_empty());
        assert_eq!(st.active_tab, ActiveTab::Library);
    });
    r.draw_frame();
}
