//! Institutional sign-in controller (`core/src/fulltext/login.ts`) and embedded
//! browser bridge contract (`core/src/fulltext/browser-bridge.ts`).
//!
//! Portable and `wasm32-unknown-unknown` clean: no direct dependency on Electrobun,
//! `std::fs`, or `std::time::SystemTime`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Map;

use zn_base::error::CoreResult;
use crate::fulltext::host::{
    BodyRef, BodyStore, InspectMeta, InspectResp, Inspection, LoginOk, LoginReq, LoginResult,
    LoginState, RunId, stage_file_with,
};
use crate::fulltext::http::{ForeignCookie, OpError};
use crate::fulltext::host::OpErrKind;
use crate::fulltext::wasm::WasmHost;
use zn_base::traits::{Clock, FsBackend};
use zn_base::util::netguard::ParsedUrl;

pub const POLL_MS: u64 = 500;
/// Fraction of `timeout_ms` after which "Keep waiting" is offered.
pub const KEEP_WAITING_AT: f64 = 0.75;
pub const HTML_CAP: usize = 256 * 1024;
pub const LINGER_MS: u64 = 1500;
pub const STANDBY_MS: u64 = 120_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 300_000;
/// A reused window's old page is ignored by the classifier for at most this long after start.
pub const STALE_URL_MS: i64 = 20_000;
/// A sign-in counts as current for this long (12 hours).
pub const SIGNED_IN_MS: i64 = 12 * 60 * 60 * 1000;

