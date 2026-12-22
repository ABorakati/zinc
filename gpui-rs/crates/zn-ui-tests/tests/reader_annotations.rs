//! Reader annotations are stored in the library: an annotation made in the PDF reader is still
//! there when the reader is reopened, edits and deletes persist, annotations written by Zotero
//! appear (and keep their extra fields when edited here), and a read-only group library is never
//! changed. Annotations inside the PDF file stay there until the user changes one, and undo and
//! redo show in the open reader.
//!
//! Every test opens a real `ReaderView` on a temporary library, drives it through the same
//! create / edit / delete paths the reader's buttons use, then opens a second reader (with a new
//! `AppState` on the same library file) to see what a user sees after closing and reopening it.

use std::time::Duration;

use gpui::{Entity, TestAppContext};
use serde_json::{json, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::annotations::{get_annotations, upsert_annotations};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_pdf_annot::{AnnotationPosition, PdfAnnotation};
use zn_ui_reader::{PdfDocumentData, ReaderAnnotation, ReaderView};
use zn_ui_state::AppState;
use zn_test_fixtures::{find_repo_demo_pdf, seed_keys, EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::ZnTestHarness;

const GROUP_ATTACHMENT: &str = "GRPATT01";
const GROUP_ANNOTATION: &str = "GRPANN01";

/// A reader on one attachment. Dropping it closes the reader.
struct OpenReader {
    reader: Entity<ReaderView>,
    _harness: ZnTestHarness,
}

fn demo_pdf() -> String {
    find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned()
}

/// Let the reader's background work and any delayed save run.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..12 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(500));
    }
    cx.run_until_parked();
}

/// Open the attachment in a reader backed by a fresh `AppState` on the fixture's library file,
/// and wait until the PDF and its stored annotations are loaded.
fn open_reader(cx: &mut TestAppContext, fixture: &TempLibraryFixture, att_key: &str) -> OpenReader {
    open_reader_on(cx, fixture, att_key, demo_pdf())
}

/// [`open_reader`] on the PDF file at `pdf`.
fn open_reader_on(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
    att_key: &str,
    pdf: String,
) -> OpenReader {
    cx.executor().allow_parking();
    let harness = cx
        .update(|cx| ZnTestHarness::from_fixture(fixture, cx))
        .expect("harness opens the temp library");
    let reader = cx.update(|cx| harness.mount_reader(att_key, "Full Text PDF", Some(pdf), cx));
    for _ in 0..50 {
        cx.run_until_parked();
        if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        cx.read(|cx| reader.read(cx).is_ready_for_test()),
        "the PDF should finish loading"
    );
    settle(cx);
    OpenReader {
        reader,
        _harness: harness,
    }
}

fn shown(cx: &mut TestAppContext, open: &OpenReader) -> Vec<ReaderAnnotation> {
    cx.read(|cx| open.reader.read(cx).annotations_for_test())
}

fn shown_by_id(cx: &mut TestAppContext, open: &OpenReader, id: &str) -> Option<ReaderAnnotation> {
    shown(cx, open).into_iter().find(|a| a.id == id)
}

fn add_annotation(
    cx: &mut TestAppContext,
    open: &OpenReader,
    page_index: usize,
    text: &str,
    comment: &str,
) -> String {
    let id = open.reader.update(cx, |v, cx| {
        v.add_annotation_for_test(page_index, text, comment, cx)
    });
    settle(cx);
    id
}

fn set_comment(cx: &mut TestAppContext, open: &OpenReader, id: &str, comment: &str) {
    open.reader.update(cx, |v, cx| {
        v.set_annotation_comment_for_test(id, comment, cx)
    });
    settle(cx);
}

fn delete_annotation(cx: &mut TestAppContext, open: &OpenReader, id: &str) {
    open.reader
        .update(cx, |v, cx| v.delete_annotation_for_test(id, cx));
    settle(cx);
}

