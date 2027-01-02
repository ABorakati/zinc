//! Parity tests for `core/test/connector/connector.test.ts`: the requests the Zotero Connector browser extension
//! sends, replayed against `route_connector_api`.

use super::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zn_base::traits::HttpResponse;
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{list_items, patch_item_at, ItemDetail, ListOptions};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;

const TITLE: &str = "Outcomes after liver transplantation";
const PDF: &[u8] = b"%PDF-1.4\n% fake pdf body for tests\n%%EOF\n";

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct MockHttp {
    calls: RefCell<Vec<String>>,
    status: Cell<u16>,
    body: Vec<u8>,
}
impl HttpBackend for MockHttp {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        self.calls.borrow_mut().push(req.url);
        Ok(HttpResponse {
            status: self.status.get(),
            headers: BTreeMap::new(),
            body: self.body.clone(),
        })
    }
}

/// A library with the collections `COLLAAA1` > `COLLAAA2`, a connector state, a session manager and a mock network.
struct Fx {
    db: RusqliteBackend,
    db_str: String,
    state: ConnectorState,
    sessions: SessionManager,
    http: MockHttp,
    // Declared last so the folder is removed after the database file closed.
    _dir: TempDir,
}

impl Fx {
    fn new(prefix: &str) -> Self {
        let dir = TempDir::new(prefix);
        let db_str = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        create_collection(
            &db,
            "Root",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
            },
        )
        .unwrap();
        create_collection(
            &db,
            "Sub",
            Some("COLLAAA1"),
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA2".into()),
            },
        )
        .unwrap();
        Self {
            db,
            db_str,
            state: ConnectorState::new(),
            sessions: SessionManager::new(),
            http: MockHttp {
                calls: RefCell::new(Vec::new()),
                status: Cell::new(200),
                body: b"<html>x</html>".to_vec(),
            },
            _dir: dir,
        }
    }

    fn ctx_with<'a>(
        &'a self,
        fft: Option<&'a FindFullTextFn<'a>>,
        rec: Option<&'a RecognizeFn<'a>>,
    ) -> ConnectorCtx<'a> {
        ConnectorCtx {
            db: &self.db,
            fs: &NativeFs,
            http: &self.http,
            state: &self.state,
            sessions: &self.sessions,
            db_file: Some(&self.db_str),
            storage_cfg: None,
            files_cfg: None,
            zotero_base: None,
            styles_dir: None,
            clock: None,
            extra_integration_origins: None,
            find_full_text: fft,
            recognize: rec,
        }
    }

    fn send(&self, req: ApiRequest) -> ApiResponse {
        route_connector_api(&self.ctx_with(None, None), &req).expect("route matched")
    }

    fn post(&self, path: &str, body: Value) -> ApiResponse {
        self.send(make_req("POST", path, Some(body), &[]))
    }

    fn select(&self, v: Value) {
        assert!(self.state.set_selection(&v));
    }
}

fn make_req(
    method: &str,
    path: &str,
    json_body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> ApiRequest {
    let mut headers = BTreeMap::new();
    headers.insert("X-Zotero-Connector-API-Version".into(), "3".into());
    headers.insert("X-Zotero-Version".into(), "5.0.0".into());
    let body = json_body.map(|v| {
        headers.insert("Content-Type".into(), "application/json".into());
        serde_json::to_vec(&v).unwrap()
    });
    for (k, v) in extra_headers {
        headers.insert((*k).to_owned(), (*v).to_owned());
    }
    ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: BTreeMap::new(),
        headers,
        body,
    }
}

fn raw_req(path: &str, body: &[u8], headers: &[(&str, &str)]) -> ApiRequest {
    let mut r = make_req("POST", path, None, headers);
    r.body = Some(body.to_vec());
    r
}

fn json_of(res: &ApiResponse) -> Value {
    serde_json::from_slice(&res.body).unwrap_or(Value::Null)
}

fn article_with(id: &str, title: &str) -> Value {
    json!({
        "id": id,
        "itemType": "journalArticle",
        "title": title,
        "creators": [
            { "firstName": "Jane", "lastName": "Smith", "creatorType": "author" },
            { "firstName": "Raj", "lastName": "Patel", "creatorType": "author" }
        ],
        "date": "2023-11-02",
        "publicationTitle": "BMJ",
        "volume": "383",
        "DOI": "10.1136/bmj-2023-078378",
        "url": "https://www.bmj.com/content/383/bmj-2023-078378",
        "accessDate": "CURRENT_TIMESTAMP",
        "tags": ["liver", { "tag": "transplant", "type": 0 }],
        "notes": [{ "note": "<p>Translator note</p>" }],
        "attachments": [
            { "id": "att1", "title": "Full Text PDF", "url": "https://www.bmj.com/x.pdf", "mimeType": "application/pdf", "parentItem": id },
            {
                "id": "att2",
                "title": "Publisher link",
                "url": "https://www.bmj.com/content/383/bmj-2023-078378",
                "mimeType": "text/html",
                "snapshot": false,
                "parentItem": id
            }
        ],
        "seeAlso": []
    })
}

fn article() -> Value {
    article_with("item1", TITLE)
}

fn save_body(items: Vec<Value>, sid: &str) -> Value {
    json!({ "sessionID": sid, "uri": "https://www.bmj.com/content/383", "items": items })
}

fn find_top(db: &dyn SqlBackend, title: &str) -> Option<ItemDetail> {
    let rows = db
        .query_rows(
            "SELECT key FROM items WHERE title = ? AND parent_key IS NULL",
            &[SqlValue::Text(title.to_owned())],
        )
        .unwrap();
    let key = rows.first()?.get_str("key")?.to_owned();
    get_item_detail(db, &key).unwrap()
}

fn key_of(d: &ItemDetail) -> String {
    d.data["key"].as_str().unwrap().to_owned()
}

fn save_one(fx: &Fx, sid: &str) -> ItemDetail {
    let r = fx.post("/connector/saveItems", save_body(vec![article()], sid));
    assert_eq!(r.status, 201);
    find_top(&fx.db, TITLE).unwrap()
}

struct Kid {
    key: String,
    item_type: String,
    d: Value,
    deleted: i64,
}

