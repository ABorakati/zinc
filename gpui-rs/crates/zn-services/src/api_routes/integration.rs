//! The Zotero word-processor protocol: `POST /connector/document/execCommand`,
//! `POST /connector/document/respond` and the dialog queue `GET /zotero-next/integration/dialogs`,
//! `POST /zotero-next/integration/dialogs/:id` (`core/src/zport/integration.ts`).
//!
//! The state machine lives in `zn_zport::integration`. This file adds what only the app can give it:
//!
//! - [`AppFormatter`]: the citation engine (`zn_cite_runtime`) behind the state machine, with the
//!   Quick Copy style, style lookup, whole-document formatting (citations and bibliography entries
//!   with their layout) and single-citation formatting.
//! - One [`IntegrationState`] per app, shared by the listeners on ports 23119 and 23120 (they
//!   share one `UiSelectionState`, which keys the state). Both listeners and the app window see the
//!   same transaction and the same dialog queue.
//! - Dialogs are answered over HTTP only (no in-process `IntegrationUi`): the app window polls
//!   `GET /zotero-next/integration/dialogs` (at least once a minute, or the dialogs are skipped:
//!   new documents take the Quick Copy style and the citation dialog alerts in Word) and answers
//!   with `POST /zotero-next/integration/dialogs/:id`. The headless engine has no window, so it
//!   queues every dialog and opens a window for it ([`set_dialog_wake`]).
//!
//! The old server held the `respond` request open while a person used a dialog, and the official
//! plugins rely on that. A `respond` that reaches a dialog is therefore held on the listener's
//! dialog thread, which has its own library connection, up to `HOLD_MS`, until the dialog is
//! answered (on either port) and then returns the command that follows. After the hold it answers
//! with a `Document.cleanup` command, which does nothing in the official Google Docs client: the
//! client answers it like any other command, and that `respond` is held again until the answer.
//! Every reply has to be a command, because the client reads `command` without checking. There is
//! no in-process answer function: the app window answers over HTTP.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{header, json_response, text_response};
use zn_base::traits::SqlBackend;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat};
use zn_cite_runtime::{CiteRuntime, CiteSessionKey, CiteSessionUpdate};
use zn_zport::integration::{
    handle_integration_request, html_to_runs, ClientCommand, DocCitationInput,
    FormatDocumentOutput, FormattedBibEntry, FormattedBibliography, IntegrationFormatter,
    IntegrationState, Run, StyleInfo,
};

use super::RouteCtx;
use crate::connector_server::UiSelectionState;

/// Quick Copy style when neither the app window, `prefs.json` nor `cite-settings.json` names one.
const DEFAULT_STYLE: &str = "vancouver";

// ---------------------------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------------------------

/// The one transaction of an app, plus the command a `respond` waits for after a dialog.
pub(crate) struct Shared {
    pub(crate) state: IntegrationState,
    /// The command that followed an answered dialog; handed out by the next `respond`.
    pub(crate) parked: Option<ClientCommand>,
    /// Set in the headless engine, which has no window of its own.
    window: Option<DialogWindow>,
}

/// Opens a window that polls and shows the queued dialog. Runs with the dialog queue locked.
pub type DialogWake = Box<dyn Fn() -> anyhow::Result<()> + Send>;

/// Opens windows for prompts and dialogs that nobody shows.
pub(crate) struct DialogWindow {
    open: DialogWake,
    /// How long a window may take to show a dialog it was opened for.
    attach_ms: i64,
    /// When a window was last opened, and for which dialog.
    opened: Option<(i64, String)>,
}

impl DialogWindow {
    pub(crate) fn new(open: DialogWake) -> Self {
        Self {
            open,
            attach_ms: ATTACH_MS,
            opened: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn attach_within(mut self, ms: i64) -> Self {
        self.attach_ms = ms;
        self
    }

    /// Opens a window for the prompt `id`, asked at `created`, unless one shows it, is starting
    /// or may still take it. `polled` is when a window last asked for something to show. `false`
    /// when no window can be opened, or the one that was did not come.
    pub(crate) fn ensure(&mut self, id: &str, created: i64, polled: i64, now: i64) -> bool {
        let showing = polled > created && now - polled < GONE_MS;
        let lingering =
            polled <= created && created - polled < LINGER_MS && now - created < LINGER_WAIT_MS;
        if showing || lingering {
            return true;
        }
        let failed = match &self.opened {
            Some((at, last)) if last == id && polled <= *at => now - at >= self.attach_ms,
            Some((at, last)) if last != id && polled <= *at && now - at < STARTING_MS => false,
            _ => {
                self.opened = Some((now, id.to_owned()));
                (self.open)()
                    .inspect_err(|e| log::warn!("zn-services: no window for a dialog: {e:#}"))
                    .is_err()
            }
        };
        if failed {
            self.opened = None;
        }
        !failed
    }
}

/// How long a new window may take to show its dialog before the command ends with an alert.
const ATTACH_MS: i64 = 20_000;
/// A window opened for an earlier dialog this recently is still starting; it takes the new one.
const STARTING_MS: i64 = 5_000;
/// A dialog window that polled this recently may still be open (it lingers after an answer) ...
const LINGER_MS: i64 = 2_000;
/// ... so it gets this long to take the next dialog before another window is opened.
const LINGER_WAIT_MS: i64 = 1_500;
/// A window showing a dialog polls all the time; after this long without a poll it is gone.
const GONE_MS: i64 = 15_000;

/// Queue word-processor dialogs even when no window polls, and open one with `wake` to show them.
pub(crate) fn set_dialog_wake(ui: &Arc<UiSelectionState>, wake: DialogWake) {
    let slot = slot_for(ui);
    let mut shared = slot.lock().unwrap_or_else(PoisonError::into_inner);
    shared.state.opens_dialog_window = true;
    shared.window = Some(DialogWindow::new(wake));
}

/// Mutex + Condvar pair backing one app's integration slot so waiters (both HTTP `respond`
/// holds and Port 23116 dialog waits) wake immediately when a dialog is answered or aborted.
pub(crate) struct SlotState {
    inner: Mutex<Shared>,
    changed: Condvar,
}

impl SlotState {
    pub(crate) fn new(shared: Shared) -> Self {
        Self {
            inner: Mutex::new(shared),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, Shared>> {
        self.inner.lock()
    }

    pub(crate) fn notify_all(&self) {
        self.changed.notify_all();
    }

    pub(crate) fn wait_timeout<'a>(
        &self,
        guard: MutexGuard<'a, Shared>,
        dur: Duration,
    ) -> MutexGuard<'a, Shared> {
        match self.changed.wait_timeout(guard, dur) {
            Ok((g, _)) => g,
            Err(poisoned) => poisoned.into_inner().0,
        }
    }
}

pub(crate) type Slot = Arc<SlotState>;

/// One slot per `UiSelectionState` (both listeners of an app share it; each test server has its
/// own). Slots of dropped states are removed on the next lookup.
static SLOTS: Mutex<Vec<(Weak<UiSelectionState>, Slot)>> = Mutex::new(Vec::new());

pub(crate) fn slot_for(ui: &Arc<UiSelectionState>) -> Slot {
    let mut registry = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
    registry.retain(|(weak, _)| weak.strong_count() > 0);
    if let Some((_, slot)) = registry
        .iter()
        .find(|(weak, _)| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(ui)))
    {
        return Arc::clone(slot);
    }
    let slot = Arc::new(SlotState::new(Shared {
        state: IntegrationState::new(),
        parked: None,
        window: None,
    }));
    registry.push((Arc::downgrade(ui), Arc::clone(&slot)));
    slot
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------------

enum Route<'a> {
    Exec,
    Respond,
    Poll,
    Answer(&'a str),
}

fn route_of(req: &ApiRequest) -> Option<Route<'_>> {
    let post = req.method.eq_ignore_ascii_case("POST");
    let get = req.method.eq_ignore_ascii_case("GET");
    match req.path.as_str() {
        "/connector/document/execCommand" if post => Some(Route::Exec),
        "/connector/document/respond" if post => Some(Route::Respond),
        "/zotero-next/integration/dialogs" if get => Some(Route::Poll),
        path if post => {
            let id = path.strip_prefix("/zotero-next/integration/dialogs/")?;
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then_some(Route::Answer(id))
        }
        _ => None,
    }
}

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let route = route_of(req)?;
    let slot = slot_for(ctx.ui_selection);
    let fmt = AppFormatter::for_request(ctx);
    {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = &mut *guard;
        let now = now_ms();
        expire_dialog(shared, ctx.db, &fmt, now);
        shared.state.tick_timeouts(now);

        match route {
            Route::Exec => {
                let res =
                    handle_integration_request(&mut shared.state, ctx.db, &fmt, None, req, now)?;
                if res.status == 200 {
                    // a new transaction: nothing of the last one is wanted any more
                    shared.parked = None;
                    slot.notify_all();
                }
                return Some(res);
            }
            Route::Respond => {
                if let Some(cmd) = shared.parked.take() {
                    if shared.state.in_progress() || cmd.command == "Document.complete" {
                        return Some(command_json(&cmd));
                    }
                }
                if shared.state.pending_dialog.is_none() {
                    let res = handle_integration_request(
                        &mut shared.state,
                        ctx.db,
                        &fmt,
                        None,
                        req,
                        now,
                    )?;
                    if res.status != 202 || shared.state.pending_dialog.is_none() {
                        return Some(res);
                    }
                }
                // a dialog is open (new, or the client repeats `respond`): hold the request below
            }
            Route::Poll => {
                return handle_integration_request(&mut shared.state, ctx.db, &fmt, None, req, now);
            }
            Route::Answer(id) => {
                let body = parse_body(req);
                let secret = header(req, "x-zinc-dialog-secret")
                    .or_else(|| body.get("secret").and_then(Value::as_str))
                    .unwrap_or("");
                let result = body.get("result").filter(|v| !v.is_null()).cloned();
                return Some(
                    match shared
                        .state
                        .answer_dialog(ctx.db, &fmt, id, secret, result, now)
                    {
                        Ok(next) => {
                            shared.parked = next;
                            slot.notify_all();
                            json_response(200, &json!({ "ok": true }))
                        }
                        Err((status, value)) => json_response(status, &value),
                    },
                );
            }
        }
    } // the lock is released: the hold below takes it only for each check

