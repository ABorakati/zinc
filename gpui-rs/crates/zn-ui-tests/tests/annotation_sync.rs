//! The tags of a highlight survive the whole way: zotero.org, the library, an edit in the reader, and
//! back. Annotations that belong to the PDF file stay as they are.
//!
//! zotero.org is a stand-in in memory that checks tags as the real one does. The sync and the reader
//! are the real code.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Entity, TestAppContext};
use serde_json::{json, Map, Value};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::annotations::get_annotations;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;
use zn_sync::websync::client::{ClientOptions, ZoteroWebClient};
use zn_sync::websync::pull::{pull_once, PullContext};
use zn_sync::websync::push::{push_once, PushContext};
use zn_sync::websync::state::{set_state, set_sync_mode, SyncModeName};
use zn_test_fixtures::{find_repo_demo_pdf, EnvIsolationGuard, TempLibraryFixture};
use zn_ui_reader::{AnnotationPopupAction, ReaderAnnotation, ReaderView};
use zn_ui_tests::ZnTestHarness;

const PDF: &str = "PDFATT01";
const MARK: &str = "MARKTAG1";

#[derive(Default)]
struct Objects {
    version: i64,
    items: BTreeMap<String, Map<String, Value>>,
    /// Every object that was sent, as it was sent.
    sent: Vec<Map<String, Value>>,
    refused: Vec<String>,
}

#[derive(Clone, Default)]
struct ZoteroOrg(Arc<Mutex<Objects>>);

impl ZoteroOrg {
    fn put(&self, item: Value) {
        let mut all = self.0.lock().unwrap();
        all.version += 1;
        let mut item = item.as_object().unwrap().clone();
        item.insert("version".into(), json!(all.version));
        all.items.insert(item["key"].as_str().unwrap().to_owned(), item);
    }

    fn tags(&self, key: &str) -> Value {
        let mut tags = self.0.lock().unwrap().items[key]["tags"].clone();
        tags.as_array_mut().unwrap().sort_by_key(|tag| tag["tag"].as_str().unwrap().to_owned());
        tags
    }

    fn field(&self, key: &str, field: &str) -> Value {
        self.0.lock().unwrap().items[key][field].clone()
    }

    fn take_sent(&self) -> Vec<Map<String, Value>> {
        std::mem::take(&mut self.0.lock().unwrap().sent)
    }

    fn refused(&self) -> Vec<String> {
        self.0.lock().unwrap().refused.clone()
    }
}

/// zotero.org refuses an object with a tag that has anything but `tag` and `type`.
fn tag_error(item: &Map<String, Value>) -> Option<String> {
    let tags = item.get("tags")?.as_array()?;
    let known = |name: &&String| *name == "tag" || *name == "type";
    let bad = tags.iter().flat_map(|tag| tag.as_object().unwrap().keys()).find(|name| !known(name))?;
    Some(format!("Invalid tag property '{bad}'"))
}

impl HttpBackend for ZoteroOrg {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let mut all = self.0.lock().unwrap();
        let (path, query) = req.url.split_once('?').unwrap_or((&req.url, ""));
        let param = |name: &str| {
            let found = query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='));
            found.map(|v| v.replace("%2C", ","))
        };
        let body = if req.method == "POST" {
            let objects: Vec<Map<String, Value>> = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
            let version = all.version + 1;
            let (mut done, mut failed) = (Map::new(), Map::new());
            for (at, object) in objects.into_iter().enumerate() {
                let key = object["key"].as_str().unwrap().to_owned();
                all.sent.push(object.clone());
                if let Some(message) = tag_error(&object) {
                    all.refused.push(message.clone());
                    failed.insert(at.to_string(), json!({ "key": key, "code": 400, "message": message }));
                    continue;
                }
                all.version = version;
                let item = all.items.entry(key.clone()).or_default();
                item.extend(object);
                item.insert("version".into(), json!(version));
                done.insert(at.to_string(), json!({ "key": key, "version": version }));
            }
            json!({ "successful": done, "unchanged": {}, "failed": failed })
        } else if path.ends_with("/deleted") {
            json!({ "items": [], "collections": [] })
        } else if path.ends_with("/collections") {
            if param("format").is_some() { json!({}) } else { json!([]) }
        } else if param("format").as_deref() == Some("versions") {
            let since: i64 = param("since").map_or(0, |v| v.parse().unwrap());
            let new = all.items.iter().filter(|(_, item)| item["version"].as_i64().unwrap() > since);
            new.map(|(key, item)| (key.clone(), item["version"].clone())).collect::<Map<_, _>>().into()
        } else {
            let keys = param("itemKey").unwrap();
            let found = keys.split(',').filter_map(|key| all.items.get(key));
            found.map(|item| json!({ "key": item["key"], "version": item["version"], "data": item })).collect()
        };
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::from([("Last-Modified-Version".to_owned(), all.version.to_string())]),
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}