fn children(db: &dyn SqlBackend, key: &str) -> Vec<Kid> {
    db.query_rows(
        "SELECT key, item_type, data, deleted FROM items WHERE parent_key = ? ORDER BY date_added, rowid",
        &[SqlValue::Text(key.to_owned())],
    )
    .unwrap()
    .iter()
    .map(|r| Kid {
        key: r.get_str("key").unwrap().to_owned(),
        item_type: r.get_str("item_type").unwrap().to_owned(),
        d: serde_json::from_str(r.get_str("data").unwrap()).unwrap(),
        deleted: r.get_i64("deleted").unwrap_or(0),
    })
    .collect()
}

fn tags_of(d: &ItemDetail) -> Vec<(String, i64)> {
    let mut v: Vec<(String, i64)> = d.tags.iter().map(|t| (t.tag.clone(), t.tag_type)).collect();
    v.sort();
    v
}

fn pair(tag: &str, ty: i64) -> (String, i64) {
    (tag.to_owned(), ty)
}

fn looks_like_iso_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 11
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
}

fn attachment_row(db: &dyn SqlBackend, key: &str) -> SqlRowCopy {
    let rows = db
        .query_rows(
            "SELECT link_mode, path, url, content_type FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    let r = rows.first().expect("attachment row");
    SqlRowCopy {
        link_mode: r.get_str("link_mode").unwrap_or("").to_owned(),
        path: r.get_str("path").unwrap_or("").to_owned(),
        url: r.get_str("url").unwrap_or("").to_owned(),
        content_type: r.get_str("content_type").unwrap_or("").to_owned(),
    }
}

struct SqlRowCopy {
    link_mode: String,
    path: String,
    url: String,
    content_type: String,
}

// ---------------------------------------------------------------- ping

#[test]
fn ping_get_is_html_and_post_prefs_leave_out_translators_hash() {
    let fx = Fx::new("zn-par-ping");
    let g = fx.send(make_req("GET", "/connector/ping", None, &[]));
    assert_eq!(g.status, 200);
    assert!(g.headers["content-type"].contains("text/html"));
    assert!(String::from_utf8_lossy(&g.body).contains("Zotero is running"));

    let p = fx.post("/connector/ping", json!({}));
    assert_eq!(p.status, 200);
    let pj = json_of(&p);
    let prefs = &pj["prefs"];
    assert_eq!(prefs["automaticSnapshots"], true);
    assert_eq!(prefs["downloadAssociatedFiles"], true);
    assert_eq!(prefs["canUserAddNote"], true);
    assert_eq!(prefs["supportsTagsAutocomplete"], true);
    assert!(prefs.get("translatorsHash").is_none());
}

#[test]
fn web_page_origin_save_is_refused_and_nothing_is_saved() {
    let fx = Fx::new("zn-par-origin");
    let evil = ApiRequest {
        method: "POST".into(),
        path: "/connector/saveItems".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::from([
            ("Content-Type".into(), "application/json".into()),
            ("Origin".into(), "https://evil.example".into()),
        ]),
        body: Some(serde_json::to_vec(&save_body(vec![article()], "S1")).unwrap()),
    };
    assert_eq!(fx.send(evil).status, 403);
    assert!(find_top(&fx.db, TITLE).is_none());
}

#[test]
fn preflight_is_allowed_for_the_extension_and_refused_for_web_pages() {
    let fx = Fx::new("zn-par-preflight");
    let pre = fx.send(make_req("OPTIONS", "/connector/saveItems", None, &[]));
    assert_eq!(pre.status, 200);
    let ext = fx.send(make_req(
        "OPTIONS",
        "/connector/saveItems",
        None,
        &[("Origin", "chrome-extension://abcdef")],
    ));
    assert_eq!(ext.status, 200);
    let web = fx.send(make_req(
        "OPTIONS",
        "/connector/saveItems",
        None,
        &[("Origin", "https://evil.example")],
    ));
    assert_eq!(web.status, 403);
}

// ---------------------------------------------------------------- a group library is not a save target

#[test]
fn group_collection_selection_saves_to_my_library_and_stale_target_falls_back() {
    let fx = Fx::new("zn-par-group");
    let lib = upsert_group_library(
        &fx.db,
        &GroupInfo {
            group_id: 777,
            name: "Read-only group".into(),
            editable: false,
            files_editable: false,
            version: 1,
        },
    )
    .unwrap();
    fx.db
        .execute(
            "INSERT INTO collections(key, name, library_id) VALUES('GROUPCOL1', 'Group coll', ?)",
            &[SqlValue::Integer(lib.id)],
        )
        .unwrap();
    fx.select(json!({ "kind": "collection", "key": "GROUPCOL1" }));

    let sel = fx.post("/connector/getSelectedCollection", json!({}));
    assert_eq!(sel.status, 200);
    let sj = json_of(&sel);
    assert_eq!(sj["id"], Value::Null);
    assert_eq!(sj["name"], "My Library");
    assert_eq!(sj["editable"], true);
    assert!(sj["notice"].as_str().unwrap().contains("Read-only group"));
    assert!(!sj["targets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == "CGROUPCOL1"));

    let saved = fx.post("/connector/saveItems", save_body(vec![article()], "G1"));
    assert_eq!(saved.status, 201);
    let it = find_top(&fx.db, TITLE).unwrap();
    assert!(it.collections.is_empty());

    // a target id of that collection (an extension with a stale picker) falls back too
    let upd = fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "G1", "target": "CGROUPCOL1", "tags": [] }),
    );
    assert_eq!(upd.status, 200);
    let after = get_item_detail(&fx.db, &key_of(&it)).unwrap().unwrap();
    assert!(after.collections.is_empty());
}

// ---------------------------------------------------------------- saveItems

