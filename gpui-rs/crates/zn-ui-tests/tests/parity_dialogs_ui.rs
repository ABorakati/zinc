//! Headless GPUI UI parity tests for cross-platform ZotMoov attachment modals
//! (Rename Attachment File, Move/Copy Confirmation, Convert to Stored Confirmation)
//! and split Install Plugin file/folder browse controls on Windows & Linux.
//!
//! All tests use isolated throwaway temp libraries (`TempLibraryFixture`) and
//! `EnvIsolationGuard` so `data/library.sqlite` and real user prefs are never touched.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_ui_chrome::OverlayHostView;
use zn_ui_state::{ActiveDialog, AppState, MenuAction};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::bind_text_input_keys;

const PARENT: &str = "PARITY01";
const ATT: &str = "PARATT01";

fn seed_parent_and_attachment(fixture: &TempLibraryFixture, file_name: &str) -> PathBuf {
    let storage_dir = fixture
        .db_path
        .parent()
        .expect("library folder")
        .join("storage")
        .join(ATT);
    fs::create_dir_all(&storage_dir).expect("create storage dir");
    let file_path = storage_dir.join(file_name);
    fs::write(&file_path, b"%PDF-1.4 parity modal test").expect("write attachment pdf");

    let db = fixture.open_db().expect("open fixture db");
    let parent_json = serde_json::json!({
        "key": PARENT,
        "itemType": "journalArticle",
        "title": "Cross-Platform Reference Parity",
        "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Lovelace"}],
        "date": "2026-04-01"
    });
    db.execute(
        "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
         VALUES(?, 'journalArticle', 'Cross-Platform Reference Parity', 'Lovelace', 2026, ?, '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z')",
        &[
            SqlValue::Text(PARENT.to_owned()),
            SqlValue::Text(parent_json.to_string()),
        ],
    )
    .expect("insert parent item");

    let att_json = serde_json::json!({
        "key": ATT,
        "itemType": "attachment",
        "linkMode": "imported_file",
        "title": file_name
    });
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
         VALUES(?, 'attachment', ?, ?, ?, '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z', 1)",
        &[
            SqlValue::Text(ATT.to_owned()),
            SqlValue::Text(PARENT.to_owned()),
            SqlValue::Text(file_name.to_owned()),
            SqlValue::Text(att_json.to_string()),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path)
         VALUES(?, 'imported_file', 'application/pdf', ?)",
        &[
            SqlValue::Text(ATT.to_owned()),
            SqlValue::Text(file_path.to_string_lossy().into_owned()),
        ],
    )
    .expect("insert attachment row");

    file_path
}

