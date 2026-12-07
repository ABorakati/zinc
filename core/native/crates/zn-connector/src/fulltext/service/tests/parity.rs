//! Parity tests for `core/test/fulltext/fulltext.test.ts`, `permissions.test.ts` and the API rows of
//! `login.test.ts`: what the Find Full Text service writes, how it maps engine outcomes, its settings,
//! institution search and sign-in. The engine is scripted (the TS tests need the real WASM engine).

use super::*;
use crate::fulltext::login::{
    BannerPatch, BridgeCookie, BrowserBridge, BrowserLoadRequest, BrowserLoadResult, CapturedPdf,
    FinishMode, LoginRequest, LoginSession, LoginUserAction,
};
use serde_json::json;
use std::rc::Rc;
use zn_base::traits::HttpResponse;

const DOI: &str = "10.1371/journal.pmed.1000097";
const PDF_URL: &str = "https://oa.example.test/paper.pdf";
const ARTICLE_URL: &str = "https://www.nature.com/articles/s41586-020-2649-2";
const IDP_URL: &str = "https://login.openathens.net/auth/x";

// ---------------------------------------------------------------- fakes

/// Answers each step with the next scripted envelope, records every step input and classifies login
/// pages by URL.
struct RecEngine {
    steps: VecDeque<String>,
    inputs: Rc<RefCell<Vec<Value>>>,
}

impl RecEngine {
    fn new(steps: Vec<String>) -> (Self, Rc<RefCell<Vec<Value>>>) {
        let inputs = Rc::new(RefCell::new(Vec::new()));
        (
            Self {
                steps: steps.into(),
                inputs: inputs.clone(),
            },
            inputs,
        )
    }
}

impl FulltextEngineBackend for RecEngine {
    fn step_json(&mut self, in_json: &str) -> Result<String, EngineBridgeError> {
        self.inputs
            .borrow_mut()
            .push(serde_json::from_str(in_json).unwrap());
        Ok(self.steps.pop_front().unwrap_or_else(|| {
            r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#
                .to_owned()
        }))
    }
    fn inspect_json(&mut self, meta: &str, _body: &[u8]) -> Result<String, EngineBridgeError> {
        let v: Value = serde_json::from_str(meta).unwrap();
        let expect = v["spec"]["expect"].as_str().unwrap_or("none");
        Ok(json!({ "ok": { "expect": expect } }).to_string())
    }
    fn login_state_json(&mut self, url: &str, _html: &str) -> Result<String, EngineBridgeError> {
        let state = if url.contains("nature.com/articles") {
            "landed"
        } else {
            "pending"
        };
        Ok(json!({ "ok": { "state": state } }).to_string())
    }
    fn reset_engine(&mut self) -> Result<(), EngineBridgeError> {
        Ok(())
    }
    fn reinit_engine(&mut self) -> Result<(), EngineBridgeError> {
        Ok(())
    }
    fn reinit_pure(&mut self) -> Result<(), EngineBridgeError> {
        Ok(())
    }
}

fn envelope(effects: Value) -> String {
    json!({ "ok": { "effects": effects, "next_timer": null, "more": false, "ignored": [], "stats": {} } })
        .to_string()
}

fn run_finished(items: Value) -> String {
    envelope(json!([{
        "type": "run_finished",
        "run": 1,
        "report": { "run": 1, "counts": {}, "items": items, "ledger": {} }
    }]))
}

fn service_with(fs: &MemFs, steps: Vec<String>) -> (FulltextService, Rc<RefCell<Vec<Value>>>) {
    let (engine, inputs) = RecEngine::new(steps);
    let svc = FulltextService::new(
        fs,
        "/mem/data",
        None,
        None,
        None,
        Some(WasmHost::new(Box::new(engine))),
    );
    (svc, inputs)
}

fn insert_article(db: &RusqliteBackend, key: &str, library: i64) {
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
         VALUES(?, 'journalArticle', NULL, ?, 'Cold-stored whole blood', ?, '2024-01-01', '2024-01-01')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(library),
            SqlValue::Text(
                json!({
                    "title": "Cold-stored whole blood",
                    "DOI": DOI,
                    "date": "2009-07-21",
                    "creators": [{ "creatorType": "author", "lastName": "Moher", "firstName": "David" }]
                })
                .to_string(),
            ),
        ],
    )
    .unwrap();
}

