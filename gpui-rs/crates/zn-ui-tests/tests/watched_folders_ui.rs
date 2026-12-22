//! Headless GPUI UI harness tests for Watched Folders + Auto-Match PDFs.
//!
//! Covers:
//! * mounting and drawing `SettingsView` on the **Files & Storage** section (empty, populated,
//!   and with recent auto-imports) without panics;
//! * Settings search matching the Watched Folders entries for queries like `"watched"` and
//!   `"auto-import"`;
//! * master toggle, adding/updating/removing watched folders, toggling `enabled` / `recursive` /
//!   `auto_retrieve_metadata`, changing `file_action` and `collection_key`, and verifying every
//!   setting persists across `PersistedPrefs` restarts;
//! * triggering **Scan Now** on a throwaway folder containing a real PDF alongside `.crdownload`
//!   and `.part` partial downloads, verifying partials are ignored, the PDF is imported into the
//!   target collection, mock-HTTP `pdf_metadata` creates and reparents the parent item, the
//!   original moves to `Imported/`, recent activity is recorded, and the success toast fires.
//!
//! Every test runs against an isolated throwaway SQLite library and config folder and never
//! touches `data/library.sqlite`.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_settings::{
    SectionId, SettingsView, matching_settings_for_section, query_tokens, section_match_count,
};
use zn_ui_state::{
    AppState, PersistedPrefs, ToastKind, WatchedFileAction, WatchedImportStatus,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

struct MockCrossrefHttp;

impl HttpBackend for MockCrossrefHttp {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        if req.url.contains("10.48550") {
            let body = json!({
                "status": "ok",
                "message": {
                    "type": "journal-article",
                    "title": ["Attention Is All You Need"],
                    "DOI": "10.48550/arXiv.1706.03762",
                    "author": [
                        { "given": "Ashish", "family": "Vaswani" }
                    ],
                    "published-print": { "date-parts": [[2017]] },
                    "container-title": ["NeurIPS"]
                }
            })
            .to_string();
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: body.into_bytes(),
            });
        }
        Ok(HttpResponse {
            status: 404,
            headers: BTreeMap::new(),
            body: Vec::new(),
        })
    }
}

/// Minimal valid PDF with a real text layer that `hayro` can extract for identifier lookup.
fn pdf_with_text(text: &str) -> Vec<u8> {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    let stream = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET\n");
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    let objs = vec![
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_owned(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n".to_owned(),
        "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_owned(),
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            stream.len(),
            stream
        ),
    ];
    for obj in &objs {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn draw_settings(vcx: &mut VisualTestContext, settings: &Entity<SettingsView>) {
    vcx.executor().advance_clock(Duration::from_millis(25));
    vcx.run_until_parked();
    let view = settings.clone();
    vcx.draw(
        point(px(0.), px(0.)),
        size(px(1280.), px(800.)),
        move |_, _| view.into_element(),
    );
}

fn open_fixture_state(fixture: &TempLibraryFixture) -> AppState {
    AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open throwaway library")
}

#[gpui::test]
fn settings_view_renders_watched_folders_under_files_and_matches_search_queries(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("wf-ui-render").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let watch_dir = fixture.dir.join("inbox");
    fs::create_dir_all(&watch_dir).expect("create watch dir");
    let watch_str = watch_dir.to_string_lossy().into_owned();

    let app_state = open_fixture_state(&fixture);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_view = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st_for_view, cx));

    // 1. Render Files & Storage with no watched folders configured yet.
    state.update(vcx, |s, cx| s.open_settings(Some("files"), cx));
    draw_settings(vcx, &settings);

    // 2. Add a watched folder and render the populated Watched Folders card cleanly.
    state.update(vcx, |s, cx| s.add_watched_folder(watch_str.clone(), cx));
    draw_settings(vcx, &settings);

    // 3. Verify Settings search indexes and renders Watched Folders for key queries.
    for query in ["watched", "auto-import"] {
        let tokens = query_tokens(query);
        assert!(
            section_match_count(SectionId::Files, &tokens) >= 2,
            "expected '{query}' to match Watched Folders settings under Files & Storage"
        );
        let ids: Vec<&str> = matching_settings_for_section(SectionId::Files, &tokens)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(
            ids.contains(&"files.watched_enabled"),
            "query '{query}' should include files.watched_enabled; got {ids:?}"
        );
        assert!(
            ids.contains(&"files.watched_folders"),
            "query '{query}' should include files.watched_folders; got {ids:?}"
        );

        state.update(vcx, |s, cx| {
            s.settings_query = query.to_owned();
            cx.notify();
        });
        draw_settings(vcx, &settings);
    }

    state.update(vcx, |s, _| s.stop_services());
}