    let never_stops = AtomicBool::new(false);
    let held = hold_for_dialog(&slot, HOLD_MS, &never_stops, |shared, now| {
        tick_dialog(shared, ctx.db, &fmt, now)
    });
    Some(match held {
        Held::Command(cmd) => command_json(&cmd),
        Held::Waiting(_) => command_json(&ClientCommand {
            command: "Document.cleanup".to_owned(),
            arguments: vec![Value::String(String::new())],
        }),
        Held::Gone => text_response(
            409,
            "text/plain",
            "No integration transaction is in progress",
        ),
    })
}

/// How long a `respond` that reaches a dialog is held for the answer before it answers
/// with a command that does nothing.
#[cfg(not(test))]
const HOLD_MS: u64 = 25_000;
#[cfg(test)]
const HOLD_MS: u64 = 200;
/// Maximum Condvar wait slice while holding a `respond` request so dialog expiry is still
/// checked periodically even when no answer notification arrives.
const HOLD_WAIT_SLICE_MS: u64 = 250;

/// What a wait for a dialog ends with.
pub(crate) enum Held {
    /// The dialog was answered (or cancelled): the command that follows it.
    Command(ClientCommand),
    /// Still open after the hold: the id of the open dialog.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the tests read the id"))]
    Waiting(String),
    /// No dialog and no command: the transaction is gone.
    Gone,
}

/// The official Word and Google Docs plugins expect `respond` to answer only once the person has
/// used the dialog, as the old server did, and port 23116 has to wait the same way. This holds the
/// calling thread using the slot's `Condvar` (waking immediately when answered or aborted, and
/// running `tick` at most every [`HOLD_WAIT_SLICE_MS`]) until the dialog is answered, cancelled or
/// timed out, `stop` is set, or `hold_ms` has passed.
pub(crate) fn hold_for_dialog(
    slot: &SlotState,
    hold_ms: u64,
    stop: &AtomicBool,
    mut tick: impl FnMut(&mut Shared, i64),
) -> Held {
    let start = Instant::now();
    let limit = Duration::from_millis(hold_ms);
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Held::Gone;
        }
        let now = now_ms();
        tick(&mut guard, now);
        guard.state.tick_timeouts(now);
        if let Some(cmd) = guard.parked.take() {
            return Held::Command(cmd);
        }
        let open = match &guard.state.pending_dialog {
            Some(dialog) => dialog.id.clone(),
            None => return Held::Gone,
        };
        let spent = start.elapsed();
        if spent >= limit {
            return Held::Waiting(open);
        }
        let wait = Duration::from_millis(HOLD_WAIT_SLICE_MS).min(limit - spent);
        guard = slot.wait_timeout(guard, wait);
    }
}

fn command_json(cmd: &ClientCommand) -> ApiResponse {
    json_response(
        200,
        &json!({ "command": cmd.command, "arguments": cmd.arguments }),
    )
}

/// The request body as JSON; some clients encode it twice (a JSON string holding JSON), and a body
/// that is not JSON stays a string.
fn parse_body(req: &ApiRequest) -> Value {
    let raw = req
        .body
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::String(inner)) => serde_json::from_str(&inner).unwrap_or(Value::String(inner)),
        Ok(value) => value,
        Err(_) => Value::String(raw),
    }
}

/// An unanswered dialog counts as cancelled after the dialog timeout (the old server resolved it
/// with `null`), so the transaction goes on instead of waiting for it for ever.
pub(crate) fn expire_dialog(
    shared: &mut Shared,
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    now: i64,
) {
    let Some(dialog) = shared.state.pending_dialog.as_ref() else {
        return;
    };
    if now - dialog.created_at_ms <= shared.state.options.dialog_timeout_ms {
        return;
    }
    let (id, secret) = (dialog.id.clone(), dialog.secret.clone());
    // answering counts as a UI poll; an expiry is no sign that a UI is there
    let last_poll = shared.state.last_poll_ms;
    if let Ok(next) = shared.state.answer_dialog(db, fmt, &id, &secret, None, now) {
        shared.parked = next;
    }
    shared.state.last_poll_ms = last_poll;
}

