//! Parity tests for `core/test/fulltext/login.test.ts` (institutions, settings, Runner effects),
//! `core/test/fulltext/permissions.test.ts` (snapshot library) and the cancel row of
//! `core/test/fulltext/fulltext.test.ts`.

use super::*;
use crate::fulltext::login::{
    BannerPatch, BridgeCookie, BrowserBridge, BrowserLoadRequest, BrowserLoadResult, CapturedPdf,
    FinishMode, LoginRequest, LoginSession, LoginUserAction,
};
use serde_json::json;
use std::rc::Rc;
use zn_base::traits::HttpRequest;
use zn_db::db::libraries::GroupInfo;

const ARTICLE_URL: &str = "https://www.nature.com/articles/s41586-020-2649-2";
const ARTICLE_HTML: &str = "<html><head><meta name='citation_pdf_url' content='https://www.nature.com/a.pdf'><title>x</title></head><body>article</body></html>";
const ENTRY_URL: &str = "https://go.openathens.net/redirector/ucl.ac.uk?url=x";
const IDP_URL: &str = "https://login.openathens.net/auth/x";

fn pdf_bytes() -> Vec<u8> {
    format!(
        "%PDF-1.4\n{}trailer\n<< /Root 1 0 R >>\n%%EOF\n",
        "% filler line of ordinary pdf comment text................\n".repeat(900)
    )
    .into_bytes()
}

// ---------------------------------------------------------------- institutions and settings

fn institution(v: Value) -> InstitutionSettings {
    normalize_institution(&v).unwrap()
}

#[test]
fn no_institution_configured_defaults_to_none_and_kcl_preset_works_when_selected() {
    let default_cfg = build_engine_config(&FulltextSettings::default(), BuildOptions::default());
    assert_eq!(default_cfg.institution["name"], "No institution");
    assert_eq!(default_cfg.inst["enabled"], false);
    assert_eq!(default_cfg.inst["login_mode"], "handoff");

    let kcl_settings = FulltextSettings {
        institution: Some(institution(json!({ "id": "kcl", "name": "King's College London" }))),
        ..Default::default()
    };
    let cfg = build_engine_config(&kcl_settings, BuildOptions::default());
    let i = &cfg.institution;
    assert_eq!(i["name"], "King's College London");
    assert_eq!(i["openathens_domain"], "kcl.ac.uk");
    assert_eq!(
        i["ezproxy"],
        json!({ "login_host": "login.kcl.idm.oclc.org", "suffix": "kcl.idm.oclc.org" })
    );
    assert_eq!(i["libkey_library_id"], 286);
    let inst = &cfg.inst;
    for flag in [
        "enabled",
        "use_openathens",
        "use_saml",
        "use_ezproxy",
        "check_alma",
    ] {
        assert_eq!(inst[flag], true, "{flag}");
    }
    assert_eq!(inst["login_mode"], "handoff");
}