#[test]
fn save_items_creates_item_creators_automatic_tags_notes_and_link_attachments() {
    let fx = Fx::new("zn-par-save");
    fx.select(json!({ "kind": "collection", "key": "COLLAAA1" }));
    let rev = fx.state.get_rev();
    let r = fx.post("/connector/saveItems", save_body(vec![article()], "S1"));
    assert_eq!(r.status, 201);
    assert!(r.body.is_empty());
    assert!(fx.state.get_rev() > rev);

    let it = find_top(&fx.db, TITLE).unwrap();
    assert_eq!(it.data["itemType"], "journalArticle");
    assert_eq!(
        it.data["creators"],
        json!([
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Raj", "lastName": "Patel" }
        ])
    );
    assert_eq!(it.data["publicationTitle"], "BMJ");
    assert_eq!(it.data["DOI"], "10.1136/bmj-2023-078378");
    assert!(looks_like_iso_timestamp(
        it.data["accessDate"].as_str().unwrap()
    ));
    assert_eq!(it.collections, vec!["COLLAAA1"]);
    assert_eq!(tags_of(&it), vec![pair("liver", 1), pair("transplant", 1)]);
    assert!(it.data.get("id").is_none());
    assert!(it.data.get("attachments").is_none());

    // only the link-only attachment is created now
    let kids = children(&fx.db, &key_of(&it));
    assert_eq!(
        kids.iter()
            .map(|k| k.item_type.as_str())
            .collect::<Vec<_>>(),
        vec!["note", "attachment"]
    );
    assert_eq!(kids[0].d["note"], "<p>Translator note</p>");
    assert_eq!(kids[1].d["linkMode"], "linked_url");
    assert_eq!(
        kids[1].d["url"],
        "https://www.bmj.com/content/383/bmj-2023-078378"
    );
    assert_eq!(kids[1].d["title"], "Publisher link");
    assert_eq!(kids[1].d["contentType"], "text/html");

    // shows up in the normal item list for the collection
    let list = list_items(
        &fx.db,
        &ListOptions {
            collection: Some("COLLAAA1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(list.items.iter().any(|i| i.title == TITLE));
}

#[test]
fn duplicate_session_and_outdated_connector_answer_with_error_bodies() {
    let fx = Fx::new("zn-par-dup");
    let r = fx.post("/connector/saveItems", save_body(vec![article()], "S9"));
    assert_eq!(r.status, 201);
    assert!(find_top(&fx.db, TITLE).unwrap().collections.is_empty());
    let dup = fx.post(
        "/connector/saveItems",
        save_body(vec![article_with("x", "Another title")], "S9"),
    );
    assert_eq!(dup.status, 409);
    assert_eq!(json_of(&dup), json!({ "error": "SESSION_EXISTS" }));
    assert!(find_top(&fx.db, "Another title").is_none());
    let old = fx.send(make_req(
        "POST",
        "/connector/saveItems",
        Some(save_body(vec![article()], "S10")),
        &[("X-Zotero-Connector-API-Version", "2")],
    ));
    assert_eq!(old.status, 400);
    assert_eq!(
        json_of(&old),
        json!({ "error": "CONNECTOR_VERSION_OUTDATED" })
    );
}

#[test]
fn several_items_in_one_save_are_all_created() {
    let fx = Fx::new("zn-par-several");
    let mut two = article_with("b", "Two");
    two["DOI"] = json!("10.1/two");
    let r = fx.post(
        "/connector/saveItems",
        save_body(vec![article_with("a", "One"), two], "S3"),
    );
    assert_eq!(r.status, 201);
    assert!(find_top(&fx.db, "One").is_some());
    assert!(find_top(&fx.db, "Two").is_some());
}

// ---------------------------------------------------------------- attachments

#[test]
fn save_attachment_stores_the_pdf_as_imported_url_with_a_zotero_file_name() {
    let fx = Fx::new("zn-par-att");
    let it = save_one(&fx, "S1");
    let meta = json!({
        "id": "att1",
        "url": "https://www.bmj.com/x.pdf",
        "contentType": "application/pdf",
        "parentItemID": "item1",
        "title": "Full Text PDF"
    });
    let res = fx.send(raw_req(
        "/connector/saveAttachment?sessionID=S1",
        PDF,
        &[
            ("Content-Type", "application/pdf"),
            ("X-Metadata", &meta.to_string()),
        ],
    ));
    assert_eq!(res.status, 201);

    let kids = children(&fx.db, &key_of(&it));
    let att = kids
        .iter()
        .find(|k| k.d["contentType"] == "application/pdf")
        .expect("pdf child");
    assert_eq!(att.d["linkMode"], "imported_url");
    assert_eq!(att.d["url"], "https://www.bmj.com/x.pdf");
    assert_eq!(att.d["title"], "Full Text PDF");
    assert_eq!(
        att.d["filename"],
        "Smith and Patel - 2023 - Outcomes after liver transplantation.pdf"
    );

    let row = attachment_row(&fx.db, &att.key);
    assert_eq!(row.link_mode, "imported_url");
    assert_eq!(row.url, "https://www.bmj.com/x.pdf");
    assert_eq!(row.content_type, "application/pdf");
    assert!(std::path::Path::new(&row.path).exists());
    assert_eq!(std::fs::read(&row.path).unwrap(), PDF.to_vec());
    assert!(row
        .path
        .replace('\\', "/")
        .contains(&format!("/storage/{}/", att.key)));

    // the stored file is what the item reports and what the attachment API serves
    let detail = get_item_detail(&fx.db, &key_of(&it)).unwrap().unwrap();
    assert!(
        detail
            .children
            .iter()
            .find(|c| c.key == att.key)
            .unwrap()
            .has_file
    );
    let served = zn_db::db::attachments::get_attachment(&fx.db, &att.key)
        .unwrap()
        .unwrap();
    assert_eq!(served.path.as_deref(), Some(row.path.as_str()));
}

#[test]
fn save_attachment_without_metadata_session_or_known_session_answers_with_error_bodies() {
    let fx = Fx::new("zn-par-atterr");
    let _it = save_one(&fx, "S1");
    let meta = json!({
        "id": "att1",
        "url": "https://www.bmj.com/x.pdf",
        "contentType": "application/pdf",
        "parentItemID": "item1",
        "title": "Full Text PDF"
    })
    .to_string();
    let hdrs = [
        ("Content-Type", "application/pdf"),
        ("X-Metadata", meta.as_str()),
    ];

    let no_meta = fx.send(raw_req(
        "/connector/saveAttachment?sessionID=S1",
        PDF,
        &[("Content-Type", "application/pdf")],
    ));
    assert_eq!(no_meta.status, 400);
    assert_eq!(
        json_of(&no_meta),
        json!({ "error": "METADATA_NOT_PROVIDED" })
    );

    let no_session = fx.send(raw_req("/connector/saveAttachment", PDF, &hdrs));
    assert_eq!(no_session.status, 400);
    assert_eq!(
        json_of(&no_session),
        json!({ "error": "SESSION_ID_NOT_PROVIDED" })
    );

    let bad_session = fx.send(raw_req(
        "/connector/saveAttachment?sessionID=nope",
        PDF,
        &hdrs,
    ));
    assert_eq!(
        json_of(&bad_session),
        json!({ "error": "SESSION_NOT_FOUND" })
    );
}

#[test]
fn save_snapshot_creates_a_webpage_item_and_save_single_file_attaches_the_html() {
    let fx = Fx::new("zn-par-snap");
    fx.select(json!({ "kind": "collection", "key": "COLLAAA1" }));
    let url = "https://example.org/a/page";
    let snap = fx.post(
        "/connector/saveSnapshot",
        json!({ "sessionID": "W1", "url": url, "referrer": "", "title": "An example page" }),
    );
    assert_eq!(snap.status, 201);
    let page = find_top(&fx.db, "An example page").unwrap();
    assert_eq!(page.data["itemType"], "webpage");
    assert_eq!(page.data["url"], url);
    assert_eq!(page.collections, vec!["COLLAAA1"]);

    let html =
        "<html><head><title>An example page</title></head><body>hello snapshot</body></html>";
    let sf = fx.post(
        "/connector/saveSingleFile",
        json!({ "sessionID": "W1", "snapshotContent": html, "url": url, "title": "Snapshot" }),
    );
    assert_eq!(sf.status, 201);
    let kids = children(&fx.db, &key_of(&page));
    assert_eq!(kids.len(), 1);
    let att = &kids[0];
    assert_eq!(att.d["linkMode"], "imported_url");
    assert_eq!(att.d["contentType"], "text/html");
    assert_eq!(att.d["title"], "Snapshot");
    assert_eq!(att.d["url"], url);
    assert_eq!(att.d["filename"], "An example page.html");
    let row = attachment_row(&fx.db, &att.key);
    assert_eq!(std::fs::read_to_string(&row.path).unwrap(), html);

    let missing = fx.post(
        "/connector/saveSingleFile",
        json!({ "sessionID": "nope", "snapshotContent": html, "url": url }),
    );
    assert_eq!(json_of(&missing), json!({ "error": "SESSION_NOT_FOUND" }));
}

#[test]
fn save_single_file_after_save_items_finds_the_item_fetches_the_page_and_reports_failure() {
    let fx = Fx::new("zn-par-sf");
    let it = save_one(&fx, "S4");
    let page_url = "https://www.bmj.com/content/383/bmj-2023-078378";
    let body = json!({
        "sessionID": "S4",
        "snapshotContent": "",
        "url": page_url,
        "title": "Snapshot",
        "items": [{ "id": "item1" }]
    });

    let sf = fx.post("/connector/saveSingleFile", body.clone());
    assert_eq!(sf.status, 201);
    let kids = children(&fx.db, &key_of(&it));
    let snapshot = kids
        .iter()
        .find(|k| k.d["contentType"] == "text/html" && k.d["linkMode"] == "imported_url")
        .expect("snapshot child");
    let row = attachment_row(&fx.db, &snapshot.key);
    assert_eq!(
        std::fs::read_to_string(&row.path).unwrap(),
        "<html>x</html>"
    );
    assert_eq!(*fx.http.calls.borrow(), vec![page_url.to_owned()]);

    fx.http.status.set(500);
    let fail = fx.post("/connector/saveSingleFile", body);
    assert_eq!(fail.status, 500);
}

#[test]
fn empty_snapshot_fallback_only_fetches_the_saved_page_itself() {
    let fx = Fx::new("zn-par-ssrf");
    let _it = save_one(&fx, "S5");
    for url in [
        "http://127.0.0.1:23119/connector/ping",
        "file:///C:/Windows/win.ini",
        "https://evil.example/",
    ] {
        let r = fx.post(
            "/connector/saveSingleFile",
            json!({ "sessionID": "S5", "snapshotContent": "", "url": url, "items": [{ "id": "item1" }] }),
        );
        assert_eq!(r.status, 500, "{url}");
    }
    assert!(fx.http.calls.borrow().is_empty());

    let ok = fx.post(
        "/connector/saveSingleFile",
        json!({
            "sessionID": "S5",
            "snapshotContent": "",
            "url": "https://www.bmj.com/content/383/bmj-2023-078378#section",
            "items": [{ "id": "item1" }]
        }),
    );
    assert_eq!(ok.status, 201);
    assert_eq!(
        *fx.http.calls.borrow(),
        vec!["https://www.bmj.com/content/383/bmj-2023-078378#section".to_owned()]
    );
}

#[test]
fn standalone_pdf_lands_in_the_selected_collection_and_follows_the_recognised_parent() {
    let fx = Fx::new("zn-par-standalone");
    fx.select(json!({ "kind": "collection", "key": "COLLAAA1" }));
    let seen_collections: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let recognized_for: RefCell<String> = RefCell::new(String::new());
    let rec = |d: &dyn SqlBackend, att_key: &str| -> CoreResult<()> {
        *recognized_for.borrow_mut() = att_key.to_owned();
        let att = get_item_detail(d, att_key)?.expect("attachment exists");
        *seen_collections.borrow_mut() = att.collections.clone();
        let input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "journalArticle",
            "title": "Recognized paper",
            "collections": ["COLLAAA1"]
        }))
        .unwrap();
        let p = create_item(d, &input, None, CreateItemOptions::default())?;
        let pk = p.data["key"].as_str().unwrap().to_owned();
        d.execute(
            "UPDATE items SET parent_key = ? WHERE key = ?",
            &[
                SqlValue::Text(pk.clone()),
                SqlValue::Text(att_key.to_owned()),
            ],
        )?;
        let mut patch = Map::new();
        patch.insert("parentItem".into(), Value::String(pk));
        patch_item_at(d, att_key, &patch, None)?;
        Ok(())
    };
    let ctx = fx.ctx_with(None, Some(&rec));

    let meta = json!({ "url": "https://arxiv.org/pdf/1234.pdf", "contentType": "application/pdf", "title": "1234.pdf" });
    let res = route_connector_api(
        &ctx,
        &raw_req(
            "/connector/saveStandaloneAttachment?sessionID=P1",
            PDF,
            &[
                ("Content-Type", "application/pdf"),
                ("X-Metadata", &meta.to_string()),
            ],
        ),
    )
    .unwrap();
    assert_eq!(res.status, 201);
    assert_eq!(json_of(&res), json!({ "canRecognize": true }));
    assert!(!recognized_for.borrow().is_empty());
    // before recognition the PDF sat in the collection selected in the UI
    assert_eq!(*seen_collections.borrow(), vec!["COLLAAA1".to_owned()]);

    let rec_res = route_connector_api(
        &ctx,
        &make_req(
            "POST",
            "/connector/getRecognizedItem",
            Some(json!({ "sessionID": "P1" })),
            &[],
        ),
    )
    .unwrap();
    assert_eq!(rec_res.status, 200);
    assert_eq!(
        json_of(&rec_res),
        json!({ "title": "Recognized paper", "itemType": "journalArticle" })
    );

    // the attachment is now a child of the recognised item
    let parent = find_top(&fx.db, "Recognized paper").unwrap();
    let parent_detail = get_item_detail(&fx.db, &key_of(&parent)).unwrap().unwrap();
    assert_eq!(
        parent_detail
            .children
            .iter()
            .map(|c| c.content_type.clone())
            .collect::<Vec<_>>(),
        vec![Some("application/pdf".to_owned())]
    );

    let unknown = route_connector_api(
        &ctx,
        &make_req(
            "POST",
            "/connector/getRecognizedItem",
            Some(json!({ "sessionID": "nope" })),
            &[],
        ),
    )
    .unwrap();
    assert_eq!(json_of(&unknown), json!({ "error": "SESSION_NOT_FOUND" }));
}