/// Runs while a word processor waits for a dialog: opens a window for a dialog nobody shows, and
/// ends the command with an alert when none can be opened or none comes.
pub(crate) fn tick_dialog(
    shared: &mut Shared,
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    now: i64,
) {
    expire_dialog(shared, db, fmt, now);
    let (Some(window), Some(dialog)) = (&mut shared.window, &shared.state.pending_dialog) else {
        return;
    };
    let polled = shared.state.last_poll_ms;
    if !window.ensure(&dialog.id, dialog.created_at_ms, polled, now) {
        shared.parked = shared.state.dialog_not_shown(now);
    }
}

// ---------------------------------------------------------------------------------------------
// The formatter over the app's citation engine
// ---------------------------------------------------------------------------------------------

/// `IntegrationFormatter` over a [`CiteRuntime`] (the engine the app and both servers share).
pub(crate) struct AppFormatter<'a> {
    rt: &'a CiteRuntime,
    /// The Quick Copy style the app window reported (empty when it has not).
    hint_style: String,
    /// `cite-settings.json` beside the library, which can carry the Quick Copy locale.
    settings_file: Option<PathBuf>,
}

impl<'a> AppFormatter<'a> {
    pub(crate) fn for_request(ctx: &RouteCtx<'a>) -> Self {
        let hint_style = ctx
            .ui_selection
            .bbt_hints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .quick_copy_style
            .trim()
            .to_owned();
        let settings_file = ctx
            .db_path
            .filter(|p| !p.trim().is_empty() && *p != ":memory:")
            .and_then(|p| Path::new(p).parent().map(|d| d.join("cite-settings.json")));
        let rt: &'a CiteRuntime = ctx.ui_selection.cite_runtime();
        Self {
            rt,
            hint_style,
            settings_file,
        }
    }

    /// One formatting pass with no kept session (every Word command sends the whole document).
    fn run_engine(
        &self,
        style_id: &str,
        locale: &str,
        items: &[Value],
        clusters: &[CiteCluster],
        uncited: &[String],
        want_bibliography: bool,
    ) -> CoreResult<CiteSessionUpdate> {
        let locale = Some(locale.trim()).filter(|l| !l.is_empty());
        let key = CiteSessionKey::new("", style_id, locale, CiteOutputFormat::Html);
        let engine = self.rt.document_engine();
        let update = self
            .rt
            .format_document_once(&key, engine, items, clusters, uncited, want_bibliography)
            .map_err(engine_error)?;
        Ok(update)
    }
}

fn engine_error(err: anyhow::Error) -> CoreError {
    CoreError::InvalidInput(format!("{err:#}"))
}

/// The id the engine knows a style by: a `www.zotero.org/styles/` address in a document's
/// preferences is cut down to the id.
fn engine_style_id(style_id: &str) -> &str {
    let id = style_id.trim();
    id.strip_prefix("http://www.zotero.org/styles/")
        .or_else(|| id.strip_prefix("https://www.zotero.org/styles/"))
        .unwrap_or(id)
}

