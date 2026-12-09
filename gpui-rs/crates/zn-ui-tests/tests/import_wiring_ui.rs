//! Headless GPUI UI harness tests for the expanded Import Dialog, full text
//! import wiring (`zn_ops::import_text_into_library`), and Mendeley Desktop
//! SQLite import wiring (`zn_sync::import::mendeley::import_mendeley`).
//!
//! All tests use isolated throwaway temp libraries (`TempLibraryFixture`) and
//! `EnvIsolationGuard` so `data/library.sqlite` and real user prefs are never touched.

use std::fs;

use gpui::{
    AppContext as _, ClipboardItem, Entity, IntoElement, Modifiers, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::Value;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_ui_chrome::OverlayHostView;
use zn_ui_state::{ActiveDialog, AppState, MenuAction};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::bind_text_input_keys;

#[cfg(target_os = "macos")]
const PASTE_KEY: &str = "cmd-v";
#[cfg(not(target_os = "macos"))]
const PASTE_KEY: &str = "ctrl-v";

fn open_seeded_state(
    cx: &mut TestAppContext,
    label: &str,
) -> (Entity<AppState>, TempLibraryFixture, EnvIsolationGuard) {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    (state, fixture, env)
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
fn import_dialog_shows_all_ten_format_pills_and_preserves_notes_collections_and_dedup(
    cx: &mut TestAppContext,
) {
    let (state, fixture, _env) = open_seeded_state(cx, "import-dialog-pills-rdf");
    let initial_items = state.read_with(cx, |s, _| s.items.len());

    let rdf_path = fixture.dir.join("refs.rdf");
    let rdf_content = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF
 xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
 xmlns:z="http://www.zotero.org/namespaces/export#"
 xmlns:dc="http://purl.org/dc/elements/1.1/"
 xmlns:dcterms="http://purl.org/dc/terms/"
 xmlns:bib="http://purl.org/net/biblio#">
  <bib:Article rdf:about="#item_1">
    <z:itemType>journalArticle</z:itemType>
    <dc:title>Headless UI RDF Import Study</dc:title>
    <dc:identifier>DOI 10.1000/ui.import.rdf.1</dc:identifier>
    <dc:date>2025</dc:date>
    <dcterms:isReferencedBy rdf:resource="#note_1"/>
  </bib:Article>
  <bib:Memo rdf:about="#note_1">
    <rdf:value>&lt;p&gt;Preserved child note via Import dialog&lt;/p&gt;</rdf:value>
  </bib:Memo>
  <z:Collection rdf:about="#col_root">
    <dc:title>UI Root Collection</dc:title>
    <dcterms:hasPart rdf:resource="#col_sub"/>
  </z:Collection>
  <z:Collection rdf:about="#col_sub">
    <dc:title>UI Nested Collection</dc:title>
    <dcterms:hasPart rdf:resource="#item_1"/>
  </z:Collection>
</rdf:RDF>"##;
    fs::write(&rdf_path, rdf_content).expect("write RDF fixture");

    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));

    state.update(vcx, |s, cx| {
        s.run_menu_action(MenuAction::OpenImportDialog, cx)
    });
    draw_view(vcx, &overlay, 1024., 760.);

    assert!(vcx.read(|cx| matches!(
        state.read(cx).open_dialog,
        Some(ActiveDialog::ImportFile)
    )));
    assert!(vcx.debug_bounds("import-file-dialog").is_some());
    assert!(vcx.debug_bounds("import-format-pills").is_some());
    assert!(vcx.debug_bounds("import-path-input").is_some());
    assert!(vcx.debug_bounds("import-dialog-submit").is_some());

    for sel in [
        "import-format-pill-auto",
        "import-format-pill-bibtex",
        "import-format-pill-ris",
        "import-format-pill-csljson",
        "import-format-pill-endnote-xml",
        "import-format-pill-rdf",
        "import-format-pill-pubmed-nbib",
        "import-format-pill-mods",
        "import-format-pill-sqlite",
        "import-format-pill-mendeley",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "missing import format pill `{sel}`"
        );
    }

    // Paste path into the auto-focused source path input, select Zotero RDF pill, and submit.
    let path_str = rdf_path.to_string_lossy().into_owned();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str.clone())));
    vcx.simulate_keystrokes(PASTE_KEY);
    draw_view(vcx, &overlay, 1024., 760.);

    click_selector(vcx, &overlay, "import-format-pill-rdf", 1024., 760.);
    click_selector(vcx, &overlay, "import-dialog-submit", 1024., 760.);

    let imported_key = vcx.read(|cx| {
        let s = state.read(cx);
        assert!(s.open_dialog.is_none(), "import dialog should close on submit");
        assert_eq!(s.items.len(), initial_items + 1);
        assert!(
            s.collections.iter().any(|c| c.name == "UI Root Collection"),
            "missing root collection from RDF"
        );
        assert!(
            s.collections.iter().any(|c| c.name == "UI Nested Collection"),
            "missing nested collection from RDF"
        );
        s.items
            .iter()
            .find(|i| i.title == "Headless UI RDF Import Study")
            .expect("imported item present in AppState")
            .key
            .clone()
    });

    // Verify child note persisted in SQLite.
    let ro = RusqliteBackend::open_readonly(fixture.db_path_str().unwrap()).expect("open readonly");
    let notes = ro
        .query_rows(
            "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
            &[SqlValue::Text(imported_key)],
        )
        .expect("query child notes");
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0]
            .get_str("data")
            .unwrap_or_default()
            .contains("Preserved child note via Import dialog")
    );

    // Re-importing the exact same file skips the duplicate DOI cleanly.
    state.update(vcx, |s, cx| s.import_from_path(&path_str, "auto", cx));
    vcx.run_until_parked();
    vcx.read(|cx| {
        let s = state.read(cx);
        assert_eq!(
            s.items.len(),
            initial_items + 1,
            "duplicate DOI must be skipped on re-import"
        );
        let latest = s.notifications.first().expect("toast notification recorded");
        assert!(
            latest.title.contains("skipped 1 duplicate"),
            "expected duplicate skip toast, got: {}",
            latest.title
        );
    });
}