fn attachment_row(fixture: &TempLibraryFixture, key: &str) -> (String, String) {
    let db = fixture.open_db().expect("open fixture db");
    let rows = db
        .query_rows(
            "SELECT link_mode, path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .expect("query attachment row");
    let row = rows.first().expect("attachment row must exist");
    (
        row.get_str("link_mode").unwrap_or("").to_owned(),
        row.get_str("path").unwrap_or("").to_owned(),
    )
}

fn open_state_with_fixture(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
) -> (Entity<AppState>, EnvIsolationGuard) {
    let env = EnvIsolationGuard::enter(Some(fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    (state, env)
}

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

#[gpui::test]
fn zotmoov_rename_attachment_modal_renames_file_cross_platform(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("parity-rename-modal").expect("fixture");
    let orig_path = seed_parent_and_attachment(&fixture, "original.pdf");
    let (state, _env) = open_state_with_fixture(cx, &fixture);

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    state.update(vcx, |s, cx| {
        s.rename_attachment_file(vec![PARENT.to_owned()], cx);
    });
    draw_view(vcx, &overlay, 1024., 760.);

    vcx.read(|cx| match &state.read(cx).open_dialog {
        Some(ActiveDialog::RenameAttachmentFile { current_name, .. }) => {
            assert_eq!(current_name, "original.pdf");
        }
        other => panic!("expected RenameAttachmentFile modal, got {other:?}"),
    });
    assert!(
        vcx.debug_bounds("dialog-rename-attachment-file").is_some(),
        "Rename Attachment File modal must render via OverlayHostView"
    );

    // Replace pre-filled filename with a new name and confirm via the GPUI modal button.
    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("Lovelace-2026-Renamed.pdf");
    draw_view(vcx, &overlay, 1024., 760.);
    click_selector(vcx, &overlay, "dialog-confirm-btn", 1024., 760.);
    vcx.run_until_parked();

    vcx.read(|cx| {
        assert!(
            state.read(cx).open_dialog.is_none(),
            "Rename modal should close after submit"
        );
    });

    let expected_path = orig_path.with_file_name("Lovelace-2026-Renamed.pdf");
    assert!(
        expected_path.exists(),
        "renamed file must exist at {}",
        expected_path.display()
    );
    assert!(!orig_path.exists(), "original filename must be replaced");

    let (link_mode, db_path) = attachment_row(&fixture, ATT);
    assert_eq!(link_mode, "imported_file");
    assert_eq!(db_path, expected_path.to_string_lossy());
}

#[gpui::test]
fn edit_title_changes_the_title_and_not_the_file(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("edit-title").expect("fixture");
    let path = seed_parent_and_attachment(&fixture, "original.pdf");
    let (state, _env) = open_state_with_fixture(cx, &fixture);
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    let title = |vcx: &mut VisualTestContext| {
        state.read_with(vcx, |s, _| {
            let detail = zn_db::db::items::get_item_detail(s.db(), ATT).expect("read").expect("the attachment");
            detail.data["title"].as_str().expect("a title").to_owned()
        })
    };

    state.update(vcx, |s, cx| s.run_menu_action(MenuAction::EditAttachmentTitle(ATT.to_owned()), cx));
    draw_view(vcx, &overlay, 1024., 760.);
    assert!(vcx.debug_bounds("dialog-edit-attachment-title").is_some());
    // The dialog starts with the title of now, and the new text goes behind it.
    vcx.simulate_keystrokes("end");
    vcx.simulate_input(" (supplement)");
    draw_view(vcx, &overlay, 1024., 760.);
    click_selector(vcx, &overlay, "dialog-confirm-btn", 1024., 760.);
    vcx.run_until_parked();

    assert!(vcx.read(|cx| state.read(cx).open_dialog.is_none()));
    assert_eq!(title(vcx), "original.pdf (supplement)");
    assert!(path.exists(), "the file keeps its name");
    assert_eq!(attachment_row(&fixture, ATT).1, path.to_string_lossy());

    state.update(vcx, |s, cx| s.undo(cx));
    assert_eq!(title(vcx), "original.pdf");

    // A title that is only the file name follows a rename, and one that somebody wrote stays.
    for (own, name, expected) in [(None, "first.pdf", "first.pdf"), (Some("Supplement"), "second.pdf", "Supplement")] {
        state.update(vcx, |s, cx| {
            if let Some(own) = own {
                s.save_attachment_title(ATT, own, cx);
            }
            s.execute_rename_attachment_file(vec![ATT.to_owned()], name.to_owned(), cx);
        });
        vcx.run_until_parked();
        assert!(path.with_file_name(name).exists(), "{name}");
        assert_eq!(title(vcx), expected);
    }

    // Undo gives the file its old name back, and the title that followed it.
    let (first, second) = (path.with_file_name("first.pdf"), path.with_file_name("second.pdf"));
    state.update(vcx, |s, cx| {
        assert!(s.undo(cx));
        assert!(!s.undo(cx), "one after the other");
    });
    vcx.run_until_parked();
    assert!(first.exists() && !second.exists());
    assert_eq!(attachment_row(&fixture, ATT).1, first.to_string_lossy());
    state.update(vcx, |s, cx| assert!(s.redo(cx)));
    vcx.run_until_parked();
    assert!(second.exists() && !first.exists());
    for _ in 0..3 {
        state.update(vcx, |s, cx| assert!(s.undo(cx)));
        vcx.run_until_parked();
    }
    assert!(path.exists() && !first.exists() && !second.exists());
    assert_eq!(title(vcx), "original.pdf");

    // A name that Zinc would not give itself, and a title without the ending.
    let odd = path.with_file_name("Two  spaces.pdf");
    fs::rename(&path, &odd).unwrap();
    fixture
        .open_db()
        .unwrap()
        .execute("UPDATE attachments SET path = ? WHERE item_key = ?", &[SqlValue::Text(odd.to_string_lossy().into_owned()), SqlValue::Text(ATT.to_owned())])
        .unwrap();
    state.update(vcx, |s, cx| {
        s.save_attachment_title(ATT, "Two  spaces", cx);
        s.execute_rename_attachment_file(vec![ATT.to_owned()], "new.pdf".to_owned(), cx);
    });
    vcx.run_until_parked();
    assert_eq!(title(vcx), "new.pdf");
    state.update(vcx, |s, cx| assert!(s.undo(cx)));
    vcx.run_until_parked();
    assert!(odd.exists() && !path.with_file_name("new.pdf").exists());
    assert_eq!(title(vcx), "Two  spaces");

    // The file is gone: the message says it, and the next undo takes the change before.
    state.update(vcx, |s, cx| assert!(s.redo(cx)));
    vcx.run_until_parked();
    fs::remove_file(path.with_file_name("new.pdf")).unwrap();
    state.update(vcx, |s, cx| assert!(s.undo(cx)));
    vcx.run_until_parked();
    let message = state.read_with(vcx, |s, _| s.toasts.last().unwrap().description.clone()).unwrap();
    assert!(message.contains("file is missing"), "{message}");
    state.update(vcx, |s, cx| assert!(s.undo(cx)));
    assert_ne!(title(vcx), "new.pdf");
}

/// The folder for the agent files of the paper.
const PAPER_FOLDER: &str = "AGENTS Lovelace 2026 Cross-Platform Reference Parity";

fn add_agent_file(fixture: &TempLibraryFixture) -> PathBuf {
    let path = fixture.dir.join("storage/AGENTS01/AGENTS.md");
    fs::create_dir_all(path.parent().unwrap()).expect("create storage dir");
    fs::write(&path, "notes").expect("write agent file");
    let db = fixture.open_db().expect("open fixture db");
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
         VALUES('AGENTS01', 'attachment', ?, 'AI notes', '{}', '', '', 1)",
        &[SqlValue::Text(PARENT.to_owned())],
    )
    .expect("insert agent file");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path)
         VALUES('AGENTS01', 'imported_file', 'text/markdown', ?)",
        &[SqlValue::Text(path.to_string_lossy().into_owned())],
    )
    .expect("insert agent file row");
    path
}