fn pdf_http() -> MockHttp<impl Fn(&HttpRequest) -> CoreResult<HttpResponse>> {
    MockHttp(|_: &HttpRequest| {
        let mut h = BTreeMap::new();
        h.insert("content-type".into(), "application/pdf".into());
        Ok(HttpResponse {
            status: 200,
            headers: h,
            body: b"%PDF-1.4\nhello".to_vec(),
        })
    })
}

fn http_status(res: CoreResult<impl std::fmt::Debug>) -> Option<u16> {
    match res {
        Err(CoreError::Http { status, .. }) => Some(status),
        _ => None,
    }
}

// ---------------------------------------------------------------- the open access hit

#[test]
fn an_open_access_hit_attaches_the_pdf_writes_the_rows_and_leaves_no_temp_slots() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    insert_article(&db, "ITEM0001", 1);

    let step1 = envelope(json!([{
        "type": "http", "op": 10, "run": 1, "item": 1, "route": "oa",
        "req": { "method": "get", "url": PDF_URL, "headers": {}, "ua": "default", "timeout_ms": 5000, "follow_redirects": true, "max_bytes": 100000 },
        "retain": "pdf", "inspect": { "expect": "pdf" }
    }]));
    let step2 = envelope(json!([{
        "type": "save_pdf", "op": 11, "run": 1, "item": 1,
        "req": { "item": 1, "body": { "handle": 1, "len": 14 }, "trim_prefix": 0, "version": "published", "url_to_store": PDF_URL, "route": "oa", "source": "openalex" }
    }]));
    let step3 = run_finished(json!([{
        "item": 1, "key": "1/ITEM0001",
        "outcome": { "kind": "saved", "route": "oa", "source": "openalex", "version": "published", "url": PDF_URL, "attachment_key": "1/SAVED" }
    }]));
    let (mut svc, _inputs) = service_with(&fs, vec![step1, step2, step3]);

    let job_id = svc
        .start(&db, &fs, &clock, None, &["ITEM0001".into()], true)
        .unwrap();
    let mut extracted = Vec::new();
    let mut after = |k: &str| extracted.push(k.to_owned());
    svc.drive(
        &db,
        &fs,
        &pdf_http(),
        &clock,
        None,
        Some(&mut after),
        None,
        16,
    );

    let job = svc.get_job(&job_id).unwrap();
    assert!(job.done);
    assert_eq!(job.items.len(), 1);
    assert_eq!(job.items[0].state, FullTextItemState::Attached);
    assert_eq!(job.items[0].source.as_deref(), Some("OpenAlex"));

    // exactly one attachment row under the item
    let kids = db
        .query_rows(
            "SELECT key, item_type, parent_key, data FROM items WHERE parent_key = 'ITEM0001'",
            &[],
        )
        .unwrap();
    assert_eq!(kids.len(), 1);
    let att_key = kids[0].get_str("key").unwrap().to_owned();
    assert_eq!(att_key.len(), 8);
    assert_eq!(kids[0].get_str("item_type"), Some("attachment"));
    let data: Value = serde_json::from_str(kids[0].get_str("data").unwrap()).unwrap();
    assert_eq!(data["itemType"], "attachment");
    assert_eq!(data["parentItem"], "ITEM0001");
    assert_eq!(data["linkMode"], "imported_url");
    assert_eq!(data["contentType"], "application/pdf");
    assert_eq!(data["title"], "Full Text PDF");

    let att = db
        .query_rows(
            "SELECT link_mode, content_type, url, path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(att_key.clone())],
        )
        .unwrap();
    assert_eq!(att[0].get_str("link_mode"), Some("imported_url"));
    assert_eq!(att[0].get_str("content_type"), Some("application/pdf"));
    assert_eq!(att[0].get_str("url"), Some(PDF_URL));
    let expected_path =
        format!("/mem/data/storage/{att_key}/Moher - 2009 - Cold-stored whole blood.pdf");
    assert_eq!(att[0].get_str("path"), Some(expected_path.as_str()));
    assert!(fs.exists(&expected_path));
    assert_eq!(
        fs.read_bytes(&expected_path).unwrap(),
        b"%PDF-1.4\nhello".to_vec()
    );

    // text extraction was asked for once, for the new attachment
    assert_eq!(extracted, vec![att_key]);
    // the staged download left nothing behind
    assert!(
        !fs.0.borrow().keys().any(|k| k.contains(".fulltext-tmp")),
        "temp slot files are left: {:?}",
        fs.0.borrow().keys().collect::<Vec<_>>()
    );
}

