//! Parity tests for `core/test/fulltext/login.test.ts`: the decision table and the sign-in controller.
//! The engine's page classifier is replaced by a URL-based one (the TS tests use the real WASM engine).

use super::*;
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

const ARTICLE_URL: &str = "https://www.nature.com/articles/s41586-020-2649-2";
const ARTICLE_HTML: &str = "<html><head><meta name='citation_pdf_url' content='https://www.nature.com/a.pdf'><title>x</title></head><body>article</body></html>";
const CA_URL: &str = "https://login.microsoftonline.com/x/login?secret=1";
const CA_HTML: &str =
    "<html><body>AADSTS53000: Device is not in required device state: compliant.</body></html>";
const IDP_URL: &str = "https://login.openathens.net/auth/x";
const ENTRY_URL: &str = "https://go.openathens.net/redirector/ucl.ac.uk?url=x";

fn pdf_bytes() -> Vec<u8> {
    format!(
        "%PDF-1.4\n{}trailer\n<< /Root 1 0 R >>\n%%EOF\n",
        "% filler line of ordinary pdf comment text................\n".repeat(900)
    )
    .into_bytes()
}

// ---------------------------------------------------------------- decide (pure table)

fn state(s: &str, code: Option<&str>) -> LoginState {
    LoginState {
        state: s.to_owned(),
        code: code.map(str::to_owned),
    }
}

fn base<'a>() -> DecideInput<'a> {
    DecideInput {
        state: None,
        state_str: Some("pending"),
        elapsed_ms: 0,
        timeout_ms: 60_000,
        extended: false,
        window_closed: false,
        user_action: None,
        pdf_captured: false,
    }
}

#[test]
fn decide_priority_is_pdf_then_closed_or_skip_then_handoff_then_refused_then_landed_then_timeout() {
    let landed = state("landed", None);
    let all = DecideInput {
        pdf_captured: true,
        window_closed: true,
        user_action: Some(LoginUserAction::Handoff),
        state: Some(&landed),
        elapsed_ms: 99_999,
        ..base()
    };
    assert_eq!(decide(&all).done, Some(LoginResult::Pdf));
    let no_pdf = DecideInput {
        pdf_captured: false,
        ..all.clone()
    };
    assert_eq!(decide(&no_pdf).done, Some(LoginResult::ClosedByUser));
    let handoff_only = DecideInput {
        window_closed: false,
        ..no_pdf.clone()
    };
    assert_eq!(decide(&handoff_only).done, Some(LoginResult::Handoff));

    // the Skip button closes like the window does, even on a landed page
    let skip = decide(&DecideInput {
        user_action: Some(LoginUserAction::Skip),
        state: Some(&landed),
        ..base()
    });
    assert_eq!(skip.done, Some(LoginResult::ClosedByUser));

    // refused beats landed and timeout; the code travels along, an absent code is none
    let refused_code = state("refused", Some("AADSTS53000"));
    let r = decide(&DecideInput {
        state: Some(&refused_code),
        elapsed_ms: 99_999,
        ..base()
    });
    assert_eq!(r.done, Some(LoginResult::CaBlocked));
    assert_eq!(r.ca_error.as_deref(), Some("AADSTS53000"));
    let refused_plain = state("refused", None);
    let r2 = decide(&DecideInput {
        state: Some(&refused_plain),
        ..base()
    });
    assert_eq!(r2.done, Some(LoginResult::CaBlocked));
    assert_eq!(r2.ca_error, None);

    // landed beats the timeout; a pending page only times out at the limit
    let late_landed = decide(&DecideInput {
        state: Some(&landed),
        elapsed_ms: 99_999,
        ..base()
    });
    assert_eq!(late_landed.done, Some(LoginResult::Landed));
    assert_eq!(
        decide(&DecideInput {
            elapsed_ms: 60_000,
            ..base()
        })
        .done,
        Some(LoginResult::Timeout)
    );
}

