//! Programs that want to change the library over Zotero's addresses have to ask the person first.
//!
//! - `/api/users/*` and `/api/groups/*`, as in Zotero 10: `POST /api/local/authorize` shows the
//!   question and answers with a key that the program sends with its writes
//!   (`api_routes/zotero_local_api.rs` checks it).
//! - `/better-bibtex/json-rpc`: Better BibTeX's clients know no key, so each request that changes
//!   something waits for a question of its own.
//!
//! - The `zinc` command, when the assistant of AI Chat runs it, asks here before it changes something
//!   ([`allow_command`], `zn_engine_ctl::assistant_command`).
//!
//! This runs on the thread of the connection. Only one question is open at a time and others are
//! refused at once, so waiting for the person holds up nothing else.

use serde_json::{Value, json};
use zn_base::error::CoreResult;
use zn_base::http::{header, json_response, text_response};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_engine_ctl::{
    PendingAssistantCommand, PendingLibraryChange, PendingPrompt, clean_claim,
};
use zn_zport::bbt_rpc::{StateChange, state_changes};

use super::UiSelectionState;
use super::prompts::PromptOutcome;
use crate::api_routes::core_error;
use crate::api_routes::zotero_local_api::{refuse_server_id, with_server_id};

pub(super) const AUTHORIZE_PATH: &str = "/api/local/authorize";

/// Longest name of a program in a question.
const MAX_NAME: usize = 60;
/// Longest collection or file name in a question; of a longer one the middle is left out.
const MAX_TARGET: usize = 160;
/// Changes of one request that the question spells out.
const MAX_CHANGES: usize = 4;
/// Lines about a command of the assistant, and the length of each.
const MAX_DETAILS: usize = 24;
const MAX_VALUE: usize = 300;
/// When to come back while another question is open.
const BUSY_RETRY_SECS: u64 = 10;

/// Asks whether the program may do `changes`, or have a key when there are none.
fn ask(
    ui: &UiSelectionState,
    req: &ApiRequest,
    program: &str,
    changes: Vec<String>,
) -> PromptOutcome {
    let origin = claimed_origin(req);
    ui.prompts.ask(|id| {
        PendingPrompt::LibraryChange(PendingLibraryChange {
            id,
            program: program.to_owned(),
            origin,
            changes,
        })
    })
}

/// The browser extension a request says it comes from. Other origins were refused before.
fn claimed_origin(req: &ApiRequest) -> Option<String> {
    header(req, "origin")
        .map(|origin| clean_claim(origin, MAX_TARGET))
        .filter(|origin| !origin.is_empty())
}

/// `POST /api/local/authorize` with `{"appName": …}`, as in Zotero's `server_localAPI.js`.
pub(super) fn authorize(
    ui: &UiSelectionState,
    req: &ApiRequest,
    server_id: CoreResult<String>,
) -> ApiResponse {
    match server_id {
        Ok(id) => with_server_id(answer_authorize(ui, req, &id), &id),
        Err(err) => core_error(&err),
    }
}

fn answer_authorize(ui: &UiSelectionState, req: &ApiRequest, server_id: &str) -> ApiResponse {
    let text = |status, message: &str| text_response(status, "text/plain", message);
    if !req.method.eq_ignore_ascii_case("POST") {
        return text(400, "Endpoint does not support method\n");
    }
    if !ui.zotero_local_api_enabled() {
        return text(403, "Local API is not enabled");
    }
    if let Some(refused) = refuse_server_id(req, server_id) {
        return refused;
    }
    let body = match serde_json::from_slice::<Value>(req.body.as_deref().unwrap_or_default()) {
        Ok(body) => body,
        Err(_) if req.body.is_some() => return text(400, "Invalid JSON provided\n"),
        Err(_) => Value::Null,
    };
    let program = clean_claim(body["appName"].as_str().unwrap_or(""), MAX_NAME);
    if program.is_empty() {
        return text(400, "appName is required");
    }
    let denied = |why: Option<&str>| {
        let mut body = json!({ "denied": true });
        if let Some(why) = why {
            body["error"] = why.into();
        }
        json_response(403, &body)
    };
    let wait = |seconds: u64| {
        let mut res = text(429, "Too many authorization requests");
        res.headers.insert("Retry-After".to_owned(), seconds.to_string());
        res
    };
    match ask(ui, req, &program, Vec::new()) {
        PromptOutcome::Approved { always } => {
            let origin = claimed_origin(req);
            match ui.local_api_keys().issue(&program, origin.as_deref(), always) {
                Ok(key) => json_response(200, &json!({ "key": key, "remember": always })),
                Err(err) => {
                    log::error!("zn-services: could not make a key for a program: {err:#}");
                    text(500, "Zinc could not save the permission")
                }
            }
        }
        PromptOutcome::Denied => denied(None),
        PromptOutcome::TimedOut => denied(Some("nobody answered the question in Zinc")),
        PromptOutcome::NoUiAttached => {
            denied(Some("Zinc could not show its question. Open Zinc and try again"))
        }
        PromptOutcome::Busy => wait(BUSY_RETRY_SECS),
        PromptOutcome::CoolingDown(seconds) => wait(seconds),
    }
}