#[test]
fn login_mode_is_window_with_an_embedded_browser_unless_settings_force_a_hand_off() {
    let embedded = BuildOptions {
        embedded_browser: true,
    };
    assert_eq!(
        build_engine_config(&FulltextSettings::default(), embedded).inst["login_mode"],
        "window"
    );

    let forced_by_institution = FulltextSettings {
        institution: Some(institution(json!({ "name": "X", "loginMode": "handoff" }))),
        ..Default::default()
    };
    assert_eq!(
        build_engine_config(&forced_by_institution, embedded).inst["login_mode"],
        "handoff"
    );

    let mut inst_override = Map::new();
    inst_override.insert("login_mode".into(), json!("handoff"));
    let forced_by_engine = FulltextSettings {
        engine: Some(EngineOverrides {
            inst: Some(inst_override),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        build_engine_config(&forced_by_engine, embedded).inst["login_mode"],
        "handoff"
    );
}

#[test]
fn a_chosen_institution_drives_the_engine_config_and_nothing_of_kcl_leaks_in() {
    let settings = FulltextSettings {
        institution: Some(institution(json!({
            "id": "ucl",
            "name": "University College London",
            "openathensDomain": "ucl.ac.uk",
            "shibbolethEntityId": "https://shib-idp.ucl.ac.uk/shibboleth",
            "proxyPrefix": ""
        }))),
        ..Default::default()
    };
    let cfg = build_engine_config(&settings, BuildOptions::default());
    let i = &cfg.institution;
    assert_eq!(i["name"], "University College London");
    assert_eq!(i["openathens_domain"], "ucl.ac.uk");
    assert_eq!(i["saml_entity_id"], "https://shib-idp.ucl.ac.uk/shibboleth");
    assert_eq!(i["ezproxy"], Value::Null);
    assert_eq!(i["alma"], Value::Null);
    assert_eq!(i["entra_tenant"], Value::Null);
    assert_eq!(i["libkey_library_id"], Value::Null);
    let all = serde_json::to_string(&cfg).unwrap().to_lowercase();
    assert!(!all.contains("kcl"), "KCL leaked into the config: {all}");
    assert_eq!(cfg.inst["use_openathens"], true);
    assert_eq!(cfg.inst["use_saml"], true);
    assert_eq!(cfg.inst["use_ezproxy"], false);
    assert_eq!(cfg.inst["check_alma"], false);
}

#[test]
fn none_is_open_access_only_and_a_custom_proxy_needs_a_valid_address() {
    let none = FulltextSettings {
        institution: Some(institution(json!({ "id": "none", "name": "" }))),
        ..Default::default()
    };
    assert_eq!(
        build_engine_config(&none, BuildOptions::default()).inst["enabled"],
        false
    );

    let r = resolve_institution(Some(&institution(json!({
        "id": "other",
        "name": "Uni of Nowhere",
        "proxyPrefix": "https://login.nowhere.idm.oclc.org/login?url="
    }))));
    assert_eq!(
        r.engine.ezproxy,
        Some(EzproxyConfig {
            login_host: "login.nowhere.idm.oclc.org".into(),
            suffix: "nowhere.idm.oclc.org".into()
        })
    );
    assert!(r.engine.ezproxy_all_hosts);

    for bad in [
        json!({ "id": "other", "name": "X", "proxyPrefix": "https://a.b.org/some/path" }),
        json!({ "id": "other", "name": "X", "openathensDomain": "not a domain" }),
        json!({ "id": "other", "name": "X", "shibbolethEntityId": "idp.x.org" }),
        json!({ "id": "other", "name": "" }),
    ] {
        assert!(normalize_institution(&bad).is_err(), "{bad}");
    }
    assert!(parse_proxy_prefix("login.x.idm.oclc.org").is_ok());
}

#[test]
fn warm_up_target_is_open_athens_then_proxy_then_shibboleth_then_none() {
    let target = |extra: Value| {
        let mut base = json!({ "id": "other", "name": "X" });
        for (k, v) in extra.as_object().unwrap() {
            base[k.as_str()] = v.clone();
        }
        warmup_target(&resolve_institution(Some(&institution(base))).engine)
    };
    let oa = target(json!({ "openathensDomain": "ucl.ac.uk" })).unwrap();
    assert_eq!(
        oa.url,
        "https://go.openathens.net/redirector/ucl.ac.uk?url=https%3A%2F%2Fwww.nature.com%2F"
    );
    assert_eq!(oa.realm, "openathens");

    let proxy = target(json!({
        "proxyPrefix": "login.x.idm.oclc.org",
        "shibbolethEntityId": "https://idp.x.org/shib"
    }))
    .unwrap();
    assert_eq!(proxy.realm, "ezproxy");

    let saml = target(json!({ "shibbolethEntityId": "https://idp.x.org/shib" })).unwrap();
    assert!(saml
        .url
        .contains("sp.nature.com/saml/login?idp=https%3A%2F%2Fidp.x.org%2Fshib"));
    assert_eq!(saml.realm, "saml");

    assert!(target(json!({})).is_none());
}

#[test]
fn preset_search_finds_kcl_ucl_and_lists_everything_for_an_empty_query() {
    let ids = |q: &str| -> Vec<String> { search_presets(q).into_iter().map(|p| p.id).collect() };
    assert_eq!(ids("king"), vec!["kcl"]);
    assert_eq!(ids("univ college"), vec!["ucl"]);
    assert!(search_presets("").len() > 20);
}

// ---------------------------------------------------------------- snapshot library and permissions

fn insert_article(db: &RusqliteBackend, key: &str, library: i64, title: &str) {
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
         VALUES(?, 'journalArticle', NULL, ?, ?, ?, '2024-01-01', '2024-01-01')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(library),
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(json!({ "title": title }).to_string()),
        ],
    )
    .unwrap();
}

fn snapshot_library(db: &RusqliteBackend, key: &str) -> ItemInfo {
    let fs = MemFs::default();
    let mut snap = snapshot_items_with(db, &fs, None, &[key.to_owned()], 1).unwrap();
    assert!(snap.missing.is_empty());
    snap.items.remove(0)
}

fn lock(db: &RusqliteBackend, library: i64, editable: i64, files_editable: i64) {
    db.execute(
        "UPDATE libraries SET editable = ?, files_editable = ? WHERE id = ?",
        &[
            SqlValue::Integer(editable),
            SqlValue::Integer(files_editable),
            SqlValue::Integer(library),
        ],
    )
    .unwrap();
}

