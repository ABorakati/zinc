//! Headless GPUI UI and integration tests for the 5 Zinc review checklist items:
//!
//! 1. Abstract edits typed without pressing Enter are saved on flush and window close.
//! 2. `Ctrl+Shift+C` (`Cmd+Shift+C` on macOS) copies a formatted bibliography entry and
//!    `Ctrl+Shift+A` (`Cmd+Shift+A` on macOS) copies a short in-text citation.
//! 3. Deleting a collection and invoking Undo (`st.undo(cx)`) restores the collection and its
//!    item memberships.
//! 4. Case-only attachment rename through `MenuAction::RenameAttachmentFromMetadata` preserves
//!    the file contents and updates the actual on-disk capitalization (verified via `read_dir`).
//! 5. Converting a linked attachment to a stored copy through
//!    `MenuAction::ConvertAttachmentToStored` updates SQLite `linkMode` to `"imported_file"`,
//!    copies the exact bytes into `storage/<att_key>/`, and leaves the original external file
//!    untouched.
//!
//! Every test runs against an isolated throwaway `TempLibraryFixture` guarded by
//! `EnvIsolationGuard` so `data/library.sqlite` and real user config/data dirs are never touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Focusable as _, IntoElement, Modifiers, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::list_collections;
use zn_db::db::items::{ItemDetail, get_item_detail};
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::files::zotmoov::base_name_for;
use zn_gpui_app::apply_app_shortcuts;
use zn_ui_chrome::OverlayHostView;
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{
    ActiveDialog, AppState, CiteEngine, MenuAction, ShortcutRegistry, ToastKind,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_theme::bind_text_input_keys;

/// Primary modifier spelling for GPUI `simulate_keystrokes` on the active OS.
const MAIN_KEY: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

fn draw_view<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
) {
    let v = view.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
        v.into_element()
    });
    vcx.run_until_parked();
}

fn settle_view<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
) {
    vcx.executor().advance_clock(Duration::from_millis(50));
    vcx.run_until_parked();
    draw_view(vcx, view, w, h);
}

fn click_selector<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    selector: &'static str,
    w: f32,
    h: f32,
) {
    draw_view(vcx, view, w, h);
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected element `{selector}` to be rendered"));
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    draw_view(vcx, view, w, h);
}

fn load_item_detail(fixture: &TempLibraryFixture, key: &str) -> ItemDetail {
    let db = fixture.open_db().expect("open fixture db");
    get_item_detail(&db as &dyn SqlBackend, key)
        .expect("query item detail")
        .unwrap_or_else(|| panic!("expected item {key} to exist in fixture DB"))
}

fn attachment_row(fixture: &TempLibraryFixture, att_key: &str) -> (String, String) {
    let db = fixture.open_db().expect("open fixture db");
    let rows = db
        .query_rows(
            "SELECT link_mode, path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(att_key.to_owned())],
        )
        .expect("query attachment row");
    let row = rows
        .first()
        .unwrap_or_else(|| panic!("expected attachment row for {att_key}"));
    (
        row.get_str("link_mode").unwrap_or("").to_owned(),
        row.get_str("path").unwrap_or("").to_owned(),
    )
}

fn seed_pdf_attachment(
    fixture: &TempLibraryFixture,
    parent_key: &str,
    att_key: &str,
    link_mode: &str,
    file_path: &Path,
) {
    let file_name = file_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment.pdf".to_owned());
    let path_str = file_path.to_string_lossy().into_owned();
    let mut att_json = json!({
        "key": att_key,
        "itemType": "attachment",
        "parentItem": parent_key,
        "linkMode": link_mode,
        "title": file_name,
        "contentType": "application/pdf",
        "filename": file_name,
    });
    if link_mode == "linked_file" {
        att_json["path"] = json!(path_str);
    }

    let db = fixture.open_db().expect("open fixture db");
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
         VALUES(?, 'attachment', ?, ?, ?, '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z', 1)",
        &[
            SqlValue::Text(att_key.to_owned()),
            SqlValue::Text(parent_key.to_owned()),
            SqlValue::Text(file_name),
            SqlValue::Text(att_json.to_string()),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path)
         VALUES(?, ?, 'application/pdf', ?)",
        &[
            SqlValue::Text(att_key.to_owned()),
            SqlValue::Text(link_mode.to_owned()),
            SqlValue::Text(path_str),
        ],
    )
    .expect("insert attachment row");
}