/// What the library file holds for one attachment, read through a separate connection.
fn stored(fixture: &TempLibraryFixture, att_key: &str) -> Vec<Value> {
    let db = fixture.open_db().expect("open fixture");
    get_annotations(&db, att_key).expect("read stored annotations")
}

fn stored_by_id(fixture: &TempLibraryFixture, att_key: &str, id: &str) -> Option<Value> {
    stored(fixture, att_key)
        .into_iter()
        .find(|a| a["id"].as_str() == Some(id))
}

fn exec(db: &dyn SqlBackend, sql: &str, params: &[SqlValue]) {
    db.execute(sql, params).expect("execute SQL");
}

/// The sample document's pages without any annotation.
fn plain_pdf_bytes() -> Vec<u8> {
    PdfDocumentData::load(None, "Annotated elsewhere")
        .bytes
        .to_vec()
}

/// Write a PDF into the fixture that carries one highlight named `id` (none when empty, as many
/// PDF tools write them) and return its path.
fn annotated_pdf(fixture: &TempLibraryFixture, id: &str) -> String {
    let highlight = PdfAnnotation {
        id: id.to_owned(),
        annotation_type: "highlight".to_owned(),
        text: None,
        comment: "already in the file".to_owned(),
        color: "#ffd400".to_owned(),
        page_label: None,
        sort_index: None,
        position: AnnotationPosition {
            page_index: 0,
            rects: Some(vec![[72.0, 600.0, 300.0, 614.0]]),
            paths: None,
            width: None,
            rotation: None,
            font_size: None,
        },
        author_name: String::new(),
        date_modified: String::new(),
        tags: Vec::new(),
        transferable: None,
    };
    let bytes = zn_pdf_annot::write_pdf_annotations(&plain_pdf_bytes(), &[highlight])
        .expect("annotate the test PDF");
    let path = fixture.dir.join("annotated.pdf");
    std::fs::write(&path, bytes).expect("write the test PDF");
    path.to_string_lossy().into_owned()
}

/// Add an attachment of the personal library for the PDF at `path`.
fn add_pdf_attachment(fixture: &TempLibraryFixture, key: &str, path: &str) {
    let db = fixture.open_db().expect("open fixture");
    exec(
        &db,
        "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
         VALUES(?, 'attachment', 'paper.pdf', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1)",
        &[SqlValue::Text(key.to_owned())],
    );
    exec(
        &db,
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(path.to_owned()),
        ],
    );
}

#[gpui::test]
fn a_new_highlight_is_saved_in_each_of_two_papers_with_an_unnamed_annotation(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-two-papers").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf = annotated_pdf(&fixture, "");

    for att in ["PAPER001", "PAPER002"] {
        add_pdf_attachment(&fixture, att, &pdf);
        let open = open_reader_on(cx, &fixture, att, pdf.clone());
        assert_eq!(shown(cx, &open).len(), 1, "the file's annotation is shown");

        let id = add_annotation(cx, &open, 0, "new highlight", "");

        let rows = stored(&fixture, att);
        assert_eq!(rows.len(), 1, "only the new highlight: {rows:?}");
        assert_eq!(rows[0]["id"], id.as_str());
    }
}

#[gpui::test]
fn a_deleted_annotation_of_the_file_stays_away_until_the_file_drops_it(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-hidden").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = "PAPER001";
    let pdf = annotated_pdf(&fixture, "FILE0001");
    add_pdf_attachment(&fixture, att, &pdf);
    let file_before = std::fs::read(&pdf).expect("read the PDF");

    {
        let first = open_reader_on(cx, &fixture, att, pdf.clone());
        assert!(shown_by_id(cx, &first, "FILE0001").is_some());
        delete_annotation(cx, &first, "FILE0001");
    }
    assert!(stored(&fixture, att).is_empty());
    assert_eq!(
        std::fs::read(&pdf).expect("read the PDF"),
        file_before,
        "the file is only written when the user asks"
    );

    {
        let second = open_reader_on(cx, &fixture, att, pdf.clone());
        assert!(shown(cx, &second).is_empty(), "it does not come back");
    }

    // Another program removes it from the file: there is nothing left to remember.
    std::fs::write(&pdf, plain_pdf_bytes()).expect("rewrite the PDF");
    let third = open_reader_on(cx, &fixture, att, pdf.clone());
    assert!(shown(cx, &third).is_empty());
    let state = third._harness.state.clone();
    let hidden = cx.read(|cx| state.read(cx).hidden_reader_annotations(att));
    assert!(hidden.is_empty(), "{hidden:?}");
}

