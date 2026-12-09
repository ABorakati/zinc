use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use zn_db::db::items::get_item_detail;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{FilesConfig, NativeFs};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-ops-import-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().into_owned()
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const BIB: &str = "@article{a, title={First}, author={Smith, Ann}, year={2020}, doi={10.1234/abc}}\n\
    @article{b, title={Second}, author={Jones, Bo}, year={2021}, doi={https://doi.org/10.1234/ABC}}\n\
    @article{c, title={Third}, author={Lee, Cy}, year={2022}}\n";

const CSL: &str = r#"[{"id":"k1","type":"article-journal","title":"Better Title","author":[{"family":"Smith","given":"Ann"}],"issued":{"date-parts":[[2020]]},"keyword":["alpha","beta"],"DOI":"10.5555/xyz"}]"#;

fn count(db: &RusqliteBackend, sql: &str, params: &[SqlValue]) -> i64 {
    db.query_rows(sql, params).unwrap()[0].get_i64("n").unwrap()
}

fn env() -> FileEnv {
    FileEnv::new(None, FilesConfig::default(), None)
}

fn import(db: &RusqliteBackend, req: &ImportTextRequest) -> ImportTextResult {
    import_text_with(db, &NativeFs, &env(), req).unwrap()
}

fn refusal(file: &str, base: Option<&str>) -> String {
    attachment_refusal(file, base).unwrap_or_default()
}

fn failure(result: CoreResult<ImportTextResult>) -> String {
    err_text(&result.expect_err("the import should be refused"))
}

#[test]
fn duplicate_doi_is_skipped_and_reported_and_items_land_in_a_new_collection() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let mut req = ImportTextRequest::new(BIB);
    req.collection_name = Some("  Reading list ".into());
    let r = import(&db, &req);
    assert_eq!(r.format, ImportFormat::Bibtex);
    assert_eq!((r.created, r.skipped), (2, 1));
    assert_eq!(r.item_keys.len(), 2);
    assert_eq!(r.duplicates.len(), 1);
    assert_eq!(r.duplicates[0].matched_on, "DOI");
    assert_eq!(r.duplicates[0].index, 1);
    assert_eq!(r.duplicates[0].existing_key, None);
    assert_eq!(r.collections, 1);
    let ck = r.collection_key.clone().unwrap();
    let name = db
        .query_rows(
            "SELECT name FROM collections WHERE key = ?",
            &[SqlValue::Text(ck.clone())],
        )
        .unwrap();
    assert_eq!(name[0].get_str("name"), Some("Reading list"));
    let filed = count(
        &db,
        "SELECT count(*) AS n FROM collection_items WHERE collection_key = ?",
        &[SqlValue::Text(ck)],
    );
    assert_eq!(filed, 2);
}

#[test]
fn import_policy_keeps_duplicates_and_preview_writes_nothing() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let preview = preview_import_text(&db, &ImportTextRequest::new(BIB)).unwrap();
    assert_eq!(preview.total, 3);
    assert_eq!(preview.duplicates.len(), 1);
    assert_eq!(count(&db, "SELECT count(*) AS n FROM items", &[]), 0);

    let mut req = ImportTextRequest::new(BIB);
    req.duplicate_policy = ImportDuplicatePolicy::Import;
    req.collection_name = Some(String::new());
    let r = import(&db, &req);
    assert_eq!((r.created, r.skipped), (3, 0));
    assert_eq!(r.duplicates.len(), 1);
    assert_eq!(r.collection_key, None);
    assert_eq!(r.collections, 0);
}

#[test]
fn doi_already_in_the_library_is_reported_with_its_key() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let single = "@article{a, title={First}, author={Smith, Ann}, doi={10.1234/abc}}";
    let first = import(&db, &ImportTextRequest::new(single));
    let again = import(&db, &ImportTextRequest::new(BIB));
    assert_eq!(again.skipped, 2);
    assert_eq!(
        again.duplicates[0].existing_key.as_deref(),
        Some(first.item_keys[0].as_str())
    );
}

#[test]
fn only_books_match_on_isbn() {
    let book = serde_json::json!({ "itemType": "book", "ISBN": "0-306-40615-2" });
    let ids = Identifiers::of(book.as_object().unwrap());
    assert_eq!(ids.isbns, vec!["9780306406157".to_owned()]);
    let chapter = serde_json::json!({ "itemType": "bookSection", "ISBN": "0-306-40615-2" });
    let chapter_ids = Identifiers::of(chapter.as_object().unwrap());
    assert!(chapter_ids.isbns.is_empty());

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let existing = create_item(
        &db,
        book.as_object().unwrap(),
        None,
        CreateItemOptions::default(),
    )
    .unwrap();
    let known = KnownIds::load(&db, USER_LIBRARY).unwrap();
    let hit = known.lookup(&ids).unwrap();
    assert_eq!(hit.kind, "ISBN");
    assert_eq!(
        hit.existing.as_deref(),
        existing.data.get("key").and_then(Value::as_str)
    );
}