// ---------------------------------------------------------------- resolvers

#[test]
fn attachment_resolver_returns_the_attached_title_and_reports_failure_as_text() {
    let fx = Fx::new("zn-par-resolver");
    let mut no_doi = article_with("nodoi", "No doi here");
    no_doi.as_object_mut().unwrap().remove("DOI");
    no_doi["url"] = json!("");
    let saved = fx.post(
        "/connector/saveItems",
        save_body(vec![article(), no_doi], "R1"),
    );
    assert_eq!(saved.status, 201);

    let found = |d: &dyn SqlBackend, key: &str| -> CoreResult<Option<String>> {
        let k = store_web_attachment_with(
            d,
            &NativeFs,
            None,
            None,
            None,
            None,
            &StoreOpts {
                parent_key: Some(key),
                library_id: None,
                collection_key: None,
                bytes: &[1, 2, 3],
                url: "https://oa.example/paper.pdf",
                title: Some("oa.pdf"),
                content_type: "application/pdf",
                filename: Some("oa.pdf"),
            },
            None,
        )?;
        Ok(Some(k))
    };
    let nothing = |_d: &dyn SqlBackend, _key: &str| -> CoreResult<Option<String>> { Ok(None) };

    let ok_ctx = fx.ctx_with(Some(&found), None);
    let ok = route_connector_api(
        &ok_ctx,
        &make_req(
            "POST",
            "/connector/saveAttachmentFromResolver",
            Some(json!({ "sessionID": "R1", "itemID": "item1" })),
            &[],
        ),
    )
    .unwrap();
    assert_eq!(ok.status, 201);
    assert!(ok.headers["content-type"].contains("text/plain"));
    assert_eq!(String::from_utf8_lossy(&ok.body), "oa.pdf");

    let none_ctx = fx.ctx_with(Some(&nothing), None);
    let fail = route_connector_api(
        &none_ctx,
        &make_req(
            "POST",
            "/connector/saveAttachmentFromResolver",
            Some(json!({ "sessionID": "R1", "itemID": "item1" })),
            &[],
        ),
    )
    .unwrap();
    assert_eq!(fail.status, 500);
    assert_eq!(
        String::from_utf8_lossy(&fail.body),
        "Failed to save an attachment"
    );
}