#[gpui::test]
fn quick_edits_are_written_at_once_and_indexed_once(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-index").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;
    let open = open_reader(cx, &fixture, att);
    let found = |word: &str| {
        let db = fixture.open_db().expect("open fixture");
        db.query_rows(
            "SELECT count(*) AS matches FROM search WHERE search MATCH ?",
            &[SqlValue::Text(word.to_owned())],
        )
        .expect("search")[0]
            .get_i64("matches")
            .expect("count")
    };
    let runs = cx.read(AppState::annotation_index_runs_for_test);

    let id = open.reader.update(cx, |v, cx| {
        v.add_annotation_for_test(0, "passage", "draft", cx)
    });
    for edit in 1..=10 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        let comment = format!("axolotl{edit}");
        open.reader.update(cx, |v, cx| {
            v.set_annotation_comment_for_test(&id, &comment, cx)
        });
    }
    let row = stored_by_id(&fixture, att, &id).expect("written at once");
    assert_eq!(row["comment"], "axolotl10");
    assert_eq!(found("axolotl10"), 0, "search waits for the edits to pause");

    settle(cx);
    assert_eq!(cx.read(AppState::annotation_index_runs_for_test) - runs, 1);
    assert_eq!(found("axolotl10"), 1);
}

#[gpui::test]
fn undo_and_redo_change_what_the_open_reader_shows(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-undo").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;
    let open = open_reader(cx, &fixture, att);
    let id = add_annotation(cx, &open, 0, "passage", "first");
    set_comment(cx, &open, &id, "second");
    let state = open._harness.state.clone();

    let step = |cx: &mut TestAppContext, redo: bool| {
        let done = state.update(cx, |s, cx| if redo { s.redo(cx) } else { s.undo(cx) });
        assert!(done, "there is a step to take");
        settle(cx);
        let live = shown_by_id(cx, &open, &id).map(|a| a.comment);
        let saved = stored_by_id(&fixture, att, &id)
            .map(|row| row["comment"].as_str().unwrap_or_default().to_owned());
        assert_eq!(live, saved, "the reader shows what the library holds");
        live
    };

    assert_eq!(step(cx, false).as_deref(), Some("first"));
    assert_eq!(step(cx, true).as_deref(), Some("second"));
    assert_eq!(step(cx, false).as_deref(), Some("first"));
    assert_eq!(step(cx, false), None, "undoing the creation removes it");
    assert_eq!(step(cx, true).as_deref(), Some("first"));
}

/// An annotation as Zotero writes it: PDF-point rectangles with the origin at the bottom left,
/// tag objects, a page label, a sort index, and fields this app does not use.
fn zotero_highlight(id: &str) -> Value {
    json!({
        "id": id,
        "type": "highlight",
        "color": "#ff6666",
        "text": "Pooled sensitivity reached 0.93",
        "comment": "Check against table 2",
        "pageLabel": "1",
        "sortIndex": "00000|000412|00172",
        "position": { "pageIndex": 0, "rects": [[72.0, 600.0, 300.0, 614.0]] },
        "tags": [{ "name": "methods" }, { "name": "to-cite" }],
        "authorName": "Dr Zotero",
        "dateCreated": "2026-03-01T09:00:00Z",
        "dateModified": "2026-03-01T09:30:00Z"
    })
}

