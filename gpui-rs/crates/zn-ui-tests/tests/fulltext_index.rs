//! Exercise indexing through library actions with isolated, on-disk SQLite libraries.

use std::fs;
use std::sync::Arc;

use gpui::{AppContext as _, Entity, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, TestAppContext, px, size};
use serde_json::json;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, ListOptions, create_item, list_items};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::extract::service::{ExtractOptions, extract_fulltext};
use zn_ui_state::{AppState, MenuAction};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

struct OfflineMetadata;

impl HttpBackend for OfflineMetadata {
    fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
        Err(CoreError::http(503, "offline test"))
    }
}

fn open_state(cx: &mut TestAppContext, fixture: &TempLibraryFixture) -> Entity<AppState> {
    let mut state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    state.metadata_http_hook = Some(Arc::new(OfflineMetadata));
    cx.update(|cx| cx.new(|_| state))
}

fn sample_pdf() -> String {
    let first = "BT /F1 14 Tf 72 720 Td (quokka echolocation) Tj ET";
    let second = "BT /F1 14 Tf 72 720 Td (wombat burrows) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> >> >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R /Resources << /Font << /F1 7 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{first}\nendstream", first.len()),
        format!("<< /Length {} >>\nstream\n{second}\nendstream", second.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    pdf_with_objects(&objects)
}

fn pdf_with_objects(objects: &[String]) -> String {
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{obj}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    pdf.push_str(&format!("xref\n0 {size}\n0000000000 65535 f \n"));
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    pdf
}

/// An ICC profile (RGB to XYZ) whose only tag is an `mAB` table with three sampled curves.
fn icc_profile_with_curve_tables() -> Vec<u8> {
    const TAG_START: u32 = 128 + 4 + 12;
    let mut tag = b"mAB \0\0\0\0\x03\x03\0\0".to_vec();
    // Where the B curves, matrix, M curves, colour table and A curves start; 0 means "none".
    for offset in [32u32, 0, 0, 0, 0] {
        tag.extend(offset.to_be_bytes());
    }
    for _ in 0..3 {
        tag.extend(b"curv\0\0\0\0\0\0\0\x03");
        // Three samples, and padding to a multiple of four bytes.
        for sample in [0u16, 0x4000, 0xFFFF, 0] {
            tag.extend(sample.to_be_bytes());
        }
    }
    let tag_len = tag.len() as u32;

    let mut profile = vec![0u8; 128];
    profile[0..4].copy_from_slice(&(TAG_START + tag_len).to_be_bytes());
    profile[8..12].copy_from_slice(&0x0430_0000u32.to_be_bytes());
    profile[12..24].copy_from_slice(b"mntrRGB XYZ ");
    // Created on 2026-01-01.
    profile[24..30].copy_from_slice(&[0x07, 0xEA, 0, 1, 0, 1]);
    profile[36..40].copy_from_slice(b"acsp");
    profile.extend(1u32.to_be_bytes());
    profile.extend(b"A2B0");
    profile.extend(TAG_START.to_be_bytes());
    profile.extend(tag_len.to_be_bytes());
    profile.extend(tag);
    profile
}

/// One page, filled with a colour of the ICC profile, with a line of text on it.
fn pdf_with_colour_profile(profile: &[u8]) -> String {
    let content = "/CS0 cs 0.2 0.4 0.6 sc 0 0 612 792 re f 0 0 0 sc BT /F1 14 Tf 72 720 Td (numbat stripes) Tj ET";
    let profile: String = profile.iter().map(|byte| format!("{byte:02x}")).collect();
    pdf_with_objects(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ColorSpace << /CS0 [/ICCBased 6 0 R] >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!(
            "<< /N 3 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{profile}>\nendstream",
            profile.len() + 1
        ),
    ])
}

/// The colour in the middle of the first page.
fn page_colour(pdf: String) -> [u8; 3] {
    let pdf = hayro::hayro_syntax::Pdf::new(pdf.into_bytes()).unwrap();
    let pages = hayro::render_pdf(&pdf, 0.1, Default::default(), &Default::default(), None).unwrap();
    let pixels = pages[0].data();
    let middle = pixels[pixels.len() / 2 + usize::from(pages[0].width()) / 2];
    [middle.r, middle.g, middle.b]
}

fn drop_pdf(cx: &mut TestAppContext, state: &Entity<AppState>, fixture: &TempLibraryFixture) {
    let pdf = fixture.dir.join("article.pdf");
    fs::write(&pdf, sample_pdf()).unwrap();
    state.update(cx, |state, cx| state.add_dropped_files(vec![pdf], None, cx));
    cx.run_until_parked();
}