#[test]
fn my_library_items_are_editable_user_library_items() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    insert_article(&db, "MINE0001", 1, "Mine");
    let info = snapshot_library(&db, "MINE0001");
    assert_eq!(
        info.snapshot.library,
        ItemLibrary {
            id: 1,
            kind: "user".into(),
            files_editable: true,
            name: "My Library".into()
        }
    );
    assert_eq!(info.snapshot.key, "1/MINE0001");
}

#[test]
fn group_items_carry_the_groups_id_kind_name_and_a_file_permission_that_flips_with_the_group() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let g = upsert_group_library(
        &db,
        &GroupInfo {
            group_id: 55,
            name: "Group 55".into(),
            editable: true,
            files_editable: true,
            version: 1,
        },
    )
    .unwrap()
    .id;
    insert_article(&db, "SHARED01", g, "Shared");

    let info = snapshot_library(&db, "SHARED01");
    assert_eq!(
        info.snapshot.library,
        ItemLibrary {
            id: g,
            kind: "group".into(),
            files_editable: true,
            name: "Group 55".into()
        }
    );
    assert_eq!(info.snapshot.key, format!("{g}/SHARED01"));

    // the group forbids file changes, or the user may not edit the group at all: no file saves either way
    lock(&db, g, 1, 0);
    assert!(
        !snapshot_library(&db, "SHARED01")
            .snapshot
            .library
            .files_editable
    );
    lock(&db, g, 0, 1);
    assert!(
        !snapshot_library(&db, "SHARED01")
            .snapshot
            .library
            .files_editable
    );
    lock(&db, g, 1, 1);
    assert!(
        snapshot_library(&db, "SHARED01")
            .snapshot
            .library
            .files_editable
    );
}

#[test]
fn an_item_that_already_has_a_pdf_says_so_in_its_snapshot() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let fs = MemFs::default();
    insert_article(&db, "HASPDF01", 1, "Already there");
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
         VALUES('ATT00001', 'attachment', 'HASPDF01', 1, 'Full Text PDF', '{\"title\":\"Full Text PDF\"}', '2024-01-01', '2024-01-01')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url)
         VALUES('ATT00001', 'imported_url', 'application/pdf', '/mem/storage/ATT00001/paper.pdf', NULL)",
        &[],
    )
    .unwrap();
    fs.write_bytes("/mem/storage/ATT00001/paper.pdf", b"%PDF-1.4\nbody")
        .unwrap();
    let with_file = snapshot_items_with(&db, &fs, None, &["HASPDF01".into()], 1).unwrap();
    let s = &with_file.items[0].snapshot;
    assert_eq!(s.pdf_attachments, 1);
    assert_eq!(
        s.best_attachment,
        BestAttachment {
            kind: "pdf".into(),
            exists: Some(true)
        }
    );

    // the stored file went missing: the attachment is still counted but reported as not there
    fs.remove_file("/mem/storage/ATT00001/paper.pdf").unwrap();
    let without = snapshot_items_with(&db, &fs, None, &["HASPDF01".into()], 1).unwrap();
    assert_eq!(
        without.items[0].snapshot.best_attachment.exists,
        Some(false)
    );
    assert_eq!(without.items[0].snapshot.pdf_attachments, 1);
}

// ---------------------------------------------------------------- a scripted engine and a runner harness

struct Clk(i64);
impl Clock for Clk {
    fn now_ms(&self) -> i64 {
        self.0
    }
    fn now_iso(&self) -> String {
        "2026-01-01T00:00:00Z".to_owned()
    }
}

struct NoCb;
impl RunnerCallbacks for NoCb {}

/// An engine that answers each step with the effects its closure returns for that step number, answers
/// `inspect` with the requested `expect` and classifies login pages by URL. It records every step input.
struct EffectEngine {
    n: usize,
    make: Box<dyn FnMut(usize) -> Vec<Value>>,
    inputs: Rc<RefCell<Vec<Value>>>,
}