#[test]
fn better_csl_json_is_read_by_name_and_tags_follow_the_choice() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let mut req = ImportTextRequest::new(CSL);
    req.format = Some("Better CSL JSON".into());
    let r = import(&db, &req);
    assert_eq!((r.format, r.created), (ImportFormat::Csljson, 1));
    let detail = get_item_detail(&db, &r.item_keys[0]).unwrap().unwrap();
    assert_eq!(
        detail.data.get("DOI").and_then(Value::as_str),
        Some("10.5555/xyz")
    );
    assert_eq!(detail.tags.len(), 2);

    let mut untagged = ImportTextRequest::new(CSL);
    untagged.format = Some("auto".into());
    untagged.auto_tag = false;
    untagged.duplicate_policy = ImportDuplicatePolicy::Import;
    let r = import(&db, &untagged);
    let detail = get_item_detail(&db, &r.item_keys[0]).unwrap().unwrap();
    assert!(detail.tags.is_empty());
    assert_eq!(r.duplicates.len(), 1);

    assert_eq!(
        ImportFormat::from_name("BibLaTeX").unwrap(),
        ImportFormat::Bibtex
    );
    assert_eq!(
        ImportFormat::from_name("medline").unwrap(),
        ImportFormat::PubmedNbib
    );
    assert_eq!(
        ImportFormat::from_name("endnote-xml").unwrap(),
        ImportFormat::EndnoteXml
    );
}

#[test]
fn formats_without_a_reader_are_refused_and_nothing_is_written() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for name in ["pubmed-xml", "csl-yaml"] {
        let mut req = ImportTextRequest::new(BIB);
        req.format = Some(name.into());
        let message = failure(import_text_with(&db, &NativeFs, &env(), &req));
        assert!(
            message.contains("cannot be imported yet"),
            "{name}: {message}"
        );
    }
    let pubmed_xml = "<?xml version=\"1.0\"?><PubmedArticleSet><PubmedArticle></PubmedArticle></PubmedArticleSet>";
    let message = failure(import_text_with(
        &db,
        &NativeFs,
        &env(),
        &ImportTextRequest::new(pubmed_xml),
    ));
    assert!(message.contains("PubMed XML"), "{message}");

    let mut unknown = ImportTextRequest::new(BIB);
    unknown.format = Some("nope".into());
    assert!(failure(import_text_with(&db, &NativeFs, &env(), &unknown)).contains("unknown format"));
    assert_eq!(count(&db, "SELECT count(*) AS n FROM items", &[]), 0);
}

#[test]
fn requests_that_cannot_run_are_errors() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let blank = failure(import_text_with(
        &db,
        &NativeFs,
        &env(),
        &ImportTextRequest::new("  \n"),
    ));
    assert_eq!(blank, "text is required");
    let mut req = ImportTextRequest::new(BIB);
    req.collection_key = Some("NOSUCHKEY".into());
    assert_eq!(
        failure(import_text_with(&db, &NativeFs, &env(), &req)),
        "collection not found"
    );
}

#[test]
fn attachment_paths_stay_inside_the_import_folder() {
    let base = Some("/imports/lib");
    assert!(refusal("//server/share/a.pdf", base).contains("network"));
    assert!(refusal("/etc/passwd", base).contains("outside"));
    assert!(attachment_refusal("/imports/lib/sub/a.pdf", base).is_none());
    assert!(refusal("/imports/lib/a.pdf", None).contains("import folder"));

    let escaped = attachment_path(Some("../secret.pdf"), base).unwrap();
    assert!(refusal(&escaped, base).contains("outside"));
    assert_eq!(
        attachment_path(Some("./sub/a.pdf"), base).as_deref(),
        Some("/imports/lib/sub/a.pdf")
    );
    assert_eq!(attachment_path(Some("sub/a.pdf"), None), None);
    assert_eq!(
        attachment_path(Some("file:///home/me/a%20b.pdf"), None).as_deref(),
        Some("/home/me/a b.pdf")
    );
    assert_eq!(
        attachment_path(Some("file:///C:/docs/a.pdf"), None).as_deref(),
        Some("C:/docs/a.pdf")
    );
    let unc = attachment_path(Some("file://server/share/a.pdf"), None).unwrap();
    assert!(refusal(&unc, base).contains("network"));
}

