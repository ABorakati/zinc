//! Exercise indexing through library actions with isolated, on-disk SQLite libraries.

use std::fs;
use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use serde_json::json;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, ListOptions, create_item, list_items};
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
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{obj}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 8\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    pdf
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