#[gpui::test]
fn mendeley_import_wiring_imports_pdfs_highlights_and_sticky_notes(cx: &mut TestAppContext) {
    let (state, fixture, _env) = open_seeded_state(cx, "import-mendeley-wiring");
    let initial_items = state.read_with(cx, |s, _| s.items.len());

    let m_dir = fixture.dir.join("mendeley-src");
    let dl_dir = m_dir.join("Downloaded");
    fs::create_dir_all(&dl_dir).expect("create Downloaded dir");
    let pdf_path = dl_dir.join("mendeley-paper.pdf");
    fs::write(&pdf_path, b"%PDF-1.4 mendeley").expect("write dummy pdf");

    let m_db_path = m_dir.join("bob@www.mendeley.com.sqlite");
    {
        let m = RusqliteBackend::open_file(&m_db_path.to_string_lossy()).expect("create mendeley db");
        m.execute_batch(
            "BEGIN;
             CREATE TABLE Documents (
                 id INTEGER PRIMARY KEY, uuid TEXT, type TEXT, title TEXT, abstract TEXT,
                 year TEXT, month TEXT, day TEXT, publication TEXT, volume TEXT, issue TEXT, pages TEXT,
                 doi TEXT, isbn TEXT, issn TEXT, publisher TEXT, city TEXT, country TEXT, note TEXT,
                 added TEXT, modified TEXT, inTrash TEXT, favourite TEXT, citationKey TEXT, pmid TEXT
             );
             CREATE TABLE DocumentContributors (documentId INTEGER, contribution TEXT, firstNames TEXT, lastName TEXT);
             CREATE TABLE DocumentTags (documentId INTEGER, tag TEXT);
             CREATE TABLE DocumentFolders (documentId INTEGER, folderId INTEGER);
             CREATE TABLE Folders (id INTEGER PRIMARY KEY, name TEXT, parentId INTEGER, groupId INTEGER);
             CREATE TABLE DocumentFiles (documentId INTEGER, hash TEXT);
             CREATE TABLE Files (hash TEXT, localUrl TEXT);
             CREATE TABLE FileHighlights (id INTEGER PRIMARY KEY, author TEXT, uuid TEXT, documentId INTEGER, fileHash TEXT, createdTime TEXT, unlinked TEXT, color TEXT);
             CREATE TABLE FileHighlightRects (id INTEGER PRIMARY KEY, highlightId INTEGER, page INTEGER, x1 REAL, y1 REAL, x2 REAL, y2 REAL);
             CREATE TABLE FileNotes (id INTEGER PRIMARY KEY, author TEXT, uuid TEXT, documentId INTEGER, fileHash TEXT, page INTEGER, x REAL, y REAL, note TEXT, createdTime TEXT, color TEXT, unlinked TEXT);
             INSERT INTO Documents VALUES (1, '{EEEEEEEE-1111-2222-3333-444444444444}', 'JournalArticle', 'Mendeley Annotated Study', 'Abstract', '2024', '2', '10', 'Nature Medicine', '30', '2', '100-112', '10.1038/nm.2024.1', NULL, NULL, 'Springer', 'London', 'UK', '', '1707523200', '1707523200', 'false', 'true', 'bob2024', '');
             INSERT INTO DocumentContributors VALUES (1, 'DocumentAuthor', 'Bob', 'Lee');
             INSERT INTO DocumentTags VALUES (1, 'mendeley-tag');
             INSERT INTO Folders VALUES (7, 'Mendeley Clinical', -1, 0);
             INSERT INTO DocumentFolders VALUES (1, 7);
             INSERT INTO FileHighlights VALUES (1, 'Bob Lee', 'hl-1', 1, 'hpdf', '2024-02-11T09:00:00Z', 'false', '#ffd400');
             INSERT INTO FileHighlightRects VALUES (1, 1, 1, 70.0, 520.0, 260.0, 535.0);
             INSERT INTO FileNotes VALUES (1, 'Bob Lee', 'fn-1', 1, 'hpdf', 2, 100.0, 410.0, 'Verify cohort N', '2024-02-11T09:05:00Z', 'blue', 'false');
             COMMIT;",
        )
        .expect("seed mendeley db");
        let norm = pdf_path.to_string_lossy().replace('\\', "/");
        let file_url = if norm.starts_with('/') {
            format!("file://{norm}")
        } else {
            format!("file:///{norm}")
        };
        m.execute(
            "INSERT INTO Files VALUES ('hpdf', ?)",
            &[SqlValue::Text(file_url)],
        )
        .expect("insert file row");
        m.execute("INSERT INTO DocumentFiles VALUES (1, 'hpdf')", &[])
            .expect("insert doc-file row");
    }

    let m_path_str = m_db_path.to_string_lossy().into_owned();
    state.update(cx, |s, cx| s.import_from_path(&m_path_str, "mendeley", cx));
    cx.run_until_parked();

    let paper_key = state.read_with(cx, |s, _| {
        assert_eq!(s.items.len(), initial_items + 1);
        assert!(
            s.collections.iter().any(|c| c.name == "Mendeley Clinical"),
            "Mendeley folder must appear in collections"
        );
        let latest = s.notifications.first().expect("Mendeley toast recorded");
        assert!(
            latest.title.contains("Imported 1 item(s) from Mendeley"),
            "unexpected toast title: {}",
            latest.title
        );
        let desc = latest.description.as_deref().unwrap_or("");
        assert!(
            desc.contains("2 annotation(s)"),
            "expected annotation count in toast detail, got: {desc}"
        );
        s.items
            .iter()
            .find(|i| i.title == "Mendeley Annotated Study")
            .expect("Mendeley item present")
            .key
            .clone()
    });

    let ro = RusqliteBackend::open_readonly(fixture.db_path_str().unwrap()).expect("open readonly");
    let atts = ro
        .query_rows(
            "SELECT i.key FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ? AND a.link_mode = 'imported_file'",
            &[SqlValue::Text(paper_key)],
        )
        .expect("query imported pdf attachment");
    assert_eq!(atts.len(), 1);
    let att_key = atts[0].get_str("key").expect("attachment key");

    let anns = zn_db::db::annotations::get_annotations(&ro, att_key).expect("read annotations");
    assert_eq!(anns.len(), 2);
    assert!(
        anns.iter()
            .any(|a| a.get("type").and_then(Value::as_str) == Some("highlight"))
    );
    assert!(
        anns.iter()
            .any(|a| a.get("type").and_then(Value::as_str) == Some("note")
                && a.get("comment").and_then(Value::as_str) == Some("Verify cohort N"))
    );

    // Re-importing skips existing UUID without duplicating items.
    state.update(cx, |s, cx| s.import_from_path(&m_path_str, "mendeley", cx));
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert_eq!(s.items.len(), initial_items + 1);
    });
}