// ---------------------------------------------------------------- updateSession

#[test]
fn update_session_moves_items_adds_tags_keeps_automatic_ones_and_edits_the_note_in_place() {
    let fx = Fx::new("zn-par-update");
    let saved = fx.post("/connector/saveItems", save_body(vec![article()], "U1"));
    assert_eq!(saved.status, 201);
    let key = key_of(&find_top(&fx.db, TITLE).unwrap());

    let upd = fx.post(
        "/connector/updateSession",
        json!({
            "sessionID": "U1",
            "target": "CCOLLAAA2",
            "tags": ["alpha", "beta, gamma"],
            "note": "My *comment*"
        }),
    );
    assert_eq!(upd.status, 200);
    assert_eq!(json_of(&upd), json!({}));
    let it = get_item_detail(&fx.db, &key).unwrap().unwrap();
    assert_eq!(it.collections, vec!["COLLAAA2"]);
    assert_eq!(
        tags_of(&it),
        vec![
            pair("alpha", 0),
            pair("beta, gamma", 0),
            pair("liver", 1),
            pair("transplant", 1)
        ]
    );
    let note = children(&fx.db, &key)
        .into_iter()
        .find(|k| k.item_type == "note" && k.d["note"].as_str().unwrap_or("").contains("comment"))
        .expect("user note");
    assert_eq!(note.d["note"], "<p>My *comment*</p>");

    // later change: back to the library, other tags, edited note -> the same note item is updated
    fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "U1", "target": "L1", "tags": ["alpha"], "note": "Edited" }),
    );
    let it = get_item_detail(&fx.db, &key).unwrap().unwrap();
    assert!(it.collections.is_empty());
    assert_eq!(
        it.tags.iter().map(|t| t.tag.as_str()).collect::<Vec<_>>(),
        vec!["alpha", "liver", "transplant"]
    );
    let notes: Vec<Kid> = children(&fx.db, &key)
        .into_iter()
        .filter(|k| k.item_type == "note" && k.deleted == 0)
        .collect();
    let mut texts: Vec<String> = notes
        .iter()
        .map(|n| n.d["note"].as_str().unwrap().to_owned())
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["<p>Edited</p>", "<p>Translator note</p>"]);
    let edited = notes
        .iter()
        .find(|n| n.d["note"] == "<p>Edited</p>")
        .unwrap();
    assert_eq!(edited.key, note.key);

    // an erased note is removed (the translator's own note stays)
    fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "U1", "target": "L1", "tags": [], "note": "" }),
    );
    let after: Vec<String> = children(&fx.db, &key)
        .into_iter()
        .filter(|k| k.item_type == "note" && k.deleted == 0)
        .map(|n| n.d["note"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(after, vec!["<p>Translator note</p>"]);
    let it = get_item_detail(&fx.db, &key).unwrap().unwrap();
    assert_eq!(
        it.tags.iter().map(|t| t.tag.as_str()).collect::<Vec<_>>(),
        vec!["liver", "transplant"]
    );
}

#[test]
fn update_session_reports_an_unknown_session() {
    let fx = Fx::new("zn-par-updunk");
    let r = fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "zzz", "target": "L1" }),
    );
    assert_eq!(json_of(&r), json!({ "error": "SESSION_NOT_FOUND" }));
}