#[test]
fn an_item_that_already_has_a_pdf_is_refused_by_the_saver_and_nothing_is_created() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    insert_article(&db, "PAR00001", 1);
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
         VALUES('ATT00001', 'attachment', 'PAR00001', 1, 'Full Text PDF', '{\"title\":\"Full Text PDF\"}', '2024-01-01', '2024-01-01')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url)
         VALUES('ATT00001', 'imported_url', 'application/pdf', '/mem/storage/ATT00001/old.pdf', NULL)",
        &[],
    )
    .unwrap();

    let mut bodies = BodyStore::new("/mem/tmp");
    let slot = bodies.alloc_slot(&fs, clock.now_ms()).unwrap();
    fs.write_bytes(&slot.path, b"%PDF-1.4\nbody").unwrap();
    let body = bodies.put_file(slot.path, slot.dir, 13, Some(1));
    let req = SavePdfReq {
        item: 1,
        body,
        trim_prefix: 0,
        version: "published".into(),
        url_to_store: "https://example.org/a.pdf".into(),
        route: "oa".into(),
        source: "openalex".into(),
    };
    let err = save_pdf(
        SavePdfCtx {
            db: &db,
            fs: &fs,
            clock: &clock,
            db_file: None,
            data_dir: "/mem",
            base_dir: None,
            bodies: &mut bodies,
            key_of_item: &|_| Some("PAR00001".to_owned()),
            ezproxy_suffix: "",
            after_save: None,
        },
        &req,
    )
    .unwrap_err();
    assert_eq!(err.kind, OpErrKind::AlreadyHasPdf);
    let children = db
        .query_rows("SELECT key FROM items WHERE parent_key = 'PAR00001'", &[])
        .unwrap();
    assert_eq!(children.len(), 1);
}

// ---------------------------------------------------------------- permissions

fn group(db: &RusqliteBackend, group_id: i64, editable: bool, files_editable: bool) -> i64 {
    upsert_group_library(
        db,
        &zn_db::db::libraries::GroupInfo {
            group_id,
            name: format!("Group {group_id}"),
            editable,
            files_editable,
            version: 1,
        },
    )
    .unwrap()
    .id
}

fn try_save(
    db: &RusqliteBackend,
    fs: &MemFs,
    parent: &str,
) -> Result<SavePdfResult, crate::fulltext::http::OpError> {
    let clock = TestClock(1_700_000_000_000);
    let mut bodies = BodyStore::new("/mem/tmp");
    let slot = bodies.alloc_slot(fs, clock.now_ms()).unwrap();
    fs.write_bytes(&slot.path, b"%PDF-1.4 body").unwrap();
    let body = bodies.put_file(slot.path, slot.dir, 13, Some(1));
    let req = SavePdfReq {
        item: 1,
        body,
        trim_prefix: 0,
        version: "published".into(),
        url_to_store: "https://example.org/a.pdf".into(),
        route: "x".into(),
        source: "y".into(),
    };
    let parent = parent.to_owned();
    let lookup = move |_: ItemId| Some(parent.clone());
    let res = save_pdf(
        SavePdfCtx {
            db,
            fs,
            clock: &clock,
            db_file: None,
            data_dir: "/mem",
            base_dir: None,
            bodies: &mut bodies,
            key_of_item: &lookup,
            ezproxy_suffix: "",
            after_save: None,
        },
        &req,
    );
    res
}

#[test]
fn a_read_only_group_refuses_the_save_and_creates_nothing() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let g = group(&db, 56, true, true);
    insert_article(&db, "SHARED01", g);
    // the group stops letting this user edit while a job runs
    db.execute(
        "UPDATE libraries SET editable = 0, files_editable = 0 WHERE id = ?",
        &[SqlValue::Integer(g)],
    )
    .unwrap();

    let err = try_save(&db, &fs, "SHARED01").unwrap_err();
    assert_eq!(err.kind, OpErrKind::NotEditable);
    let children = db
        .query_rows("SELECT key FROM items WHERE parent_key = 'SHARED01'", &[])
        .unwrap();
    assert!(children.is_empty());
    assert!(
        !fs.0.borrow().keys().any(|k| k.starts_with("/mem/storage")),
        "a storage folder was created: {:?}",
        fs.0.borrow().keys().collect::<Vec<_>>()
    );
}