#[gpui::test]
fn watched_folder_controls_update_app_state_and_persist_across_restarts(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("wf-ui-persist").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let col = {
        let db = fixture.open_db().expect("open fixture db");
        create_collection(
            &db,
            "Auto Inbox",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("create target collection")
    };

    let watch_dir = fixture.dir.join("downloads");
    fs::create_dir_all(&watch_dir).expect("create watch dir");
    let watch_str = watch_dir.to_string_lossy().into_owned();

    let app_state = open_fixture_state(&fixture);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_view = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st_for_view, cx));
    state.update(vcx, |s, cx| s.open_settings(Some("files"), cx));

    // Defaults start disabled with no folders.
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(!s.watched_folders_settings().enabled);
        assert!(s.watched_folders_settings().folders.is_empty());
        assert!(!s.watched_folders_running());
    });

    // Adding a folder enables watching and starts the background watcher immediately.
    state.update(vcx, |s, cx| {
        s.add_watched_folder(watch_str.clone(), cx);
        // Duplicate folder paths are ignored rather than creating a second entry.
        s.add_watched_folder(watch_str.clone(), cx);
    });
    let folder_id = vcx.read(|cx| {
        let s = state.read(cx);
        assert!(s.watched_folders_settings().enabled);
        assert_eq!(s.watched_folders_settings().folders.len(), 1);
        assert!(s.watched_folders_running());
        let f = &s.watched_folders_settings().folders[0];
        assert_eq!(f.path, watch_str);
        assert!(f.enabled);
        assert!(!f.recursive);
        assert!(f.auto_retrieve_metadata);
        assert!(!f.import_existing, "import_existing must default to false");
        assert_eq!(f.file_action, WatchedFileAction::KeepInPlace);
        f.id.clone()
    });

    // Toggling master switch off stops the watcher live; toggling back on restarts it.
    state.update(vcx, |s, cx| s.set_watched_folders_enabled(false, cx));
    vcx.read(|cx| assert!(!state.read(cx).watched_folders_running()));
    state.update(vcx, |s, cx| s.set_watched_folders_enabled(true, cx));
    vcx.read(|cx| assert!(state.read(cx).watched_folders_running()));

    // Cycle file_action (KeepInPlace -> MoveToSubfolder -> MoveToStorage), recursive,
    // auto_retrieve_metadata, enabled, and collection_key.
    for action in [
        WatchedFileAction::KeepInPlace,
        WatchedFileAction::move_to_imported(),
        WatchedFileAction::MoveToStorage,
    ] {
        let fid = folder_id.clone();
        let next = action.clone();
        state.update(vcx, |s, cx| {
            s.update_watched_folder(&fid, |f| f.file_action = next, cx);
        });
        vcx.read(|cx| {
            assert_eq!(
                state.read(cx).watched_folders_settings().folders[0].file_action,
                action
            );
        });
    }

    let fid = folder_id.clone();
    let col_key = col.key.clone();
    state.update(vcx, |s, cx| {
        s.update_watched_folder(
            &fid,
            |f| {
                f.recursive = true;
                f.auto_retrieve_metadata = false;
                f.file_action = WatchedFileAction::move_to_imported();
                f.collection_key = Some(col_key.clone());
            },
            cx,
        );
    });
    draw_settings(vcx, &settings);

    // Verify PersistedPrefs on disk AND a freshly reopened AppState match every updated field.
    let prefs_file = zn_ui_state::backend::prefs_path().expect("isolated prefs path");
    let saved_prefs: PersistedPrefs =
        serde_json::from_str(&fs::read_to_string(&prefs_file).expect("read prefs.json"))
            .expect("parse prefs.json");
    assert!(saved_prefs.watched_folders.enabled);
    assert_eq!(saved_prefs.watched_folders.folders.len(), 1);
    assert_eq!(
        saved_prefs.watched_folders.folders[0].file_action,
        WatchedFileAction::move_to_imported()
    );

    let mut reopened = open_fixture_state(&fixture);
    assert!(reopened.watched_folders_settings().enabled);
    assert_eq!(reopened.watched_folders_settings().folders.len(), 1);
    let restored = &reopened.watched_folders_settings().folders[0];
    assert_eq!(restored.path, watch_str);
    assert!(restored.enabled);
    assert!(restored.recursive);
    assert!(!restored.auto_retrieve_metadata);
    assert_eq!(restored.file_action, WatchedFileAction::move_to_imported());
    assert_eq!(restored.collection_key.as_deref(), Some(col.key.as_str()));
    reopened.stop_services();

    // Toggling per-folder enabled off pauses the watcher; removing the folder clears prefs.
    let fid = folder_id.clone();
    state.update(vcx, |s, cx| {
        s.update_watched_folder(&fid, |f| f.enabled = false, cx);
    });
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(!s.watched_folders_settings().folders[0].enabled);
        assert!(!s.watched_folders_running());
    });

    state.update(vcx, |s, cx| s.remove_watched_folder(&folder_id, cx));
    draw_settings(vcx, &settings);
    vcx.read(|cx| {
        let s = state.read(cx);
        assert!(s.watched_folders_settings().folders.is_empty());
        assert!(!s.watched_folders_running());
    });

    let mut reopened_after_remove = open_fixture_state(&fixture);
    assert!(reopened_after_remove.watched_folders_settings().folders.is_empty());
    reopened_after_remove.stop_services();
    state.update(vcx, |s, _| s.stop_services());
}