/// The names of the files in this folder.
fn names_in(dir: &Path) -> Vec<String> {
    let files = fs::read_dir(dir).expect("read the folder");
    let mut names: Vec<_> = files.map(|file| file.expect("file").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[gpui::test]
fn a_copy_or_move_to_a_folder_asks_about_the_agent_files(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("copy-agent-files").expect("fixture");
    let original = seed_parent_and_attachment(&fixture, "paper.pdf");
    let agent_file = add_agent_file(&fixture);
    let (state, _env) = open_state_with_fixture(cx, &fixture);
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    let summary = |vcx: &VisualTestContext| {
        vcx.read(|cx| match &state.read(cx).open_dialog {
            Some(ActiveDialog::ConfirmMoveAttachments { summary, .. }) => summary.clone(),
            other => panic!("expected ConfirmMoveAttachments modal, got {other:?}"),
        })
    };
    // Not ticked, ticked, ticked and unticked again.
    for (clicks, expected) in [(0, vec!["paper.pdf"]), (1, vec![PAPER_FOLDER, "paper.pdf"]), (2, vec!["paper.pdf"])] {
        let target = fixture.dir.join(format!("export-{clicks}"));
        fs::create_dir_all(&target).expect("create folder");
        let dir = target.to_string_lossy().into_owned();
        state.update(vcx, |s, cx| s.move_attachment_files(vec![PARENT.to_owned()], true, Some(dir), cx));
        draw_view(vcx, &overlay, 1024., 760.);
        assert!(summary(vcx).contains("Copy 1 file "), "{}", summary(vcx));
        for _ in 0..clicks {
            click_selector(vcx, &overlay, "dialog-include-ai-notes", 1024., 760.);
        }
        let said = if clicks == 1 { "Copy 2 files " } else { "Copy 1 file " };
        assert!(summary(vcx).contains(said), "{}", summary(vcx));
        click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
        vcx.run_until_parked();
        assert_eq!(names_in(&target), expected);
    }
    assert_eq!(names_in(&fixture.dir.join("export-1").join(PAPER_FOLDER)), ["AGENTS.md"]);
    assert!(original.exists(), "a copy leaves the original in place");
    assert!(agent_file.exists(), "a copy leaves the original in place");

    // The user chose the agent file too, so there is nothing to ask.
    let target = fixture.dir.join("export-0");
    let dir = target.to_string_lossy().into_owned();
    state.update(vcx, |s, cx| {
        s.move_attachment_files(vec![PARENT.to_owned(), "AGENTS01".to_owned()], true, Some(dir.clone()), cx);
    });
    draw_view(vcx, &overlay, 1024., 760.);
    assert!(vcx.debug_bounds("dialog-include-ai-notes").is_none(), "the agent file was chosen by itself");

    // A move takes the agent file along unless the user unticks it.
    let target = fixture.dir.join("moved");
    fs::create_dir_all(&target).expect("create folder");
    let dir = target.to_string_lossy().into_owned();
    state.update(vcx, |s, cx| s.move_attachment_files(vec![PARENT.to_owned()], false, Some(dir), cx));
    draw_view(vcx, &overlay, 1024., 760.);
    for said in ["Move 2 files ", "Move 1 file ", "Move 2 files "] {
        assert!(summary(vcx).contains(said), "{}", summary(vcx));
        click_selector(vcx, &overlay, "dialog-include-ai-notes", 1024., 760.);
    }
    click_selector(vcx, &overlay, "dialog-include-ai-notes", 1024., 760.);
    click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
    vcx.run_until_parked();
    let moved = target.join(PAPER_FOLDER).join("AGENTS.md");
    assert!(moved.exists() && target.join("paper.pdf").exists() && !original.exists() && !agent_file.exists());
    assert_eq!(attachment_row(&fixture, "AGENTS01"), ("linked_file".to_owned(), moved.to_string_lossy().into_owned()));

    // The PDF is missing: the agent file can still be copied.
    fs::remove_file(target.join("paper.pdf")).expect("remove the PDF");
    let dir = fixture.dir.join("export-0").to_string_lossy().into_owned();
    state.update(vcx, |s, cx| s.move_attachment_files(vec![PARENT.to_owned()], true, Some(dir), cx));
    draw_view(vcx, &overlay, 1024., 760.);
    assert!(summary(vcx).contains("Copy 0 files "), "{}", summary(vcx));
    assert!(vcx.debug_bounds("dialog-include-ai-notes").is_some());
}

#[gpui::test]
fn a_paper_with_only_agent_files_can_be_copied_to_a_folder(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("copy-only-agent-files").expect("fixture");
    seed_parent_and_attachment(&fixture, "paper.pdf");
    add_agent_file(&fixture);
    fixture.open_db().expect("db").execute("UPDATE items SET deleted = 1 WHERE key = ?", &[SqlValue::Text(ATT.to_owned())]).expect("trash");
    let target = fixture.dir.join("export");
    fs::create_dir_all(&target).expect("create folder");
    let (state, _env) = open_state_with_fixture(cx, &fixture);
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    let dir = target.to_string_lossy().into_owned();
    state.update(vcx, |s, cx| s.move_attachment_files(vec![PARENT.to_owned()], true, Some(dir), cx));
    draw_view(vcx, &overlay, 1024., 760.);
    assert!(vcx.debug_bounds("dialog-include-ai-notes").is_none(), "there is nothing to choose");
    click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
    vcx.run_until_parked();
    assert_eq!(names_in(&target), [PAPER_FOLDER]);
}

#[gpui::test]
fn zotmoov_move_and_convert_confirmation_modals_work_via_overlay_host(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("parity-move-convert-modal").expect("fixture");
    let orig_path = seed_parent_and_attachment(&fixture, "paper.pdf");
    let linked_dir = fixture.dir.join("linked_library");
    fs::create_dir_all(&linked_dir).expect("create linked dir");
    let linked_dir_str = linked_dir.to_string_lossy().into_owned();

    let (state, _env) = open_state_with_fixture(cx, &fixture);
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    // 1. Move stored attachment to custom folder via in-app GPUI confirmation modal.
    state.update(vcx, |s, cx| {
        s.move_attachment_files(
            vec![PARENT.to_owned()],
            false,
            Some(linked_dir_str.clone()),
            cx,
        );
    });
    draw_view(vcx, &overlay, 1024., 760.);

    vcx.read(|cx| match &state.read(cx).open_dialog {
        Some(ActiveDialog::ConfirmMoveAttachments {
            is_copy,
            target_dir,
            summary,
            ..
        }) => {
            assert!(!is_copy);
            assert_eq!(target_dir, &linked_dir_str);
            assert!(summary.contains("Move 1 file"), "unexpected summary: {summary}");
        }
        other => panic!("expected ConfirmMoveAttachments modal, got {other:?}"),
    });
    assert!(
        vcx.debug_bounds("dialog-confirm-move-attachments").is_some(),
        "ConfirmMoveAttachments modal must render"
    );

    click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
    vcx.run_until_parked();

    let moved_path = linked_dir.join("paper.pdf");
    assert!(moved_path.exists(), "moved file must exist in target folder");
    assert!(!orig_path.exists(), "original stored file must be moved");
    let (mode_after_move, path_after_move) = attachment_row(&fixture, ATT);
    assert_eq!(mode_after_move, "linked_file");
    assert_eq!(path_after_move, moved_path.to_string_lossy());

    // 2. Convert linked file back to stored file via in-app GPUI confirmation modal.
    state.update(vcx, |s, cx| {
        s.convert_attachments_to_stored(vec![PARENT.to_owned()], cx);
    });
    draw_view(vcx, &overlay, 1024., 760.);

    vcx.read(|cx| match &state.read(cx).open_dialog {
        Some(ActiveDialog::ConfirmConvertToStored { summary, .. }) => {
            assert!(
                summary.contains("Convert 1 file"),
                "unexpected convert summary: {summary}"
            );
        }
        other => panic!("expected ConfirmConvertToStored modal, got {other:?}"),
    });
    assert!(
        vcx.debug_bounds("dialog-confirm-convert-to-stored").is_some(),
        "ConfirmConvertToStored modal must render"
    );

    click_selector(vcx, &overlay, "dialog-attachment-confirm-btn", 1024., 760.);
    vcx.run_until_parked();

    assert!(
        !moved_path.exists(),
        "linked source should be moved back to library storage"
    );
    let (mode_after_convert, path_after_convert) = attachment_row(&fixture, ATT);
    assert_eq!(mode_after_convert, "imported_file");
    assert!(
        Path::new(&path_after_convert).exists(),
        "converted stored file must exist at {path_after_convert}"
    );
}

#[gpui::test]
fn install_plugin_dialog_renders_split_file_and_folder_browse_controls(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("parity-plugin-picker").expect("fixture");
    let (state, _env) = open_state_with_fixture(cx, &fixture);

    // 1. Windows/Linux split picker mode (!can_select_mixed_files_and_dirs()):
    //    must expose separate file (.znplugin/.zip) and folder browse buttons.
    let st_split = state.clone();
    let (split_overlay, vcx) = cx.add_window_view(move |_, cx| {
        OverlayHostView::new(st_split, cx).with_split_plugin_picker(true)
    });

    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenPluginManager, cx);
    });
    draw_view(vcx, &split_overlay, 1024., 760.);

    vcx.read(|cx| {
        assert!(matches!(
            state.read(cx).open_dialog,
            Some(ActiveDialog::PluginManager)
        ));
    });
    assert!(
        vcx.debug_bounds("install-plugin-browse-file").is_some(),
        "split Install Plugin dialog must render Choose .znplugin / .zip button"
    );
    assert!(
        vcx.debug_bounds("install-plugin-browse-folder").is_some(),
        "split Install Plugin dialog must render Choose Folder button"
    );
    assert!(
        vcx.debug_bounds("install-plugin-browse-mixed").is_none(),
        "mixed button should not render in split picker mode"
    );

    // 2. macOS mixed picker mode (TestPlatform::can_select_mixed_files_and_dirs() == true):
    //    renders the unified Install Plugin button.
    let st_mixed = state.clone();
    let (mixed_overlay, vcx_mixed) =
        cx.add_window_view(move |_, cx| OverlayHostView::new(st_mixed, cx));
    draw_view(vcx_mixed, &mixed_overlay, 1024., 760.);
    assert!(
        vcx_mixed.debug_bounds("install-plugin-browse-mixed").is_some(),
        "mixed picker platform should render unified Install Plugin button"
    );
}

/// Nobody takes the last visible plugin for the last one: the dialog uses the height of the window, and scrolls only
/// when that is not enough.
#[gpui::test]
fn the_plugins_dialog_uses_the_height_of_the_window(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("plugins-height").expect("fixture");
    let (state, _env) = open_state_with_fixture(cx, &fixture);
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    state.update(vcx, |s, cx| s.run_menu_action(MenuAction::OpenPluginManager, cx));
    // The plugins that come with Zinc are enough to fill a small window.
    for (height, scrolls) in [(3000., false), (480., true)] {
        vcx.simulate_resize(size(px(1024.), px(height)));
        draw_view(vcx, &overlay, 1024., height);
        let list = vcx.debug_bounds("plugin-manager-scroll").expect("the list");
        assert_eq!(vcx.read(|cx| overlay.read(cx).plugins_scroll_range()) > 1., scrolls, "{height}: {list:?}");
        assert!(f32::from(list.top()) > 0. && f32::from(list.bottom()) < height - 40., "{height}: {list:?}");
        assert!(f32::from(list.size.height) > if scrolls { 150. } else { 400. }, "{height}: {list:?}");
    }
}