#[test]
fn keep_waiting_is_offered_at_75_percent_and_extends_once() {
    let at = |elapsed: i64, extended: bool, action: Option<LoginUserAction>| {
        decide(&DecideInput {
            elapsed_ms: elapsed,
            extended,
            user_action: action,
            ..base()
        })
    };
    assert!(!at(44_999, false, None).offer_keep_waiting);
    assert_eq!(
        at(45_000, false, None),
        Decision {
            offer_keep_waiting: true,
            ..Default::default()
        }
    );
    assert_eq!(
        at(60_000, false, Some(LoginUserAction::KeepWaiting)),
        Decision {
            extend: true,
            ..Default::default()
        }
    );
    // already extended once: the next timeout is final
    assert_eq!(
        at(120_000, true, Some(LoginUserAction::KeepWaiting)).done,
        Some(LoginResult::Timeout)
    );
    // and nothing is offered a second time
    assert!(!at(100_000, true, None).offer_keep_waiting);
}

#[test]
fn a_challenge_page_only_asks_for_the_hint() {
    let challenge = state("challenge_shown", None);
    assert_eq!(
        decide(&DecideInput {
            state: Some(&challenge),
            ..base()
        }),
        Decision {
            show_challenge_hint: true,
            ..Default::default()
        }
    );
}

// ---------------------------------------------------------------- fakes

type Script = Box<dyn FnMut(usize, &mut WinState)>;

fn script(f: impl FnMut(usize, &mut WinState) + 'static) -> Script {
    Box::new(f)
}

fn noop_script() -> Script {
    Box::new(|_: usize, _: &mut WinState| {})
}

#[derive(Default)]
struct WinState {
    url: String,
    html_of: HashMap<String, String>,
    actions: Vec<LoginUserAction>,
    closed: bool,
    pdf: Option<CapturedPdf>,
    banners: Vec<BannerPatch>,
    finished: Vec<(FinishMode, Option<u64>)>,
    polls: usize,
}

struct Hub {
    clock: TestClock,
    scripts: RefCell<VecDeque<Script>>,
    opens: RefCell<Vec<LoginRequest>>,
    windows: RefCell<Vec<Rc<RefCell<WinState>>>>,
    parked: RefCell<Option<Rc<RefCell<WinState>>>>,
    waiting_updates: RefCell<Vec<(String, u32)>>,
}

impl Hub {
    fn new(clock: TestClock) -> Rc<Self> {
        Rc::new(Self {
            clock,
            scripts: RefCell::new(VecDeque::new()),
            opens: RefCell::new(Vec::new()),
            windows: RefCell::new(Vec::new()),
            parked: RefCell::new(None),
            waiting_updates: RefCell::new(Vec::new()),
        })
    }

    fn push(&self, s: Script) {
        self.scripts.borrow_mut().push_back(s);
    }

    fn window(&self, i: usize) -> Rc<RefCell<WinState>> {
        self.windows.borrow()[i].clone()
    }
}

struct Bridge(Rc<Hub>);

struct Win {
    st: Rc<RefCell<WinState>>,
    script: Script,
    hub: Rc<Hub>,
}

impl LoginSession for Win {
    fn url(&self) -> String {
        self.st.borrow().url.clone()
    }
    fn html(&mut self, _max_chars: usize) -> String {
        let s = self.st.borrow();
        s.html_of.get(&s.url).cloned().unwrap_or_default()
    }
    fn take_actions(&mut self) -> Vec<LoginUserAction> {
        std::mem::take(&mut self.st.borrow_mut().actions)
    }
    fn closed(&self) -> bool {
        self.st.borrow().closed
    }
    fn captured_pdf(&self) -> Option<CapturedPdf> {
        self.st.borrow().pdf.clone()
    }
    fn set_banner(&mut self, patch: BannerPatch) {
        self.st.borrow_mut().banners.push(patch);
    }
    fn wait_for_change(&mut self, ms: u64) {
        self.hub.clock.advance(ms as i64);
        let mut s = self.st.borrow_mut();
        s.polls += 1;
        let n = s.polls;
        (self.script)(n, &mut *s);
    }
    fn finish(&mut self, mode: FinishMode, standby_ms: Option<u64>) {
        self.st.borrow_mut().finished.push((mode, standby_ms));
        if mode == FinishMode::Standby {
            *self.hub.parked.borrow_mut() = Some(self.st.clone());
        }
    }
}