#[test]
fn a_snapshot_and_its_page_follow_the_session_target_and_tags() {
    let fx = Fx::new("zn-par-snapfollow");
    let snap = fx.post(
        "/connector/saveSnapshot",
        json!({ "sessionID": "U3", "url": "https://example.org/p", "title": "Page" }),
    );
    assert_eq!(snap.status, 201);
    let upd = fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "U3", "target": "CCOLLAAA1", "tags": ["web"], "note": "" }),
    );
    assert_eq!(upd.status, 200);
    let page = find_top(&fx.db, "Page").unwrap();
    assert_eq!(page.collections, vec!["COLLAAA1"]);
    assert_eq!(tags_of(&page), vec![pair("web", 0)]);

    // the attachment saved with the snapshot belongs to the same top-level item, so it moves with the page
    let sf = fx.post(
        "/connector/saveSingleFile",
        json!({
            "sessionID": "U3",
            "snapshotContent": "<html><body>p</body></html>",
            "url": "https://example.org/p",
            "title": "Snapshot"
        }),
    );
    assert_eq!(sf.status, 201);
    let kids = children(&fx.db, &key_of(&page));
    assert_eq!(kids.len(), 1);
    assert_eq!(kids[0].d["contentType"], "text/html");
    let upd2 = fx.post(
        "/connector/updateSession",
        json!({ "sessionID": "U3", "target": "L1", "tags": [], "note": "" }),
    );
    assert_eq!(upd2.status, 200);
    let page = get_item_detail(&fx.db, &key_of(&page)).unwrap().unwrap();
    assert!(page.collections.is_empty());
    assert_eq!(page.children.len(), 1);
}

// ---------------------------------------------------------------- import

#[test]
fn import_ris_lands_in_the_selected_collection_with_its_keyword_tag() {
    let fx = Fx::new("zn-par-import");
    fx.select(json!({ "kind": "collection", "key": "COLLAAA1" }));
    let ris = "TY  - JOUR\nTI  - Imported via RIS\nAU  - Doe, John\nPY  - 2021\nJO  - Journal of Tests\nKW  - imported\nER  - \n";
    let res = fx.send(raw_req(
        "/connector/import?session=I1",
        ris.as_bytes(),
        &[("Content-Type", "application/x-research-info-systems")],
    ));
    assert_eq!(res.status, 201);
    let out = json_of(&res);
    assert_eq!(out.as_array().unwrap().len(), 1);
    assert_eq!(out[0]["title"], "Imported via RIS");
    assert_eq!(out[0]["itemType"], "journalArticle");
    let it = find_top(&fx.db, "Imported via RIS").unwrap();
    assert_eq!(it.collections, vec!["COLLAAA1"]);
    assert_eq!(tags_of(&it), vec![pair("imported", 1)]);

    let bad = fx.send(raw_req(
        "/connector/import?session=I2",
        b"not a bibliography",
        &[("Content-Type", "text/plain")],
    ));
    assert_eq!(bad.status, 400);
}

// ---------------------------------------------------------------- origin matrix and snapshot SSRF

#[test]
fn saves_from_cross_site_null_origin_and_word_processor_pages_are_refused() {
    let fx = Fx::new("zn-par-matrix");
    let save = |extra: &[(&str, &str)], sid: &str, title: &str| {
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        for (k, v) in extra {
            headers.insert((*k).to_owned(), (*v).to_owned());
        }
        fx.send(ApiRequest {
            method: "POST".into(),
            path: "/connector/saveItems".into(),
            query: BTreeMap::new(),
            headers,
            body: Some(
                serde_json::to_vec(&save_body(vec![article_with("i", title)], sid)).unwrap(),
            ),
        })
    };

    assert_eq!(
        save(&[("Sec-Fetch-Site", "cross-site")], "M1", "Cross site").status,
        403
    );
    assert_eq!(
        save(&[("Sec-Fetch-Site", "same-site")], "M2", "Same site").status,
        403
    );
    assert_eq!(save(&[("Origin", "null")], "M3", "Null origin").status, 403);
    assert_eq!(
        save(
            &[("Origin", "https://docs.google.com")],
            "M4",
            "Word processor"
        )
        .status,
        403
    );
    for refused in ["Cross site", "Same site", "Null origin", "Word processor"] {
        assert!(find_top(&fx.db, refused).is_none(), "{refused} was saved");
    }

    // the extension itself, and a plain local client, are allowed
    assert_eq!(
        save(
            &[("Origin", "chrome-extension://abcdef")],
            "M5",
            "From the extension"
        )
        .status,
        201
    );
    assert_eq!(
        save(&[("Sec-Fetch-Site", "none")], "M6", "Typed in").status,
        201
    );
    assert!(find_top(&fx.db, "From the extension").is_some());
    assert!(find_top(&fx.db, "Typed in").is_some());
}