// ---------------------------------------------------------------------------------------------
// 1. Abstract typed without Enter is saved on flush and window close
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn abstract_typed_without_enter_is_saved_on_flush_and_close(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("checklist-abstract-flush").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));

    state.update(vcx, |s, cx| {
        let idx = s
            .items
            .iter()
            .position(|it| it.key == seed_keys::ITEM_LANCET)
            .expect("seeded ITEM_LANCET");
        s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
    });
    settle_view(vcx, &view, 520., 900.);

    let initial_abstract = load_item_detail(&fixture, seed_keys::ITEM_LANCET)
        .data
        .get("abstractNote")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(
        !initial_abstract.is_empty(),
        "seeded ITEM_LANCET should have an initial abstract"
    );

    // Open/focus the Abstract editor and type a new abstract WITHOUT pressing Enter.
    let typed_on_flush = "Typed abstract without Enter, persisted on flush_pending_edits.";
    let v = view.clone();
    let initial_clone = initial_abstract.clone();
    vcx.update(|window, cx| {
        v.update(cx, |v, cx| {
            v.test_begin_field_edit("abstractNote", &initial_clone, window, cx);
        });
    });
    settle_view(vcx, &view, 520., 900.);

    vcx.simulate_keystrokes(&format!("{MAIN_KEY}-a backspace"));
    vcx.simulate_input(typed_on_flush);
    draw_view(vcx, &view, 520., 900.);

    // Still editing and not discarded before flush; SQLite still holds the previous abstract.
    assert_eq!(
        vcx.read(|cx| state.read(cx).editing_field.as_deref().map(str::to_owned)),
        Some("abstractNote".to_owned()),
        "abstract editor should remain active before flush"
    );
    assert_eq!(
        vcx.read(|cx| view.read(cx).test_field_input_text(cx)),
        typed_on_flush,
        "typed abstract text must not be discarded before flush"
    );
    assert_eq!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .data
            .get("abstractNote")
            .and_then(Value::as_str),
        Some(initial_abstract.as_str()),
        "abstract should not have been submitted via Enter yet"
    );

    // Flush via the exact close/quit/switch handler and verify SQLite persisted the exact text.
    let v = view.clone();
    vcx.update(|_, cx| v.update(cx, |v, cx| v.flush_pending_edits(cx)));
    vcx.run_until_parked();

    assert_eq!(
        vcx.read(|cx| state.read(cx).editing_field.clone()),
        None,
        "flush_pending_edits should clear editing_field"
    );
    assert_eq!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .data
            .get("abstractNote")
            .and_then(Value::as_str),
        Some(typed_on_flush),
        "flush_pending_edits must save the typed abstractNote to SQLite"
    );

    // Also verify the window-close handler saves an unsubmitted abstract edit on close.
    let pane = view.downgrade();
    vcx.update(|window, cx| ItemPaneView::save_note_edits_before_window_closes(pane, window, cx));

    let typed_on_close = "Second abstract typed without Enter, persisted on window close.";
    let v = view.clone();
    vcx.update(|window, cx| {
        v.update(cx, |v, cx| {
            v.test_begin_field_edit("abstractNote", typed_on_flush, window, cx);
        });
    });
    settle_view(vcx, &view, 520., 900.);

    vcx.simulate_keystrokes(&format!("{MAIN_KEY}-a backspace"));
    vcx.simulate_input(typed_on_close);
    draw_view(vcx, &view, 520., 900.);
    assert_eq!(
        vcx.read(|cx| view.read(cx).test_field_input_text(cx)),
        typed_on_close
    );

    assert!(vcx.simulate_close(), "window close should succeed");
    assert_eq!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .data
            .get("abstractNote")
            .and_then(Value::as_str),
        Some(typed_on_close),
        "window close must flush the unsubmitted abstractNote edit to SQLite"
    );
}