fn sync(db: &RusqliteBackend, server: &ZoteroOrg) {
    let mut options = ClientOptions::with_key_getter(Arc::new(|| Ok(Some("key".to_owned()))));
    options.base = Arc::new(|| "http://server".to_owned());
    options.sleep = Arc::new(|_| {});
    let client = &ZoteroWebClient::new(options);
    pull_once(&PullContext {
        db, fs: &NativeFs, http: server, client, user_id: 7, ref_lib: None, data_dir: "/nowhere",
        files_config: None, zotero_base: None, now_iso: None,
    })
    .expect("receive");
    push_once(&PushContext {
        db, fs: &NativeFs, http: server, client, user_id: 7, ref_lib: None, data_dir: "/nowhere",
        own_storage_dir: None, files_config: None, zotero_base: None, now_iso: None,
    })
    .expect("send");
}

fn highlight(tags: Value) -> Value {
    json!({
        "key": MARK, "itemType": "annotation", "parentItem": PDF, "annotationType": "highlight",
        "annotationText": "quoted words", "annotationComment": "", "annotationColor": "#ffd400",
        "annotationPageLabel": "1", "annotationSortIndex": "00000|000412|00172", "annotationAuthorName": "",
        "annotationPosition": "{\"pageIndex\":0,\"rects\":[[72,604.123,301.457,616.891]]}",
        "dateAdded": "2026-01-01T00:00:00Z", "dateModified": "2026-01-01T00:00:00Z",
        "tags": tags, "relations": {}
    })
}

/// A library that has received a PDF and a highlight with `tags` from zotero.org.
fn received(fixture: &TempLibraryFixture, tags: Value) -> ZoteroOrg {
    let server = ZoteroOrg::default();
    server.put(json!({
        "key": PDF, "itemType": "attachment", "linkMode": "imported_url", "contentType": "application/pdf",
        "title": "paper.pdf", "filename": "paper.pdf", "tags": [], "collections": [], "relations": {},
        "dateAdded": "2026-01-01T00:00:00Z", "dateModified": "2026-01-01T00:00:00Z"
    }));
    server.put(highlight(tags));
    let db = fixture.open_db().unwrap();
    set_sync_mode(&db, SyncModeName::ZoteroOrg).unwrap();
    set_state(&db, "web_bound_user_id", Some("7")).unwrap();
    sync(&db, &server);
    assert!(server.take_sent().is_empty());
    server
}

struct Open {
    reader: Entity<ReaderView>,
    _harness: ZnTestHarness,
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..12 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(500));
    }
    cx.run_until_parked();
}

fn open_reader(cx: &mut TestAppContext, fixture: &TempLibraryFixture) -> Open {
    cx.executor().allow_parking();
    let harness = cx.update(|cx| ZnTestHarness::from_fixture(fixture, cx)).expect("open the library");
    let pdf = find_repo_demo_pdf().expect("the demo PDF").to_string_lossy().into_owned();
    let reader = cx.update(|cx| harness.mount_reader(PDF, "paper.pdf", Some(pdf), cx));
    for _ in 0..50 {
        cx.run_until_parked();
        if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    settle(cx);
    Open { reader, _harness: harness }
}

fn shown(cx: &mut TestAppContext, open: &Open) -> ReaderAnnotation {
    let all = cx.read(|cx| open.reader.read(cx).annotations_for_test());
    all.into_iter().find(|a| a.id == MARK).expect("the annotation is shown")
}

fn act(cx: &mut TestAppContext, open: &Open, action: AnnotationPopupAction) {
    open.reader.update(cx, |view, cx| view.annotation_action_for_test(action, cx));
    settle(cx);
}

fn comment(cx: &mut TestAppContext, open: &Open, text: &str) {
    open.reader.update(cx, |view, cx| view.set_annotation_comment_for_test(MARK, text, cx));
    settle(cx);
}

fn two_tags() -> Value {
    json!([{ "tag": "from-title", "type": 1 }, { "tag": "methods" }])
}

#[gpui::test]
fn a_new_comment_on_a_received_highlight_keeps_its_tags(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("annotation-sync-comment").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = received(&fixture, two_tags());

    let open = open_reader(cx, &fixture);
    comment(cx, &open, "mine");
    sync(&fixture.open_db().unwrap(), &server);

    assert_eq!(server.field(MARK, "annotationComment"), "mine");
    assert_eq!(server.tags(MARK), two_tags());
    assert_eq!(shown(cx, &open).tags, ["from-title", "methods"], "the reader shows them");
    let sent = server.take_sent();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].contains_key("tags"), "nobody changed the tags: {sent:?}");
}