#[test]
fn a_snapshot_session_never_fetches_loopback_file_or_foreign_urls() {
    let fx = Fx::new("zn-par-snapssrf");
    let snap = fx.post(
        "/connector/saveSnapshot",
        json!({ "sessionID": "W9", "url": "https://example.org/a/page", "title": "An example page" }),
    );
    assert_eq!(snap.status, 201);
    for url in [
        "http://127.0.0.1:23119/connector/ping",
        "file:///C:/Windows/win.ini",
        "https://evil.example/",
    ] {
        let r = fx.post(
            "/connector/saveSingleFile",
            json!({ "sessionID": "W9", "snapshotContent": "", "url": url }),
        );
        assert!(r.status >= 400, "{url}: {}", r.status);
    }
    assert!(fx.http.calls.borrow().is_empty());
    let page = find_top(&fx.db, "An example page").unwrap();
    assert!(children(&fx.db, &key_of(&page)).is_empty());
}

// ---------------------------------------------------------------- group libraries

/// A group with a collection below another one. Returns its library id.
fn add_group(fx: &Fx, editable: bool, files_editable: bool) -> i64 {
    let group = GroupInfo { group_id: 777, name: "Lab".into(), editable, files_editable, version: 1 };
    let id = upsert_group_library(&fx.db, &group).unwrap().id;
    fx.db
        .execute_batch(&format!(
            "INSERT INTO collections(key, name, library_id) VALUES('GROUPCO1', 'Papers', {id});
             INSERT INTO collections(key, name, parent_key, library_id) VALUES('GROUPCO2', 'Theory', 'GROUPCO1', {id});"
        ))
        .unwrap();
    id
}

/// `type title` of every item of a library, sorted.
fn items_in(fx: &Fx, library_id: i64) -> Vec<String> {
    let sql = "SELECT item_type || ' ' || COALESCE(title, '') AS t FROM items WHERE library_id = ? AND deleted = 0 ORDER BY t";
    let rows = fx.db.query_rows(sql, &[SqlValue::Integer(library_id)]).unwrap();
    rows.iter().map(|row| row.get_str("t").unwrap().trim().to_owned()).collect()
}

fn paper(session: &str) -> Value {
    let item = json!({ "id": "p1", "itemType": "journalArticle", "title": "A paper", "attachments": [], "notes": [] });
    save_body(vec![item], session)
}

fn send_pdf(fx: &Fx, session: &str, parent: &str, title: &str) -> ApiResponse {
    let meta = json!({ "sessionID": session, "parentItemID": parent, "id": title, "title": title, "url": "https://example.org/a.pdf" });
    fx.send(raw_req(
        "/connector/saveAttachment",
        b"%PDF-1.4 a",
        &[("Content-Type", "application/pdf"), ("X-Metadata", &meta.to_string())],
    ))
}

#[test]
fn the_targets_are_the_collections_of_every_library_that_takes_items() {
    let fx = Fx::new("zn-par-gtargets");
    let group = add_group(&fx, true, false);
    let root = format!("L{group}");
    fx.select(json!({ "kind": "library", "libraryId": group }));
    let answer = json_of(&fx.post("/connector/getSelectedCollection", json!({})));
    assert_eq!(answer["libraryID"], group);
    assert_eq!((&answer["id"], &answer["name"], &answer["libraryName"]), (&Value::Null, &json!("Lab"), &json!("Lab")));
    assert_eq!((&answer["filesEditable"], answer.get("notice")), (&json!(false), None));
    let targets: Vec<_> = answer["targets"].as_array().unwrap().iter().map(|t| {
        (t["id"].as_str().unwrap(), t["level"].as_i64().unwrap(), t["filesEditable"].as_bool().unwrap())
    }).collect();
    assert_eq!(targets[0], ("L1", 0, true));
    assert_eq!(targets[targets.len() - 3..], [(root.as_str(), 0, false), ("CGROUPCO1", 1, false), ("CGROUPCO2", 2, false)]);
    assert!(answer["tags"].get("L1").is_some() && answer["tags"].get(&root).is_some());

    fx.select(json!({ "kind": "collection", "key": "GROUPCO2" }));
    let answer = json_of(&fx.post("/connector/getSelectedCollection", json!({})));
    assert_eq!((&answer["id"], &answer["name"], &answer["libraryName"]), (&json!("CGROUPCO2"), &json!("Theory"), &json!("Lab")));

    // A read-only group is not offered, and saves go to My Library.
    make_read_only(&fx);
    let answer = json_of(&fx.post("/connector/getSelectedCollection", json!({})));
    assert_eq!((&answer["id"], &answer["libraryID"]), (&Value::Null, &json!(1)));
    assert!(answer["notice"].as_str().unwrap().contains("Lab"));
    assert!(answer["targets"].as_array().unwrap().iter().all(|t| t["id"] != root.as_str() && t["id"] != "CGROUPCO1"));
}

fn make_read_only(fx: &Fx) {
    fx.db.execute("UPDATE libraries SET editable = 0 WHERE group_id = 777", &[]).unwrap();
}

#[test]
fn saves_go_into_the_group_that_is_open() {
    let fx = Fx::new("zn-par-gsave");
    let group = add_group(&fx, true, true);
    fx.select(json!({ "kind": "library", "libraryId": group }));
    assert_eq!(fx.post("/connector/saveItems", paper("G1")).status, 201);
    assert_eq!(send_pdf(&fx, "G1", "p1", "PDF").status, 201);
    let page = json!({ "sessionID": "G2", "url": "https://example.org/p", "title": "Page" });
    assert_eq!(fx.post("/connector/saveSnapshot", page).status, 201);
    let import = raw_req("/connector/import?session=G3", b"TY  - JOUR\nTI  - Imported\nER  - \n", &[]);
    assert_eq!(fx.send(import).status, 201);
    let meta = json!({ "sessionID": "G4", "title": "Alone", "url": "https://example.org/b.pdf" }).to_string();
    let pdf = [("Content-Type", "application/pdf"), ("X-Metadata", meta.as_str())];
    assert_eq!(fx.send(raw_req("/connector/saveStandaloneAttachment", b"%PDF-1.4 b", &pdf)).status, 201);
    assert_eq!(
        items_in(&fx, group),
        ["attachment Alone", "attachment PDF", "journalArticle A paper", "journalArticle Imported", "webpage Page"]
    );
    assert!(items_in(&fx, 1).is_empty());

    fx.select(json!({ "kind": "collection", "key": "GROUPCO2" }));
    assert_eq!(fx.post("/connector/saveItems", save_body(vec![article()], "G5")).status, 201);
    assert_eq!(find_top(&fx.db, TITLE).unwrap().collections, ["GROUPCO2"]);
    assert!(items_in(&fx, 1).is_empty());
}