fn zotero_underline(id: &str) -> Value {
    json!({
        "id": id,
        "type": "underline",
        "color": "#2ea8e5",
        "text": "site-level calibration",
        "comment": "",
        "pageLabel": "2",
        "sortIndex": "00001|000090|00300",
        "position": { "pageIndex": 1, "rects": [[100.0, 480.0, 260.0, 494.0]] },
        "tags": [],
        "authorName": "Dr Zotero",
        "dateCreated": "2026-03-02T10:00:00Z",
        "dateModified": "2026-03-02T10:00:00Z"
    })
}

#[gpui::test]
fn annotation_created_in_the_reader_is_there_after_reopening(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-create").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;

    let id = {
        let first = open_reader(cx, &fixture, att);
        let id = add_annotation(
            cx,
            &first,
            0,
            "Prospective multi-centre calibration",
            "first comment",
        );
        assert!(!id.is_empty(), "the new annotation gets an id");

        let live = shown_by_id(cx, &first, &id).expect("the new annotation shows in the reader");
        assert_eq!(live.comment, "first comment");
        assert_eq!(live.page_index, 0);
        id
    };

    // The library file holds it, in Zotero's annotation format.
    let row = stored_by_id(&fixture, att, &id).expect("annotation saved to the library");
    assert_eq!(row["comment"], "first comment");
    assert_eq!(row["text"], "Prospective multi-centre calibration");
    assert_eq!(row["position"]["pageIndex"], 0);
    assert!(
        row["sortIndex"].as_str().is_some_and(|s| !s.is_empty()),
        "a sort index is stored: {row}"
    );

    // Closing and reopening the reader shows it again.
    let second = open_reader(cx, &fixture, att);
    let again = shown_by_id(cx, &second, &id).expect("annotation is shown after reopening");
    assert_eq!(again.comment, "first comment");
    assert_eq!(
        again.text.as_deref(),
        Some("Prospective multi-centre calibration")
    );
    assert_eq!(again.page_index, 0);
    assert!(
        shown(cx, &second).iter().filter(|a| a.id == id).count() == 1,
        "the annotation is not duplicated by reopening"
    );
}

#[gpui::test]
fn highlight_created_in_reading_view_persists_across_reopen(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-reading-view").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;

    let (id, phrase) = {
        let first = open_reader(cx, &fixture, att);
        first
            .reader
            .update(cx, |v, cx| v.set_reading_view(true, cx));
        settle(cx);

        // Select a phrase of the paper's text and save it through the selection bar's own path.
        let (page, phrase) = first
            .reader
            .update(cx, |v, _| v.reading_sample_phrase_for_test())
            .expect("the paper has a paragraph of selectable text");
        let selected = first.reader.update(cx, |v, cx| {
            v.select_reading_text_for_test(page, &phrase, cx)
        });
        assert!(selected, "dragging over Reading View text selects it");
        let saved = first.reader.update(cx, |v, cx| {
            v.commit_selection_for_test(1, "made in reading view", cx)
        });
        assert!(saved, "the bar saves the selection as an annotation");
        settle(cx);

        let live = shown(cx, &first)
            .into_iter()
            .find(|a| a.text.as_deref() == Some(phrase.as_str()))
            .expect("the new highlight shows in the reader");
        assert_eq!(live.comment, "made in reading view");
        assert_eq!(live.annotation_type, "highlight");
        assert!(!live.rects.is_empty(), "the highlight has PDF rectangles");
        (live.id, phrase)
    };

    // The library file holds it in Zotero's format: its text, its comment, and its rectangles.
    let row = stored_by_id(&fixture, att, &id).expect("highlight saved to the library");
    assert_eq!(row["type"], "highlight");
    assert_eq!(row["text"], phrase.as_str());
    assert_eq!(row["comment"], "made in reading view");
    let rects = row["position"]["rects"]
        .as_array()
        .expect("stored position has rectangles");
    assert!(!rects.is_empty(), "stored highlight has rectangles: {row}");
    for rect in rects {
        let sides: Vec<f64> = rect
            .as_array()
            .expect("a rectangle is four numbers")
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        assert_eq!(sides.len(), 4, "rectangle {rect}");
        assert!(
            sides[2] > sides[0] && sides[3] > sides[1],
            "rectangle has area: {rect}"
        );
    }

    // A fresh reader on the same library shows it again, once.
    let second = open_reader(cx, &fixture, att);
    let again = shown_by_id(cx, &second, &id).expect("highlight is shown after reopening");
    assert_eq!(again.text.as_deref(), Some(phrase.as_str()));
    assert_eq!(again.comment, "made in reading view");
    assert!(!again.rects.is_empty());
    assert_eq!(shown(cx, &second).iter().filter(|a| a.id == id).count(), 1);
}