#[test]
fn attachments_copy_links_files_and_refuse_everything_else() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.path("in")).unwrap();
    std::fs::write(dir.path("in/paper.pdf"), b"%PDF-1.4 test").unwrap();
    std::fs::write(dir.path("outside.pdf"), b"%PDF-1.4 secret").unwrap();

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let env = env().with_storage_dir(dir.path("storage"));
    let mut req = ImportTextRequest::new("x");
    req.base_path = Some(PathBuf::from(dir.path("in")));
    let mut run = Run::new(&db, &NativeFs, &env, &req, USER_LIBRARY, None);

    let att = |title: Option<&str>, url: Option<&str>, path: Option<String>| ParsedAttachment {
        title: title.map(str::to_owned),
        url: url.map(str::to_owned),
        path,
        content_type: None,
    };
    let attachments = [
        att(Some("Full text"), None, Some("paper.pdf".into())),
        att(Some("Publisher"), Some("https://example.org/p"), None),
        att(None, None, Some(dir.path("outside.pdf"))),
        att(None, None, Some("missing.pdf".into())),
        att(None, Some("javascript:alert(1)"), None),
    ];
    let data = serde_json::json!({ "itemType": "journalArticle", "title": "Parent" });
    let parent = run
        .add_item(
            "item 1",
            data.as_object().unwrap().clone(),
            &["<p>note</p>".to_owned()],
            &attachments,
            &[],
        )
        .unwrap();

    assert_eq!(run.attachments, 2);
    assert_eq!(run.notes, 1);
    assert_eq!(run.errors.len(), 3, "{:?}", run.errors);
    assert!(run.errors.iter().any(|e| e.contains("outside the folder")));
    assert!(run.errors.iter().any(|e| e.contains("not found")));
    let children = count(
        &db,
        "SELECT count(*) AS n FROM items WHERE parent_key = ? AND item_type = 'attachment'",
        &[SqlValue::Text(parent.clone())],
    );
    assert_eq!(children, 2);
    let stored = count(
        &db,
        "SELECT count(*) AS n FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.parent_key = ? AND a.link_mode = 'imported_file'",
        &[SqlValue::Text(parent)],
    );
    assert_eq!(stored, 1);
    let storage = dir.path("storage");
    assert!(std::path::Path::new(&storage)
        .read_dir()
        .unwrap()
        .next()
        .is_some());
}

#[test]
fn jabref_bibtex_imports_pdfs_notes_and_nested_collections_end_to_end() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.path("export/papers")).unwrap();
    std::fs::write(dir.path("export/papers/study.pdf"), b"%PDF-1.4 jabref").unwrap();

    let bib = r#"
@article{smith2024,
  title = {JabRef End-to-End Study},
  author = {Smith, Jane},
  year = {2024},
  file = {Full Text:papers/study.pdf:PDF;Publisher:https\://example.org/study:URL},
  groups = {Deep Learning, Reviews},
  comment = {Author comment},
  review = {Reviewer note}
}

@Comment{jabref-meta: grouping:
0 AllEntriesGroup:;
1 StaticGroup:Research\;0\;1\;\;\;\;;
2 StaticGroup:Deep Learning\;0\;1\;\;\;\;;
1 StaticGroup:Reviews\;0\;1\;\;\;\;;
}
"#;

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let file_env = env().with_storage_dir(dir.path("storage"));
    let mut req = ImportTextRequest::new(bib);
    req.base_path = Some(PathBuf::from(dir.path("export")));

    let res = import_text_with(&db, &NativeFs, &file_env, &req).unwrap();
    assert_eq!(res.format, ImportFormat::Bibtex);
    assert_eq!(res.created, 1);
    assert_eq!(res.attachments, 2);
    assert_eq!(res.notes, 2);
    assert_eq!(res.collections, 3); // Research, Deep Learning, Reviews
    assert!(res.errors.is_empty(), "{:?}", res.errors);

    // Verify nested hierarchy: Research -> Deep Learning
    let research_key = db
        .query_rows(
            "SELECT key FROM collections WHERE name = 'Research' AND parent_key IS NULL",
            &[],
        )
        .unwrap()[0]
        .get_str("key")
        .unwrap()
        .to_owned();
    let dl_key = db
        .query_rows(
            "SELECT key FROM collections WHERE name = 'Deep Learning' AND parent_key = ?",
            &[SqlValue::Text(research_key)],
        )
        .unwrap()[0]
        .get_str("key")
        .unwrap()
        .to_owned();
    let in_dl = count(
        &db,
        "SELECT count(*) AS n FROM collection_items WHERE collection_key = ? AND item_key = ?",
        &[
            SqlValue::Text(dl_key),
            SqlValue::Text(res.item_keys[0].clone()),
        ],
    );
    assert_eq!(in_dl, 1);
}