#[test]
fn a_group_that_forbids_file_changes_refuses_and_one_that_allows_them_saves_into_the_group() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let g = group(&db, 57, true, false);
    insert_article(&db, "SHARED02", g);
    let err = try_save(&db, &fs, "SHARED02").unwrap_err();
    assert_eq!(err.kind, OpErrKind::NotEditable);

    db.execute(
        "UPDATE libraries SET files_editable = 1 WHERE id = ?",
        &[SqlValue::Integer(g)],
    )
    .unwrap();
    let saved = try_save(&db, &fs, "SHARED02").unwrap();
    let row = db
        .query_rows(
            "SELECT library_id FROM items WHERE key = ?",
            &[SqlValue::Text(saved.attachment_key)],
        )
        .unwrap();
    assert_eq!(row[0].get_i64("library_id"), Some(g));
}

// ---------------------------------------------------------------- outcomes the engine reports

fn finish_with(outcome: Value) -> FullTextJobItem {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    insert_article(&db, "ITEM0001", 1);
    let (mut svc, _) = service_with(
        &fs,
        vec![run_finished(
            json!([{ "item": 1, "key": "1/ITEM0001", "outcome": outcome }]),
        )],
    );
    let id = svc
        .start(&db, &fs, &clock, None, &["ITEM0001".into()], false)
        .unwrap();
    svc.drive(&db, &fs, &pdf_http(), &clock, None, None, None, 8);
    let job = svc.get_job(&id).unwrap();
    assert!(job.done);
    job.items.into_iter().next().unwrap()
}

#[test]
fn a_paywalled_paper_ends_needs_sign_in_with_the_open_athens_hand_off_url() {
    let redirector =
        "https://go.openathens.net/redirector/ucl.ac.uk?url=https%3A%2F%2Fdoi.org%2F10.1371";
    let it = finish_with(json!({
        "kind": "not_entitled",
        "handoff": { "redirector_url": redirector, "doi_url": "https://doi.org/10.1371/x" }
    }));
    assert_eq!(it.state, FullTextItemState::NeedsSignIn);
    assert_eq!(it.handoff_url.as_deref(), Some(redirector));
    assert_eq!(it.source.as_deref(), Some("Institutional access"));
    assert!(it.attachment_key.is_none());

    // without any hand-off link the paper is simply not available
    let plain = finish_with(json!({ "kind": "not_entitled", "handoff": {} }));
    assert_eq!(plain.state, FullTextItemState::NotFound);
    assert!(plain.handoff_url.is_none());
}

#[test]
fn the_hand_off_link_prefers_the_open_athens_redirector_then_libkey_then_the_proxy_then_the_doi() {
    let all = Handoff {
        redirector_url: Some("https://r.example/".into()),
        ezproxy_url: Some("https://e.example/".into()),
        libkey_url: Some("https://l.example/".into()),
        doi_url: Some("https://d.example/".into()),
    };
    assert_eq!(
        handoff_url(Some(&all)).as_deref(),
        Some("https://r.example/")
    );
    let mut h = all.clone();
    h.redirector_url = None;
    assert_eq!(handoff_url(Some(&h)).as_deref(), Some("https://l.example/"));
    h.libkey_url = None;
    assert_eq!(handoff_url(Some(&h)).as_deref(), Some("https://e.example/"));
    h.ezproxy_url = None;
    assert_eq!(handoff_url(Some(&h)).as_deref(), Some("https://d.example/"));
    h.doi_url = None;
    assert_eq!(handoff_url(Some(&h)), None);
    assert_eq!(handoff_url(None), None);
}