#[gpui::test]
fn edit_and_delete_in_the_reader_persist_across_reopening(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-edit-delete").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;

    let (keep, drop_id, sort_index_before) = {
        let first = open_reader(cx, &fixture, att);
        let keep = add_annotation(cx, &first, 0, "alpha passage", "alpha comment");
        let drop_id = add_annotation(cx, &first, 1, "beta passage", "beta comment");
        assert_ne!(keep, drop_id, "each annotation gets its own id");
        let sort_index =
            stored_by_id(&fixture, att, &keep).expect("alpha saved")["sortIndex"].clone();
        assert!(
            stored_by_id(&fixture, att, &drop_id).is_some(),
            "beta saved"
        );
        (keep, drop_id, sort_index)
    };

    // In a reopened reader: edit one annotation that came from the library, delete the other.
    {
        let second = open_reader(cx, &fixture, att);
        assert!(shown_by_id(cx, &second, &keep).is_some());
        assert!(shown_by_id(cx, &second, &drop_id).is_some());

        set_comment(cx, &second, &keep, "alpha comment, edited");
        delete_annotation(cx, &second, &drop_id);

        let live = shown_by_id(cx, &second, &keep).expect("edited annotation still shows");
        assert_eq!(live.comment, "alpha comment, edited");
        assert!(
            shown_by_id(cx, &second, &drop_id).is_none(),
            "the deleted annotation disappears from the reader"
        );
    }

    // The library file reflects both changes, and the edit kept the original sort index.
    let edited =
        stored_by_id(&fixture, att, &keep).expect("edited annotation stays in the library");
    assert_eq!(edited["comment"], "alpha comment, edited");
    assert_eq!(edited["text"], "alpha passage");
    assert_eq!(edited["sortIndex"], sort_index_before);
    assert!(
        stored_by_id(&fixture, att, &drop_id).is_none(),
        "the deleted annotation is removed from the library"
    );

    // A third reader shows the final state.
    let third = open_reader(cx, &fixture, att);
    let kept = shown_by_id(cx, &third, &keep).expect("edited annotation is shown after reopening");
    assert_eq!(kept.comment, "alpha comment, edited");
    assert_eq!(kept.text.as_deref(), Some("alpha passage"));
    assert!(
        shown_by_id(cx, &third, &drop_id).is_none(),
        "the deleted annotation stays deleted after reopening"
    );
}