#[test]
fn endnote_xml_and_ris_resolve_internal_pdf_against_data_pdf_and_refuse_traversal() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.path("en/MyLibrary.Data/PDF/1234567890")).unwrap();
    std::fs::create_dir_all(dir.path("en/PDF/sub")).unwrap();
    std::fs::write(
        dir.path("en/MyLibrary.Data/PDF/1234567890/paper.pdf"),
        b"%PDF-1.4 data-pdf",
    )
    .unwrap();
    std::fs::write(dir.path("en/PDF/sub/second.pdf"), b"%PDF-1.4 sibling-pdf").unwrap();
    std::fs::write(dir.path("secret.pdf"), b"%PDF-1.4 outside").unwrap();

    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xml><records>
  <record>
    <ref-type name="Journal Article">17</ref-type>
    <contributors><authors><author>Doe, Jane</author></authors></contributors>
    <titles><title>EndNote Data PDF Study</title></titles>
    <dates><year>2024</year></dates>
    <urls>
      <pdf-urls>
        <url>internal-pdf://1234567890/paper.pdf</url>
        <url>internal-pdf://sub/second.pdf</url>
        <url>internal-pdf://../../../secret.pdf</url>
      </pdf-urls>
    </urls>
  </record>
</records></xml>"#;

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let file_env = env().with_storage_dir(dir.path("storage"));
    let mut req = ImportTextRequest::new(xml);
    req.base_path = Some(PathBuf::from(dir.path("en")));

    let res = import_text_with(&db, &NativeFs, &file_env, &req).unwrap();
    assert_eq!(res.format, ImportFormat::EndnoteXml);
    assert_eq!(res.created, 1);
    assert_eq!(res.attachments, 2);
    assert_eq!(res.errors.len(), 1, "{:?}", res.errors);
    assert!(
        res.errors[0].contains("outside the folder"),
        "{:?}",
        res.errors
    );

    // Also verify RIS L1 internal-pdf:// resolution
    let ris = "\
TY  - JOUR
TI  - RIS Internal PDF Study
AU  - Lee, Bo
PY  - 2024
L1  - internal-pdf://1234567890/paper.pdf
ER  - 
";
    let mut ris_req = ImportTextRequest::new(ris);
    ris_req.base_path = Some(PathBuf::from(dir.path("en")));
    let ris_res = import_text_with(&db, &NativeFs, &file_env, &ris_req).unwrap();
    assert_eq!(ris_res.format, ImportFormat::Ris);
    assert_eq!(ris_res.attachments, 1);
    assert!(ris_res.errors.is_empty(), "{:?}", ris_res.errors);
}

#[test]
fn enw_and_csv_import_end_to_end_with_attachments_and_collections() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.path("in/PDF/999")).unwrap();
    std::fs::create_dir_all(dir.path("in/docs")).unwrap();
    std::fs::write(dir.path("in/PDF/999/refer.pdf"), b"%PDF-1.4 enw").unwrap();
    std::fs::write(dir.path("in/docs/csv_paper.pdf"), b"%PDF-1.4 csv").unwrap();

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let file_env = env().with_storage_dir(dir.path("storage"));

    assert_eq!(ImportFormat::from_name("enw").unwrap(), ImportFormat::Enw);
    assert_eq!(ImportFormat::from_name("refer").unwrap(), ImportFormat::Enw);
    assert_eq!(ImportFormat::from_name("csv").unwrap(), ImportFormat::Csv);

    let enw_text = "\
%0 Journal Article
%T Refer Tagged Import
%A Smith, Ann
%D 2024
%J Nature
%R 10.1000/enw.1
%> internal-pdf://999/refer.pdf
";
    let mut enw_req = ImportTextRequest::new(enw_text);
    enw_req.base_path = Some(PathBuf::from(dir.path("in")));
    let enw_res = import_text_with(&db, &NativeFs, &file_env, &enw_req).unwrap();
    assert_eq!(enw_res.format, ImportFormat::Enw);
    assert_eq!(enw_res.created, 1);
    assert_eq!(enw_res.attachments, 1);
    assert!(enw_res.errors.is_empty(), "{:?}", enw_res.errors);

    let csv_text = "\
Title,Authors,Year,Journal,DOI,Tags,File Attachments,Collections
\"CSV Paper\",\"Jones, Cy\",2024,Science,10.1000/csv.1,neuro; imaging,docs/csv_paper.pdf,Brain/Imaging
";
    let mut csv_req = ImportTextRequest::new(csv_text);
    csv_req.base_path = Some(PathBuf::from(dir.path("in")));
    let csv_res = import_text_with(&db, &NativeFs, &file_env, &csv_req).unwrap();
    assert_eq!(csv_res.format, ImportFormat::Csv);
    assert_eq!(csv_res.created, 1);
    assert_eq!(csv_res.attachments, 1);
    assert_eq!(csv_res.collections, 2); // Brain -> Imaging
    assert!(csv_res.errors.is_empty(), "{:?}", csv_res.errors);
}