#[test]
fn no_open_access_copy_no_identifier_and_oa_only_misses_are_not_found_states() {
    let none = finish_with(json!({ "kind": "no_identifier" }));
    assert_eq!(none.state, FullTextItemState::NotFound);
    assert_eq!(
        none.message.as_deref(),
        Some("No DOI or other identifier to search with")
    );

    let missed = finish_with(json!({ "kind": "not_found", "reason": "all_failed" }));
    assert_eq!(missed.state, FullTextItemState::NotFound);
    assert_eq!(missed.message.as_deref(), Some("No full text found"));

    let oa_only = finish_with(json!({ "kind": "not_found", "reason": "oa_only" }));
    assert_eq!(oa_only.state, FullTextItemState::NotFound);
    assert_eq!(
        oa_only.message.as_deref(),
        Some("No open access full text found")
    );
    assert!(oa_only.handoff_url.is_none());
}

// ---------------------------------------------------------------- what the engine is told

#[test]
fn open_access_only_runs_say_so_and_institutional_access_can_be_switched_off() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    insert_article(&db, "ITEM0001", 1);

    let (mut svc, inputs) = service_with(&fs, vec![run_finished(json!([]))]);
    svc.update_settings(
        &fs,
        None,
        &json!({ "institution": { "id": "ucl", "name": "University College London" } }),
    )
    .unwrap();
    svc.start(&db, &fs, &clock, None, &["ITEM0001".into()], true)
        .unwrap();
    svc.drive(&db, &fs, &pdf_http(), &clock, None, None, None, 8);
    let commands: Vec<Value> = inputs
        .borrow()
        .iter()
        .flat_map(|i| i["commands"].as_array().cloned().unwrap_or_default())
        .collect();
    let configure = commands.iter().find(|c| c["type"] == "configure").unwrap();
    assert_eq!(configure["config"]["inst"]["enabled"], true);
    let start = commands.iter().find(|c| c["type"] == "start_run").unwrap();
    assert_eq!(start["mode"], "oa_only");

    // switching institutional access off in the settings file reaches the engine's config
    let (mut svc2, inputs2) = service_with(&fs, vec![run_finished(json!([]))]);
    svc2.update_settings(&fs, None, &json!({ "institutional": false }))
        .unwrap();
    svc2.start(&db, &fs, &clock, None, &["ITEM0001".into()], false)
        .unwrap();
    svc2.drive(&db, &fs, &pdf_http(), &clock, None, None, None, 8);
    let commands2: Vec<Value> = inputs2
        .borrow()
        .iter()
        .flat_map(|i| i["commands"].as_array().cloned().unwrap_or_default())
        .collect();
    let configure2 = commands2.iter().find(|c| c["type"] == "configure").unwrap();
    assert_eq!(configure2["config"]["inst"]["enabled"], false);
    let start2 = commands2.iter().find(|c| c["type"] == "start_run").unwrap();
    assert_eq!(start2["mode"], "full");
    assert!(!svc2.settings_view(&fs, None).institutional);
}

// ---------------------------------------------------------------- cancel