impl BrowserBridge for Bridge {
    fn open_login(&self, req: &LoginRequest) -> CoreResult<Box<dyn LoginSession>> {
        let hub = &self.0;
        hub.opens.borrow_mut().push(req.clone());
        let script = hub
            .scripts
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(noop_script);
        let parked = hub.parked.borrow_mut().take();
        let st = match parked {
            // the parked window is reused: a new session, the old page still showing
            Some(s) => {
                s.borrow_mut().finished.clear();
                s
            }
            None => {
                let s = Rc::new(RefCell::new(WinState::default()));
                hub.windows.borrow_mut().push(s.clone());
                s
            }
        };
        Ok(Box::new(Win {
            st,
            script,
            hub: hub.clone(),
        }))
    }
    fn update_waiting(&self, realm: &str, waiting: u32) {
        self.0
            .waiting_updates
            .borrow_mut()
            .push((realm.to_owned(), waiting));
    }
    fn load(&self, _req: &BrowserLoadRequest) -> CoreResult<BrowserLoadResult> {
        Err(CoreError::Unsupported("unused".into()))
    }
    fn cookies_for(&self, _url: &str) -> CoreResult<Vec<BridgeCookie>> {
        Ok(Vec::new())
    }
    fn close_all(&self) {}
}

/// Classifies pages by URL like the real engine would: the Entra "device not compliant" page is refused,
/// publisher article pages are landed, everything else is pending. The first `challenge_calls` classifications
/// of any other page answer "challenge_shown".
struct UrlEngine {
    calls: usize,
    challenge_calls: usize,
}