impl FulltextEngineBackend for EffectEngine {
    fn step_json(&mut self, in_json: &str) -> Result<String, EngineBridgeError> {
        self.n += 1;
        let v: Value = serde_json::from_str(in_json).unwrap();
        self.inputs.borrow_mut().push(v);
        let effects = (self.make)(self.n);
        Ok(json!({
            "ok": { "effects": effects, "next_timer": null, "more": false, "ignored": [], "stats": {} }
        })
        .to_string())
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

/// Walks to the article after two polls (or closes at poll `close_at`).
struct LandSession {
    polls: usize,
    close_at: Option<usize>,
}

impl LoginSession for LandSession {
    fn url(&self) -> String {
        if self.polls >= 2 && self.close_at.is_none() {
            ARTICLE_URL.to_owned()
        } else {
            IDP_URL.to_owned()
        }
    }
    fn html(&mut self, _max_chars: usize) -> String {
        ARTICLE_HTML.to_owned()
    }
    fn take_actions(&mut self) -> Vec<LoginUserAction> {
        Vec::new()
    }
    fn closed(&self) -> bool {
        self.close_at.is_some_and(|n| self.polls >= n)
    }
    fn captured_pdf(&self) -> Option<CapturedPdf> {
        None
    }
    fn set_banner(&mut self, _patch: BannerPatch) {}
    fn wait_for_change(&mut self, _ms: u64) {
        self.polls += 1;
    }
    fn finish(&mut self, _mode: FinishMode, _standby_ms: Option<u64>) {}
}

struct FakeBridge {
    load_result: BrowserLoadResult,
    load_fails: bool,
    load_reqs: RefCell<Vec<BrowserLoadRequest>>,
    cookies: Vec<BridgeCookie>,
    cookie_calls: RefCell<Vec<String>>,
    close_at: Option<usize>,
}

impl FakeBridge {
    fn new() -> Self {
        Self {
            load_result: BrowserLoadResult {
                final_url: "https://x.test/".into(),
                status: 200,
                url_trail: Vec::new(),
                page_html: None,
                pdf: None,
                ms: 5,
            },
            load_fails: false,
            load_reqs: RefCell::new(Vec::new()),
            cookies: Vec::new(),
            cookie_calls: RefCell::new(Vec::new()),
            close_at: None,
        }
    }
}

impl BrowserBridge for FakeBridge {
    fn open_login(&self, _req: &LoginRequest) -> CoreResult<Box<dyn LoginSession>> {
        Ok(Box::new(LandSession {
            polls: 0,
            close_at: self.close_at,
        }))
    }
    fn update_waiting(&self, _realm: &str, _waiting: u32) {}
    fn load(&self, req: &BrowserLoadRequest) -> CoreResult<BrowserLoadResult> {
        self.load_reqs.borrow_mut().push(req.clone());
        if self.load_fails {
            return Err(CoreError::Io("window crashed".into()));
        }
        Ok(self.load_result.clone())
    }
    fn cookies_for(&self, url: &str) -> CoreResult<Vec<BridgeCookie>> {
        self.cookie_calls.borrow_mut().push(url.to_owned());
        Ok(self.cookies.clone())
    }
    fn close_all(&self) {}
}

/// A network that records what it was asked and answers a small HTML page.
struct RecHttp {
    seen: RefCell<Vec<(String, Option<String>)>>,
}

impl RecHttp {
    fn new() -> Self {
        Self {
            seen: RefCell::new(Vec::new()),
        }
    }
    fn urls(&self) -> Vec<String> {
        let mut v: Vec<String> = self.seen.borrow().iter().map(|(u, _)| u.clone()).collect();
        v.sort();
        v
    }
}

impl HttpBackend for RecHttp {
    fn send(&self, req: HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
        self.seen
            .borrow_mut()
            .push((req.url.clone(), req.headers.get("Cookie").cloned()));
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "text/html".into());
        Ok(zn_base::traits::HttpResponse {
            status: 200,
            headers,
            body: b"<html>plain</html>".to_vec(),
        })
    }
}

struct Harness {
    runner: Runner,
    wasm: WasmHost,
    bodies: BodyStore,
    state: PersistStore,
    fs: MemFs,
    client: HttpClient,
    clock: Clk,
    inputs: Rc<RefCell<Vec<Value>>>,
}

impl Harness {
    fn new(make: impl FnMut(usize) -> Vec<Value> + 'static) -> Self {
        let inputs = Rc::new(RefCell::new(Vec::new()));
        let engine = EffectEngine {
            n: 0,
            make: Box::new(make),
            inputs: inputs.clone(),
        };
        let fs = MemFs::default();
        let state = PersistStore::load(&fs, None);
        Self {
            runner: Runner::new(),
            wasm: WasmHost::new(Box::new(engine)),
            bodies: BodyStore::new("/mem/tmp"),
            state,
            fs,
            client: HttpClient::new(),
            clock: Clk(1_700_000_000_000),
            inputs,
        }
    }

    fn kick(&mut self, bridge: Option<&dyn BrowserBridge>, http: &dyn HttpBackend) {
        self.runner.send(vec![Command::DumpState]);
        self.runner.run_until_quiet(
            &mut self.wasm,
            &mut self.client,
            http,
            &mut self.bodies,
            &mut self.state,
            &self.fs,
            &self.clock,
            bridge,
            None,
            None,
            &mut NoCb,
            8,
        );
    }