#[gpui::test]
fn scan_now_imports_valid_pdf_ignores_partials_matches_metadata_and_updates_ui(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("wf-ui-scan-now").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let col = {
        let db = fixture.open_db().expect("open fixture db");
        create_collection(
            &db,
            "Watched Papers",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("create target collection")
    };

    let watch_dir = fixture.dir.join("watched-downloads");
    fs::create_dir_all(&watch_dir).expect("create watch dir");
    let watch_str = watch_dir.to_string_lossy().into_owned();

    // Seed one valid PDF (with DOI) and two partial downloads that must be ignored.
    let valid_pdf = watch_dir.join("vaswani2017.pdf");
    let partial_cr = watch_dir.join("in-progress.pdf.crdownload");
    let partial_ff = watch_dir.join("in-progress.pdf.part");
    fs::write(
        &valid_pdf,
        pdf_with_text("Attention Is All You Need DOI: 10.48550/arXiv.1706.03762"),
    )
    .expect("write valid pdf");
    fs::write(&partial_cr, pdf_with_text("Partial Chrome download"))
        .expect("write .crdownload");
    fs::write(&partial_ff, pdf_with_text("Partial Firefox download"))
        .expect("write .part");
    // Backdate mtimes well past DEFAULT_SETTLE_DURATION (1 s) so Scan Now is deterministic
    // without sleeping for real wall-clock time.
    let settled_mtime = SystemTime::now() - Duration::from_secs(60);
    for path in [&valid_pdf, &partial_cr, &partial_ff] {
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(settled_mtime))
            .expect("backdate watched test file mtime");
    }

    let mut app_state = open_fixture_state(&fixture);
    app_state.metadata_http_hook = Some(Arc::new(MockCrossrefHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_view = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st_for_view, cx));
    state.update(vcx, |s, cx| s.open_settings(Some("files"), cx));

    // Add folder (import_existing defaults to false -> pre-existing PDF is baseline-skipped).
    state.update(vcx, |s, cx| {
        s.add_watched_folder(watch_str.clone(), cx);
        let fid = s.watched_folders_settings().folders[0].id.clone();
        s.update_watched_folder(
            &fid,
            |f| {
                f.collection_key = Some(col.key.clone());
                f.file_action = WatchedFileAction::move_to_imported();
                f.auto_retrieve_metadata = true;
            },
            cx,
        );
    });
    let folder_id = vcx.read(|cx| state.read(cx).watched_folders_settings().folders[0].id.clone());

    // Pre-existing files must not be auto-imported before Scan Now.
    state.update(vcx, |s, cx| s.poll_service_events(cx));
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert!(
            state.read(cx).watched_folder_activity().is_empty(),
            "baseline PDF must not auto-import when import_existing is false"
        );
    });

    // Files were backdated past DEFAULT_SETTLE_DURATION (1s), so trigger Scan Now immediately.
    state.update(vcx, |s, cx| {
        s.scan_watched_folder_now(Some(folder_id.clone()), cx);
    });

    // Pump service polling + GPUI background tasks until the import & metadata match finish.
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        state.update(vcx, |s, cx| s.poll_service_events(cx));
        vcx.executor().advance_clock(Duration::from_millis(25));
        vcx.run_until_parked();
        let done = vcx.read(|cx| !state.read(cx).watched_folder_activity().is_empty());
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    // Verify UI state, recent activity, toast, post-import move, and partial-file exclusion.
    let parent_key = vcx.read(|cx| {
        let s = state.read(cx);
        let activity = s.watched_folder_activity();
        assert_eq!(
            activity.len(),
            1,
            "only the valid PDF should be imported; got activity: {activity:?}"
        );
        assert_eq!(activity[0].status, WatchedImportStatus::Matched);
        assert_eq!(activity[0].title, "Attention Is All You Need");
        assert_eq!(activity[0].file_name, "vaswani2017.pdf");

        let matched_item = s
            .items
            .iter()
            .find(|it| it.title == "Attention Is All You Need" && it.item_type == "journalArticle")
            .expect("matched parent item must appear in AppState::items");
        assert!(
            s.toasts.iter().any(|t| {
                t.kind == ToastKind::Success && t.title.contains("Attention Is All You Need")
            }),
            "expected success toast naming the matched paper; got {:?}",
            s.toasts.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        matched_item.key.clone()
    });

    // Original PDF moved into Imported/; partial downloads untouched in watch_dir.
    assert!(!valid_pdf.exists(), "original PDF should be moved out of inbox");
    assert!(
        watch_dir.join("Imported").join("vaswani2017.pdf").is_file(),
        "original PDF should be archived in Imported/"
    );
    assert!(partial_cr.is_file(), ".crdownload file must be ignored");
    assert!(partial_ff.is_file(), ".part file must be ignored");

    // Verify SQLite DB has parent in target collection and child PDF reparented underneath it.
    let db = fixture.open_db().expect("reopen fixture db");
    let col_rows = db
        .query_rows(
            "SELECT collection_key FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(parent_key.clone())],
        )
        .expect("query parent collection");
    assert_eq!(
        col_rows.first().and_then(|r| r.get_str("collection_key")),
        Some(col.key.as_str()),
        "matched parent item must belong to target collection"
    );
    let child_rows = db
        .query_rows(
            "SELECT key, item_type, json_extract(data, '$.filename') AS filename
             FROM items
             WHERE parent_key = ? AND deleted = 0",
            &[SqlValue::Text(parent_key)],
        )
        .expect("query reparented PDF child");
    assert_eq!(child_rows.len(), 1);
    assert_eq!(child_rows[0].get_str("item_type"), Some("attachment"));
    assert_eq!(child_rows[0].get_str("filename"), Some("vaswani2017.pdf"));

    // Verify only the parent item + its PDF child exist (no partial files imported).
    let total_items = db
        .query_rows("SELECT COUNT(*) AS n FROM items WHERE deleted = 0", &[])
        .expect("count items")[0]
        .get_i64("n")
        .unwrap_or(0);
    assert_eq!(total_items, 2, "expected 1 parent item + 1 PDF attachment");

    // Re-draw SettingsView now that Recent Auto-Imports is populated.
    draw_settings(vcx, &settings);

    state.update(vcx, |s, _| s.stop_services());
}