/// Emptying a field without Enter, and then opening another field or paper, or changing the item type.
#[gpui::test]
fn an_emptied_field_is_saved_but_a_title_keeps_its_text(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("review-emptied-field").expect("seeded fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    let key = seed_keys::ITEM_LANCET;
    state.update(vcx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == key).expect("seeded ITEM_LANCET");
        s.select_item(key.to_owned(), idx, false, false, cx);
    });
    settle_view(vcx, &view, 520., 900.);
    let saved = |field: &str| {
        let detail = load_item_detail(&fixture, key);
        detail.data.get(field).and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let year = |cx: &gpui::App| state.read(cx).items.iter().find(|it| it.key == key).expect("the paper").year;
    let (title, date) = (saved("title"), saved("date"));
    assert!(!title.is_empty() && !date.is_empty() && vcx.read(year).is_some());

    let type_into = |vcx: &mut gpui::VisualTestContext, field: &str, keys: &str| {
        let before = saved(field);
        vcx.update(|window, cx| view.update(cx, |v, cx| v.test_begin_field_edit(field, &before, window, cx)));
        settle_view(vcx, &view, 520., 900.);
        vcx.simulate_keystrokes(&format!("{MAIN_KEY}-a backspace {keys}"));
    };

    assert_eq!(saved("callNumber"), "");
    type_into(vcx, "callNumber", "space");
    type_into(vcx, "title", "");
    type_into(vcx, "date", "space");
    type_into(vcx, "volume", "7");
    assert_eq!(saved("callNumber"), "", "a space is no text");
    assert_eq!(saved("date"), "");
    assert_eq!(vcx.read(year), None, "the list shows no year");
    assert_eq!(saved("title"), title);

    state.update(vcx, |s, cx| s.undo(cx));
    assert_eq!(saved("date"), date, "a space in an empty field and an emptied title leave nothing to undo");

    type_into(vcx, "date", "");
    state.update(vcx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key != key).expect("another paper");
        s.select_item(s.items[idx].key.clone(), idx, false, false, cx);
    });
    settle_view(vcx, &view, 520., 900.);
    assert_eq!(saved("date"), "", "another paper is open");

    state.update(vcx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == key).expect("seeded ITEM_LANCET");
        s.select_item(key.to_owned(), idx, false, false, cx);
    });
    settle_view(vcx, &view, 520., 900.);
    type_into(vcx, "title", "");
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.test_choose_item_type(key, "book", cx);
            v.test_confirm_item_type_change(cx);
        })
    });
    settle_view(vcx, &view, 520., 900.);
    assert_eq!((saved("itemType").as_str(), saved("title")), ("book", title));
}

// ---------------------------------------------------------------------------------------------
// 2. Ctrl+Shift+C copies bibliography and Ctrl+Shift+A copies in-text citation
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn ctrl_shift_c_copies_bibliography_and_ctrl_shift_a_copies_citation(cx: &mut TestAppContext) {
    // Explicitly assert the default shortcut table bindings in zn-ui-state.
    let defaults = ShortcutRegistry::new();
    let bib_def = zn_ui_state::shortcuts::command("library.copy_bibliography")
        .expect("library.copy_bibliography shortcut definition");
    let cite_def = zn_ui_state::shortcuts::command("library.copy_citation")
        .expect("library.copy_citation shortcut definition");
    assert_eq!(bib_def.defaults, &["ctrl-shift-c"]);
    assert_eq!(cite_def.defaults, &["ctrl-shift-a"]);
    assert_eq!(
        defaults.display_for("library.copy_bibliography", false),
        "Ctrl+Shift+C"
    );
    assert_eq!(
        defaults.display_for("library.copy_bibliography", true),
        "Cmd+Shift+C"
    );
    assert_eq!(
        defaults.display_for("library.copy_citation", false),
        "Ctrl+Shift+A"
    );
    assert_eq!(
        defaults.display_for("library.copy_citation", true),
        "Cmd+Shift+A"
    );

    let fixture = TempLibraryFixture::seeded("checklist-copy-shortcuts").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    // Hayagriva is built in and offline, so formatting never needs an external citeproc-js bundle.
    app_state.cite_engine = CiteEngine::Hayagriva;
    app_state.cite_style = "apa".into();
    let shortcuts = app_state.shortcuts.clone();
    cx.update(|cx| {
        apply_app_shortcuts(cx, &shortcuts);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));

    // Select ITEM_LANCET (Patel & Vance, 2026, The Lancet Digital Health) and focus the item list.
    state.update(vcx, |s, cx| {
        let idx = s
            .items
            .iter()
            .position(|it| it.key == seed_keys::ITEM_LANCET)
            .expect("seeded ITEM_LANCET");
        s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
    });
    draw_view(vcx, &list, 960., 680.);
    let list_for_focus = list.clone();
    vcx.update(|window, cx| {
        let fh = list_for_focus.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
    });
    draw_view(vcx, &list, 960., 680.);

    // Dispatch Ctrl+Shift+C (Cmd+Shift+C on macOS) -> full formatted bibliography entry.
    vcx.simulate_keystrokes(&format!("{MAIN_KEY}-shift-c"));
    vcx.run_until_parked();

    let bib = vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("Ctrl+Shift+C must write a bibliography entry to the clipboard");
    let bib_lower = bib.to_lowercase();
    assert!(
        bib.contains("Patel"),
        "bibliography must include author surname: {bib}"
    );
    assert!(
        bib.contains("2026"),
        "bibliography must include publication year: {bib}"
    );
    assert!(
        bib_lower.contains("diagnostic accuracy") || bib_lower.contains("lancet digital health"),
        "bibliography must include article title or journal text: {bib}"
    );

    // Dispatch Ctrl+Shift+A (Cmd+Shift+A on macOS) -> short in-text citation.
    vcx.simulate_keystrokes(&format!("{MAIN_KEY}-shift-a"));
    vcx.run_until_parked();

    let citation = vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("Ctrl+Shift+A must write a citation to the clipboard");
    let citation_lower = citation.to_lowercase();
    assert!(
        citation.contains("Patel"),
        "citation must include author surname: {citation}"
    );
    assert!(
        citation.contains("2026"),
        "citation must include publication year: {citation}"
    );
    assert!(
        citation.len() < bib.len(),
        "in-text citation ({citation:?}) must be shorter than bibliography ({bib:?})"
    );
    assert!(
        !citation_lower.contains("diagnostic accuracy of foundation models"),
        "in-text citation must not contain the full article title: {citation}"
    );
    assert!(vcx.read(|cx| state.read(cx).toasts.is_empty()), "copying says nothing");
}