    /// Every completion the engine was handed so far.
    fn completions(&self) -> Vec<Value> {
        self.inputs
            .borrow()
            .iter()
            .flat_map(|i| i["completions"].as_array().cloned().unwrap_or_default())
            .collect()
    }

    fn completion(&self, op: u64) -> Value {
        self.completions()
            .into_iter()
            .find(|c| c["op"] == op)
            .unwrap_or_else(|| panic!("no completion for op {op}: {:?}", self.completions()))
    }
}

fn login_effect(op: u64) -> Value {
    json!({
        "type": "login_window",
        "op": op,
        "run": 1,
        "req": {
            "kind": "login",
            "realm": "openathens",
            "entry_url": ENTRY_URL,
            "item_title": "A paper",
            "waiting": 2,
            "timeout_ms": 60000,
            "capture_pdf": false
        }
    })
}

fn browser_effect(op: u64, req: Value) -> Value {
    json!({
        "type": "browser_load",
        "op": op,
        "run": 1,
        "item": 1,
        "route": "inst",
        "req": req,
        "inspect": { "expect": "page", "requested": {}, "route": "inst" }
    })
}

fn http_effect(op: u64, route: &str, url: &str, expect: &str, retain: &str, method: &str) -> Value {
    json!({
        "type": "http",
        "op": op,
        "run": 1,
        "item": 1,
        "route": route,
        "req": {
            "method": method,
            "url": url,
            "headers": {},
            "ua": "plain",
            "timeout_ms": 7000,
            "follow_redirects": true,
            "max_bytes": 10_000_000
        },
        "retain": retain,
        "inspect": { "expect": expect, "requested": {}, "route": route }
    })
}

fn first_step_only(effects: Vec<Value>) -> impl FnMut(usize) -> Vec<Value> {
    let mut effects = Some(effects);
    move |n| {
        if n == 1 {
            effects.take().unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------- Runner: login_window / browser_load

#[test]
fn login_window_with_a_bridge_drives_the_window_and_answers_login_ok() {
    let bridge = FakeBridge::new();
    let mut h = Harness::new(first_step_only(vec![login_effect(11)]));
    h.kick(Some(&bridge), &RecHttp::new());
    let ok = h.completion(11)["ok"].clone();
    assert_eq!(ok["result"], "landed");
    assert_eq!(ok["final_url"], ARTICLE_URL);
    let handle = ok["page"]["handle"].as_u64().unwrap();
    assert!(handle > 0);
    assert_eq!(
        h.bodies.get(handle).unwrap().mem.as_deref(),
        Some(ARTICLE_HTML.as_bytes())
    );
    assert_eq!(ok["inspect"]["expect"], "page");
}

#[test]
fn login_window_without_a_bridge_answers_handoff_with_the_entry_url() {
    let mut h = Harness::new(first_step_only(vec![login_effect(12)]));
    h.kick(None, &RecHttp::new());
    assert_eq!(
        h.completion(12)["ok"],
        json!({ "result": "handoff", "final_url": ENTRY_URL, "inspect": { "expect": "none" } })
    );
}

#[test]
fn login_update_completes_its_own_op_and_reaches_the_controller() {
    let bridge = FakeBridge {
        close_at: Some(5),
        ..FakeBridge::new()
    };
    let mut h = Harness::new(|n| match n {
        1 => vec![login_effect(21)],
        2 => vec![json!({ "type": "login_update", "op": 22, "waiting": 4 })],
        _ => Vec::new(),
    });
    assert!(!h.runner.login.active());
    h.kick(Some(&bridge), &RecHttp::new());
    assert_eq!(h.completion(22)["ok"], json!({}));
    assert_eq!(h.completion(21)["ok"]["result"], "closed_by_user");
    assert_eq!(h.runner.login.pending_waiting, Some(4));
    assert!(!h.runner.login.active());
}

#[test]
fn browser_load_without_a_bridge_is_unsupported() {
    let mut h = Harness::new(first_step_only(vec![browser_effect(
        31,
        json!({ "url": "https://x.test/", "timeout_ms": 1000 }),
    )]));
    h.kick(None, &RecHttp::new());
    assert_eq!(h.completion(31)["err"]["kind"], "unsupported");
}

#[test]
fn browser_load_pdf_becomes_a_pdf_body_with_a_pdf_inspect() {
    let pdf = pdf_bytes();
    let bridge = FakeBridge {
        load_result: BrowserLoadResult {
            final_url: "https://pub.example.org/p.pdf".into(),
            status: 200,
            url_trail: vec![
                "https://a.test/x".into(),
                "https://pub.example.org/p.pdf".into(),
            ],
            page_html: None,
            pdf: Some(CapturedPdf {
                bytes: pdf.clone(),
                url: "https://pub.example.org/p.pdf".into(),
                filename: None,
            }),
            ms: 40,
        },
        ..FakeBridge::new()
    };
    let mut h = Harness::new(first_step_only(vec![browser_effect(
        32,
        json!({ "url": "https://x.test/a", "timeout_ms": 9000, "capture_pdf": true, "ua": "plain" }),
    )]));
    h.kick(Some(&bridge), &RecHttp::new());
    assert_eq!(
        *bridge.load_reqs.borrow(),
        vec![BrowserLoadRequest {
            url: "https://x.test/a".into(),
            timeout_ms: 9000,
            capture_pdf: true,
            user_agent: Some("plain".into())
        }]
    );
    let ok = h.completion(32)["ok"].clone();
    assert_eq!(ok["final_url"], "https://pub.example.org/p.pdf");
    assert_eq!(ok["status"], 200);
    assert_eq!(ok["url_trail"].as_array().unwrap().len(), 2);
    assert_eq!(ok["pdf"]["len"], pdf.len());
    assert!(ok["page"].is_null());
    assert_eq!(ok["inspect"]["expect"], "pdf");
    let path = h
        .bodies
        .get(ok["pdf"]["handle"].as_u64().unwrap())
        .unwrap()
        .path
        .clone()
        .unwrap();
    assert_eq!(h.fs.read_bytes(&path).unwrap().len(), pdf.len());
}

#[test]
fn browser_load_page_becomes_a_memory_body_inspected_with_the_effects_spec() {
    let bridge = FakeBridge {
        load_result: BrowserLoadResult {
            final_url: ARTICLE_URL.into(),
            status: 0,
            url_trail: vec![ARTICLE_URL.into()],
            page_html: Some(ARTICLE_HTML.into()),
            pdf: None,
            ms: 12,
        },
        ..FakeBridge::new()
    };
    let mut h = Harness::new(first_step_only(vec![browser_effect(
        33,
        json!({ "url": ARTICLE_URL, "timeout_ms": 9000 }),
    )]));
    h.kick(Some(&bridge), &RecHttp::new());
    let ok = h.completion(33)["ok"].clone();
    assert!(ok["pdf"].is_null());
    assert!(ok["status"].is_null(), "an unknown status stays unknown");
    let mem = h
        .bodies
        .get(ok["page"]["handle"].as_u64().unwrap())
        .unwrap()
        .mem
        .clone()
        .unwrap();
    assert_eq!(String::from_utf8(mem).unwrap(), ARTICLE_HTML);
    assert_eq!(ok["inspect"]["expect"], "page");
}

// ---------------------------------------------------------------- Runner: institutional http

#[test]
fn institutional_http_requests_get_the_browsers_cookies_open_access_ones_do_not() {
    let bridge = FakeBridge {
        cookies: vec![BridgeCookie {
            name: "sid".into(),
            value: "SECRET".into(),
            domain: ".example.org".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires: None,
        }],
        ..FakeBridge::new()
    };
    let http = RecHttp::new();
    let mut h = Harness::new(first_step_only(vec![
        http_effect(
            41,
            "inst",
            "https://pub.example.org/a",
            "page",
            "none",
            "get",
        ),
        http_effect(42, "oa", "https://pub.example.org/b", "page", "none", "get"),
    ]));
    h.kick(Some(&bridge), &http);
    assert_eq!(h.completions().len(), 2);
    let cookie_for = |url: &str| {
        http.seen
            .borrow()
            .iter()
            .find(|(u, _)| u == url)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(
        cookie_for("https://pub.example.org/a").as_deref(),
        Some("sid=SECRET")
    );
    // the bridge is asked for the institutional request only
    assert_eq!(
        *bridge.cookie_calls.borrow(),
        vec!["https://pub.example.org/a".to_owned()]
    );
}

#[test]
fn signed_in_an_institutional_page_get_is_loaded_by_the_browser_and_answered_as_http_ok() {
    let bridge = FakeBridge {
        load_result: BrowserLoadResult {
            final_url: ARTICLE_URL.into(),
            status: 200,
            url_trail: Vec::new(),
            page_html: Some(ARTICLE_HTML.into()),
            pdf: None,
            ms: 9,
        },
        ..FakeBridge::new()
    };
    let http = RecHttp::new();
    let mut h = Harness::new(first_step_only(vec![http_effect(
        51,
        "inst",
        ARTICLE_URL,
        "page",
        "page",
        "get",
    )]));
    h.runner.login.mark_signed_in(h.clock.0);
    h.kick(Some(&bridge), &http);
    assert!(http.urls().is_empty(), "the plain network was used");
    assert_eq!(
        *bridge.load_reqs.borrow(),
        vec![BrowserLoadRequest {
            url: ARTICLE_URL.into(),
            timeout_ms: 7000,
            capture_pdf: true,
            user_agent: Some("plain".into())
        }]
    );
    let ok = h.completion(51)["ok"].clone();
    assert_eq!(ok["status"], 200);
    assert_eq!(ok["final_url"], ARTICLE_URL);
    let mem = h
        .bodies
        .get(ok["body"]["handle"].as_u64().unwrap())
        .unwrap()
        .mem
        .clone()
        .unwrap();
    assert_eq!(String::from_utf8(mem).unwrap(), ARTICLE_HTML);
    assert_eq!(ok["inspect"]["expect"], "page");
}

#[test]
fn signed_in_a_pdf_the_browser_gets_is_returned_as_a_retained_pdf_body() {
    let pdf = pdf_bytes();
    let bridge = FakeBridge {
        load_result: BrowserLoadResult {
            final_url: "https://pub.example.org/p.pdf".into(),
            status: 200,
            url_trail: Vec::new(),
            page_html: None,
            pdf: Some(CapturedPdf {
                bytes: pdf.clone(),
                url: "https://pub.example.org/p.pdf".into(),
                filename: None,
            }),
            ms: 9,
        },
        ..FakeBridge::new()
    };
    let mut h = Harness::new(first_step_only(vec![http_effect(
        52,
        "inst",
        "https://pub.example.org/p.pdf",
        "pdf",
        "pdf",
        "get",
    )]));
    h.runner.login.mark_signed_in(h.clock.0);
    h.kick(Some(&bridge), &RecHttp::new());
    let ok = h.completion(52)["ok"].clone();
    assert_eq!(ok["inspect"]["expect"], "pdf");
    assert_eq!(ok["bytes"], pdf.len());
    let path = h
        .bodies
        .get(ok["body"]["handle"].as_u64().unwrap())
        .unwrap()
        .path
        .clone()
        .unwrap();
    assert_eq!(h.fs.read_bytes(&path).unwrap().len(), pdf.len());
}

#[test]
fn not_signed_in_other_routes_api_specs_and_posts_use_http_and_a_failing_browser_falls_back() {
    let bridge = FakeBridge::new();
    let http = RecHttp::new();
    let second_batch = Rc::new(std::cell::Cell::new(false));
    let sent_second = Rc::new(std::cell::Cell::new(false));
    let (flag, sent) = (second_batch.clone(), sent_second.clone());
    let mut h = Harness::new(move |n| {
        if n == 1 {
            vec![
                http_effect(61, "inst", "https://a.test/page", "page", "none", "get"), // not signed in
                http_effect(62, "oa", "https://b.test/page", "page", "none", "get"),
            ]
        } else if flag.get() && !sent.replace(true) {
            vec![
                http_effect(63, "inst", "https://c.test/post", "page", "none", "post"),
                http_effect(64, "inst", "https://d.test/api", "api", "none", "get"),
            ]
        } else {
            Vec::new()
        }
    });
    h.kick(Some(&bridge), &http);
    assert!(
        h.completions()
            .iter()
            .filter(|c| c["op"] == 61 || c["op"] == 62)
            .count()
            == 2
    );

    h.runner.login.mark_signed_in(h.clock.0);
    second_batch.set(true);
    h.kick(Some(&bridge), &http);
    assert!(
        h.completions()
            .iter()
            .filter(|c| c["op"] == 63 || c["op"] == 64)
            .count()
            == 2
    );
    assert!(bridge.load_reqs.borrow().is_empty(), "the browser was used");
    assert_eq!(
        http.urls(),
        vec![
            "https://a.test/page",
            "https://b.test/page",
            "https://c.test/post",
            "https://d.test/api"
        ]
    );

    // a browser that fails falls back to the plain network
    let failing = FakeBridge {
        load_fails: true,
        ..FakeBridge::new()
    };
    let http2 = RecHttp::new();
    let mut h2 = Harness::new(first_step_only(vec![http_effect(
        71,
        "inst",
        "https://e.test/page",
        "page",
        "none",
        "get",
    )]));
    h2.runner.login.mark_signed_in(h2.clock.0);
    h2.kick(Some(&failing), &http2);
    assert_eq!(http2.urls(), vec!["https://e.test/page"]);
    assert_eq!(h2.completion(71)["ok"]["status"], 200);
}

// ---------------------------------------------------------------- Runner: cancel

fn snapshot_for_run() -> ItemSnapshot {
    ItemSnapshot {
        item: 1,
        key: "1/ABCD1234".into(),
        library: ItemLibrary {
            id: 1,
            kind: "user".into(),
            files_editable: true,
            name: "My Library".into(),
        },
        regular: true,
        feed: false,
        item_type: "journalArticle".into(),
        title: "Paper".into(),
        fields: ItemFields {
            doi: "10.1/1".into(),
            pmid: String::new(),
            pmcid: String::new(),
            url: String::new(),
            archive_id: String::new(),
            extra: String::new(),
        },
        pdf_attachments: 0,
        best_attachment: BestAttachment {
            kind: "none".into(),
            exists: None,
        },
    }
}

#[test]
fn cancelling_a_run_aborts_the_in_flight_request_and_tells_the_engine() {
    let mut h = Harness::new(first_step_only(vec![http_effect(
        10,
        "oa",
        "https://oa.example.test/paper.pdf",
        "pdf",
        "pdf",
        "get",
    )]));
    let http = RecHttp::new();
    h.runner.send(vec![Command::StartRun {
        run: 1,
        mode: "oa_only".into(),
        interactive: false,
        items: vec![snapshot_for_run()],
        resume: Vec::new(),
    }]);
    h.runner.step_once(
        &mut h.wasm,
        &mut h.bodies,
        &mut h.state,
        &h.fs,
        None,
        &mut NoCb,
        0,
        0,
    );
    let pending = h.runner.take_pending_ops();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].op(), 10);
    assert!(!h.runner.is_op_cancelled(10));

    h.runner.send(vec![Command::CancelRun { run: 1 }]);
    assert!(
        h.runner.is_op_cancelled(10),
        "the request is still allowed to run"
    );

    // the aborted request is never sent
    for p in pending {
        h.runner.execute_pending_op(
            p,
            &mut h.wasm,
            &mut h.client,
            &http,
            &mut h.bodies,
            &h.fs,
            &h.clock,
            None,
            None,
            None,
            &mut NoCb,
        );
    }
    assert!(http.seen.borrow().is_empty());

    // the engine is told the run was cancelled and that the request was aborted
    h.runner.step_once(
        &mut h.wasm,
        &mut h.bodies,
        &mut h.state,
        &h.fs,
        None,
        &mut NoCb,
        1,
        1,
    );
    let second = h.inputs.borrow()[1].clone();
    assert_eq!(second["commands"][0]["type"], "cancel_run");
    assert_eq!(second["commands"][0]["run"], 1);
    assert_eq!(second["completions"][0]["op"], 10);
    assert_eq!(second["completions"][0]["err"]["kind"], "cancelled");
    // nothing was staged for the aborted download
    assert_eq!(h.bodies.stats(), (0, 0));
}

// ---------------------------------------------------------------- Runner: broken and missing downloads

/// A network that always fails (`None`) or always answers with the given status and a small page.
struct StatusHttp(Option<u16>);

impl HttpBackend for StatusHttp {
    fn send(&self, _req: HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
        match self.0 {
            Some(status) => Ok(zn_base::traits::HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: b"<html>gone</html>".to_vec(),
            }),
            None => Err(CoreError::Io("connection reset by peer".into())),
        }
    }
}

#[test]
fn a_broken_or_missing_download_answers_the_engine_and_stages_nothing() {
    let url = "https://oa.example.test/paper.pdf";

    // the connection breaks: the engine gets an error for the op, nothing is left on disk or in memory
    let mut broken = Harness::new(first_step_only(vec![http_effect(
        81, "oa", url, "pdf", "pdf", "get",
    )]));
    broken.kick(None, &StatusHttp(None));
    let c = broken.completion(81);
    assert!(c.get("ok").is_none(), "{c}");
    assert!(c["err"]["kind"].is_string(), "{c}");
    assert_eq!(broken.bodies.stats(), (0, 0));
    assert!(broken.fs.0.borrow().is_empty());

    // the server says 404: an answer, not a failure, and no PDF body is kept
    let mut missing = Harness::new(first_step_only(vec![http_effect(
        82, "oa", url, "pdf", "pdf", "get",
    )]));
    missing.kick(None, &StatusHttp(Some(404)));
    let c2 = missing.completion(82);
    assert_eq!(c2["ok"]["status"], 404);
    assert!(c2["ok"]["body"].is_null(), "{c2}");
    assert_eq!(missing.bodies.stats(), (0, 0));
    assert!(missing.fs.0.borrow().is_empty());
}