#[gpui::test]
fn tags_given_and_taken_away_in_the_reader_reach_zotero_org(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("annotation-sync-tags").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = received(&fixture, two_tags());
    let open = open_reader(cx, &fixture);

    let (id, tag) = (MARK.to_owned(), "key".to_owned());
    act(cx, &open, AnnotationPopupAction::AddTag { id, tag });
    sync(&fixture.open_db().unwrap(), &server);
    assert_eq!(server.refused(), [""; 0]);
    assert_eq!(server.tags(MARK), json!([{ "tag": "from-title", "type": 1 }, { "tag": "key" }, { "tag": "methods" }]));

    let (id, tag) = (MARK.to_owned(), "methods".to_owned());
    act(cx, &open, AnnotationPopupAction::RemoveTag { id, tag });
    sync(&fixture.open_db().unwrap(), &server);
    assert_eq!(server.tags(MARK), json!([{ "tag": "from-title", "type": 1 }, { "tag": "key" }]));
}

#[gpui::test]
fn a_highlight_received_by_an_older_version_keeps_its_tags(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("annotation-sync-old").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = received(&fixture, two_tags());
    let db = fixture.open_db().unwrap();
    // Zinc 0.10.3 stored the tags as zotero.org writes them.
    db.execute_batch("INSERT INTO sync_flags(name) VALUES('suppress')").unwrap();
    db.execute(
        "UPDATE annotations SET data = json_set(data, '$.tags', json(?)) WHERE key = ?",
        &[SqlValue::Text(two_tags().to_string()), SqlValue::Text(MARK.to_owned())],
    )
    .unwrap();
    db.execute_batch("DELETE FROM sync_flags").unwrap();

    let open = open_reader(cx, &fixture);
    sync(&db, &server);
    assert!(server.take_sent().is_empty(), "an unchanged highlight is not sent");
    comment(cx, &open, "mine");
    sync(&db, &server);

    assert_eq!(server.field(MARK, "annotationComment"), "mine");
    assert_eq!(server.tags(MARK), two_tags());
    assert_eq!(shown(cx, &open).tags, ["from-title", "methods"]);
}

#[gpui::test]
fn an_annotation_of_the_pdf_cannot_be_changed_in_the_reader(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("annotation-sync-external").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    received(&fixture, two_tags());
    let db = fixture.open_db().unwrap();
    db.execute(
        "UPDATE annotations SET data = json_set(data, '$.isExternal', json('true'))",
        &[],
    )
    .unwrap();
    let before = get_annotations(&db, PDF).unwrap();
    let open = open_reader(cx, &fixture);
    let was = shown(cx, &open);

    let id = || MARK.to_owned();
    for action in [
        AnnotationPopupAction::SetColor { id: id(), color: "#2ea8e5".into() },
        AnnotationPopupAction::AddTag { id: id(), tag: "key".into() },
        AnnotationPopupAction::RemoveTag { id: id(), tag: "methods".into() },
        AnnotationPopupAction::StartEditComment(id()),
        AnnotationPopupAction::Delete(id()),
    ] {
        act(cx, &open, action);
    }
    comment(cx, &open, "mine");

    assert_eq!(shown(cx, &open), was);
    assert_eq!(get_annotations(&db, PDF).unwrap(), before);
    let card = cx.read(|cx| open.reader.read(cx).annotation_card_for_test());
    assert!(!card.is_some_and(|(_, editing)| editing));
    let state = open._harness.state.clone();
    open.reader.update(cx, |view, cx| view.annotation_action_for_test(AnnotationPopupAction::Delete(id()), cx));
    let said = cx.read(|cx| state.read(cx).toasts.iter().any(|toast| toast.title.contains("part of the PDF")));
    assert!(said, "the reader says why");
}