/// `POST /api/internal/allow-command` with `{title, details}`: may AI Chat's assistant do this with
/// the `zinc` command? Only for programs with Zinc's access token, like all of `/api/internal`.
pub(super) fn allow_command(ui: &UiSelectionState, req: &ApiRequest) -> ApiResponse {
    let refuse = |status, why: &str| json_response(status, &json!({ "allowed": false, "error": why }));
    if !req.method.eq_ignore_ascii_case("POST") {
        return refuse(405, "method not allowed");
    }
    let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or_default()).unwrap_or_default();
    let title = clean_claim(body["title"].as_str().unwrap_or(""), MAX_NAME);
    if title.is_empty() {
        return refuse(400, "title is required");
    }
    let mut details = serde_json::from_value::<Vec<(String, String)>>(body["details"].clone())
        .unwrap_or_default();
    details.truncate(MAX_DETAILS);
    for (label, value) in &mut details {
        *label = clean_claim(label, MAX_NAME);
        *value = clean_claim(value, MAX_VALUE);
    }
    let outcome = ui.prompts.ask(|id| {
        PendingPrompt::AssistantCommand(PendingAssistantCommand { id, title, details })
    });
    match outcome {
        PromptOutcome::Approved { .. } => json_response(200, &json!({ "allowed": true })),
        PromptOutcome::Denied => {
            refuse(200, "The user did not allow it. Do not try it again unless the user asks for it.")
        }
        PromptOutcome::TimedOut => {
            refuse(200, "Zinc asked the user, and nobody answered within a minute.")
        }
        PromptOutcome::NoUiAttached | PromptOutcome::CoolingDown(_) => {
            refuse(200, "Zinc could not show the user its question.")
        }
        PromptOutcome::Busy => refuse(429, "Zinc has another question open."),
    }
}

/// Asks about a Better BibTeX request that changes something. The answer when it may not.
pub(super) fn ask_before(ui: &UiSelectionState, req: &ApiRequest) -> Option<ApiResponse> {
    if req.path != "/better-bibtex/json-rpc" || !req.method.eq_ignore_ascii_case("POST") {
        return None; // over GET, `handle_bbt_request` refuses every change
    }
    let body = serde_json::from_slice::<Value>(req.body.as_deref()?).ok()?;
    let changes = state_changes(&body);
    if changes.is_empty() {
        return None;
    }
    // Better BibTeX has no field for a name, so this is the best there is.
    let program = clean_claim(header(req, "user-agent").unwrap_or(""), MAX_NAME);
    let why = match ask(ui, req, &program, describe(&changes)) {
        PromptOutcome::Approved { .. } => return None,
        PromptOutcome::Denied => "Zinc did not allow this change".to_owned(),
        PromptOutcome::TimedOut => {
            "Zinc asked whether to allow this change, and nobody answered".to_owned()
        }
        PromptOutcome::NoUiAttached => {
            "Zinc has to ask before this change and could not show its question. Open Zinc and try again"
                .to_owned()
        }
        PromptOutcome::Busy => {
            "Zinc has to ask before this change, and another question is open. Try again later"
                .to_owned()
        }
        PromptOutcome::CoolingDown(seconds) => format!(
            "Zinc has to ask before this change, and has asked too often. Try again in {seconds} seconds"
        ),
    };
    let refuse = |call: &Value| {
        json!({
            "jsonrpc": "2.0",
            "error": { "code": -32000, "message": why },
            "id": call.get("id").cloned().unwrap_or(Value::Null)
        })
    };
    // Nothing of the request is done, not even what only reads.
    let answer = match &body {
        Value::Array(calls) => calls.iter().map(refuse).collect(),
        call => refuse(call),
    };
    Some(json_response(200, &answer))
}

/// The changes as the question lists them, each to be read after "wants to".
fn describe(changes: &[StateChange<'_>]) -> Vec<String> {
    let mut lines: Vec<String> = changes
        .iter()
        .take(MAX_CHANGES)
        .map(|change| match change {
            StateChange::AutoExport { collection, path } => format!(
                "save the collection {} in the file {} and keep that file up to date",
                target(collection),
                target(path)
            ),
            StateChange::ScanAux { collection, aux } => format!(
                "replace the contents of the collection {} with the papers cited in {}",
                target(collection),
                target(aux)
            ),
            StateChange::RegenerateKeys { papers: 1 } => "make a new citation key for 1 paper".to_owned(),
            StateChange::RegenerateKeys { papers } => {
                format!("make new citation keys for {papers} papers")
            }
        })
        .collect();
    match changes.len().saturating_sub(MAX_CHANGES) {
        0 => {}
        1 => lines.push("make 1 more change of this kind".to_owned()),
        more => lines.push(format!("make {more} more changes of this kind")),
    }
    lines
}

/// A name from the request in quotation marks. The end of a path matters as much as its start.
fn target(raw: &str) -> String {
    let clean = clean_claim(raw, usize::MAX);
    let length = clean.chars().count();
    if length <= MAX_TARGET {
        return format!("\u{201c}{clean}\u{201d}");
    }
    let half = MAX_TARGET / 2;
    let start: String = clean.chars().take(half).collect();
    let end: String = clean.chars().skip(length - half).collect();
    format!("\u{201c}{start}\u{2026}{end}\u{201d}")
}

#[cfg(test)]
mod tests;