#[test]
fn cancelling_a_job_makes_its_items_cancelled_creates_no_attachment_and_never_fetches() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    insert_article(&db, "ITEM0001", 1);
    // the engine answers the cancelled run with a report that has no item outcome
    let (mut svc, inputs) = service_with(&fs, vec![run_finished(json!([]))]);
    let id = svc
        .start(&db, &fs, &clock, None, &["ITEM0001".into()], true)
        .unwrap();
    assert!(svc.cancel(&id));
    assert!(!svc.cancel("ft-unknown"));

    let calls = Rc::new(RefCell::new(0usize));
    let seen = calls.clone();
    let http = MockHttp(move |_: &HttpRequest| {
        *seen.borrow_mut() += 1;
        Err(CoreError::Io("must not be called".into()))
    });
    svc.drive(&db, &fs, &http, &clock, None, None, None, 8);

    let job = svc.get_job(&id).unwrap();
    assert!(job.done);
    assert_eq!(job.items[0].state, FullTextItemState::Cancelled);
    assert_eq!(job.items[0].message.as_deref(), Some("Cancelled"));
    assert!(job.items[0].attachment_key.is_none());
    assert_eq!(*calls.borrow(), 0);
    let kids = db
        .query_rows("SELECT key FROM items WHERE parent_key = 'ITEM0001'", &[])
        .unwrap();
    assert!(kids.is_empty());
    // the engine got the cancel command for the run
    let types: Vec<String> = inputs
        .borrow()
        .iter()
        .flat_map(|i| i["commands"].as_array().cloned().unwrap_or_default())
        .map(|c| c["type"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(types.contains(&"cancel_run".to_owned()), "{types:?}");
    // cancelling a finished job is still fine
    assert!(svc.cancel(&id));
}

#[test]
fn an_outcome_cancelled_by_the_engine_is_a_cancelled_item() {
    let it = finish_with(json!({ "kind": "cancelled", "by": "user" }));
    assert_eq!(it.state, FullTextItemState::Cancelled);
    assert!(it.attachment_key.is_none());
}

// ---------------------------------------------------------------- settings

#[test]
fn settings_round_trip_is_persisted_in_the_settings_file_and_bad_input_is_rejected() {
    let fs = MemFs::default();
    let (mut svc, _) = service_with(&fs, Vec::new());

    let v0 = svc.settings_view(&fs, None);
    assert!(v0.is_default_institution);
    assert_eq!(v0.institution.name, "No institution");
    assert!(!v0.embedded_browser);

    let v1 = svc
        .update_settings(
            &fs,
            None,
            &json!({
                "institution": {
                    "id": "ucl",
                    "name": "University College London",
                    "openathensDomain": "ucl.ac.uk",
                    "shibbolethEntityId": "https://shib-idp.ucl.ac.uk/shibboleth",
                    "proxyPrefix": "",
                    "loginMode": "window"
                },
                "unpaywallEmail": "me@ucl.ac.uk"
            }),
        )
        .unwrap();
    assert_eq!(v1.institution.id, "ucl");
    assert_eq!(v1.institution.name, "University College London");
    assert_eq!(v1.institution.openathens_domain, "ucl.ac.uk");
    assert_eq!(v1.institution.proxy_prefix, "");
    assert_eq!(v1.institution.realm, "ucl");
    assert_eq!(v1.institution.login_mode.as_deref(), Some("window"));
    assert_eq!(v1.methods, vec!["openathens", "saml"]);
    assert_eq!(v1.unpaywall_email, "me@ucl.ac.uk");
    assert!(!v1.is_default_institution);

    let file: Value = serde_json::from_str(
        &fs.read_to_string("/mem/data/fulltext-settings.json")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(file["institution"]["openathensDomain"], "ucl.ac.uk");
    assert_eq!(file["institution"]["loginMode"], "window");
    assert_eq!(file["unpaywallEmail"], "me@ucl.ac.uk");

    assert_eq!(
        http_status(svc.update_settings(&fs, None, &json!({ "unpaywallEmail": "nope" }))),
        Some(400)
    );
    assert_eq!(
        http_status(svc.update_settings(
            &fs,
            None,
            &json!({ "institution": { "id": "other", "name": "X", "openathensDomain": "bad domain" } })
        )),
        Some(400)
    );
    assert_eq!(
        http_status(svc.update_settings(&fs, None, &json!({ "concurrency": 99 }))),
        Some(400)
    );
    // a refused update changed nothing
    assert_eq!(svc.settings_view(&fs, None).institution.id, "ucl");

    let back = svc
        .update_settings(&fs, None, &json!({ "institution": null }))
        .unwrap();
    assert!(back.is_default_institution);
    assert_eq!(back.institution.name, "No institution");
}

// ---------------------------------------------------------------- institution search

#[test]
fn institution_search_lists_presets_asks_the_federation_for_three_or_more_characters_and_dedupes() {
    let (svc, _) = service_with(&MemFs::default(), Vec::new());
    let urls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let seen = urls.clone();
    let http = MockHttp(move |req: &HttpRequest| {
        seen.borrow_mut().push(req.url.clone());
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: json!([
                {
                    "type": "idp",
                    "entityID": "https://idp.nowhere.ac.uk/shibboleth",
                    "title": "University of Nowhere",
                    "domain": "nowhere.ac.uk",
                    "registrationAuthority": ["http://ukfederation.org.uk"]
                },
                { "type": "idp", "entityID": "https://kclidp.kcl.ac.uk/idp/shibboleth", "title": "King's College London" },
                { "type": "idp", "entityID": "https://hidden.example/idp", "title": "Hidden", "hidden": true }
            ])
            .to_string()
            .into_bytes(),
        })
    });

    // two characters: presets only, nothing is sent
    let short = svc.search_institutions("ki", Some(&http));
    assert_eq!(
        short
            .iter()
            .filter_map(|h| h.id.clone())
            .collect::<Vec<_>>(),
        vec!["kcl"]
    );
    assert!(urls.borrow().is_empty());

    let hits = svc.search_institutions("king", Some(&http));
    assert_eq!(
        *urls.borrow(),
        vec!["https://md.seamlessaccess.org/entities/?q=king".to_owned()]
    );
    assert_eq!(hits[0].id.as_deref(), Some("kcl"));
    assert_eq!(hits[0].source, "preset");
    assert_eq!(hits[0].methods, vec!["openathens", "saml", "ezproxy"]);
    let nowhere = hits
        .iter()
        .find(|h| h.name == "University of Nowhere")
        .unwrap();
    assert_eq!(nowhere.source, "federation");
    assert_eq!(
        nowhere.shibboleth_entity_id.as_deref(),
        Some("https://idp.nowhere.ac.uk/shibboleth")
    );
    assert_eq!(nowhere.methods, vec!["saml"]);
    // the federation's King's entry is the preset's own entityID: listed once
    assert_eq!(
        hits.iter()
            .filter(|h| h.shibboleth_entity_id.as_deref()
                == Some("https://kclidp.kcl.ac.uk/idp/shibboleth"))
            .count(),
        1
    );
    assert!(!hits.iter().any(|h| h.name == "Hidden"));

    // offline: the presets still answer
    let offline = MockHttp(|_: &HttpRequest| Err(CoreError::Io("offline".into())));
    let off = svc.search_institutions("king", Some(&offline));
    assert_eq!(
        off.iter().filter_map(|h| h.id.clone()).collect::<Vec<_>>(),
        vec!["kcl"]
    );
    // and without any network backend
    assert_eq!(svc.search_institutions("king", None).len(), 1);
}