fn everything_count(db: &dyn SqlBackend, query: &str) -> usize {
    list_items(
        db,
        &ListOptions {
            q: Some(query.into()),
            qmode: Some("everything".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .items
    .len()
}

fn fts_count(db: &dyn SqlBackend, query: &str) -> i64 {
    db.query_rows(
        "SELECT count(*) AS matches FROM search WHERE search MATCH ?",
        &[SqlValue::Text(query.into())],
    )
    .unwrap()[0]
        .get_i64("matches")
        .unwrap()
}

#[gpui::test]
fn dropped_pdf_text_is_searchable_in_everything(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("drop-pdf-index").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    let db = fixture.open_db().unwrap();
    assert_eq!(everything_count(&db, "quokka"), 1);
    assert_eq!(everything_count(&db, "wombat"), 1);

    let attachments = db.query_rows("SELECT item_key FROM attachments", &[]).unwrap();
    assert_eq!(attachments.len(), 1);
    let key = attachments[0].get_str("item_key").unwrap();
    state.update(cx, |state, _| {
        state.save_reader_annotations(
            key,
            &[json!({"id": "TESTANN1", "type": "highlight", "comment": "annelid"})],
            &[],
        ).unwrap();
    });
    assert_eq!(everything_count(&db, "annelid"), 1);
    state.update(cx, |state, cx| {
        state.add_tag_to_item(key, "reading", cx);
        state.rename_tag("reading", "reviewed", cx);
    });
    assert_eq!(everything_count(&db, "annelid"), 1);
    state.update(cx, |state, _| {
        state.save_reader_annotations(key, &[], &["TESTANN1".to_owned()]).unwrap();
    });
    assert_eq!(everything_count(&db, "annelid"), 0);
}

/// A background thread has 512 KB of stack on macOS. A debug build needed more for a colour profile
/// with curve tables, and Zinc crashed while it indexed the PDF. A stack overflow ends the whole
/// test program.
#[gpui::test]
fn a_pdf_with_a_colour_profile_is_indexed_on_a_small_stack(cx: &mut TestAppContext) {
    let profile = icc_profile_with_curve_tables();
    assert_ne!(
        page_colour(pdf_with_colour_profile(&profile)),
        page_colour(pdf_with_colour_profile(b"not a profile")),
        "the profile must be used: a rejected one never reaches the curve tables"
    );

    let fixture = TempLibraryFixture::empty("colour-profile-index").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    let pdf = fixture.dir.join("colours.pdf");
    fs::write(&pdf, pdf_with_colour_profile(&profile)).unwrap();
    state.update(cx, |state, cx| state.add_dropped_files(vec![pdf], None, cx));
    cx.run_until_parked();

    let db = fixture.open_db().unwrap();
    let attachments = db.query_rows("SELECT item_key FROM attachments", &[]).unwrap();
    assert_eq!(attachments.len(), 1);
    let key = attachments[0].get_str("item_key").unwrap().to_owned();
    db.execute("DELETE FROM fulltext", &[]).unwrap();
    db.execute("DELETE FROM search", &[]).unwrap();
    assert_eq!(everything_count(&db, "numbat"), 0);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let extracted = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let db = RusqliteBackend::open_existing(&db_path).unwrap();
            extract_fulltext(&db, Some(&db_path), &key, ExtractOptions { force: true }).unwrap()
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(extracted.skipped.is_none());
    assert_eq!(everything_count(&db, "numbat"), 1);
}

#[gpui::test]
fn editing_item_note_and_tags_refreshes_fts(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("edit-fts").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().unwrap();
    let original = json!({"itemType": "journalArticle", "title": "Initial"});
    let item = create_item(&db, original.as_object().unwrap(), None, CreateItemOptions::default())
        .unwrap();
    let key = item.data["key"].as_str().unwrap();
    let state = open_state(cx, &fixture);
    state.update(cx, |state, cx| {
        state.patch_item_field(key, "title", json!("Gonfalon"), cx);
        state.create_child_note(key, cx);
        let note = state.editing_note_key.clone().unwrap();
        state.save_note_html(&note, "<p>cycad restoration</p>".into(), cx).unwrap();
        state.add_tag_to_item(key, "marginalia", cx);
        assert_eq!(fts_count(&db, "title:gonfalon"), 1);
        assert_eq!(fts_count(&db, "notes:cycad"), 1);
        assert_eq!(fts_count(&db, "tags:marginalia"), 1);
        state.set_items_deleted(&[note], true, cx);
        state.remove_tag_from_item(key, "marginalia", cx);
        state.patch_item_field(key, "title", json!("Pennant"), cx);
    });
    assert_eq!(fts_count(&db, "notes:cycad"), 0);
    assert_eq!(fts_count(&db, "tags:marginalia"), 0);
    assert_eq!(fts_count(&db, "title:gonfalon"), 0);
    assert_eq!(fts_count(&db, "title:pennant"), 1);
}

#[gpui::test]
fn rebuild_repopulates_and_applies_both_limits(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("rebuild-fts").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    let db = fixture.open_db().unwrap();
    db.execute("DELETE FROM search", &[]).unwrap();
    db.execute("DELETE FROM fulltext", &[]).unwrap();
    assert_eq!(everything_count(&db, "quokka"), 0);
    state.update(cx, |state, cx| {
        state.set_fulltext_index_limits(1, 6, cx);
        state.run_menu_action(MenuAction::RebuildSearchIndex, cx);
    });
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "quokka"), 1);
    assert_eq!(everything_count(&db, "echolocation"), 0);
    assert_eq!(everything_count(&db, "wombat"), 0);

    state.update(cx, |state, cx| {
        state.set_fulltext_index_limits(1, 500_000, cx);
        state.run_menu_action(MenuAction::RebuildSearchIndex, cx);
    });
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "echolocation"), 1);
    assert_eq!(everything_count(&db, "wombat"), 0);
}