#[test]
fn another_library_as_the_target_moves_the_save_with_its_files_and_the_users_note() {
    let fx = Fx::new("zn-par-gmove");
    let group = add_group(&fx, true, true);
    assert_eq!(fx.post("/connector/saveItems", paper("M1")).status, 201);
    assert_eq!(send_pdf(&fx, "M1", "p1", "First").status, 201);
    let update = |target: &str, note: &str| {
        let body = json!({ "sessionID": "M1", "target": target, "tags": ["new"], "note": note });
        assert_eq!(fx.post("/connector/updateSession", body).status, 200);
    };
    update("L1", "mine");
    let before = key_of(&find_top(&fx.db, "A paper").unwrap());

    update("CGROUPCO1", "mine");
    assert!(items_in(&fx, 1).is_empty());
    let moved = find_top(&fx.db, "A paper").unwrap();
    assert_eq!((moved.collections.as_slice(), tags_of(&moved)), (&["GROUPCO1".to_owned()][..], vec![pair("new", 0)]));
    assert_ne!(key_of(&moved), before);
    assert!(moved.data["relations"].as_object().is_none_or(|r| r.is_empty()));

    // A file that arrives later goes to the paper in the group, and the user's note stays one note.
    assert_eq!(send_pdf(&fx, "M1", "p1", "Second").status, 201);
    update("CGROUPCO1", "changed");
    let kids = children(&fx.db, &key_of(&moved));
    let notes: Vec<_> = kids.iter().filter(|k| k.item_type == "note" && k.deleted == 0).map(|k| k.d["note"].clone()).collect();
    assert_eq!(notes, ["<p>changed</p>"]);
    let files = fx.db.query_rows("SELECT path FROM attachments ORDER BY path", &[]).unwrap();
    assert_eq!(files.len(), 2);
    let storage = fx._dir.0.join("storage");
    let paths = files.iter().map(|row| std::path::Path::new(row.get_str("path").unwrap()));
    assert!(paths.clone().all(|path| path.is_file() && path.starts_with(&storage)), "{:?}", paths.collect::<Vec<_>>());
    let session = fx.sessions.get("M1").unwrap();
    assert!(session.lock().unwrap().get_item("Second").is_some(), "the Connector asks for the file by its own id");

    update("L1", "changed");
    assert!(items_in(&fx, group).is_empty());
    assert_eq!(items_in(&fx, 1).len(), 4);
}

#[test]
fn a_group_without_files_gets_the_item_and_a_read_only_group_gets_nothing() {
    let fx = Fx::new("zn-par-gnofiles");
    let group = add_group(&fx, true, false);
    fx.select(json!({ "kind": "library", "libraryId": group }));
    assert_eq!(fx.post("/connector/saveItems", paper("N1")).status, 201);
    assert_eq!(send_pdf(&fx, "N1", "p1", "PDF").status, 200);
    let page = json!({ "sessionID": "N3", "url": "https://example.org/p", "title": "Page" });
    assert_eq!(fx.post("/connector/saveSnapshot", page).status, 201);
    let copy = json!({ "sessionID": "N3", "snapshotContent": "<p>p</p>", "url": "https://example.org/p", "title": "Copy" });
    assert_eq!(fx.post("/connector/saveSingleFile", copy).status, 200);
    assert_eq!(items_in(&fx, group), ["journalArticle A paper", "webpage Page"]);

    // A PDF alone needs a library that takes files. It stays when the group is picked afterwards.
    let meta = json!({ "sessionID": "N2", "title": "Alone", "url": "https://example.org/b.pdf" }).to_string();
    let pdf = [("Content-Type", "application/pdf"), ("X-Metadata", meta.as_str())];
    assert_eq!(fx.send(raw_req("/connector/saveStandaloneAttachment", b"%PDF-1.4 b", &pdf)).status, 201);
    let target = format!("L{group}");
    let update = json!({ "sessionID": "N2", "target": target, "tags": ["qubits"] });
    assert_ne!(fx.post("/connector/updateSession", update).status, 200);
    assert_eq!(items_in(&fx, 1), ["attachment Alone"]);
    let tagged = "SELECT i.title FROM items i JOIN item_tags t ON t.item_key = i.key WHERE t.tag = 'qubits'";
    assert_eq!(fx.db.query_rows(tagged, &[]).unwrap().len(), 1, "the tags are there all the same");

    make_read_only(&fx);
    assert_eq!(fx.post("/connector/saveItems", save_body(vec![article()], "N4")).status, 201);
    assert!(items_in(&fx, 1).contains(&format!("journalArticle {TITLE}")));
    assert_eq!(items_in(&fx, group).len(), 2);
}

/// The linked files folder is for My Library only: the members of a group could not open a linked file.
#[test]
fn a_file_goes_into_the_linked_files_folder_but_not_in_a_group() {
    let fx = Fx::new("zn-par-glinked");
    let group = add_group(&fx, true, true);
    let linked = fx._dir.0.join("Papers");
    let config = json!({ "storage": { "dir": linked, "linked": true, "auto": true } });
    std::fs::write(fx._dir.0.join("zotero-next.config.json"), config.to_string()).unwrap();
    let save = |selection: Value, title: &str| {
        fx.select(selection);
        let url = format!("https://example.org/{title}.pdf");
        let meta = json!({ "sessionID": title, "title": title, "url": url }).to_string();
        let pdf = [("Content-Type", "application/pdf"), ("X-Metadata", meta.as_str())];
        assert_eq!(fx.send(raw_req("/connector/saveStandaloneAttachment", PDF, &pdf)).status, 201);
        let sql = "SELECT a.path FROM attachments a JOIN items i ON i.key = a.item_key WHERE i.title = ?";
        PathBuf::from(fx.db.query_rows(sql, &[SqlValue::Text(title.to_owned())]).unwrap()[0].get_str("path").unwrap())
    };
    let mine = save(json!({ "kind": "library" }), "mine");
    assert!(mine.starts_with(&linked), "{mine:?}");
    let shared = save(json!({ "kind": "library", "libraryId": group }), "shared");
    assert!(shared.starts_with(fx._dir.0.join("storage")), "{shared:?}");
}