// ---------------------------------------------------------------- sign-in

struct WarmSession {
    polls: usize,
    finished: Rc<RefCell<Vec<FinishMode>>>,
}

impl LoginSession for WarmSession {
    fn url(&self) -> String {
        if self.polls >= 2 {
            ARTICLE_URL.to_owned()
        } else {
            IDP_URL.to_owned()
        }
    }
    fn html(&mut self, _max_chars: usize) -> String {
        "<html><body>article</body></html>".to_owned()
    }
    fn take_actions(&mut self) -> Vec<LoginUserAction> {
        Vec::new()
    }
    fn closed(&self) -> bool {
        false
    }
    fn captured_pdf(&self) -> Option<CapturedPdf> {
        None
    }
    fn set_banner(&mut self, _patch: BannerPatch) {}
    fn wait_for_change(&mut self, _ms: u64) {
        self.polls += 1;
    }
    fn finish(&mut self, mode: FinishMode, _standby_ms: Option<u64>) {
        self.finished.borrow_mut().push(mode);
    }
}

struct SignInBridge {
    opens: RefCell<Vec<LoginRequest>>,
    finished: Rc<RefCell<Vec<FinishMode>>>,
    cookies: Vec<BridgeCookie>,
    cookie_calls: RefCell<Vec<String>>,
}

impl SignInBridge {
    fn new() -> Self {
        Self {
            opens: RefCell::new(Vec::new()),
            finished: Rc::new(RefCell::new(Vec::new())),
            cookies: Vec::new(),
            cookie_calls: RefCell::new(Vec::new()),
        }
    }
}

impl BrowserBridge for SignInBridge {
    fn open_login(&self, req: &LoginRequest) -> CoreResult<Box<dyn LoginSession>> {
        self.opens.borrow_mut().push(req.clone());
        Ok(Box::new(WarmSession {
            polls: 0,
            finished: self.finished.clone(),
        }))
    }
    fn update_waiting(&self, _realm: &str, _waiting: u32) {}
    fn load(&self, _req: &BrowserLoadRequest) -> CoreResult<BrowserLoadResult> {
        Err(CoreError::Unsupported("unused".into()))
    }
    fn cookies_for(&self, url: &str) -> CoreResult<Vec<BridgeCookie>> {
        self.cookie_calls.borrow_mut().push(url.to_owned());
        Ok(self.cookies.clone())
    }
    fn close_all(&self) {}
}