/// Quick Copy style and locale from `cite-settings.json` (`{"quickCopy": {"style", "locale"}}`).
fn read_quick_copy_file(path: &Path) -> (Option<String>, Option<String>) {
    let Some(value) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return (None, None);
    };
    let field = |name: &str| {
        value
            .pointer(&format!("/quickCopy/{name}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    (field("style"), field("locale"))
}

/// The Quick Copy style saved in the app's `prefs.json` (`cite_style`).
fn prefs_json_style() -> Option<String> {
    use zn_base::util::platform_dirs::{config_dir, config_dir_override, DirInput};
    let dir = match config_dir_override() {
        Some(root) => root,
        None => PathBuf::from(config_dir(&DirInput::default())).join("zotero-next-gpui"),
    };
    let text = std::fs::read_to_string(dir.join("prefs.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("cite_style")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl IntegrationFormatter for AppFormatter<'_> {
    /// Style: what the app window reported, else `prefs.json`, else `cite-settings.json`, else
    /// Vancouver. Locale: `cite-settings.json`, else empty (the style's own).
    fn quick_copy_settings(&self, _db: &dyn SqlBackend) -> (String, String) {
        let file = self
            .settings_file
            .as_deref()
            .map(read_quick_copy_file)
            .unwrap_or((None, None));
        let style = Some(self.hint_style.clone())
            .filter(|s| !s.is_empty())
            .or_else(prefs_json_style)
            .or(file.0)
            .unwrap_or_else(|| DEFAULT_STYLE.to_owned());
        (style, file.1.unwrap_or_default())
    }

    fn resolve_style(&self, style_id: &str) -> CoreResult<StyleInfo> {
        let id = engine_style_id(style_id);
        let (summary, xml) = self.rt.style_summary_and_xml(id, None).map_err(|_| {
            CoreError::InvalidInput(format!("the citation style \"{id}\" is not installed"))
        })?;
        Ok(StyleInfo {
            xml,
            default_locale: summary.default_locale,
            xclass: summary.class,
            title: summary.title,
            has_bibliography: summary.has_bibliography,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn format_document(
        &self,
        _doc_id: &str,
        style_id: &str,
        locale: &str,
        citations: &[DocCitationInput],
        csl_by_id: &BTreeMap<String, Map<String, Value>>,
        uncited: &[String],
        omitted: &[String],
        custom: &BTreeMap<String, Vec<Run>>,
    ) -> CoreResult<FormatDocumentOutput> {
        let id = engine_style_id(style_id);
        let summary = self.rt.style_summary(id, None).map_err(|_| {
            CoreError::InvalidInput(format!("the citation style \"{id}\" is not installed"))
        })?;
        let want_bibliography = summary.has_bibliography;
        let clusters = clusters_of(citations, csl_by_id);
        let mut seen = BTreeSet::new();
        let uncited_ids: Vec<String> = if want_bibliography {
            uncited
                .iter()
                .filter(|id| csl_by_id.contains_key(*id) && seen.insert((*id).clone()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        if clusters.is_empty() && uncited_ids.is_empty() {
            return Ok(FormatDocumentOutput {
                citations: BTreeMap::new(),
                bibliography: want_bibliography.then(|| FormattedBibliography {
                    all: Vec::new(),
                    hanging: false,
                    second_field_align: false,
                    entry_spacing: 1.0,
                }),
            });
        }
        let update = self.run_engine(
            engine_style_id(style_id),
            locale,
            &engine_items(csl_by_id),
            &clusters,
            &uncited_ids,
            want_bibliography,
        )?;
        let citations = citation_runs(&clusters, &update);
        let bibliography = want_bibliography.then(|| bibliography_of(&update, omitted, custom));
        Ok(FormatDocumentOutput {
            citations,
            bibliography,
        })
    }

    fn format_single(
        &self,
        style_id: &str,
        locale: &str,
        citation: &DocCitationInput,
        csl_by_id: &BTreeMap<String, Map<String, Value>>,
    ) -> CoreResult<Vec<Run>> {
        let clusters = clusters_of(std::slice::from_ref(citation), csl_by_id);
        if clusters.is_empty() {
            return Ok(Vec::new());
        }
        let update = self.run_engine(
            engine_style_id(style_id),
            locale,
            &engine_items(csl_by_id),
            &clusters,
            &[],
            false,
        )?;
        let mut runs = citation_runs(&clusters, &update);
        Ok(runs.remove(&clusters[0].id).unwrap_or_default())
    }
}

/// Every CSL item with its map key as `id` (the id the clusters cite).
fn engine_items(csl_by_id: &BTreeMap<String, Map<String, Value>>) -> Vec<Value> {
    csl_by_id
        .iter()
        .map(|(id, csl)| {
            let mut item = csl.clone();
            item.insert("id".to_owned(), Value::String(id.clone()));
            Value::Object(item)
        })
        .collect()
}

/// The clusters the engine formats. A citation with nothing known to cite is left out, so it is
/// not part of the context the others are formatted in (as in the old server).
fn clusters_of(
    citations: &[DocCitationInput],
    csl_by_id: &BTreeMap<String, Map<String, Value>>,
) -> Vec<CiteCluster> {
    let non_empty = |s: &Option<String>| s.clone().filter(|v| !v.is_empty());
    citations
        .iter()
        .filter_map(|c| {
            let items: Vec<CiteClusterItem> = c
                .items
                .iter()
                .filter(|i| csl_by_id.contains_key(&i.id))
                .map(|i| {
                    let locator = non_empty(&i.locator);
                    CiteClusterItem {
                        id: i.id.clone(),
                        label: locator.as_ref().and(non_empty(&i.label)),
                        locator,
                        prefix: non_empty(&i.prefix),
                        suffix: non_empty(&i.suffix),
                        suppress_author: i.suppress_author == Some(true),
                        author_only: i.author_only == Some(true),
                    }
                })
                .collect();
            (!items.is_empty()).then(|| CiteCluster {
                id: c.citation_id.clone(),
                items,
                // 0 (an in-text style) lets the engine number the clusters itself
                note_index: u32::try_from(c.note_index).ok().filter(|n| *n > 0),
                unsorted: c.unsorted,
            })
        })
        .collect()
}

/// Formatted runs per citation id.
fn citation_runs(
    clusters: &[CiteCluster],
    update: &CiteSessionUpdate,
) -> BTreeMap<String, Vec<Run>> {
    let mut html: BTreeMap<&str, &str> = update
        .changes
        .iter()
        .map(|c| (c.id.as_str(), c.text.as_str()))
        .collect();
    if let Some(texts) = &update.citations {
        for (cluster, text) in clusters.iter().zip(texts) {
            html.insert(cluster.id.as_str(), text.as_str());
        }
    }
    clusters
        .iter()
        .filter_map(|c| {
            html.get(c.id.as_str())
                .map(|text| (c.id.clone(), layout_runs(text)))
        })
        .collect()
}

/// The bibliography entry by entry with the style's layout, the bibliography editor's choices
/// applied: entries whose items are all omitted are flagged, a single-item entry takes its custom
/// text.
fn bibliography_of(
    update: &CiteSessionUpdate,
    omitted: &[String],
    custom: &BTreeMap<String, Vec<Run>>,
) -> FormattedBibliography {
    let omitted: BTreeSet<&str> = omitted.iter().map(String::as_str).collect();
    let (raw, params) = match &update.bibliography_detail {
        Some(detail) => (
            detail
                .entries
                .iter()
                .map(|e| (e.ids.clone(), e.html.clone(), e.trailing.clone()))
                .collect::<Vec<_>>(),
            detail.params.clone(),
        ),
        // an engine that reports no entries: the text, one entry per line, with no item ids
        None => (
            update
                .bibliography
                .as_deref()
                .unwrap_or("")
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| (Vec::new(), escape_html(l), String::new()))
                .collect(),
            Value::Null,
        ),
    };
    let all = raw
        .into_iter()
        .map(|(ids, html, trailing)| {
            let default_runs = entry_runs(&html, &trailing);
            let custom_runs = if ids.len() == 1 {
                custom.get(&ids[0])
            } else {
                None
            };
            FormattedBibEntry {
                omitted: !ids.is_empty() && ids.iter().all(|id| omitted.contains(id.as_str())),
                custom: custom_runs.is_some(),
                runs: custom_runs.cloned().unwrap_or_else(|| default_runs.clone()),
                default_runs,
                ids,
            }
        })
        .collect();
    FormattedBibliography {
        all,
        hanging: truthy(params.get("hangingindent")),
        second_field_align: truthy(params.get("second-field-align")),
        entry_spacing: match params.get("entryspacing") {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(1.0),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(1.0),
            _ => 1.0,
        },
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ---------------------------------------------------------------------------------------------
// Engine HTML -> runs (`htmlToRuns` of `core/src/cite/docfields.ts`)
// ---------------------------------------------------------------------------------------------

fn is_div_tag(token: &str) -> bool {
    let rest = token
        .strip_prefix("</")
        .or_else(|| token.strip_prefix('<'))
        .unwrap_or("");
    rest.get(..3).is_some_and(|n| n.eq_ignore_ascii_case("div"))
        && rest[3..]
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || c == '>')
}

/// Splits HTML into tags (`<x ...>`, `</x>`), text and lone `<` characters.
fn html_tokens(html: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        let len = if let Some(after) = rest.strip_prefix('<') {
            let name = after.strip_prefix('/').unwrap_or(after);
            match (name.chars().next(), rest.find('>')) {
                (Some(c), Some(gt)) if c.is_ascii_alphabetic() => gt + 1,
                _ => 1,
            }
        } else {
            rest.find('<').unwrap_or(rest.len())
        };
        tokens.push(&rest[..len]);
        rest = &rest[len..];
    }
    tokens
}

/// Layout whitespace around an entry's `<div>`s (indentation, the newline after the last one) is
/// not content; whitespace anywhere else is.
fn strip_div_layout_whitespace(html: &str) -> String {
    let tokens = html_tokens(html);
    let last = tokens.len().saturating_sub(1);
    let mut out = String::with_capacity(html.len());
    for (n, token) in tokens.iter().enumerate() {
        let blank = !token.starts_with('<') && token.trim().is_empty();
        if blank
            && tokens.len() > 1
            && (n == 0 || is_div_tag(tokens[n - 1]))
            && (n == last || is_div_tag(tokens[n + 1]))
        {
            continue;
        }
        out.push_str(token);
    }
    out
}

/// A citation's engine HTML as runs.
fn layout_runs(html: &str) -> Vec<Run> {
    html_to_runs(&strip_div_layout_whitespace(html))
}

fn plain_style(run: &Run) -> bool {
    [run.i, run.b, run.sup, run.sub, run.sc]
        .iter()
        .all(|flag| flag.unwrap_or(0) == 0)
}

/// Makes the spaces at the end of `runs` exactly `trailing` (the engine's own plain-text ending of
/// the entry; the HTML cannot tell them from layout whitespace).
fn set_trailing_space(runs: &mut Vec<Run>, trailing: &str) {
    let have = {
        let plain: String = runs.iter().map(|r| r.t.as_str()).collect();
        plain.len() - plain.trim_end_matches(' ').len()
    };
    if have == trailing.chars().count() {
        return;
    }
    let mut drop = have;
    while drop > 0 {
        let Some(last) = runs.last_mut() else { break };
        let kept = last.t.trim_end_matches(' ').len();
        let removed = last.t.len() - kept;
        if removed == 0 {
            break;
        }
        drop = drop.saturating_sub(removed);
        if kept > 0 {
            last.t.truncate(kept);
        } else {
            runs.pop();
        }
    }
    if trailing.is_empty() {
        return;
    }
    match runs.last_mut() {
        Some(last) if plain_style(last) => last.t.push_str(trailing),
        _ => runs.push(Run {
            t: trailing.to_owned(),
            ..Default::default()
        }),
    }
}

/// One bibliography entry's engine HTML as runs, ending in exactly `trailing` spaces.
fn entry_runs(html: &str, trailing: &str) -> Vec<Run> {
    let mut runs = layout_runs(html);
    set_trailing_space(&mut runs, trailing);
    runs
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::api_routes::test_support::{Reply, TestServer};
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_zport::integration::{build_prefs_xml, default_prefs, runs_to_plain};

    fn item(db: &RusqliteBackend, key: &str, data: Value) {
        create_item(
            db,
            data.as_object().expect("item object"),
            None,
            CreateItemOptions {
                key: Some(key.to_owned()),
                ..Default::default()
            },
        )
        .expect("create item");
    }

    /// A server on a library with two items (`AAAAAAA1`, `BBBBBBB2`) and the Quick Copy style
    /// pinned (so the tests never read the real `prefs.json`).
    fn server(tag: &str) -> TestServer {
        let srv = TestServer::start(tag);
        // the server thread has opened (and migrated) the library once it answers
        assert_eq!(srv.get("/connector/ping").status, 200);
        let db = RusqliteBackend::open_library(&srv.dir.join("library.sqlite").to_string_lossy())
            .expect("open library");
        item(
            &db,
            "AAAAAAA1",
            json!({ "itemType": "journalArticle", "title": "Deep learning for radiology",
                "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                "date": "2020" }),
        );
        item(
            &db,
            "BBBBBBB2",
            json!({ "itemType": "book", "title": "Surgical anatomy" }),
        );
        drop(db);
        srv.server
            .ui_selection()
            .bbt_hints
            .lock()
            .unwrap()
            .quick_copy_style = "vancouver".to_owned();
        srv
    }

    /// The in-memory Word document of the add-in's client loop.
    struct FakeWord {
        fields: Vec<Value>,
        doc_data: String,
        cursor: Option<String>,
        n: usize,
        alerts: Vec<String>,
        log: Vec<String>,
    }

    impl FakeWord {
        fn new(doc_data: String) -> Self {
            Self {
                fields: Vec::new(),
                doc_data,
                cursor: None,
                n: 0,
                alerts: Vec::new(),
                log: Vec::new(),
            }
        }

        fn field_mut(&mut self, id: &str) -> &mut Value {
            self.fields
                .iter_mut()
                .find(|f| f["id"] == json!(id))
                .expect("field exists")
        }

        fn handle(&mut self, command: &str, args: &[Value]) -> Value {
            self.log.push(command.to_owned());
            let text_arg = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("").to_owned();
            match command {
                "Application.getActiveDocument" => json!({
                    "documentID": "doc1",
                    "outputFormat": "html",
                    "supportedNotes": ["footnotes", "endnotes"],
                    "supportsTextInsertion": true,
                    "supportsCitationMerging": true,
                    "processorName": "Test Word"
                }),
                "Document.getDocumentData" => Value::String(self.doc_data.clone()),
                "Document.setDocumentData" => {
                    self.doc_data = text_arg(1);
                    Value::Null
                }
                "Document.canInsertField" => Value::Bool(true),
                "Document.cursorInField" => self
                    .cursor
                    .clone()
                    .map(|id| self.field_mut(&id).clone())
                    .unwrap_or(Value::Null),
                "Document.insertField" => {
                    self.n += 1;
                    let field = json!({
                        "id": format!("f{}", self.n),
                        "code": "TEMP",
                        "text": "{Updating}",
                        "noteType": args.get(2).and_then(Value::as_i64).unwrap_or(0),
                        "adjacent": false
                    });
                    self.cursor = Some(format!("f{}", self.n));
                    self.fields.push(field.clone());
                    field
                }
                "Document.getFields" => Value::Array(self.fields.clone()),
                "Document.displayAlert" => {
                    self.alerts.push(text_arg(1));
                    json!(1)
                }
                "Field.setCode" => {
                    let code = text_arg(2);
                    self.field_mut(&text_arg(1))["code"] = Value::String(code);
                    Value::Null
                }
                "Field.setText" => {
                    let plain = runs_to_plain(&html_to_runs(&text_arg(2)));
                    self.field_mut(&text_arg(1))["text"] = Value::String(plain);
                    Value::Null
                }
                "Field.delete" | "Field.removeCode" => {
                    let id = text_arg(1);
                    self.fields.retain(|f| f["id"] != json!(id));
                    if self.cursor.as_deref() == Some(id.as_str()) {
                        self.cursor = None;
                    }
                    Value::Null
                }
                _ => Value::Null,
            }
        }
    }

    /// The id of the dialog that `reply` waits for: a `Document.cleanup` while one is open.
    fn waiting_dialog(srv: &TestServer, reply: &Reply) -> Option<String> {
        if reply.status != 200 || reply.json()["command"] != json!("Document.cleanup") {
            return None;
        }
        srv.get("/zotero-next/integration/dialogs").json()["pending"][0]["id"]
            .as_str()
            .map(str::to_owned)
    }

    /// Answers each command with the fake document until `Document.complete`, a dialog wait or an
    /// error. Returns that last reply.
    fn pump(srv: &TestServer, word: &mut FakeWord, mut reply: Reply) -> Reply {
        for _ in 0..300 {
            if reply.status != 200 || waiting_dialog(srv, &reply).is_some() {
                return reply;
            }
            let cmd = reply.json();
            let name = cmd["command"].as_str().expect("command name").to_owned();
            if name == "Document.complete" {
                return reply;
            }
            let args = cmd["arguments"].as_array().cloned().unwrap_or_default();
            let answer = word.handle(&name, &args);
            reply = srv.post("/connector/document/respond", &answer);
        }
        panic!("the command never completed: {:?}", word.log);
    }

    fn exec(srv: &TestServer, command: &str) -> Reply {
        srv.post(
            "/connector/document/execCommand",
            &json!({ "command": command, "docId": "doc1" }),
        )
    }

    fn vancouver_doc() -> String {
        build_prefs_xml(&default_prefs("vancouver", "en-US"), None)
    }

    #[test]
    fn exec_command_starts_a_transaction_and_guards_bad_requests() {
        let srv = server("int-exec");
        let first = exec(&srv, "refresh");
        assert_eq!(first.status, 200, "{}", first.text());
        assert_eq!(
            first.json(),
            json!({ "command": "Application.getActiveDocument", "arguments": [] })
        );
        assert!(first
            .header("content-type")
            .is_some_and(|t| t.starts_with("application/json")));

        // one transaction at a time
        let busy = exec(&srv, "refresh");
        assert_eq!(busy.status, 503);
        assert_eq!(
            busy.text(),
            "Integration transaction is already in progress"
        );
        // a body without a command is refused whether or not a transaction runs
        for body in [
            json!({ "docId": "doc1" }),
            json!({ "command": 7 }),
            json!([]),
        ] {
            let bad = srv.post("/connector/document/execCommand", &body);
            assert_eq!(bad.status, 400);
            assert_eq!(bad.text(), "Invalid request");
        }
        let junk = srv.call_raw(
            "POST",
            "/connector/document/execCommand",
            Some(b"not json at all".to_vec()),
            &[],
        );
        assert_eq!(
            (junk.status, junk.text().as_str()),
            (400, "Invalid request")
        );
    }

    #[test]
    fn exec_command_accepts_a_double_encoded_body() {
        let srv = server("int-double");
        let inner = json!({ "command": "refresh", "docId": "doc1" }).to_string();
        let reply = srv.call_raw(
            "POST",
            "/connector/document/execCommand",
            Some(serde_json::to_vec(&Value::String(inner)).unwrap()),
            &[],
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(
            reply.json()["command"],
            json!("Application.getActiveDocument")
        );
    }

    #[test]
    fn respond_without_a_transaction_answers_409() {
        let srv = server("int-409");
        let reply = srv.post("/connector/document/respond", &Value::Null);
        assert_eq!(reply.status, 409);
        assert_eq!(reply.text(), "No integration transaction is in progress");
    }

    #[test]
    fn dialog_listing_is_empty_when_idle_and_unknown_answers_are_404() {
        let srv = server("int-dialogs");
        let idle = srv.get("/zotero-next/integration/dialogs");
        assert_eq!(idle.status, 200);
        assert_eq!(idle.json(), json!({ "pending": [], "inProgress": false }));

        assert_eq!(exec(&srv, "refresh").status, 200);
        assert_eq!(
            srv.get("/zotero-next/integration/dialogs").json(),
            json!({ "pending": [], "inProgress": true })
        );

        let unknown = srv.post(
            "/zotero-next/integration/dialogs/nosuchdialog",
            &json!({ "secret": "x", "result": null }),
        );
        assert_eq!(unknown.status, 404);
        assert_eq!(unknown.json(), json!({ "error": "no such dialog" }));
    }

    #[test]
    fn a_citation_dialog_over_http_inserts_and_formats_a_citation() {
        let srv = server("int-citation");
        let mut word = FakeWord::new(vancouver_doc());
        // a UI client appears: one poll marks it present, so dialogs are queued for it
        assert_eq!(srv.get("/zotero-next/integration/dialogs").status, 200);

        // the dialog opens: `respond` is held for the hold time (this one-thread server cannot
        // answer meanwhile), then answers with a command that does nothing
        let started = Instant::now();
        let reply = pump(&srv, &mut word, exec(&srv, "addEditCitation"));
        assert!(started.elapsed() >= Duration::from_millis(150));
        let waiting = waiting_dialog(&srv, &reply).expect("the dialog is open");
        // the Google Docs client reads `command` and `arguments` of every reply without checking
        assert_eq!(
            reply.json(),
            json!({ "command": "Document.cleanup", "arguments": [""] })
        );

        let listing = srv.get("/zotero-next/integration/dialogs").json();
        assert_eq!(listing["inProgress"], json!(true));
        let dialog = &listing["pending"][0];
        assert_eq!(dialog["id"], json!(waiting));
        assert_eq!(dialog["kind"], json!("citation"));
        assert_eq!(dialog["payload"]["isNote"], json!(false));
        let secret = dialog["secret"].as_str().expect("secret").to_owned();
        assert!(secret.len() > 16);

        // the word processor answers that command and is held again, for as long as the dialog is open
        let started = Instant::now();
        let again = srv.post("/connector/document/respond", &Value::Null);
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert_eq!(waiting_dialog(&srv, &again), Some(waiting.clone()));

        // a missing or wrong secret leaves the dialog open
        let answer = json!({ "result": { "items": [{ "key": "BBBBBBB2" }] } });
        let refused = srv.post(
            &format!("/zotero-next/integration/dialogs/{waiting}"),
            &answer,
        );
        assert_eq!(refused.status, 403);
        assert_eq!(
            refused.json(),
            json!({ "error": "missing or wrong dialog secret" })
        );
        let wrong = srv.call_raw(
            "POST",
            &format!("/zotero-next/integration/dialogs/{waiting}"),
            Some(serde_json::to_vec(&answer).unwrap()),
            &[("x-zinc-dialog-secret", "nope")],
        );
        assert_eq!(wrong.status, 403);

        // the right secret, in the header or the body, answers it
        let ok = srv.call_raw(
            "POST",
            &format!("/zotero-next/integration/dialogs/{waiting}"),
            Some(serde_json::to_vec(&answer).unwrap()),
            &[("x-zinc-dialog-secret", secret.as_str())],
        );
        assert_eq!(ok.status, 200, "{}", ok.text());
        assert_eq!(ok.json(), json!({ "ok": true }));

        // the next `respond` carries the command that follows the dialog; the rest runs to the end
        let next = srv.post("/connector/document/respond", &Value::Null);
        assert_eq!(next.status, 200, "{}", next.text());
        let done = pump(&srv, &mut word, next);
        assert_eq!(done.json()["command"], json!("Document.complete"));
        assert_eq!(word.fields.len(), 1, "{:?}", word.log);
        let text = word.fields[0]["text"].as_str().unwrap();
        assert!(
            text.contains('1') && text.len() <= 6,
            "citation text: {text:?}"
        );
        assert!(word.fields[0]["code"]
            .as_str()
            .unwrap()
            .starts_with("ITEM CSL_CITATION {"));

        // the dialog is gone
        let gone = srv.post(
            &format!("/zotero-next/integration/dialogs/{waiting}"),
            &answer,
        );
        assert_eq!(gone.status, 404);
        assert_eq!(
            srv.get("/zotero-next/integration/dialogs").json(),
            json!({ "pending": [], "inProgress": false })
        );
    }

    #[test]
    fn without_a_ui_poll_new_documents_take_quick_copy_and_the_citation_dialog_alerts() {
        let srv = server("int-no-ui");
        let mut word = FakeWord::new(String::new());
        let done = pump(&srv, &mut word, exec(&srv, "addEditCitation"));
        assert_eq!(done.status, 200, "{}", done.text());
        assert_eq!(done.json()["command"], json!("Document.complete"));
        assert!(
            word.alerts
                .iter()
                .any(|a| a.contains("not showing its citation dialog")),
            "{:?}",
            word.alerts
        );
        assert!(word.fields.is_empty());
        // a new transaction can start: the first one finished
        assert_eq!(exec(&srv, "refresh").status, 200);
    }

    #[test]
    fn with_only_the_engine_running_a_window_opens_once_and_answers_the_dialog() {
        let srv = server("int-engine");
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        set_dialog_wake(
            srv.server.ui_selection(),
            Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );
        let mut word = FakeWord::new(vancouver_doc());
        let reply = pump(&srv, &mut word, exec(&srv, "addEditCitation"));
        assert!(waiting_dialog(&srv, &reply).is_some(), "{} {:?}", reply.text(), word.log);
        // Word answers `respond` while the window starts: no second window
        let reply = srv.post("/connector/document/respond", &Value::Null);
        assert!(waiting_dialog(&srv, &reply).is_some());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        let listing = srv.get("/zotero-next/integration/dialogs").json();
        let dialog = &listing["pending"][0];
        let answered = srv.post(
            &format!(
                "/zotero-next/integration/dialogs/{}",
                dialog["id"].as_str().expect("dialog id")
            ),
            &json!({ "secret": dialog["secret"], "result": { "items": [{ "key": "AAAAAAA1" }] } }),
        );
        assert_eq!(answered.status, 200, "{}", answered.text());
        let next = srv.post("/connector/document/respond", &Value::Null);
        let done = pump(&srv, &mut word, next);
        assert_eq!(done.json()["command"], json!("Document.complete"));
        assert_eq!(word.fields.len(), 1, "{:?}", word.log);
        assert!(word.alerts.is_empty(), "{:?}", word.alerts);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_window_that_cannot_open_alerts_and_the_next_command_works() {
        let srv = server("int-no-window");
        set_dialog_wake(
            srv.server.ui_selection(),
            Box::new(|| Err(anyhow::anyhow!("no display"))),
        );
        let mut word = FakeWord::new(vancouver_doc());
        let done = pump(&srv, &mut word, exec(&srv, "addEditCitation"));
        assert_eq!(done.json()["command"], json!("Document.complete"));
        assert_eq!(word.alerts.len(), 1, "{:?}", word.alerts);
        assert!(word.alerts[0].contains("not showing its citation dialog"));
        assert!(word.fields.is_empty());
        assert_eq!(exec(&srv, "refresh").status, 200);
    }

    #[test]
    fn windows_open_only_when_none_shows_or_starts_and_a_missing_one_ends_the_wait() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let rt = CiteRuntime::new();
        let fmt = AppFormatter {
            rt: &rt,
            hint_style: String::new(),
            settings_file: None,
        };
        let ui = Arc::new(UiSelectionState::new());
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        set_dialog_wake(
            &ui,
            Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );
        let slot = slot_for(&ui);
        let mut shared = slot.lock().unwrap();
        let open = |shared: &mut Shared, id: &str, at: i64| {
            shared.state.pending_dialog = Some(zn_zport::integration::PendingDialogInfo {
                id: id.to_owned(),
                kind: zn_zport::integration::DialogKind::Citation,
                payload: Value::Null,
                secret: String::new(),
                created_at_ms: at,
            });
        };
        let mut tick = |shared: &mut Shared, at: i64| {
            tick_dialog(shared, &db, &fmt, at);
            wakes.load(Ordering::SeqCst)
        };
        let t = 1_000_000;
        open(&mut shared, "a", t);
        assert_eq!(tick(&mut shared, t), 1);
        // the client gave up on it; the window still starting takes the next dialog
        open(&mut shared, "b", t + 1_000);
        assert_eq!(tick(&mut shared, t + 1_000), 1);
        let _ = shared.state.poll_dialogs(t + 2_000);
        assert_eq!(tick(&mut shared, t + 2_100), 1);

        // answered at once and closed: the next citation, within 5 s of the first window, waits
        // only for a window that lingers and then gets one of its own
        shared.state.last_poll_ms = t + 2_500;
        open(&mut shared, "c", t + 3_000);
        assert_eq!(tick(&mut shared, t + 3_000), 1);
        assert_eq!(tick(&mut shared, t + 4_600), 2);
        assert_eq!(tick(&mut shared, t + 20_000), 2);
        assert!(shared.state.pending_dialog.is_some());

        // that window never came
        tick(&mut shared, t + 4_600 + ATTACH_MS);
        assert!(shared.state.pending_dialog.is_none());
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        // ... and the next command does not wait for it
        open(&mut shared, "d", t + 4_700 + ATTACH_MS);
        assert_eq!(tick(&mut shared, t + 4_700 + ATTACH_MS), 3);
    }

    fn shared_with_dialog(id: &str) -> SlotState {
        let mut state = IntegrationState::new();
        state.pending_dialog = Some(zn_zport::integration::PendingDialogInfo {
            id: id.to_owned(),
            kind: zn_zport::integration::DialogKind::Citation,
            payload: Value::Null,
            secret: "s".repeat(24),
            created_at_ms: now_ms(),
        });
        SlotState::new(Shared {
            state,
            parked: None,
            window: None,
        })
    }

    #[test]
    fn a_held_request_returns_the_command_once_another_thread_answers() {
        let slot = Arc::new(shared_with_dialog("dlg1"));
        let answerer = {
            let slot = Arc::clone(&slot);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(120));
                let mut shared = slot.lock().unwrap();
                shared.state.pending_dialog = None;
                shared.parked = Some(ClientCommand {
                    command: "Field.setCode".to_owned(),
                    arguments: vec![json!("doc1")],
                });
                slot.notify_all();
            })
        };
        let started = Instant::now();
        let held = hold_for_dialog(&slot, 5_000, &AtomicBool::new(false), |_, _| {});
        answerer.join().unwrap();
        let elapsed = started.elapsed();
        match held {
            Held::Command(cmd) => {
                assert_eq!(cmd.command, "Field.setCode");
                assert_eq!(cmd.arguments, vec![json!("doc1")]);
            }
            Held::Waiting(_) | Held::Gone => panic!("the answer was not picked up"),
        }
        // it waited for the answer and did not run to the end of the hold
        assert!(elapsed >= Duration::from_millis(100), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(3_000), "{elapsed:?}");
        assert!(slot.lock().unwrap().parked.is_none());
    }

    #[test]
    fn a_held_request_that_is_not_answered_reports_the_open_dialog() {
        let slot = shared_with_dialog("dlg2");
        let started = Instant::now();
        let held = hold_for_dialog(&slot, 200, &AtomicBool::new(false), |_, _| {});
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(matches!(held, Held::Waiting(id) if id == "dlg2"));
        // the dialog was never touched
        assert!(slot.lock().unwrap().state.pending_dialog.is_some());
    }

    #[test]
    fn a_held_request_ends_when_the_transaction_is_gone() {
        let slot = shared_with_dialog("dlg3");
        slot.lock().unwrap().state.pending_dialog = None;
        assert!(matches!(
            hold_for_dialog(&slot, 1_000, &AtomicBool::new(false), |_, _| {}),
            Held::Gone
        ));
    }

    fn csl(id: &str, title: &str) -> (String, Map<String, Value>) {
        let item = json!({
            "id": id, "type": "article-journal", "title": title,
            "author": [{ "family": "Smith", "given": "Jane" }],
            "issued": { "date-parts": [[2020]] },
            "container-title": "Journal of Tests"
        });
        (id.to_owned(), item.as_object().unwrap().clone())
    }

    fn citation(id: &str, item_ids: &[&str]) -> DocCitationInput {
        DocCitationInput {
            citation_id: id.to_owned(),
            note_index: 0,
            items: item_ids
                .iter()
                .map(|i| zn_zport::integration::DocCitationItemInput {
                    id: (*i).to_owned(),
                    locator: None,
                    label: None,
                    prefix: None,
                    suffix: None,
                    suppress_author: None,
                    author_only: None,
                })
                .collect(),
            unsorted: false,
        }
    }

    fn formatter<'a>(rt: &'a CiteRuntime, hint: &str) -> AppFormatter<'a> {
        AppFormatter {
            rt,
            hint_style: hint.to_owned(),
            settings_file: None,
        }
    }

    #[test]
    fn resolve_style_reports_class_title_and_bibliography() {
        let rt = CiteRuntime::new();
        let fmt = formatter(&rt, "");
        let vancouver = fmt.resolve_style("vancouver").expect("bundled style");
        assert_eq!(vancouver.xclass, "in-text");
        assert!(vancouver.has_bibliography);
        assert!(!vancouver.title.is_empty());
        assert!(
            vancouver.xml.contains("<style"),
            "xml: {}",
            vancouver.xml.len()
        );

        // a style address from a document's preferences is the same style
        let by_address = fmt
            .resolve_style("http://www.zotero.org/styles/vancouver")
            .expect("by address");
        assert_eq!(by_address.title, vancouver.title);

        let note = fmt
            .resolve_style("chicago-note-bibliography")
            .expect("note style");
        assert_eq!(note.xclass, "note");

        let missing = fmt.resolve_style("no-such-style-anywhere").unwrap_err();
        assert!(missing.to_string().contains("not installed"), "{missing}");
    }

    #[test]
    fn format_single_formats_one_inline_item() {
        let rt = CiteRuntime::new();
        let fmt = formatter(&rt, "");
        let items = BTreeMap::from([csl("i1", "Deep learning for radiology")]);
        let runs = fmt
            .format_single("vancouver", "", &citation("c1", &["i1"]), &items)
            .expect("format");
        let text = runs_to_plain(&runs);
        assert!(text.contains('1'), "citation text: {text:?}");
        // an item that is not known leaves nothing to show
        let none = fmt
            .format_single("vancouver", "", &citation("c2", &["ghost"]), &items)
            .expect("format");
        assert!(none.is_empty());
    }

    #[test]
    fn format_document_numbers_citations_and_lists_entries_with_edits() {
        let rt = CiteRuntime::new();
        let fmt = formatter(&rt, "");
        let items = BTreeMap::from([
            csl("i1", "Deep learning for radiology"),
            csl("i2", "Surgical anatomy"),
        ]);
        let citations = [citation("c1", &["i1"]), citation("c2", &["i2"])];
        let plain = |out: &FormatDocumentOutput, id: &str| runs_to_plain(&out.citations[id]);

        let out = fmt
            .format_document(
                "doc",
                "vancouver",
                "",
                &citations,
                &items,
                &[],
                &[],
                &BTreeMap::new(),
            )
            .expect("format");
        assert!(plain(&out, "c1").contains('1'), "{}", plain(&out, "c1"));
        assert!(plain(&out, "c2").contains('2'), "{}", plain(&out, "c2"));
        let bibliography = out.bibliography.expect("bibliography");
        let ids: Vec<Vec<String>> = bibliography.all.iter().map(|e| e.ids.clone()).collect();
        assert_eq!(ids, vec![vec!["i1".to_owned()], vec!["i2".to_owned()]]);
        assert!(runs_to_plain(&bibliography.all[0].runs).contains("Deep learning"));
        assert!(bibliography.all.iter().all(|e| !e.omitted && !e.custom));

        // the bibliography editor: leave one entry out, replace the text of another
        let custom = BTreeMap::from([(
            "i1".to_owned(),
            vec![Run {
                t: "My own entry".to_owned(),
                ..Default::default()
            }],
        )]);
        let edited = fmt
            .format_document(
                "doc",
                "vancouver",
                "",
                &citations,
                &items,
                &[],
                &["i2".to_owned()],
                &custom,
            )
            .expect("format")
            .bibliography
            .expect("bibliography");
        assert!(edited.all[0].custom && !edited.all[0].omitted);
        assert_eq!(runs_to_plain(&edited.all[0].runs), "My own entry");
        assert!(runs_to_plain(&edited.all[0].default_runs).contains("Deep learning"));
        assert!(edited.all[1].omitted && !edited.all[1].custom);

        // an uncited item is listed after the cited ones
        let with_uncited = fmt
            .format_document(
                "doc",
                "vancouver",
                "",
                &citations[..1],
                &items,
                &["i2".to_owned()],
                &[],
                &BTreeMap::new(),
            )
            .expect("format")
            .bibliography
            .expect("bibliography");
        assert_eq!(with_uncited.all.len(), 2);
        // a style with no citations and nothing uncited has an empty bibliography
        let empty = fmt
            .format_document(
                "doc",
                "vancouver",
                "",
                &[],
                &items,
                &[],
                &[],
                &BTreeMap::new(),
            )
            .expect("format");
        assert!(empty.citations.is_empty());
        assert!(empty.bibliography.expect("bibliography").all.is_empty());
    }

    #[test]
    fn entry_html_becomes_runs_with_the_styles_trailing_spaces() {
        // layout whitespace around the divs is dropped, italics and the end of the entry are kept
        let runs = entry_runs(
            "  <div class=\"csl-entry\">Smith J. <i>Title</i>. 2020.  </div>\n",
            " ",
        );
        assert_eq!(runs_to_plain(&runs), "Smith J. Title. 2020. ");
        assert_eq!(runs[1].t, "Title");
        assert_eq!(runs[1].i, Some(1));
        assert_eq!(runs_to_plain(&entry_runs("<div>Text. </div>", "")), "Text.");
        assert_eq!(
            runs_to_plain(&entry_runs("<div>Text.</div>", "  ")),
            "Text.  "
        );

        // second-field-align: label, one tab, text (the blank between the divs is layout)
        let aligned = entry_runs(
            "<div class=\"csl-entry\"><div class=\"csl-left-margin\">1.</div> <div class=\"csl-right-inline\">Text</div></div>",
            "",
        );
        assert_eq!(runs_to_plain(&aligned), "1.\tText");
        // a citation keeps the blank inside its own text
        assert_eq!(
            runs_to_plain(&layout_runs("(Smith, <i>a</i> 2020)")),
            "(Smith, a 2020)"
        );
        assert_eq!(runs_to_plain(&layout_runs("a &amp; b")), "a & b");
    }

    #[test]
    fn quick_copy_follows_the_app_then_the_settings_file() {
        let rt = CiteRuntime::new();
        let db = RusqliteBackend::open_library(":memory:").expect("memory library");
        let dir = std::env::temp_dir().join(format!("zn-int-qc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cite-settings.json");
        std::fs::write(
            &file,
            r#"{"quickCopy":{"style":"ieee","locale":"fr-FR","mode":"bibliography","format":"html"}}"#,
        )
        .unwrap();
        let mut fmt = formatter(&rt, "nature");
        fmt.settings_file = Some(file);
        // the style the app window shows wins, the locale only exists in the settings file
        assert_eq!(
            fmt.quick_copy_settings(&db),
            ("nature".to_owned(), "fr-FR".to_owned())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