#[gpui::test]
fn annotations_written_by_zotero_appear_and_keep_their_fields_when_edited(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-zotero").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let att = seed_keys::ATT_LANCET_PDF;

    {
        let db = fixture.open_db().expect("open fixture");
        upsert_annotations(
            &db,
            att,
            &[zotero_highlight("ZOTHL001"), zotero_underline("ZOTUL002")],
        )
        .expect("store annotations as Zotero wrote them");
    }

    let open = open_reader(cx, &fixture, att);

    let highlight = shown_by_id(cx, &open, "ZOTHL001").expect("Zotero highlight appears");
    assert_eq!(highlight.annotation_type, "highlight");
    assert_eq!(highlight.color, "#ff6666");
    assert_eq!(highlight.comment, "Check against table 2");
    assert_eq!(
        highlight.text.as_deref(),
        Some("Pooled sensitivity reached 0.93")
    );
    assert_eq!(highlight.page_index, 0);
    assert_eq!(highlight.author_name, "Dr Zotero");
    assert_eq!(
        highlight.tags,
        vec!["methods".to_owned(), "to-cite".to_owned()]
    );
    assert_eq!(highlight.rects.len(), 1, "one highlighted line");
    let rect = highlight.rects[0];
    assert!(
        (0.0..=1.0).contains(&rect.x)
            && (0.0..=1.0).contains(&rect.y)
            && rect.w > 0.0
            && rect.h > 0.0,
        "the rectangle is placed on the page: {rect:?}"
    );

    let underline = shown_by_id(cx, &open, "ZOTUL002").expect("Zotero underline appears");
    assert_eq!(underline.annotation_type, "underline");
    assert_eq!(underline.color, "#2ea8e5");
    assert_eq!(underline.page_index, 1);
    assert!(underline.comment.is_empty());

    // Editing a Zotero annotation here changes the comment and keeps what Zotero stored.
    set_comment(cx, &open, "ZOTHL001", "Checked against table 2");
    let row = stored_by_id(&fixture, att, "ZOTHL001").expect("Zotero annotation still stored");
    assert_eq!(row["comment"], "Checked against table 2");
    assert_eq!(row["sortIndex"], "00000|000412|00172");
    assert_eq!(row["pageLabel"], "1");
    assert_eq!(row["dateCreated"], "2026-03-01T09:00:00Z");
    assert_eq!(row["authorName"], "Dr Zotero");
    assert_eq!(row["color"], "#ff6666");
    assert_eq!(row["text"], "Pooled sensitivity reached 0.93");
    let tags: Vec<&str> = row["tags"]
        .as_array()
        .expect("tags stay a list")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tags, ["methods", "to-cite"]);

    // The other Zotero annotation was not touched.
    let other = stored_by_id(&fixture, att, "ZOTUL002").expect("second annotation still stored");
    assert_eq!(other["dateModified"], "2026-03-02T10:00:00Z");
    assert_eq!(other["comment"], "");
}