fn openathens_cookie() -> BridgeCookie {
    BridgeCookie {
        name: "oa".into(),
        value: "x".into(),
        domain: ".openathens.net".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

#[test]
fn sign_in_without_a_bridge_is_unavailable_and_the_status_says_not_available() {
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    let (mut svc, _) = service_with(&fs, Vec::new());
    let r = svc.sign_in(&fs, &clock, None, None).unwrap();
    assert_eq!(
        r,
        FullTextSignInResult {
            result: "unavailable".into(),
            institution: "No institution".into(),
            ca_error: None
        }
    );
    let st = svc.sign_in_status(&fs, &clock, None);
    assert!(!st.available);
    assert!(!st.signed_in);
    assert_eq!(st.institution.as_deref(), Some("No institution"));
}

#[test]
fn sign_in_with_a_bridge_uses_the_configured_institution_and_the_status_follows() {
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    let bridge = SignInBridge::new();
    let (mut svc, _) = service_with(&fs, Vec::new());
    svc.update_settings(
        &fs,
        Some(&bridge),
        &json!({
            "institution": {
                "id": "ucl",
                "name": "University College London",
                "openathensDomain": "ucl.ac.uk",
                "shibbolethEntityId": "",
                "proxyPrefix": ""
            }
        }),
    )
    .unwrap();

    let st0 = svc.sign_in_status(&fs, &clock, Some(&bridge));
    assert!(st0.available);
    assert!(!st0.signed_in);
    assert_eq!(st0.realm.as_deref(), Some("ucl"));
    assert_eq!(
        st0.institution.as_deref(),
        Some("University College London")
    );

    let r = svc.sign_in(&fs, &clock, Some(&bridge), None).unwrap();
    assert_eq!(
        r,
        FullTextSignInResult {
            result: "landed".into(),
            institution: "University College London".into(),
            ca_error: None
        }
    );
    let opens = bridge.opens.borrow();
    assert_eq!(opens.len(), 1);
    assert_eq!(
        opens[0].entry_url,
        "https://go.openathens.net/redirector/ucl.ac.uk?url=https%3A%2F%2Fwww.nature.com%2F"
    );
    assert_eq!(opens[0].realm, "openathens");
    assert_eq!(opens[0].kind, "warmup");
    assert!(!opens[0].capture_pdf);
    assert!(
        !serde_json::to_string(&*opens)
            .unwrap()
            .to_lowercase()
            .contains("kcl"),
        "KCL leaked into the sign-in request"
    );
    // the warm-up window is not parked
    assert_eq!(*bridge.finished.borrow(), vec![FinishMode::Close]);
    drop(opens);

    assert!(svc.sign_in_status(&fs, &clock, Some(&bridge)).signed_in);
}

#[test]
fn the_status_is_signed_in_when_the_session_holds_cookies_and_stays_so_without_rereading_them() {
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    let mut bridge = SignInBridge::new();
    bridge.cookies = vec![openathens_cookie()];
    let (mut svc, _) = service_with(&fs, Vec::new());
    svc.update_settings(
        &fs,
        Some(&bridge),
        &json!({ "institution": { "id": "ucl", "name": "University College London" } }),
    )
    .unwrap();

    assert!(svc.sign_in_status(&fs, &clock, Some(&bridge)).signed_in);
    assert_eq!(
        bridge.cookie_calls.borrow()[0],
        "https://login.openathens.net/"
    );

    // marked signed in: the cookies are not asked for again, even though they are gone
    bridge.cookies = Vec::new();
    let calls = bridge.cookie_calls.borrow().len();
    assert!(svc.sign_in_status(&fs, &clock, Some(&bridge)).signed_in);
    assert_eq!(bridge.cookie_calls.borrow().len(), calls);
}

#[test]
fn an_institution_without_a_sign_in_method_gets_no_method_and_opens_no_window() {
    let fs = MemFs::default();
    let clock = TestClock(1_700_000_000_000);
    let bridge = SignInBridge::new();
    let (mut svc, _) = service_with(&fs, Vec::new());
    svc.update_settings(
        &fs,
        Some(&bridge),
        &json!({ "institution": { "id": "other", "name": "Uni of Nowhere" } }),
    )
    .unwrap();
    let r = svc.sign_in(&fs, &clock, Some(&bridge), None).unwrap();
    assert_eq!(
        r,
        FullTextSignInResult {
            result: "no_method".into(),
            institution: "Uni of Nowhere".into(),
            ca_error: None
        }
    );
    assert!(bridge.opens.borrow().is_empty());
}