// ---------------------------------------------------------------- browser-bridge contract

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginUserAction {
    Skip,
    Handoff,
    KeepWaiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishMode {
    Close,
    Standby,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPdf {
    pub bytes: Vec<u8>,
    pub url: String,
    pub filename: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BannerPatch {
    pub waiting: Option<u32>,
    pub offer_keep_waiting: Option<bool>,
    pub challenge_hint: Option<bool>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    pub entry_url: String,
    pub realm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institution_name: Option<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_title: Option<String>,
    pub waiting: u32,
    pub capture_pdf: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserLoadRequest {
    pub url: String,
    pub timeout_ms: u64,
    pub capture_pdf: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLoadResult {
    pub final_url: String,
    pub status: u16,
    pub url_trail: Vec<String>,
    pub page_html: Option<String>,
    pub pdf: Option<CapturedPdf>,
    pub ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    #[serde(default)]
    pub expires: Option<f64>,
}

impl From<&BridgeCookie> for ForeignCookie {
    fn from(c: &BridgeCookie) -> Self {
        Self {
            name: c.name.clone(),
            value: c.value.clone(),
            domain: c.domain.clone(),
            path: c.path.clone(),
            secure: c.secure,
            expires: c.expires,
        }
    }
}

pub trait LoginSession {
    fn url(&self) -> String;
    fn html(&mut self, max_chars: usize) -> String;
    fn take_actions(&mut self) -> Vec<LoginUserAction>;
    fn closed(&self) -> bool;
    fn captured_pdf(&self) -> Option<CapturedPdf>;
    fn set_banner(&mut self, patch: BannerPatch);
    fn wait_for_change(&mut self, ms: u64);
    fn finish(&mut self, mode: FinishMode, standby_ms: Option<u64>);
}

pub trait BrowserBridge {
    fn open_login(&self, req: &LoginRequest) -> CoreResult<Box<dyn LoginSession>>;
    fn update_waiting(&self, realm: &str, waiting: u32);
    fn load(&self, req: &BrowserLoadRequest) -> CoreResult<BrowserLoadResult>;
    fn cookies_for(&self, url: &str) -> CoreResult<Vec<BridgeCookie>>;
    fn close_all(&self);
}

// ---------------------------------------------------------------- pure decision

#[derive(Debug, Clone, Default)]
pub struct DecideInput<'a> {
    pub state: Option<&'a LoginState>,
    pub state_str: Option<&'a str>,
    pub elapsed_ms: i64,
    pub timeout_ms: i64,
    pub extended: bool,
    pub window_closed: bool,
    pub user_action: Option<LoginUserAction>,
    pub pdf_captured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Decision {
    pub done: Option<LoginResult>,
    pub ca_error: Option<String>,
    pub extend: bool,
    pub offer_keep_waiting: bool,
    pub show_challenge_hint: bool,
}

/// Pure poll decision (`core/src/fulltext/login.ts decide`).
/// Priority: pdfCaptured > windowClosed/skip > handoff > refused > landed > timeout
/// (after at most one "keep waiting" extension).
pub fn decide(s: &DecideInput<'_>) -> Decision {
    let st = s
        .state
        .map(|l| l.state.as_str())
        .or(s.state_str)
        .unwrap_or("");
    let code = s.state.and_then(|l| l.code.as_deref());
    let elapsed = s.elapsed_ms.max(0);
    let timeout = s.timeout_ms.max(0);

    if s.pdf_captured {
        return Decision {
            done: Some(LoginResult::Pdf),
            ..Default::default()
        };
    }
    if s.window_closed || s.user_action == Some(LoginUserAction::Skip) {
        return Decision {
            done: Some(LoginResult::ClosedByUser),
            ..Default::default()
        };
    }
    if s.user_action == Some(LoginUserAction::Handoff) {
        return Decision {
            done: Some(LoginResult::Handoff),
            ..Default::default()
        };
    }
    if st == "refused" {
        return Decision {
            done: Some(LoginResult::CaBlocked),
            ca_error: code.filter(|c| !c.is_empty()).map(str::to_owned),
            ..Default::default()
        };
    }
    if st == "landed" {
        return Decision {
            done: Some(LoginResult::Landed),
            ..Default::default()
        };
    }
    if timeout > 0 && elapsed >= timeout {
        if !s.extended && s.user_action == Some(LoginUserAction::KeepWaiting) {
            return Decision {
                extend: true,
                ..Default::default()
            };
        }
        return Decision {
            done: Some(LoginResult::Timeout),
            ..Default::default()
        };
    }
    let mut out = Decision::default();
    if st == "challenge_shown" {
        out.show_challenge_hint = true;
    }
    if !s.extended && timeout > 0 && (elapsed as f64) >= KEEP_WAITING_AT * (timeout as f64) {
        out.offer_keep_waiting = true;
    }
    out
}

// ---------------------------------------------------------------- helpers

/// `scheme://host/path` without userinfo, query or fragment (`""` when not an http(s) URL).
pub fn strip_url(url: &str) -> String {
    let Ok(u) = ParsedUrl::parse(url) else {
        return String::new();
    };
    if u.scheme != "http" && u.scheme != "https" {
        return String::new();
    }
    format!("{}://{}{}", u.scheme, u.host(), u.path)
}

pub fn is_http_url(url: &str) -> bool {
    if url.is_empty() || url.len() > 8192 {
        return false;
    }
    match ParsedUrl::parse(url) {
        Ok(u) => u.scheme == "http" || u.scheme == "https",
        Err(_) => false,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_owned(),
        None => s.to_owned(),
    }
}

// ---------------------------------------------------------------- controller

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInResult {
    pub result: String,
    pub final_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_error: Option<String>,
}

struct DriveParams {
    entry_url: String,
    realm: String,
    kind: String,
    item_title: Option<String>,
    waiting: u32,
    timeout_ms: i64,
    capture_pdf: bool,
    warm: bool,
}

struct Outcome {
    result: LoginResult,
    final_url: String,
    ca_error: Option<String>,
    html: String,
    pdf: Option<CapturedPdf>,
}

impl Outcome {
    fn closed() -> Self {
        Self {
            result: LoginResult::ClosedByUser,
            final_url: String::new(),
            ca_error: None,
            html: String::new(),
            pdf: None,
        }
    }
}

pub struct LoginEnv<'a> {
    pub bridge: Option<&'a dyn BrowserBridge>,
    pub wasm: &'a mut WasmHost,
    pub bodies: &'a mut BodyStore,
    pub fs: &'a dyn FsBackend,
    pub clock: &'a dyn Clock,
    pub institution_name: Option<&'a str>,
    pub open_external: Option<&'a dyn Fn(&str)>,
    pub poll_ms: Option<u64>,
    pub linger_ms: Option<u64>,
    pub standby_ms: Option<u64>,
    pub cancelled: Option<&'a dyn Fn() -> bool>,
}

pub struct LoginController {
    pub signed_in_at: i64,
    pub active_realm: Option<String>,
    pub pending_waiting: Option<u32>,
}

impl Default for LoginController {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginController {
    pub fn new() -> Self {
        Self {
            signed_in_at: 0,
            active_realm: None,
            pending_waiting: None,
        }
    }

    pub fn signed_in(&self, wall_ms: i64) -> bool {
        self.signed_in_at > 0 && wall_ms.saturating_sub(self.signed_in_at) < SIGNED_IN_MS
    }

    pub fn mark_signed_in(&mut self, wall_ms: i64) {
        self.signed_in_at = wall_ms;
    }

    pub fn active(&self) -> bool {
        self.active_realm.is_some()
    }

    pub fn update(&mut self, waiting: u32, bridge: Option<&dyn BrowserBridge>) {
        self.pending_waiting = Some(waiting);
        if let (Some(realm), Some(b)) = (self.active_realm.as_deref(), bridge) {
            b.update_waiting(realm, waiting);
        }
    }

    pub fn close_all(&self, bridge: Option<&dyn BrowserBridge>) {
        if let Some(b) = bridge {
            b.close_all();
        }
    }

    /// Execute `Effect::LoginWindow`. Without a bridge, answers `"handoff"`.
    pub fn open(
        &mut self,
        run: RunId,
        req: &LoginReq,
        env: &mut LoginEnv<'_>,
    ) -> Result<LoginOk, OpError> {
        let Some(bridge) = env.bridge else {
            return Ok(LoginOk {
                result: LoginResult::Handoff,
                final_url: req.entry_url.clone(),
                ca_error: None,
                pdf: None,
                page: None,
                inspect: Inspection {
                    expect: "none".to_owned(),
                    extra: Map::new(),
                },
            });
        };
        if !is_http_url(&req.entry_url) {
            return Ok(LoginOk {
                result: LoginResult::ClosedByUser,
                final_url: String::new(),
                ca_error: None,
                pdf: None,
                page: None,
                inspect: Inspection {
                    expect: "none".to_owned(),
                    extra: Map::new(),
                },
            });
        }
        if env.cancelled.is_some_and(|c| c()) {
            return Err(OpError::new(OpErrKind::Cancelled, "cancelled"));
        }

        let params = DriveParams {
            entry_url: req.entry_url.clone(),
            realm: req.realm.clone(),
            kind: if req.kind.is_empty() {
                "login".to_owned()
            } else {
                req.kind.clone()
            },
            item_title: req.item_title.clone(),
            waiting: req.waiting.unwrap_or(0),
            timeout_ms: req
                .timeout_ms
                .filter(|&t| t > 0)
                .map(|t| t as i64)
                .unwrap_or(DEFAULT_TIMEOUT_MS as i64),
            capture_pdf: req.capture_pdf.unwrap_or(false),
            warm: false,
        };

        self.active_realm = Some(params.realm.clone());
        self.pending_waiting = None;
        let outcome = self.drive(bridge, params, env);
        self.active_realm = None;
        self.pending_waiting = None;

        let o = outcome?;
        self.build_login_ok(run, o, env)
    }

    /// Warm-up window for "Sign in to <institution>".
    pub fn warm_up(
        &mut self,
        url: &str,
        realm: &str,
        timeout_ms: u64,
        env: &mut LoginEnv<'_>,
    ) -> SignInResult {
        let Some(bridge) = env.bridge else {
            return SignInResult {
                result: "unavailable".to_owned(),
                final_url: String::new(),
                ca_error: None,
            };
        };
        if !is_http_url(url) {
            return SignInResult {
                result: "closed_by_user".to_owned(),
                final_url: String::new(),
                ca_error: None,
            };
        }
        let params = DriveParams {
            entry_url: url.to_owned(),
            realm: realm.to_owned(),
            kind: "warmup".to_owned(),
            item_title: None,
            waiting: 0,
            timeout_ms: if timeout_ms > 0 {
                timeout_ms as i64
            } else {
                DEFAULT_TIMEOUT_MS as i64
            },
            capture_pdf: false,
            warm: true,
        };
        self.active_realm = Some(params.realm.clone());
        self.pending_waiting = None;
        let res = self.drive(bridge, params, env);
        self.active_realm = None;
        self.pending_waiting = None;
        match res {
            Ok(o) => summary(&o),
            Err(_) => SignInResult {
                result: "closed_by_user".to_owned(),
                final_url: String::new(),
                ca_error: None,
            },
        }
    }

    fn drive(
        &mut self,
        bridge: &dyn BrowserBridge,
        p: DriveParams,
        env: &mut LoginEnv<'_>,
    ) -> Result<Outcome, OpError> {
        let poll_ms = env.poll_ms.unwrap_or(POLL_MS);
        let mut waiting = p.waiting;
        let mut session = match bridge.open_login(&LoginRequest {
            entry_url: p.entry_url.clone(),
            realm: p.realm.clone(),
            institution_name: env.institution_name.map(str::to_owned),
            kind: p.kind.clone(),
            item_title: p.item_title.clone(),
            waiting,
            capture_pdf: p.capture_pdf,
        }) {
            Ok(s) => s,
            Err(_) => {
                if env.cancelled.is_some_and(|c| c()) {
                    return Err(OpError::new(OpErrKind::Cancelled, "cancelled"));
                }
                return Ok(Outcome::closed());
            }
        };

        let mut hint = p.kind == "challenge";
        let mut keep = false;
        let mut extended = false;
        let mut timeout_ms = p.timeout_ms;
        let mut user_action: Option<LoginUserAction> = None;
        let mut saw_state = false;

        session.set_banner(BannerPatch {
            waiting: Some(waiting),
            challenge_hint: Some(hint),
            offer_keep_waiting: Some(false),
            status: None,
        });

        let shown = session.url();
        let mut stale_url = if !shown.is_empty() && shown != "about:blank" {
            shown
        } else {
            String::new()
        };
        let t0 = env.clock.now_ms();
        let mut outcome: Option<Outcome> = None;
        let mut aborted = false;

        loop {
            if let Some(new_w) = self.pending_waiting.take() {
                waiting = new_w;
                session.set_banner(BannerPatch {
                    waiting: Some(waiting),
                    ..Default::default()
                });
                bridge.update_waiting(&p.realm, waiting);
            }

            if env.cancelled.is_some_and(|c| c()) {
                aborted = true;
                break;
            }
            session.wait_for_change(poll_ms);
            if env.cancelled.is_some_and(|c| c()) {
                aborted = true;
                break;
            }

            for a in session.take_actions() {
                if matches!(a, LoginUserAction::Skip | LoginUserAction::Handoff)
                    || !matches!(
                        user_action,
                        Some(LoginUserAction::Skip | LoginUserAction::Handoff)
                    )
                {
                    user_action = Some(a);
                }
            }

            let elapsed = env.clock.now_ms().saturating_sub(t0);
            let pdf_captured = p.capture_pdf && !p.warm && session.captured_pdf().is_some();
            let pre = decide(&DecideInput {
                state: None,
                state_str: Some("pending"),
                elapsed_ms: elapsed,
                timeout_ms,
                extended,
                window_closed: session.closed(),
                user_action,
                pdf_captured,
            });
            if matches!(
                pre.done,
                Some(LoginResult::Pdf | LoginResult::ClosedByUser | LoginResult::Handoff)
            ) {
                outcome = Some(Outcome {
                    result: pre.done.unwrap(),
                    final_url: session.url(),
                    ca_error: None,
                    html: String::new(),
                    pdf: None,
                });
                break;
            }

            let url = session.url();
            if !stale_url.is_empty()
                && (url != stale_url || env.clock.now_ms().saturating_sub(t0) >= STALE_URL_MS)
            {
                stale_url.clear();
            }

            let mut html = String::new();
            let mut state = LoginState {
                state: "pending".to_owned(),
                code: None,
            };
            if stale_url.is_empty() && !url.is_empty() && url != "about:blank" {
                html = truncate_chars(&session.html(HTML_CAP), HTML_CAP);
                state = env.wasm.login_state(&url, Some(&html));
            }
            if state.state != "pending" {
                saw_state = true;
            }

            for a in session.take_actions() {
                if matches!(a, LoginUserAction::Skip | LoginUserAction::Handoff)
                    || !matches!(
                        user_action,
                        Some(LoginUserAction::Skip | LoginUserAction::Handoff)
                    )
                {
                    user_action = Some(a);
                }
            }

            let elapsed2 = env.clock.now_ms().saturating_sub(t0);
            let pdf_captured2 = p.capture_pdf && !p.warm && session.captured_pdf().is_some();
            let mut r = decide(&DecideInput {
                state: Some(&state),
                state_str: None,
                elapsed_ms: elapsed2,
                timeout_ms,
                extended,
                window_closed: session.closed(),
                user_action,
                pdf_captured: pdf_captured2,
            });

            if r.extend {
                extended = true;
                timeout_ms = timeout_ms.saturating_mul(2);
                user_action = None;
                keep = false;
                hint = state.state == "challenge_shown";
                session.set_banner(BannerPatch {
                    offer_keep_waiting: Some(false),
                    challenge_hint: Some(hint),
                    ..Default::default()
                });
                continue;
            }
            if let Some(done) = r.done {
                outcome = Some(Outcome {
                    result: done,
                    final_url: url,
                    ca_error: r.ca_error,
                    html: if done == LoginResult::Landed {
                        html
                    } else {
                        String::new()
                    },
                    pdf: None,
                });
                break;
            }

            if p.kind == "challenge" && !saw_state {
                r.show_challenge_hint = true;
            }
            if r.show_challenge_hint != hint || r.offer_keep_waiting != keep {
                hint = r.show_challenge_hint;
                keep = r.offer_keep_waiting;
                session.set_banner(BannerPatch {
                    challenge_hint: Some(hint),
                    offer_keep_waiting: Some(keep),
                    ..Default::default()
                });
            }
        }

        if aborted {
            session.finish(FinishMode::Close, None);
            return Err(OpError::new(OpErrKind::Cancelled, "cancelled"));
        }

        let mut o = outcome.unwrap_or_else(Outcome::closed);
        if o.result == LoginResult::Handoff
            && let Some(open_ext) = env.open_external
            && let Ok(u) = ParsedUrl::parse(&p.entry_url)
        {
            open_ext(&u.href());
        }
        if o.result == LoginResult::Pdf {
            o.pdf = session.captured_pdf();
            if let Some(ref pdf) = o.pdf
                && !pdf.url.is_empty()
            {
                o.final_url = pdf.url.clone();
            }
        }
        if (o.result == LoginResult::CaBlocked || (p.warm && o.result == LoginResult::Landed))
            && !session.closed()
        {
            if o.result == LoginResult::CaBlocked {
                let err_txt = o.ca_error.as_deref().unwrap_or("unknown");
                session.set_banner(BannerPatch {
                    status: Some(format!(
                        "Sign-in was refused by your institution ({err_txt})"
                    )),
                    ..Default::default()
                });
            }
            let linger = env.linger_ms.unwrap_or(LINGER_MS);
            if linger > 0 {
                session.wait_for_change(linger);
                if env.cancelled.is_some_and(|c| c()) {
                    session.finish(FinishMode::Close, None);
                    return Err(OpError::new(OpErrKind::Cancelled, "cancelled"));
                }
            }
        }

        let landed = matches!(o.result, LoginResult::Landed | LoginResult::Pdf);
        if landed {
            self.signed_in_at = env.clock.now_ms();
        }
        let park = !p.warm && landed && !session.closed();
        let standby = env.standby_ms.unwrap_or(STANDBY_MS);
        session.finish(
            if park {
                FinishMode::Standby
            } else {
                FinishMode::Close
            },
            if park { Some(standby) } else { None },
        );

        Ok(o)
    }

    fn build_login_ok(
        &self,
        run: RunId,
        o: Outcome,
        env: &mut LoginEnv<'_>,
    ) -> Result<LoginOk, OpError> {
        let full = matches!(o.result, LoginResult::Landed | LoginResult::Pdf);
        let mut ok = LoginOk {
            result: o.result,
            final_url: if full {
                o.final_url.clone()
            } else {
                strip_url(&o.final_url)
            },
            ca_error: None,
            pdf: None,
            page: None,
            inspect: Inspection {
                expect: "none".to_owned(),
                extra: Map::new(),
            },
        };
        if o.result == LoginResult::CaBlocked
            && let Some(ref err) = o.ca_error
        {
            ok.ca_error = Some(err.clone());
        }

        if o.result == LoginResult::Landed && !o.html.is_empty() {
            let bytes = o.html.into_bytes();
            let body_len = bytes.len();
            if let Ok(page_ref) = env.bodies.put_memory(bytes.clone(), Some(run)) {
                ok.page = Some(page_ref);
                let mut headers = BTreeMap::new();
                headers.insert("content-type".to_owned(), "text/html".to_owned());
                let meta = InspectMeta {
                    spec: serde_json::json!({ "expect": "page", "requested": {}, "route": "inst" }),
                    resp: InspectResp {
                        status: 200,
                        final_url: o.final_url,
                        headers,
                        body_len,
                        head_len: None,
                        truncated: None,
                    },
                };
                ok.inspect = env.wasm.inspect(&meta, &bytes);
            }
        } else if o.result == LoginResult::Pdf {
            let Some(pdf) = o.pdf else {
                return Err(OpError::new(
                    OpErrKind::Internal,
                    "login: the captured PDF is gone",
                ));
            };
            let slot = env
                .bodies
                .alloc_slot(env.fs, env.clock.now_ms())
                .map_err(|e| OpError::new(OpErrKind::Io, format!("login: could not store the captured PDF: {e}")))?;
            if let Err(e) = env.fs.write_bytes(&slot.path, &pdf.bytes) {
                env.bodies.discard_slot(env.fs, &slot.dir);
                return Err(OpError::new(
                    OpErrKind::Io,
                    format!("login: could not store the captured PDF: {e}"),
                ));
            }
            let staged = match stage_file_with(env.fs, &slot.path, Some(pdf.bytes.len())) {
                Ok(s) => s,
                Err(e) => {
                    env.bodies.discard_slot(env.fs, &slot.dir);
                    return Err(OpError::new(
                        OpErrKind::Io,
                        format!("login: could not store the captured PDF: {e}"),
                    ));
                }
            };
            let pdf_ref: BodyRef =
                env.bodies
                    .put_file(slot.path.clone(), slot.dir.clone(), staged.body_len, Some(run));
            ok.pdf = Some(pdf_ref);
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_owned(), "application/pdf".to_owned());
            let meta = InspectMeta {
                spec: serde_json::json!({ "expect": "pdf", "requested": {}, "route": "inst" }),
                resp: InspectResp {
                    status: 200,
                    final_url: o.final_url,
                    headers,
                    body_len: staged.body_len,
                    head_len: staged.head_len,
                    truncated: Some(staged.truncated),
                },
            };
            ok.inspect = env.wasm.inspect(&meta, &staged.bytes);
        }
        Ok(ok)
    }
}

fn summary(o: &Outcome) -> SignInResult {
    let full = matches!(o.result, LoginResult::Landed | LoginResult::Pdf);
    SignInResult {
        result: o.result.as_str().to_owned(),
        final_url: if full {
            strip_url(&o.final_url)
        } else {
            String::new()
        },
        ca_error: o.ca_error.clone().filter(|s| !s.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use serde_json::Value;
    use zn_base::error::CoreError;
    use crate::fulltext::wasm::{EngineBridgeError, FulltextEngineBackend};

    mod parity;

    #[derive(Clone)]
    struct TestClock(std::rc::Rc<std::cell::Cell<i64>>);
    impl TestClock {
        fn new(ms: i64) -> Self {
            Self(std::rc::Rc::new(std::cell::Cell::new(ms)))
        }
        fn advance(&self, ms: i64) {
            self.0.set(self.0.get() + ms);
        }
    }
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.get()
        }
        fn now_iso(&self) -> String {
            "2026-01-01T00:00:00Z".to_owned()
        }
    }

    #[derive(Default)]
    struct MemFs(RefCell<HashMap<String, Vec<u8>>>);
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.0
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io("missing".into()))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            Ok(self.0.borrow().get(path).map_or(0, |v| v.len() as u64))
        }
    }

    struct StubEngine {
        login_states: VecDeque<String>,
    }
    impl FulltextEngineBackend for StubEngine {
        fn step_json(&mut self, _: &str) -> Result<String, EngineBridgeError> {
            Ok(r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#.into())
        }
        fn inspect_json(&mut self, meta: &str, _body: &[u8]) -> Result<String, EngineBridgeError> {
            let v: Value = serde_json::from_str(meta).unwrap();
            let expect = v["spec"]["expect"].as_str().unwrap_or("none");
            Ok(format!(r#"{{"ok":{{"expect":"{expect}"}}}}"#))
        }
        fn login_state_json(&mut self, _url: &str, _html: &str) -> Result<String, EngineBridgeError> {
            let s = self
                .login_states
                .pop_front()
                .unwrap_or_else(|| r#"{"ok":{"state":"pending"}}"#.to_owned());
            Ok(s)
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

    struct FakeSession {
        url: String,
        html: String,
        closed: bool,
        pdf: Option<CapturedPdf>,
        actions: VecDeque<LoginUserAction>,
        banners: Vec<BannerPatch>,
        finished: Option<(FinishMode, Option<u64>)>,
        on_poll: Box<dyn FnMut(usize) -> Option<(String, String, Option<LoginUserAction>, bool)>>,
        polls: usize,
        clock: TestClock,
    }

    impl LoginSession for FakeSession {
        fn url(&self) -> String {
            self.url.clone()
        }
        fn html(&mut self, _max_chars: usize) -> String {
            self.html.clone()
        }
        fn take_actions(&mut self) -> Vec<LoginUserAction> {
            self.actions.drain(..).collect()
        }
        fn closed(&self) -> bool {
            self.closed
        }
        fn captured_pdf(&self) -> Option<CapturedPdf> {
            self.pdf.clone()
        }
        fn set_banner(&mut self, patch: BannerPatch) {
            self.banners.push(patch);
        }
        fn wait_for_change(&mut self, ms: u64) {
            self.clock.advance(ms as i64);
            self.polls += 1;
            if let Some((u, h, act, cl)) = (self.on_poll)(self.polls) {
                self.url = u;
                self.html = h;
                if let Some(a) = act {
                    self.actions.push_back(a);
                }
                self.closed = cl;
            }
        }
        fn finish(&mut self, mode: FinishMode, standby_ms: Option<u64>) {
            self.finished = Some((mode, standby_ms));
        }
    }

    struct FakeBridge {
        clock: TestClock,
        polls_before_land: usize,
        capture_pdf_on_poll: Option<usize>,
        close_on_poll: Option<usize>,
        action_on_poll: Option<(usize, LoginUserAction)>,
    }

    impl BrowserBridge for FakeBridge {
        fn open_login(&self, req: &LoginRequest) -> CoreResult<Box<dyn LoginSession>> {
            let _ = req;
            let land_at = self.polls_before_land;
            let close_at = self.close_on_poll;
            let act_at = self.action_on_poll;
            Ok(Box::new(FakeSession {
                url: "https://login.example/idp".into(),
                html: "<html>login</html>".into(),
                closed: false,
                pdf: self.capture_pdf_on_poll.map(|_| CapturedPdf {
                    bytes: b"%PDF-1.4\nbody".to_vec(),
                    url: "https://pub.example/paper.pdf".into(),
                    filename: None,
                }),
                actions: VecDeque::new(),
                banners: Vec::new(),
                finished: None,
                polls: 0,
                clock: self.clock.clone(),
                on_poll: Box::new(move |n| {
                    let act = act_at.and_then(|(k, a)| if k == n { Some(a) } else { None });
                    let cl = close_at == Some(n);
                    let u = if n >= land_at {
                        "https://pub.example/article".to_owned()
                    } else {
                        "https://login.example/idp".to_owned()
                    };
                    Some((u, "<html>page</html>".to_owned(), act, cl))
                }),
            }))
        }
        fn update_waiting(&self, _realm: &str, _waiting: u32) {}
        fn load(&self, _req: &BrowserLoadRequest) -> CoreResult<BrowserLoadResult> {
            Err(CoreError::Unsupported("unused".into()))
        }
        fn cookies_for(&self, _url: &str) -> CoreResult<Vec<BridgeCookie>> {
            Ok(Vec::new())
        }
        fn close_all(&self) {}
    }

    #[test]
    fn decide_priority_and_keep_waiting_extension() {
        let refused = LoginState {
            state: "refused".into(),
            code: Some("53003".into()),
        };
        let landed = LoginState {
            state: "landed".into(),
            code: None,
        };
        let challenge = LoginState {
            state: "challenge_shown".into(),
            code: None,
        };

        assert_eq!(
            decide(&DecideInput {
                state: Some(&landed),
                window_closed: true,
                user_action: Some(LoginUserAction::Handoff),
                pdf_captured: true,
                ..Default::default()
            })
            .done,
            Some(LoginResult::Pdf)
        );
        assert_eq!(
            decide(&DecideInput {
                state: Some(&landed),
                window_closed: true,
                ..Default::default()
            })
            .done,
            Some(LoginResult::ClosedByUser)
        );
        assert_eq!(
            decide(&DecideInput {
                state: Some(&landed),
                user_action: Some(LoginUserAction::Handoff),
                ..Default::default()
            })
            .done,
            Some(LoginResult::Handoff)
        );
        let r_refused = decide(&DecideInput {
            state: Some(&refused),
            ..Default::default()
        });
        assert_eq!(r_refused.done, Some(LoginResult::CaBlocked));
        assert_eq!(r_refused.ca_error.as_deref(), Some("53003"));

        // Keep waiting offered at 75%, extends once at timeout
        let at75 = decide(&DecideInput {
            elapsed_ms: 750,
            timeout_ms: 1000,
            ..Default::default()
        });
        assert!(at75.offer_keep_waiting);
        assert_eq!(at75.done, None);

        let ext = decide(&DecideInput {
            elapsed_ms: 1000,
            timeout_ms: 1000,
            user_action: Some(LoginUserAction::KeepWaiting),
            ..Default::default()
        });
        assert!(ext.extend);
        assert_eq!(ext.done, None);

        let after_ext = decide(&DecideInput {
            elapsed_ms: 2000,
            timeout_ms: 2000,
            extended: true,
            user_action: Some(LoginUserAction::KeepWaiting),
            ..Default::default()
        });
        assert_eq!(after_ext.done, Some(LoginResult::Timeout));

        let ch = decide(&DecideInput {
            state: Some(&challenge),
            elapsed_ms: 10,
            timeout_ms: 1000,
            ..Default::default()
        });
        assert!(ch.show_challenge_hint);
    }

    #[test]
    fn strip_url_and_no_bridge_handoff() {
        assert_eq!(
            strip_url("https://user:pass@example.com:8443/a/b?x=1#frag"),
            "https://example.com:8443/a/b"
        );
        assert_eq!(strip_url("javascript:alert(1)"), "");

        let mut ctl = LoginController::new();
        let mut wasm = WasmHost::new(Box::new(StubEngine {
            login_states: VecDeque::new(),
        }));
        let mut bodies = BodyStore::new("/tmp/ft-login-test");
        let fs = MemFs::default();
        let clock = TestClock::new(1_000_000);
        let mut env = LoginEnv {
            bridge: None,
            wasm: &mut wasm,
            bodies: &mut bodies,
            fs: &fs,
            clock: &clock,
            institution_name: None,
            open_external: None,
            poll_ms: Some(10),
            linger_ms: Some(0),
            standby_ms: Some(1000),
            cancelled: None,
        };
        let req = LoginReq {
            kind: "login".into(),
            realm: "kcl".into(),
            entry_url: "https://login.example/start".into(),
            item_title: None,
            waiting: Some(1),
            timeout_ms: Some(5000),
            capture_pdf: Some(false),
        };
        let ok = ctl.open(1, &req, &mut env).unwrap();
        assert_eq!(ok.result, LoginResult::Handoff);
        assert_eq!(ok.final_url, "https://login.example/start");
    }

    #[test]
    fn landed_after_polls_stages_page_and_marks_signed_in() {
        let clock = TestClock::new(1_000_000);
        let bridge = FakeBridge {
            clock: clock.clone(),
            polls_before_land: 2,
            capture_pdf_on_poll: None,
            close_on_poll: None,
            action_on_poll: None,
        };
        let mut wasm = WasmHost::new(Box::new(StubEngine {
            login_states: VecDeque::from([
                r#"{"ok":{"state":"pending"}}"#.to_owned(),
                r#"{"ok":{"state":"landed"}}"#.to_owned(),
            ]),
        }));
        let mut bodies = BodyStore::new("/tmp/ft-login-test");
        let fs = MemFs::default();
        let mut ctl = LoginController::new();
        let mut env = LoginEnv {
            bridge: Some(&bridge),
            wasm: &mut wasm,
            bodies: &mut bodies,
            fs: &fs,
            clock: &clock,
            institution_name: Some("King's College London"),
            open_external: None,
            poll_ms: Some(100),
            linger_ms: Some(0),
            standby_ms: Some(5000),
            cancelled: None,
        };
        let req = LoginReq {
            kind: "login".into(),
            realm: "kcl".into(),
            entry_url: "https://login.example/start".into(),
            item_title: Some("Paper".into()),
            waiting: Some(2),
            timeout_ms: Some(10_000),
            capture_pdf: Some(false),
        };
        let ok = ctl.open(1, &req, &mut env).unwrap();
        assert_eq!(ok.result, LoginResult::Landed);
        assert_eq!(ok.final_url, "https://pub.example/article");
        assert!(ok.page.is_some());
        assert_eq!(ok.inspect.expect, "page");
        assert!(ctl.signed_in(clock.now_ms()));
    }
}