// ---------------------------------------------------------------------------------------------
// 3. Delete collection then Undo restores collection and item memberships
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn delete_collection_then_undo_restores_collection_and_memberships(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("checklist-del-col-undo").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    let col_key = seed_keys::COL_CLINICAL;
    let col_name = "Clinical AI & Imaging";

    // Preconditions: COL_CLINICAL exists in AppState & SQLite and contains ITEM_LANCET.
    assert!(
        vcx.read(|cx| state.read(cx).collections.iter().any(|c| c.key == col_key)),
        "COL_CLINICAL must exist in AppState before deletion"
    );
    {
        let db = fixture.open_db().expect("open fixture db");
        let cols = list_collections(&db as &dyn SqlBackend, USER_LIBRARY).expect("list collections");
        assert!(
            cols.iter().any(|c| c.key == col_key),
            "COL_CLINICAL must exist in SQLite before deletion"
        );
    }
    assert!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .collections
            .iter()
            .any(|k| k == col_key),
        "ITEM_LANCET must belong to COL_CLINICAL before deletion"
    );

    // Invoke the app's own collection delete flow (ConfirmDeleteCollection -> Enter to confirm).
    state.update(vcx, |s, cx| {
        s.run_menu_action(
            MenuAction::ConfirmDeleteCollection {
                key: col_key.to_owned(),
                name: col_name.to_owned(),
            },
            cx,
        );
    });
    draw_view(vcx, &overlay, 1024., 760.);
    draw_view(vcx, &overlay, 1024., 760.);

    vcx.read(|cx| {
        assert!(
            matches!(
                &state.read(cx).open_dialog,
                Some(ActiveDialog::ConfirmDeleteCollection { key, .. }) if key == col_key
            ),
            "ConfirmDeleteCollection modal must be open"
        );
    });

    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    draw_view(vcx, &overlay, 1024., 760.);

    // Post-delete: removed from both AppState and SQLite, and ITEM_LANCET is no longer a member.
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(
            s.open_dialog.is_none(),
            "ConfirmDeleteCollection dialog must close after confirming"
        );
        assert!(
            s.collections.iter().all(|c| c.key != col_key),
            "COL_CLINICAL must be removed from AppState after deletion"
        );
    });
    {
        let db = fixture.open_db().expect("open fixture db");
        let cols = list_collections(&db as &dyn SqlBackend, USER_LIBRARY).expect("list collections");
        assert!(
            cols.iter().all(|c| c.key != col_key),
            "COL_CLINICAL must be removed from SQLite after deletion"
        );
    }
    assert!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .collections
            .iter()
            .all(|k| k != col_key),
        "ITEM_LANCET must no longer list deleted COL_CLINICAL"
    );

    // Invoke Ctrl+Z undo path (`st.undo(cx)`).
    let undone = state.update(vcx, |s, cx| s.undo(cx));
    vcx.run_until_parked();
    assert!(
        undone,
        "st.undo(cx) must return true and undo the collection deletion"
    );

    // Post-undo: collection is back in AppState and SQLite, with ITEM_LANCET membership restored.
    vcx.read(|cx| {
        let restored = state
            .read(cx)
            .collections
            .iter()
            .find(|c| c.key == col_key)
            .expect("COL_CLINICAL must be restored in AppState after undo");
        assert_eq!(restored.name, col_name);
    });
    {
        let db = fixture.open_db().expect("open fixture db");
        let cols = list_collections(&db as &dyn SqlBackend, USER_LIBRARY).expect("list collections");
        let restored = cols
            .iter()
            .find(|c| c.key == col_key)
            .expect("COL_CLINICAL must be restored in SQLite after undo");
        assert_eq!(restored.name, col_name);
    }
    assert!(
        load_item_detail(&fixture, seed_keys::ITEM_LANCET)
            .collections
            .iter()
            .any(|k| k == col_key),
        "ITEM_LANCET membership in COL_CLINICAL must be restored after undo"
    );
}