#[gpui::test]
fn read_only_group_library_annotations_cannot_be_changed(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("reader-annotations-readonly").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    // A PDF attachment in a group library. The group allowed edits when the annotation was
    // saved and then became read-only.
    {
        let db = fixture.open_db().expect("open fixture");
        let group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 77,
                name: "Lab group".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .expect("add group library");
        let data = json!({
            "key": GROUP_ATTACHMENT,
            "itemType": "attachment",
            "linkMode": "imported_file",
            "title": "Group paper.pdf"
        });
        exec(
            &db,
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES(?, 'attachment', 'Group paper.pdf', ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z', ?)",
            &[
                SqlValue::Text(GROUP_ATTACHMENT.to_owned()),
                SqlValue::Text(data.to_string()),
                SqlValue::Integer(group.id),
            ],
        );
        exec(
            &db,
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', 'application/pdf', ?)",
            &[
                SqlValue::Text(GROUP_ATTACHMENT.to_owned()),
                SqlValue::Text(demo_pdf()),
            ],
        );
        upsert_annotations(
            &db,
            GROUP_ATTACHMENT,
            &[json!({
                "id": GROUP_ANNOTATION,
                "type": "highlight",
                "color": "#ffd400",
                "text": "shared finding",
                "comment": "group comment",
                "sortIndex": "00000|000010|00100",
                "position": { "pageIndex": 0, "rects": [[72.0, 500.0, 220.0, 514.0]] },
                "tags": [],
                "authorName": "Group member",
                "dateModified": "2026-01-01T00:00:00Z"
            })],
        )
        .expect("store the group annotation while the group is editable");
        upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 77,
                name: "Lab group".into(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .expect("make the group read-only");
    }

    let first = open_reader(cx, &fixture, GROUP_ATTACHMENT);
    let group_ann =
        shown_by_id(cx, &first, GROUP_ANNOTATION).expect("the group annotation is shown");
    assert_eq!(group_ann.comment, "group comment");

    // The storage layer refuses every kind of change.
    let state = first._harness.state.clone();
    let refused = state.update(cx, |s, _| {
        (
            s.save_reader_annotations(
                GROUP_ATTACHMENT,
                &[json!({
                    "id": "NEWANN01",
                    "type": "highlight",
                    "color": "#ffd400",
                    "sortIndex": "00000|000020|00200",
                    "position": { "pageIndex": 0 },
                    "dateModified": "2026-01-02T00:00:00Z"
                })],
                &[],
            ),
            s.save_reader_annotations(
                GROUP_ATTACHMENT,
                &[json!({
                    "id": GROUP_ANNOTATION,
                    "type": "highlight",
                    "comment": "overwritten",
                    "sortIndex": "00000|000010|00100",
                    "position": { "pageIndex": 0 },
                    "dateModified": "2026-01-02T00:00:00Z"
                })],
                &[],
            ),
            s.save_reader_annotations(GROUP_ATTACHMENT, &[], &[GROUP_ANNOTATION.to_owned()]),
        )
    });
    assert!(
        refused.0.is_err(),
        "adding to a read-only library is refused"
    );
    assert!(
        refused.1.is_err(),
        "editing in a read-only library is refused"
    );
    assert!(
        refused.2.is_err(),
        "deleting in a read-only library is refused"
    );

    // The group's library decides, not the one on screen; so does a library that takes no
    // changes at all.
    state.update(cx, |s, cx| {
        assert!(s.reader_annotations_lock(GROUP_ATTACHMENT).is_some());
        assert!(s
            .create_reader_annotation_note(GROUP_ATTACHMENT, "<p>note</p>", cx)
            .is_err());
        let own = seed_keys::ATT_LANCET_PDF;
        assert!(s.reader_annotations_lock(own).is_none());
        s.library_read_only = true;
        assert!(s.reader_annotations_lock(own).is_some());
        assert!(s
            .save_reader_annotations(own, &[zotero_highlight("LOCKED01")], &[])
            .is_err());
        s.library_read_only = false;
    });

    // The reader's own create, edit and delete actions change neither the library nor what
    // it shows.
    add_annotation(cx, &first, 0, "should not be saved", "new comment");
    set_comment(cx, &first, GROUP_ANNOTATION, "edited by mistake");
    delete_annotation(cx, &first, GROUP_ANNOTATION);
    let live = shown(cx, &first);
    assert!(!live.iter().any(|a| a.comment == "new comment"));
    assert_eq!(
        shown_by_id(cx, &first, GROUP_ANNOTATION).map(|a| a.comment),
        Some("group comment".to_owned())
    );

    let rows = stored(&fixture, GROUP_ATTACHMENT);
    assert_eq!(
        rows.len(),
        1,
        "no annotation was added or removed: {rows:?}"
    );
    assert_eq!(rows[0]["id"], GROUP_ANNOTATION);
    assert_eq!(rows[0]["comment"], "group comment");
    assert_eq!(rows[0]["dateModified"], "2026-01-01T00:00:00Z");

    // Reopening shows the library's annotation as it was.
    let second = open_reader(cx, &fixture, GROUP_ATTACHMENT);
    let after = shown(cx, &second);
    let reopened = after
        .iter()
        .find(|a| a.id == GROUP_ANNOTATION)
        .expect("the group annotation is still shown after reopening");
    assert_eq!(reopened.comment, "group comment");
    assert!(
        !after
            .iter()
            .any(|a| a.comment == "new comment" || a.comment == "edited by mistake"),
        "no refused change comes back after reopening"
    );
}