#[gpui::test]
fn indexing_missing_files_leaves_existing_text(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("missing-fts").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    let db = fixture.open_db().unwrap();
    state.update(cx, |state, cx| {
        state.set_fulltext_index_limits(1, 6, cx);
        state.run_menu_action(MenuAction::IndexMissingFiles, cx);
    });
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "wombat"), 1);
    db.execute("DELETE FROM search", &[]).unwrap();
    db.execute("DELETE FROM fulltext", &[]).unwrap();
    state.update(cx, |state, cx| state.run_menu_action(MenuAction::IndexMissingFiles, cx));
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "quokka"), 1);
    assert_eq!(everything_count(&db, "wombat"), 0);
}

#[gpui::test]
fn stopping_the_index_keeps_the_text_of_the_files_not_read(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("stop-fts").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    let db = fixture.open_db().unwrap();
    state.update(cx, |state, cx| {
        state.set_fulltext_index_limits(1, 6, cx);
        state.run_menu_action(MenuAction::RebuildSearchIndex, cx);
        state.stop_search_index(cx);
    });
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "wombat"), 1, "the file was not read again");
    state.update(cx, |state, cx| {
        assert_eq!(state.fulltext_index_percent(), None);
        assert_eq!(state.toasts.last().unwrap().title, "Indexing stopped");
        state.run_menu_action(MenuAction::RebuildSearchIndex, cx);
    });
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "wombat"), 0, "it can be started again");
}

#[gpui::test]
fn the_settings_show_the_state_of_the_index_and_stop_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("index-settings").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    state.update(cx, |state, cx| {
        cx.set_global(state.build_theme_tokens());
        state.open_settings(Some("files"), cx);
        state.settings_query = "index maintenance".into();
    });
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| zn_ui_settings::SettingsView::new(st, cx));
    cx.simulate_resize(size(px(900.), px(600.)));
    cx.run_until_parked();
    let buttons = ["index-missing", "rebuild-search"];
    let before = buttons.map(|name| cx.debug_bounds(name).expect("the button"));
    assert!(cx.debug_bounds("stop-search-index").is_none());

    // Drawn while the index runs: run_until_parked would finish it.
    let draw = |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    state.update(cx, |state, cx| state.run_menu_action(MenuAction::RebuildSearchIndex, cx));
    draw(cx);
    assert_eq!(buttons.map(|name| cx.debug_bounds(name).expect("the button")), before, "the buttons stay in their place");
    let stop = cx.debug_bounds("stop-search-index").expect("the button to stop");
    assert!(stop.right() < before[0].left());
    let (position, button) = (stop.center(), MouseButton::Left);
    cx.update(|window, cx| {
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { position, button, click_count: 1, ..Default::default() }), cx);
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { position, button, click_count: 1, ..Default::default() }), cx);
    });
    cx.run_until_parked();
    assert_eq!(state.read_with(cx, |state, _| state.toasts.last().unwrap().title.clone()), "Indexing stopped");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("stop-search-index").is_none());
}

#[gpui::test]
fn files_are_read_again_after_a_restore_without_cache_data(cx: &mut TestAppContext) {
    use zn_db::library_copies::{ask_restore, copy_before_sync, set_sync_copies_exclude_cache_data};

    let fixture = TempLibraryFixture::empty("restore-fts").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let library = fixture.db_path_str().unwrap().to_owned();
    let state = open_state(cx, &fixture);
    drop_pdf(cx, &state, &fixture);
    let copy = {
        let db = fixture.open_db().unwrap();
        assert_eq!(everything_count(&db, "wombat"), 1);
        set_sync_copies_exclude_cache_data(&db, true).unwrap();
        let copy = copy_before_sync(&db, &library, || {}).unwrap().unwrap();
        db.execute("DELETE FROM items", &[]).unwrap();
        copy
    };
    cx.update(|_| drop(state));
    cx.run_until_parked();
    ask_restore(&library, &copy).unwrap();

    let restored = open_state(cx, &fixture);
    let db = fixture.open_db().unwrap();
    assert_eq!(everything_count(&db, "wombat"), 0);
    restored.update(cx, |state, cx| state.read_files_after_restore(cx));
    cx.run_until_parked();
    assert_eq!(everything_count(&db, "wombat"), 1);
    // Done once: a text that goes missing later is not looked for at every start.
    db.execute("DELETE FROM fulltext", &[]).unwrap();
    restored.update(cx, |state, cx| state.read_files_after_restore(cx));
    cx.run_until_parked();
    assert!(db.query_rows("SELECT 1 FROM fulltext", &[]).unwrap().is_empty());
}