// ---------------------------------------------------------------------------------------------
// 4. Case-only attachment rename through app action preserves file & updates on-disk casing
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn case_only_attachment_rename_through_app_action_preserves_file(cx: &mut TestAppContext) {
    const ATT_KEY: &str = "CASEATT1";
    let sentinel: &[u8] = b"%PDF-1.4\n% case-only rename sentinel payload\n%%EOF\n";

    let fixture = TempLibraryFixture::seeded("checklist-case-rename").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // Compute the exact filename that Zinc's metadata-based rename rule produces for ITEM_NEJM.
    let expected_name = {
        let db = fixture.open_db().expect("open fixture db");
        let rows = db
            .query_rows(
                "SELECT creators_summary, year, title FROM items WHERE key = ?",
                &[SqlValue::Text(seed_keys::ITEM_NEJM.to_owned())],
            )
            .expect("query parent item metadata");
        let row = rows.first().expect("seeded ITEM_NEJM row");
        let stem = base_name_for(
            row.get_str("creators_summary"),
            row.get_i64("year"),
            row.get_str("title"),
        )
        .expect("metadata base name for ITEM_NEJM");
        format!("{stem}.pdf")
    };
    let lower_name = expected_name.to_lowercase();
    assert_ne!(
        lower_name, expected_name,
        "expected metadata filename must include uppercase letters so rename is case-only"
    );

    // Place the stored attachment on disk with the exact lowercased spelling and sentinel bytes.
    let storage_dir = fixture
        .db_path
        .parent()
        .expect("library folder")
        .join("storage")
        .join(ATT_KEY);
    fs::create_dir_all(&storage_dir).expect("create attachment storage dir");
    let initial_path = storage_dir.join(&lower_name);
    fs::write(&initial_path, sentinel).expect("write sentinel pdf");
    seed_pdf_attachment(
        &fixture,
        seed_keys::ITEM_NEJM,
        ATT_KEY,
        "imported_file",
        &initial_path,
    );

    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();

    // Invoke the app's own menu action and wait for the background rename job to complete.
    state.update(cx, |st, cx| {
        st.run_menu_action(
            MenuAction::RenameAttachmentFromMetadata(vec![seed_keys::ITEM_NEJM.to_owned()]),
            cx,
        );
    });
    cx.run_until_parked();

    cx.read(|cx| {
        let errors: Vec<_> = state
            .read(cx)
            .toasts
            .iter()
            .filter(|t| t.kind == ToastKind::Error)
            .map(|t| (&t.title, &t.description))
            .collect();
        assert!(errors.is_empty(), "rename action emitted error toast(s): {errors:?}");
    });

    // Verify actual on-disk directory entry casing (critical on case-insensitive NTFS/APFS).
    let mut disk_names: Vec<String> = fs::read_dir(&storage_dir)
        .expect("read storage dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    disk_names.sort();
    assert_eq!(
        disk_names,
        vec![expected_name.clone()],
        "on-disk filename must match the new cased metadata spelling with no duplicate left behind"
    );

    // Verify sentinel bytes survived intact.
    let renamed_path = storage_dir.join(&expected_name);
    assert_eq!(
        fs::read(&renamed_path).expect("read renamed pdf"),
        sentinel,
        "case-only rename must preserve the exact file bytes"
    );

    // Verify SQLite attachment row tracks the new cased filename.
    let (link_mode, db_path) = attachment_row(&fixture, ATT_KEY);
    assert_eq!(link_mode, "imported_file");
    assert_eq!(
        Path::new(&db_path).file_name().and_then(|n| n.to_str()),
        Some(expected_name.as_str()),
        "SQLite attachment path must store the new cased filename: {db_path}"
    );
}

// ---------------------------------------------------------------------------------------------
// 5. Convert linked attachment to stored copy through app action
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn convert_linked_attachment_to_stored_copy_through_app_action(cx: &mut TestAppContext) {
    const ATT_KEY: &str = "LINKATT1";
    let sentinel: &[u8] = b"%PDF-1.4\n% convert linked attachment to stored copy sentinel\n%%EOF\n";

    let fixture = TempLibraryFixture::seeded("checklist-convert-stored").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // Place a real external PDF in a separate temp folder outside library storage.
    let external_dir = fixture.dir.join("external_linked_pdfs");
    fs::create_dir_all(&external_dir).expect("create external folder");
    let external_path = external_dir.join("external-paper.pdf");
    fs::write(&external_path, sentinel).expect("write external sentinel pdf");

    seed_pdf_attachment(
        &fixture,
        seed_keys::ITEM_GPU,
        ATT_KEY,
        "linked_file",
        &external_path,
    );

    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // Invoke the app's own ConvertAttachmentToStored menu action.
    state.update(vcx, |s, cx| {
        s.run_menu_action(
            MenuAction::ConvertAttachmentToStored(vec![seed_keys::ITEM_GPU.to_owned()]),
            cx,
        );
    });
    draw_view(vcx, &overlay, 1024., 760.);

    // Confirm the in-app Convert to Stored modal when presented.
    if vcx.read(|cx| {
        matches!(
            state.read(cx).open_dialog,
            Some(ActiveDialog::ConfirmConvertToStored { .. })
        )
    }) {
        assert!(
            vcx.debug_bounds("dialog-confirm-convert-to-stored")
                .is_some(),
            "ConfirmConvertToStored modal must render via OverlayHostView"
        );
        click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
    }
    vcx.run_until_parked();

    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(
            s.open_dialog.is_none(),
            "Convert to Stored dialog must be closed after confirmation"
        );
        let errors: Vec<_> = s
            .toasts
            .iter()
            .filter(|t| t.kind == ToastKind::Error)
            .map(|t| (&t.title, &t.description))
            .collect();
        assert!(
            errors.is_empty(),
            "convert-to-stored action emitted error toast(s): {errors:?}"
        );
    });

    // (a) Attachment linkMode in SQLite is now "imported_file".
    let (link_mode, db_path) = attachment_row(&fixture, ATT_KEY);
    assert_eq!(
        link_mode, "imported_file",
        "attachments.link_mode must become imported_file"
    );
    let detail = load_item_detail(&fixture, ATT_KEY);
    assert_eq!(
        detail.data.get("linkMode").and_then(Value::as_str),
        Some("imported_file"),
        "items.data.linkMode must become imported_file"
    );

    // (b) Stored copy exists inside `<library_dir>/storage/<att_key>/` with identical bytes.
    let expected_storage_dir = fixture
        .db_path
        .parent()
        .expect("library folder")
        .join("storage")
        .join(ATT_KEY);
    let stored_path = PathBuf::from(&db_path);
    assert!(
        stored_path.starts_with(&expected_storage_dir),
        "stored copy path ({}) must reside inside {}",
        stored_path.display(),
        expected_storage_dir.display()
    );
    assert!(
        stored_path.is_file(),
        "stored copy must exist on disk at {}",
        stored_path.display()
    );
    assert_eq!(
        fs::read(&stored_path).expect("read stored copy"),
        sentinel,
        "stored copy must match the original PDF byte-for-byte"
    );

    // (c) Linked source was moved into library storage (Zotero/ZotMoov Convert-to-Stored semantics,
    // matching `parity_dialogs_ui`, `attachment_files`, and `zotmoov` tests).
    assert!(
        !external_path.exists(),
        "linked source should be moved into library storage once stored copy is verified"
    );
}