impl FulltextEngineBackend for UrlEngine {
    fn step_json(&mut self, _: &str) -> Result<String, EngineBridgeError> {
        Ok(
            r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#
                .into(),
        )
    }
    fn inspect_json(&mut self, meta: &str, _body: &[u8]) -> Result<String, EngineBridgeError> {
        let v: Value = serde_json::from_str(meta).unwrap();
        let expect = v["spec"]["expect"].as_str().unwrap_or("none");
        Ok(json!({ "ok": { "expect": expect } }).to_string())
    }
    fn login_state_json(&mut self, url: &str, html: &str) -> Result<String, EngineBridgeError> {
        self.calls += 1;
        let out = if url.contains("login.microsoftonline.com") && html.contains("AADSTS53000") {
            json!({ "ok": { "state": "refused", "code": "AADSTS53000" } })
        } else if url.contains("nature.com/articles")
            || url.contains("sciencedirect.com/science/article")
        {
            json!({ "ok": { "state": "landed" } })
        } else if self.calls <= self.challenge_calls {
            json!({ "ok": { "state": "challenge_shown" } })
        } else {
            json!({ "ok": { "state": "pending" } })
        };
        Ok(out.to_string())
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

struct Rig {
    hub: Rc<Hub>,
    clock: TestClock,
    wasm: WasmHost,
    bodies: BodyStore,
    fs: MemFs,
    ctl: LoginController,
}

impl Rig {
    fn new() -> Self {
        Self::with_engine(UrlEngine {
            calls: 0,
            challenge_calls: 0,
        })
    }

    fn with_engine(engine: UrlEngine) -> Self {
        let clock = TestClock::new(1_000_000);
        Self {
            hub: Hub::new(clock.clone()),
            clock,
            wasm: WasmHost::new(Box::new(engine)),
            bodies: BodyStore::new("/mem/ft-login"),
            fs: MemFs::default(),
            ctl: LoginController::new(),
        }
    }

    fn open_with(
        &mut self,
        req: &LoginReq,
        institution: Option<&str>,
        open_external: Option<&dyn Fn(&str)>,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<LoginOk, OpError> {
        let bridge = Bridge(self.hub.clone());
        let mut env = LoginEnv {
            bridge: Some(&bridge),
            wasm: &mut self.wasm,
            bodies: &mut self.bodies,
            fs: &self.fs,
            clock: &self.clock,
            institution_name: institution,
            open_external,
            poll_ms: Some(500),
            linger_ms: Some(0),
            standby_ms: Some(120_000),
            cancelled,
        };
        self.ctl.open(1, req, &mut env)
    }

    fn open(&mut self, req: &LoginReq) -> LoginOk {
        self.open_with(req, None, None, None).unwrap()
    }
}

fn req(tweak: impl FnOnce(&mut LoginReq)) -> LoginReq {
    let mut r = LoginReq {
        kind: "login".into(),
        realm: "openathens".into(),
        entry_url: ENTRY_URL.into(),
        item_title: Some("A paper".into()),
        waiting: Some(2),
        timeout_ms: Some(60_000),
        capture_pdf: Some(false),
    };
    tweak(&mut r);
    r
}

/// pending on the IdP for `n - 1` polls, then the article
fn land_after(n: usize) -> Script {
    script(move |i, s| {
        if i < n {
            s.url = IDP_URL.into();
        } else {
            s.url = ARTICLE_URL.into();
            s.html_of.insert(ARTICLE_URL.into(), ARTICLE_HTML.into());
        }
    })
}

fn banner_hints(w: &WinState) -> Vec<bool> {
    w.banners.iter().filter_map(|b| b.challenge_hint).collect()
}

// ---------------------------------------------------------------- controller

#[test]
fn landed_after_n_polls_stages_the_page_inspects_it_and_parks_the_window() {
    let mut rig = Rig::new();
    rig.hub.push(land_after(4));
    let ok = rig.open(&req(|_| {}));
    assert_eq!(ok.result, LoginResult::Landed);
    assert_eq!(ok.final_url, ARTICLE_URL);
    let page = ok.page.expect("page body");
    assert_eq!(page.len, ARTICLE_HTML.len());
    assert_eq!(
        rig.bodies.get(page.handle).unwrap().mem.as_deref(),
        Some(ARTICLE_HTML.as_bytes())
    );
    assert_eq!(ok.inspect.expect, "page");

    let w = rig.hub.window(0);
    let w = w.borrow();
    assert_eq!(w.polls, 4);
    assert_eq!(w.finished, vec![(FinishMode::Standby, Some(120_000))]);
    assert_eq!(
        rig.hub.opens.borrow()[0],
        LoginRequest {
            entry_url: ENTRY_URL.into(),
            realm: "openathens".into(),
            institution_name: None,
            kind: "login".into(),
            item_title: Some("A paper".into()),
            waiting: 2,
            capture_pdf: false,
        }
    );
    assert_eq!(
        w.banners[0],
        BannerPatch {
            waiting: Some(2),
            challenge_hint: Some(false),
            offer_keep_waiting: Some(false),
            status: None,
        }
    );
    assert!(rig.ctl.signed_in_at > 0);
}

#[test]
fn closed_by_the_user_closes_the_window_and_signs_nothing_in() {
    let mut rig = Rig::new();
    rig.hub.push(script(|n, s| {
        s.url = IDP_URL.into();
        if n == 3 {
            s.closed = true;
        }
    }));
    let ok = rig.open(&req(|_| {}));
    assert_eq!(ok.result, LoginResult::ClosedByUser);
    assert!(ok.page.is_none());
    assert_eq!(
        rig.hub.window(0).borrow().finished,
        vec![(FinishMode::Close, None)]
    );
    assert_eq!(rig.ctl.signed_in_at, 0);
}

#[test]
fn the_skip_button_ends_the_sign_in_as_closed_by_the_user() {
    let mut rig = Rig::new();
    rig.hub.push(script(|n, s| {
        s.url = IDP_URL.into();
        if n == 2 {
            s.actions.push(LoginUserAction::Skip);
        }
    }));
    assert_eq!(rig.open(&req(|_| {})).result, LoginResult::ClosedByUser);
}

#[test]
fn hand_off_opens_the_entry_url_in_the_users_browser_and_closes_the_window() {
    let mut rig = Rig::new();
    rig.hub.push(script(|n, s| {
        s.url = IDP_URL.into();
        if n == 2 {
            s.actions.push(LoginUserAction::Handoff);
        }
    }));
    let opened: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let open_external = |u: &str| opened.borrow_mut().push(u.to_owned());
    let ok = rig
        .open_with(&req(|_| {}), None, Some(&open_external), None)
        .unwrap();
    assert_eq!(ok.result, LoginResult::Handoff);
    // the page the window was on, query stripped
    assert_eq!(ok.final_url, IDP_URL);
    assert_eq!(opened.borrow().len(), 1);
    assert!(
        opened.borrow()[0].starts_with("https://go.openathens.net/redirector/ucl.ac.uk"),
        "{:?}",
        opened.borrow()
    );
    assert_eq!(rig.hub.window(0).borrow().finished[0].0, FinishMode::Close);
}

#[test]
fn timeout_offers_keep_waiting_at_75_percent_and_a_click_extends_exactly_once() {
    let mut rig = Rig::new();
    rig.hub.push(script(|_n, s| s.url = IDP_URL.into()));
    let r1 = rig.open(&req(|r| r.timeout_ms = Some(5000)));
    assert_eq!(r1.result, LoginResult::Timeout);
    {
        let w = rig.hub.window(0);
        let w = w.borrow();
        assert_eq!(w.polls, 10); // 5000 ms / 500 ms
        let offer = w
            .banners
            .iter()
            .position(|b| b.offer_keep_waiting == Some(true))
            .expect("keep waiting was offered");
        assert!(offer > 0);
        // offered once, before the timeout
        assert_eq!(
            w.banners
                .iter()
                .filter(|b| b.offer_keep_waiting == Some(true))
                .count(),
            1
        );
    }

    // the user clicks Keep waiting when offered: the timeout doubles, then ends
    let mut rig2 = Rig::new();
    rig2.hub.push(script(|n, s| {
        s.url = IDP_URL.into();
        if n == 8 {
            s.actions.push(LoginUserAction::KeepWaiting);
        }
    }));
    let r2 = rig2.open(&req(|r| r.timeout_ms = Some(5000)));
    assert_eq!(r2.result, LoginResult::Timeout);
    let w2 = rig2.hub.window(0);
    let w2 = w2.borrow();
    assert_eq!(w2.polls, 20);
    assert!(w2
        .banners
        .iter()
        .any(|b| b.offer_keep_waiting == Some(false)));
}

#[test]
fn ca_blocked_comes_from_the_login_state_of_an_entra_page_and_keeps_no_query() {
    let mut rig = Rig::new();
    rig.hub.push(script(|_n, s| {
        s.url = CA_URL.into();
        s.html_of.insert(CA_URL.into(), CA_HTML.into());
    }));
    let ok = rig.open(&req(|_| {}));
    assert_eq!(ok.result, LoginResult::CaBlocked);
    assert_eq!(ok.ca_error.as_deref(), Some("AADSTS53000"));
    assert_eq!(ok.final_url, "https://login.microsoftonline.com/x/login");
    let w = rig.hub.window(0);
    let w = w.borrow();
    assert_eq!(w.finished[0].0, FinishMode::Close);
    assert!(w.banners.iter().any(|b| b.status.is_some()));
}

#[test]
fn a_challenge_page_keeps_the_window_open_and_shows_the_hint_until_it_goes_away() {
    let mut rig = Rig::with_engine(UrlEngine {
        calls: 0,
        challenge_calls: 2,
    });
    rig.hub.push(script(|n, s| {
        s.url = IDP_URL.into();
        s.html_of.insert(IDP_URL.into(), "x".into());
        if n == 6 {
            s.closed = true;
        }
    }));
    let ok = rig.open(&req(|_| {}));
    assert_eq!(ok.result, LoginResult::ClosedByUser);
    let hints = banner_hints(&rig.hub.window(0).borrow());
    assert!(hints.contains(&true), "{hints:?}");
    assert_eq!(hints.last(), Some(&false));
}

#[test]
fn a_pdf_captured_after_sign_in_is_staged_as_a_pdf_body_and_the_window_is_parked() {
    let pdf = pdf_bytes();
    let captured = pdf.clone();
    let mut rig = Rig::new();
    rig.hub.push(script(move |n, s| {
        s.url = IDP_URL.into();
        if n == 3 {
            s.pdf = Some(CapturedPdf {
                bytes: captured.clone(),
                url: "https://pub.example.org/paper.pdf".into(),
                filename: None,
            });
        }
    }));
    let ok = rig.open(&req(|r| r.capture_pdf = Some(true)));
    assert_eq!(ok.result, LoginResult::Pdf);
    assert_eq!(ok.final_url, "https://pub.example.org/paper.pdf");
    let body = ok.pdf.expect("pdf body");
    assert_eq!(body.len, pdf.len());
    let path = rig.bodies.get(body.handle).unwrap().path.clone().unwrap();
    assert!(rig.fs.exists(&path));
    assert_eq!(rig.fs.read_bytes(&path).unwrap().len(), pdf.len());
    assert_eq!(ok.inspect.expect, "pdf");
    assert!(ok.page.is_none());
    assert_eq!(
        rig.hub.window(0).borrow().finished[0].0,
        FinishMode::Standby
    );
    assert!(rig.hub.opens.borrow()[0].capture_pdf);
}

#[test]
fn standby_reuse_the_second_login_takes_the_parked_window_and_ignores_its_stale_page() {
    let mut rig = Rig::new();
    rig.hub.push(land_after(2));
    rig.hub.push(script(|n, s| {
        // the old publisher page is still showing for 3 polls, then the new route's IdP, then it lands
        if n >= 6 {
            s.url = "https://www.sciencedirect.com/science/article/pii/S0".into();
            s.html_of.insert(s.url.clone(), ARTICLE_HTML.into());
        } else if n >= 4 {
            s.url = IDP_URL.into();
        }
    }));
    let first = rig.open(&req(|_| {}));
    assert_eq!(first.result, LoginResult::Landed);
    assert!(rig.hub.parked.borrow().is_some());

    let second = rig.open(&req(|r| {
        r.realm = "saml".into();
        r.entry_url = "https://sp.nature.com/saml/login?idp=x".into();
    }));
    assert_eq!(second.result, LoginResult::Landed);
    assert_eq!(
        rig.hub.windows.borrow().len(),
        1,
        "a second window was opened"
    );
    assert_eq!(rig.hub.opens.borrow().len(), 2);
    // cumulative: 2 for the first route, then 3 polls on the stale page / IdP, landing at the 6th
    assert_eq!(rig.hub.window(0).borrow().polls, 6);
}

#[test]
fn a_waiting_count_reaches_the_window_only_while_a_window_is_open() {
    let rig = Rig::new();
    let bridge = Bridge(rig.hub.clone());
    let mut ctl = LoginController::new();

    // no window: harmless, nothing is forwarded
    ctl.update(9, Some(&bridge));
    assert!(rig.hub.waiting_updates.borrow().is_empty());

    ctl.active_realm = Some("openathens".into());
    assert!(ctl.active());
    ctl.update(5, Some(&bridge));
    assert_eq!(
        *rig.hub.waiting_updates.borrow(),
        vec![("openathens".to_owned(), 5)]
    );

    ctl.active_realm = None;
    ctl.update(7, Some(&bridge));
    assert_eq!(rig.hub.waiting_updates.borrow().len(), 1);
}

#[test]
fn a_cancelled_run_closes_the_window_and_fails_with_cancelled() {
    let mut rig = Rig::new();
    let flag = Rc::new(Cell::new(false));
    let raise = flag.clone();
    rig.hub.push(script(move |n, s| {
        s.url = IDP_URL.into();
        if n == 3 {
            raise.set(true);
        }
    }));
    let is_cancelled = || flag.get();
    let err = rig
        .open_with(&req(|_| {}), None, None, Some(&is_cancelled))
        .unwrap_err();
    assert_eq!(err.kind, OpErrKind::Cancelled);
    assert_eq!(
        rig.hub.window(0).borrow().finished.last(),
        Some(&(FinishMode::Close, None))
    );
    assert!(!rig.ctl.active());
}

#[test]
fn an_entry_url_that_is_not_http_never_reaches_the_browser() {
    let mut rig = Rig::new();
    for bad in ["file:///etc/passwd", "javascript:alert(1)", ""] {
        let ok = rig.open(&req(|r| r.entry_url = bad.into()));
        assert_eq!(ok.result, LoginResult::ClosedByUser, "{bad:?}");
        assert!(ok.page.is_none() && ok.pdf.is_none());
    }
    assert!(rig.hub.opens.borrow().is_empty());
}

#[test]
fn without_a_bridge_login_hands_off_and_a_warm_up_is_unavailable() {
    let mut wasm = WasmHost::new(Box::new(UrlEngine {
        calls: 0,
        challenge_calls: 0,
    }));
    let mut bodies = BodyStore::new("/mem/ft-login");
    let fs = MemFs::default();
    let clock = TestClock::new(1_000_000);
    let mut ctl = LoginController::new();
    let mut env = LoginEnv {
        bridge: None,
        wasm: &mut wasm,
        bodies: &mut bodies,
        fs: &fs,
        clock: &clock,
        institution_name: None,
        open_external: None,
        poll_ms: Some(500),
        linger_ms: Some(0),
        standby_ms: None,
        cancelled: None,
    };
    let ok = ctl.open(1, &req(|_| {}), &mut env).unwrap();
    assert_eq!(ok.result, LoginResult::Handoff);
    assert_eq!(ok.final_url, ENTRY_URL);
    assert_eq!(ok.inspect.expect, "none");
    assert!(ok.page.is_none() && ok.pdf.is_none() && ok.ca_error.is_none());

    let warm = ctl.warm_up("https://x.test/", "x", 1000, &mut env);
    assert_eq!(warm.result, "unavailable");
    assert_eq!(warm.final_url, "");
}

#[test]
fn the_institution_name_reaches_the_bridge_on_the_login_request() {
    let mut rig = Rig::new();
    rig.hub.push(land_after(1));
    rig.open_with(&req(|_| {}), Some("University College London"), None, None)
        .unwrap();
    assert_eq!(
        rig.hub.opens.borrow()[0].institution_name.as_deref(),
        Some("University College London")
    );
}

#[test]
fn a_warm_up_that_lands_reports_the_stripped_url_and_does_not_park_the_window() {
    let mut rig = Rig::new();
    rig.hub.push(land_after(2));
    let bridge = Bridge(rig.hub.clone());
    let mut env = LoginEnv {
        bridge: Some(&bridge),
        wasm: &mut rig.wasm,
        bodies: &mut rig.bodies,
        fs: &rig.fs,
        clock: &rig.clock,
        institution_name: Some("University College London"),
        open_external: None,
        poll_ms: Some(500),
        linger_ms: Some(0),
        standby_ms: Some(120_000),
        cancelled: None,
    };
    let res = rig.ctl.warm_up(
        "https://go.openathens.net/redirector/x?url=y",
        "openathens",
        60_000,
        &mut env,
    );
    assert_eq!(res.result, "landed");
    assert_eq!(res.final_url, ARTICLE_URL);
    assert_eq!(rig.hub.opens.borrow()[0].kind, "warmup");
    assert_eq!(
        rig.hub.window(0).borrow().finished,
        vec![(FinishMode::Close, None)]
    );
    assert!(rig.hub.parked.borrow().is_none());
    assert!(rig.ctl.signed_in_at > 0);
}
