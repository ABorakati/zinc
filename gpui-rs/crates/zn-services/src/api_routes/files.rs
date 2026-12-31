//! The old server's file and folder routes (`core/src/files/api.ts` and the two OS-opening routes
//! of `core/src/api.ts`):
//!
//! - `GET /api/files/settings`, `GET|PUT /api/files/zotero`, `POST /api/files/zotero/validate`
//! - `PUT /api/files/base-dir`, `POST /api/files/base-dir/convert`
//! - `PUT /api/files/storage`, `POST /api/files/storage/{preset,move}`
//! - `POST /api/files/{organize,attach-newest,pick-folder,reveal}`
//! - `POST /api/open-url`
//! - `POST /api/attachments/:key/{reveal,open-external}`
//!
//! The work itself is done by `zn_db::files::{storage,zotmoov}`; this file reads the request, calls
//! them and answers the old JSON. Programs are only launched through [`launch`], which tests replace
//! with a recorder, and the folder dialog is supplied by the app through [`set_folder_picker`].

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::json_response;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::os_open::{host_platform, opener_argv, OpenAction};
use zn_base::util::{is_js_whitespace, js_trim};
use zn_connector::references::sources::doi_in_path;
use zn_db::db::attachments::clear_file_cache;
use zn_db::files::replace::get_attachment;
use zn_db::files::storage::{
    apply_conversion, apply_zotmoov_preset, base_dir_info, config_file_for, count_stored_forms,
    db_file_of, inspect_data_dir, locate_zotero, plan_conversion, plan_move, read_config, run_move,
    set_base_dir, set_storage, storage_view, update_config, zotero_base_pref, BaseDirMode,
    ConvertDirection, FilesConfig, FilesConfigPatch, LocateOptions, MoveHooks, MovePlan,
    MoveReport, StoragePatch,
};
use zn_db::files::zotmoov::{
    attach_newest, plan_organize, preview_attach_newest, AttachNewestRequest, OrganizeAction,
    OrganizeRequest,
};
use zn_io::dangerous::opens_as_program;
use zn_sync::zotero_db::names::{find_zotero_data_dir, is_zotero_process_running};

use super::{error_json, RouteCtx};
use crate::connector_server::ProgramOpenDecision;

// ---------------------------------------------------------------- errors

/// An answer `{ "error": message }` with a status, the old `HttpError`.
struct HttpErr {
    status: u16,
    message: String,
}

type Res<T> = Result<T, HttpErr>;

fn fail(status: u16, message: impl Into<String>) -> HttpErr {
    HttpErr {
        status,
        message: message.into(),
    }
}

/// The text of a core error without the "invalid input:" style prefixes of its `Display`.
fn message_of(err: &CoreError) -> String {
    match err {
        CoreError::Http { message, .. } => message.clone(),
        CoreError::Sql(m)
        | CoreError::Io(m)
        | CoreError::Json(m)
        | CoreError::InvalidInput(m)
        | CoreError::Unsupported(m) => m.clone(),
    }
}

/// An error that already carries a status keeps it; any other error gets `default`.
fn keep_status(err: &CoreError, default: u16) -> HttpErr {
    match err {
        CoreError::Http {
            status, message, ..
        } => fail(*status, message.clone()),
        other => fail(default, message_of(other)),
    }
}

fn json_fail(err: serde_json::Error) -> HttpErr {
    fail(500, err.to_string())
}

// ---------------------------------------------------------------- app-supplied and OS hooks

type FolderPicker = dyn Fn(Option<&str>) -> Option<String> + Send + Sync;
type FolderListener = dyn Fn(&str) + Send + Sync;

static FOLDER_PICKER: Mutex<Option<Arc<FolderPicker>>> = Mutex::new(None);
static ZOTERO_FOLDER_LISTENER: Mutex<Option<Arc<FolderListener>>> = Mutex::new(None);
/// Tests: what `launch` was asked to open instead of starting a program.
#[cfg(test)]
static OPENED: Mutex<Vec<(OpenAction, String)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app registers its native folder dialog here. It receives the folder to start in (only when
/// that folder exists) and answers the chosen folder, or `None` when the user cancels. The server
/// thread waits for the answer, so the dialog must not need the server.
#[allow(dead_code)]
pub(crate) fn set_folder_picker(picker: Option<Box<FolderPicker>>) {
    *lock(&FOLDER_PICKER) = picker.map(Arc::from);
}

/// The app registers a listener that runs after `PUT /api/files/zotero` changed the Zotero folder,
/// with the folder now in use. The old server restarted its Zotero sync there; the app's own sync
/// lives outside this crate, so it restarts through this listener.
#[allow(dead_code)]
pub(crate) fn set_zotero_folder_listener(listener: Option<Box<FolderListener>>) {
    *lock(&ZOTERO_FOLDER_LISTENER) = listener.map(Arc::from);
}

/// Opens, reveals or browses to `target` with the operating system. The target is validated first
/// (absolute path or http(s) URL) and the command is an argument array, never a shell string.
fn launch(action: OpenAction, target: &str) -> CoreResult<()> {
    let argv = opener_argv(host_platform(), action, target)?;
    spawn_opener(action, &argv, target)
}

#[cfg(not(test))]
fn spawn_opener(_action: OpenAction, argv: &[String], _target: &str) -> CoreResult<()> {
    zn_base::util::os_open::default_spawn(argv)
}

#[cfg(test)]
fn spawn_opener(action: OpenAction, _argv: &[String], target: &str) -> CoreResult<()> {
    lock(&OPENED).push((action, target.to_owned()));
    Ok(())
}

// ---------------------------------------------------------------- request helpers

/// The JSON object of the request body; an empty or malformed body is the old 400.
fn body(req: &ApiRequest) -> Res<Map<String, Value>> {
    match super::body_json(req) {
        Some(Value::Object(m)) => Ok(m),
        Some(_) => Ok(Map::new()),
        None => Err(fail(400, "invalid JSON body")),
    }
}

/// A required, trimmed, non-empty string field.
fn str_field(v: Option<&Value>, name: &str) -> Res<String> {
    match v {
        Some(Value::String(s)) if !js_trim(s).is_empty() => Ok(js_trim(s).to_owned()),
        _ => Err(fail(400, format!("{name} is required"))),
    }
}

fn is_true(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(true))
}

fn string_of(b: &Map<String, Value>, key: &str) -> Option<String> {
    b.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn file_size(path: &str) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

// ---------------------------------------------------------------- views

/// The Zotero data folder in use: `ZN_ZOTERO_DIR`, else the one chosen in Settings, else the one
/// Zotero's own preferences name.
fn zotero_dir_in_use(cfg: &FilesConfig) -> (String, &'static str) {
    if let Ok(v) = std::env::var("ZN_ZOTERO_DIR") {
        if !v.is_empty() {
            return (v, "environment");
        }
    }
    if let Some(d) = cfg.zotero_data_dir.as_deref().filter(|d| !d.is_empty()) {
        return (d.to_owned(), "settings");
    }
    (find_zotero_data_dir(None), "zotero")
}

/// `FilesSettingsView`: library file, Zotero folder, base directory and storage location.
fn settings_view(ctx: &RouteCtx<'_>) -> Res<Value> {
    let f = db_file_of(ctx.db_path);
    let cfg = read_config(f);
    let (data_dir, source) = zotero_dir_in_use(&cfg);
    let info = base_dir_info(&cfg, zotero_base_pref(None).as_deref());
    let (absolute, relative) = count_stored_forms(ctx.db).map_err(|e| keep_status(&e, 500))?;
    let mut base = serde_json::to_value(&info).map_err(json_fail)?;
    if let Value::Object(m) = &mut base {
        m.insert(
            "stored".into(),
            json!({ "absolute": absolute, "relative": relative }),
        );
    }
    let storage = serde_json::to_value(storage_view(&cfg, f, None)).map_err(json_fail)?;
    Ok(json!({
        "library": {
            "dbPath": f,
            "configPath": f.map(config_file_for),
            "sizeBytes": f.and_then(file_size),
        },
        "zotero": {
            "dataDir": data_dir,
            "source": source,
            "configured": cfg.zotero_data_dir,
        },
        "baseDir": base,
        "storage": storage,
    }))
}

/// What a move or organize would do, as the preview answers: target, counts, a sample and the
/// skipped files grouped by reason.
fn plan_summary(plan: &MovePlan) -> Value {
    let mut reasons: Vec<(String, usize)> = Vec::new();
    for s in &plan.skipped {
        match reasons.iter_mut().find(|(r, _)| *r == s.reason) {
            Some((_, n)) => *n += 1,
            None => reasons.push((s.reason.clone(), 1)),
        }
    }
    let by_reason: Vec<Value> = reasons
        .iter()
        .map(|(reason, count)| json!({ "reason": reason, "count": count }))
        .collect();
    let skipped_sample: Vec<_> = plan.skipped.iter().take(15).collect();
    json!({
        "target": plan.target,
        "count": plan.count,
        "totalBytes": plan.total_bytes,
        "onlineOnly": plan.online_only,
        "sample": plan.sample,
        "skippedByReason": by_reason,
        "skippedSample": skipped_sample,
    })
}

/// A finished move: the report with `skipped` as a count and the first 15 skipped files.
fn report_json(report: &MoveReport) -> Res<Value> {
    let mut v = serde_json::to_value(report).map_err(json_fail)?;
    if let Value::Object(m) = &mut v {
        let sample: Vec<_> = report.skipped.iter().take(15).collect();
        m.insert("skipped".into(), json!(report.skipped.len()));
        m.insert("skippedSample".into(), json!(sample));
    }
    Ok(v)
}

// ---------------------------------------------------------------- dispatch

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let tail = req.path.strip_prefix("/api/")?;
    let method = req.method.to_ascii_uppercase();
    let result = if let Some(route) = tail.strip_prefix("files/") {
        files_route(ctx, req, &method, route.strip_suffix('/').unwrap_or(route))
    } else if tail == "open-url" {
        open_url(req, &method)
    } else {
        let parts: Vec<&str> = tail.split('/').collect();
        match parts.as_slice() {
            ["attachments", key, action @ ("reveal" | "open-external")] => {
                attachment_open(ctx, req, &method, key, *action == "reveal")
            }
            _ => return None,
        }
    };
    Some(match result {
        Ok(v) => json_response(200, &v),
        Err(e) => error_json(e.status, &e.message),
    })
}

fn files_route(ctx: &RouteCtx<'_>, req: &ApiRequest, method: &str, route: &str) -> Res<Value> {
    match (method, route) {
        ("GET", "settings") => settings_view(ctx),
        ("GET", "zotero") => zotero_locate(ctx),
        ("POST", "zotero/validate") => zotero_validate(req),
        ("PUT", "zotero") => zotero_set(ctx, req),
        ("PUT", "base-dir") => base_dir_set(ctx, req),
        ("POST", "base-dir/convert") => base_dir_convert(ctx, req),
        ("PUT", "storage") => storage_set(ctx, req),
        ("POST", "storage/preset") => storage_preset(ctx, req),
        ("POST", "organize") => organize(ctx, req),
        ("POST", "attach-newest") => attach_newest_route(ctx, req),
        ("POST", "storage/move") => storage_move(ctx, req),
        ("POST", "pick-folder") => pick_folder(req),
        ("POST", "reveal") => reveal(ctx, req),
        _ => Err(fail(404, "not found")),
    }
}

// ---------------------------------------------------------------- Zotero folder

/// `LocateResult` (profiles, candidate data folders with item counts, running?) plus `inUse`.
fn zotero_locate(ctx: &RouteCtx<'_>) -> Res<Value> {
    let cfg = read_config(db_file_of(ctx.db_path));
    let (dir, source) = zotero_dir_in_use(&cfg);
    let opts = LocateOptions {
        configured: cfg.zotero_data_dir.clone(),
        ..Default::default()
    };
    let located = locate_zotero(&opts, is_zotero_process_running());
    let mut v = serde_json::to_value(&located).map_err(json_fail)?;
    if let Value::Object(m) = &mut v {
        m.insert("inUse".into(), json!({ "dir": dir, "source": source }));
    }
    Ok(v)
}

fn zotero_validate(req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let dir = str_field(b.get("dir"), "dir")?;
    serde_json::to_value(inspect_data_dir(&dir)).map_err(json_fail)
}

fn zotero_set(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let f = db_file_of(ctx.db_path);
    let cleared = match b.get("dir") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(_) => false,
    };
    let new_dir = if cleared {
        None
    } else {
        let info = inspect_data_dir(&str_field(b.get("dir"), "dir")?);
        if !info.has_database {
            return Err(fail(400, format!("no zotero.sqlite in {}", info.dir)));
        }
        Some(info.dir)
    };
    update_config(
        f,
        &FilesConfigPatch {
            zotero_data_dir: Some(new_dir),
            ..Default::default()
        },
    )
    .map_err(|e| keep_status(&e, 500))?;
    // The old server restarted its running Zotero sync here. The app's sync service lives outside
    // this crate, so the app learns about the change through the registered listener.
    let listener = lock(&ZOTERO_FOLDER_LISTENER).clone();
    if let Some(listener) = listener {
        let (dir, _) = zotero_dir_in_use(&read_config(f));
        listener(&dir);
    }
    settings_view(ctx)
}

// ---------------------------------------------------------------- base directory

fn base_dir_set(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let f = db_file_of(ctx.db_path);
    let mode = match b.get("mode").and_then(Value::as_str) {
        Some("zotero") => BaseDirMode::Zotero,
        Some("custom") => BaseDirMode::Custom,
        Some("none") => BaseDirMode::None,
        _ => return Err(fail(400, "mode must be zotero, custom or none")),
    };
    let path = if mode == BaseDirMode::Custom {
        let p = str_field(b.get("path"), "path")?;
        if !Path::new(&p).is_dir() {
            return Err(fail(400, format!("{p} is not a folder")));
        }
        Some(p)
    } else {
        None
    };
    let before = base_dir_info(&read_config(f), zotero_base_pref(None).as_deref());
    let after = set_base_dir(f, None, mode, path.as_deref()).map_err(|e| keep_status(&e, 500))?;
    let (_, relative) = count_stored_forms(ctx.db).map_err(|e| keep_status(&e, 500))?;
    if after.effective.as_deref().is_none_or(str::is_empty) && relative > 0 {
        // put it back: those paths would no longer resolve
        let _ = set_base_dir(f, None, before.mode, before.configured.as_deref());
        return Err(fail(
            409,
            format!(
                "{relative} linked files are stored relative to the base directory. Convert them to absolute paths first."
            ),
        ));
    }
    settings_view(ctx)
}

fn base_dir_convert(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let f = db_file_of(ctx.db_path);
    let direction = match b.get("direction").and_then(Value::as_str) {
        Some("relative") => ConvertDirection::Relative,
        Some("absolute") => ConvertDirection::Absolute,
        _ => return Err(fail(400, "direction must be relative or absolute")),
    };
    if !is_true(b.get("confirm")) {
        let cfg = read_config(f);
        let plan = plan_conversion(
            ctx.db,
            &cfg,
            zotero_base_pref(None).as_deref(),
            direction,
            8,
        )
        .map_err(|e| keep_status(&e, 500))?;
        return Ok(json!({
            "direction": b.get("direction"),
            "base": plan.base,
            "count": plan.count,
            "outside": plan.outside,
            "sample": plan.sample,
        }));
    }
    let converted =
        apply_conversion(ctx.db, f, None, direction).map_err(|e| fail(409, message_of(&e)))?;
    let mut v = settings_view(ctx)?;
    if let Value::Object(m) = &mut v {
        m.insert("converted".into(), json!(converted));
    }
    Ok(v)
}

// ---------------------------------------------------------------- storage location

/// What JavaScript's `String(value)` gives, for the entries of `allowedExt`.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_owned(),
        other => other.to_string(),
    }
}

fn storage_set(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let bool_of = |k: &str| b.get(k).and_then(Value::as_bool);
    let text = |k: &str| string_of(&b, k);
    // `null` clears a folder, a string sets it, anything else leaves it alone
    let folder = |k: &str| -> Option<Option<String>> {
        match b.get(k) {
            Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            _ => None,
        }
    };
    let patch = StoragePatch {
        dir: folder("dir"),
        subfolder: text("subfolder"),
        linked: bool_of("linked"),
        auto: bool_of("auto"),
        behavior: b
            .get("behavior")
            .and_then(Value::as_str)
            .filter(|s| *s == "move" || *s == "copy")
            .map(str::to_owned),
        allowed_ext: b
            .get("allowedExt")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(js_string).collect()),
        rename: bool_of("rename"),
        file_pattern: text("filePattern"),
        agent_folder: text("agentFolder"),
        rename_title: bool_of("renameTitle"),
        add_tag: bool_of("addTag"),
        tag: text("tag"),
        strip_diacritics: bool_of("stripDiacritics"),
        undefined_str: text("undefinedStr"),
        delete_files: bool_of("deleteFiles"),
        prune_empty_dirs: bool_of("pruneEmptyDirs"),
        attach_dir: folder("attachDir"),
        attach_confirm: bool_of("attachConfirm"),
    };
    set_storage(db_file_of(ctx.db_path), &patch).map_err(|e| fail(400, message_of(&e)))?;
    settings_view(ctx)
}

/// ZotMoov's defaults around one folder: automatic move, linked files, rename from the parent,
/// tag, pdf / epub / docx / djvu.
fn storage_preset(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let dir = str_field(b.get("dir"), "dir")?;
    apply_zotmoov_preset(db_file_of(ctx.db_path), &dir).map_err(|e| fail(400, message_of(&e)))?;
    settings_view(ctx)
}

fn storage_move(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let f = db_file_of(ctx.db_path);
    let plan = plan_move(ctx.db, f, None, None).map_err(|e| fail(400, message_of(&e)))?;
    if !is_true(b.get("confirm")) {
        return Ok(plan_summary(&plan));
    }
    let report = run_move(ctx.db, f, None, &plan, MoveHooks::default())
        .map_err(|e| fail(409, message_of(&e)))?;
    clear_file_cache();
    report_json(&report)
}

// ---------------------------------------------------------------- organize and attach

fn organize(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let action = match b.get("action").and_then(Value::as_str) {
        Some("move") => OrganizeAction::Move,
        Some("copy") => OrganizeAction::Copy,
        Some("to-stored") => OrganizeAction::ToStored,
        _ => return Err(fail(400, "action must be move, copy or to-stored")),
    };
    let keys: Vec<String> = match b.get("keys") {
        Some(Value::Array(a)) if !a.is_empty() && a.iter().all(Value::is_string) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => return Err(fail(400, "keys must be a list of item keys")),
    };
    let org = OrganizeRequest {
        action,
        keys,
        dir: string_of(&b, "dir"),
        collection_key: string_of(&b, "collectionKey"),
    };
    let f = db_file_of(ctx.db_path);
    if is_true(b.get("preview")) {
        let plan = plan_organize(ctx.db, f, None, &org).map_err(|e| keep_status(&e, 500))?;
        return Ok(plan_summary(&plan));
    }
    let plan = plan_organize(ctx.db, f, None, &org).map_err(|e| keep_status(&e, 409))?;
    let report =
        run_move(ctx.db, f, None, &plan, MoveHooks::default()).map_err(|e| keep_status(&e, 409))?;
    clear_file_cache();
    report_json(&report)
}

fn attach_newest_route(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let parent_key = str_field(b.get("parentKey"), "parentKey")?;
    let f = db_file_of(ctx.db_path);
    if is_true(b.get("preview")) {
        let preview = preview_attach_newest(ctx.db, f, None, &parent_key)
            .map_err(|e| keep_status(&e, 500))?;
        return serde_json::to_value(preview).map_err(json_fail);
    }
    let result = attach_newest(
        ctx.db,
        f,
        None,
        &AttachNewestRequest {
            parent_key,
            name: string_of(&b, "name"),
            preview: false,
        },
    )
    .map_err(|e| keep_status(&e, 500))?;
    clear_file_cache();
    serde_json::to_value(result).map_err(json_fail)
}

// ---------------------------------------------------------------- folder dialog and reveal

/// The folder dialog is the app's. Without one registered the answer is `{ "path": null }`.
fn pick_folder(req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let start = b
        .get("start")
        .and_then(Value::as_str)
        .filter(|s| Path::new(s).exists());
    let picker = lock(&FOLDER_PICKER).clone();
    let path = picker.and_then(|p| p(start));
    Ok(json!({ "path": path }))
}

fn reveal(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Res<Value> {
    let b = body(req)?;
    let view = settings_view(ctx)?;
    let at = |pointer: &str| {
        view.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let path = match b.get("what").and_then(Value::as_str) {
        Some("library") => at("/library/dbPath"),
        Some("zotero") => at("/zotero/dataDir"),
        Some("baseDir") => at("/baseDir/effective"),
        Some("storage") => at("/storage/dir").or_else(|| at("/storage/ownDir")),
        _ => {
            return Err(fail(
                400,
                "what must be library, zotero, baseDir or storage",
            ))
        }
    };
    let Some(path) = path.filter(|p| !p.is_empty() && Path::new(p).exists()) else {
        return Err(fail(404, "that location does not exist yet"));
    };
    launch(OpenAction::Reveal, &path).map_err(|e| keep_status(&e, 500))?;
    Ok(json!({ "ok": true }))
}

// ---------------------------------------------------------------- open-url and attachment opening

const METHOD_NOT_ALLOWED: &str = "method not allowed";

fn open_url(req: &ApiRequest, method: &str) -> Res<Value> {
    if method != "POST" {
        return Err(fail(405, METHOD_NOT_ALLOWED));
    }
    let b = body(req)?;
    let url = match b.get("url") {
        Some(Value::String(s)) => safe_url(s)?,
        _ => return Err(fail(400, "url is required")),
    };
    launch(OpenAction::OpenUrl, &url).map_err(|e| keep_status(&e, 500))?;
    Ok(json!({ "ok": true }))
}

fn attachment_open(
    ctx: &RouteCtx<'_>,
    _req: &ApiRequest,
    method: &str,
    key: &str,
    reveal_only: bool,
) -> Res<Value> {
    if method != "POST" {
        return Err(fail(405, METHOD_NOT_ALLOWED));
    }
    let cfg = read_config(db_file_of(ctx.db_path));
    let attachment = get_attachment(ctx.db, &cfg, zotero_base_pref(None).as_deref(), key)
        .map_err(|e| keep_status(&e, 500))?
        .ok_or_else(|| fail(404, "attachment not found"))?;
    let path = attachment
        .path
        .filter(|p| !p.is_empty() && Path::new(p).exists())
        .ok_or_else(|| fail(404, "file not found on disk"))?;
    if reveal_only {
        launch(OpenAction::Reveal, &path).map_err(|e| keep_status(&e, 500))?;
    } else {
        // Explorer/OS would run an executable or script: never trust a caller-supplied confirm
        // flag. Always ask the user inside the Zinc app before opening a program.
        if opens_as_program(&path, None) {
            let label = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(key);
            match ctx
                .ui_selection
                .request_program_open_confirmation(key, label, &path)
            {
                ProgramOpenDecision::Approved => {}
                ProgramOpenDecision::Denied => {
                    return Err(fail(409, "opening this program was cancelled in Zinc"));
                }
                ProgramOpenDecision::TimedOut => {
                    return Err(fail(
                        409,
                        "this file type can run code; confirmation in Zinc timed out so it was not opened",
                    ));
                }
                ProgramOpenDecision::CoolingDown => {
                    return Err(fail(
                        409,
                        "this file type can run code; Zinc asked a short while ago and it was not allowed. Open it from Zinc instead",
                    ));
                }
                ProgramOpenDecision::NoUiAttached => {
                    return Err(fail(
                        409,
                        "this file type can run code; it was not opened. Reveal it in the folder instead, or open it from Zinc to confirm",
                    ));
                }
            }
        }
        launch(OpenAction::OpenFile, &path).map_err(|e| keep_status(&e, 500))?;
    }
    Ok(json!({ "ok": true }))
}

// ---------------------------------------------------------------- safe URLs

/// Only http(s) URLs and `doi:` identifiers may reach the operating system (`safeUrl` in
/// `core/src/api.ts`). Answers the normalised URL.
fn safe_url(input: &str) -> Res<String> {
    let invalid = || fail(400, "invalid url");
    let mut s = js_trim(input).to_owned();
    if s.is_empty()
        || s.encode_utf16().count() > 4096
        || s.chars()
            .any(|c| c <= '\u{1f}' || c == '\u{7f}' || is_js_whitespace(c))
    {
        return Err(invalid());
    }
    if s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("doi:")) {
        s = format!("https://doi.org/{}", doi_in_path(&s[4..]));
    }
    match parse_web_url(&s) {
        WebUrl::Http(href) => Ok(href),
        WebUrl::OtherScheme => Err(fail(400, "only http and https URLs can be opened")),
        WebUrl::Invalid => Err(invalid()),
    }
}

enum WebUrl {
    Http(String),
    OtherScheme,
    Invalid,
}

/// Parses the way `new URL(s)` does for the one thing `safe_url` needs to know: the scheme, and
/// for http(s) the normalised address (lower-case scheme and host, default port dropped, `/` for
/// an empty path, dot segments resolved, non-ASCII and unsafe characters percent-encoded).
fn parse_web_url(s: &str) -> WebUrl {
    let Some(colon) = s.find(':') else {
        return WebUrl::Invalid;
    };
    let scheme = &s[..colon];
    let scheme_ok = scheme
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !scheme_ok {
        return WebUrl::Invalid;
    }
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return WebUrl::OtherScheme;
    }
    let default_port: u32 = if scheme == "http" { 80 } else { 443 };

    // special schemes ignore any number of slashes before the host
    let rest = s[colon + 1..].trim_start_matches(['/', '\\']);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (&authority[..i], &authority[i + 1..]),
        None => ("", authority),
    };
    let Some((host, port)) = split_host_port(hostport) else {
        return WebUrl::Invalid;
    };

    let mut href = format!("{scheme}://");
    if !userinfo.is_empty() {
        href.push_str(userinfo);
        href.push('@');
    }
    href.push_str(&host);
    if let Some(p) = port {
        if p != default_port {
            href.push(':');
            href.push_str(&p.to_string());
        }
    }

    let (before_fragment, fragment) = match tail.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (tail, None),
    };
    let (path, query) = match before_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_fragment, None),
    };
    let path = path.replace('\\', "/");
    let path = if path.is_empty() {
        "/".to_owned()
    } else {
        normalise_path(&percent_encode(&path, "\"<>`{}"))
    };
    href.push_str(&path);
    if let Some(q) = query {
        href.push('?');
        href.push_str(&percent_encode(q, "\"<>'"));
    }
    if let Some(f) = fragment {
        href.push('#');
        href.push_str(&percent_encode(f, "\"<>`"));
    }
    WebUrl::Http(href)
}

/// Host (lower-cased) and port of an authority without credentials; `None` when either is invalid.
fn split_host_port(hostport: &str) -> Option<(String, Option<u32>)> {
    let (host, port) = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let inner = &hostport[1..close];
        let ipv6 = !inner.is_empty()
            && inner.contains(':')
            && inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
        if !ipv6 {
            return None;
        }
        let after = &hostport[close + 1..];
        let port = if after.is_empty() {
            ""
        } else {
            after.strip_prefix(':')?
        };
        (hostport[..=close].to_ascii_lowercase(), port)
    } else {
        let (host, port) = match hostport.rfind(':') {
            Some(i) => (&hostport[..i], &hostport[i + 1..]),
            None => (hostport, ""),
        };
        let forbidden = |c: char| c <= '\u{1f}' || c == '\u{7f}' || " #/:<>?@[\\]^|".contains(c);
        if host.is_empty() || host.chars().any(forbidden) {
            return None;
        }
        (host.to_ascii_lowercase(), port)
    };
    if port.is_empty() {
        return Some((host, None));
    }
    if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = port.parse().ok()?;
    if n > 65535 {
        return None;
    }
    Some((host, Some(n)))
}

/// Percent-encodes every non-ASCII character and every ASCII character listed in `extra`.
fn percent_encode(s: &str, extra: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii() && !extra.contains(ch) {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Resolves `.` and `..` segments of a path that starts with `/`.
fn normalise_path(path: &str) -> String {
    let segments: Vec<&str> = path[1..].split('/').collect();
    let last = segments.len() - 1;
    let mut out: Vec<&str> = Vec::new();
    for (i, seg) in segments.iter().enumerate() {
        let low = seg.to_ascii_lowercase();
        let single = low == "." || low == "%2e";
        let double = matches!(low.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if double {
            out.pop();
        }
        if single || double {
            if i == last {
                out.push("");
            }
        } else {
            out.push(seg);
        }
    }
    format!("/{}", out.join("/"))
}

#[cfg(test)]
mod tests {
    use zn_engine_ctl::{PendingPrompt, PromptAnswer};

    use super::*;
    use crate::api_routes::test_support::{Reply, TestServer};
    use zn_base::traits::{SqlBackend, SqlValue};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn error_of(r: &Reply) -> String {
        r.json()["error"].as_str().unwrap_or("").to_owned()
    }

    fn was_opened(action: OpenAction, target: &str) -> bool {
        lock(&OPENED)
            .iter()
            .any(|(a, t)| *a == action && t == target)
    }

    fn put(srv: &TestServer, path: &str, body: &Value) -> Reply {
        srv.call("PUT", path, Some(body))
    }

    /// True when `path` sits directly in the folder of the test library (compared by folder name,
    /// which is unique per test server).
    fn in_library_folder(srv: &TestServer, path: &str) -> bool {
        Path::new(path)
            .parent()
            .and_then(|p| p.file_name())
            == srv.dir.file_name()
    }

    fn library_file(srv: &TestServer) -> String {
        srv.dir
            .join("library.sqlite")
            .to_string_lossy()
            .into_owned()
    }

    /// A linked-file attachment item; with `file` its stored path points at that file (the API
    /// creates attachment rows without a path, so the row is updated through a second connection).
    fn make_attachment(srv: &TestServer, file: Option<&Path>, title: &str) -> String {
        let r = srv.post(
            "/api/items",
            &json!({ "data": { "itemType": "attachment", "linkMode": "linked_file",
                "contentType": "application/octet-stream", "title": title } }),
        );
        assert_eq!(r.status, 201, "{}", r.text());
        let key = r.json()["data"]["key"].as_str().expect("key").to_owned();
        if let Some(file) = file {
            let db = RusqliteBackend::open_existing(&library_file(srv)).expect("open library");
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[
                    SqlValue::Text(file.to_string_lossy().into_owned()),
                    SqlValue::Text(key.clone()),
                ],
            )
            .expect("set attachment path");
        }
        key
    }

    #[test]
    fn settings_view_reports_the_library_folder_and_the_old_keys() {
        let srv = TestServer::start("files-settings");
        let r = srv.get("/api/files/settings");
        assert_eq!(r.status, 200, "{}", r.text());
        let v = r.json();
        for k in ["library", "zotero", "baseDir", "storage"] {
            assert!(v[k].is_object(), "{k} missing in {v}");
        }

        let db_path = v["library"]["dbPath"].as_str().expect("dbPath");
        assert_eq!(Path::new(db_path).file_name().and_then(|n| n.to_str()), Some("library.sqlite"));
        assert!(in_library_folder(&srv, db_path), "{db_path}");
        let config_path = v["library"]["configPath"].as_str().expect("configPath");
        assert_eq!(
            Path::new(config_path).file_name().and_then(|n| n.to_str()),
            Some("zotero-next.config.json")
        );
        assert!(in_library_folder(&srv, config_path), "{config_path}");
        assert!(v["library"]["sizeBytes"].is_number());

        assert!(matches!(
            v["zotero"]["source"].as_str(),
            Some("environment" | "settings" | "zotero")
        ));
        assert!(v["zotero"]["dataDir"].is_string());
        assert!(v["zotero"]["configured"].is_null());

        assert!(matches!(
            v["baseDir"]["mode"].as_str(),
            Some("zotero" | "custom" | "none")
        ));
        for k in ["configured", "zotero", "effective"] {
            assert!(v["baseDir"].get(k).is_some(), "baseDir.{k} missing");
        }
        assert_eq!(
            v["baseDir"]["stored"],
            json!({ "absolute": 0, "relative": 0 })
        );

        let storage = &v["storage"];
        assert!(storage["dir"].is_null());
        let own = storage["ownDir"].as_str().expect("ownDir");
        assert!(in_library_folder(&srv, own), "{own}");
        assert_eq!(
            Path::new(own).file_name().and_then(|n| n.to_str()),
            Some("storage")
        );
        assert_eq!(storage["linked"], json!(true));
        assert_eq!(storage["auto"], json!(true));
        assert_eq!(storage["behavior"], json!("move"));
        assert_eq!(storage["allowedExt"], json!([]));
        assert_eq!(storage["tag"], json!("zotmoov"));
        assert!(storage["patternHelp"].is_string());
        assert!(storage["suggestions"].is_array());
    }

    #[test]
    fn storage_put_is_read_back_and_bad_values_are_client_errors() {
        let srv = TestServer::start("files-storage");
        let out = srv.dir.join("media");
        let put_reply = put(
            &srv,
            "/api/files/storage",
            &json!({ "dir": out.to_string_lossy(), "behavior": "copy", "linked": false,
                "allowedExt": [".PDF", "*.epub"], "addTag": true, "tag": " mine ",
                "attachDir": null, "bogus": 1 }),
        );
        assert_eq!(put_reply.status, 200, "{}", put_reply.text());
        let got = srv.get("/api/files/settings").json();
        assert_eq!(put_reply.json()["storage"], got["storage"]);
        let s = &got["storage"];
        let dir = s["dir"].as_str().expect("dir");
        assert_eq!(
            Path::new(dir).file_name().and_then(|n| n.to_str()),
            Some("media")
        );
        assert_eq!(s["behavior"], json!("copy"));
        assert_eq!(s["linked"], json!(false));
        assert_eq!(s["allowedExt"], json!(["pdf", "epub"]));
        assert_eq!(s["addTag"], json!(true));
        assert_eq!(s["tag"], json!("mine"));
        assert!(s["attachDir"].is_null());
        // the settings live in the config file next to the library
        assert!(srv.dir.join("zotero-next.config.json").is_file());

        // null clears the folder again
        let cleared = put(&srv, "/api/files/storage", &json!({ "dir": null }));
        assert_eq!(cleared.json()["storage"]["dir"], Value::Null);
        // a value of the wrong kind is ignored, not an error
        let ignored = put(
            &srv,
            "/api/files/storage",
            &json!({ "behavior": "sideways" }),
        );
        assert_eq!(ignored.status, 200);
        assert_eq!(ignored.json()["storage"]["behavior"], json!("copy"));

        let blank_tag = put(&srv, "/api/files/storage", &json!({ "tag": "  " }));
        assert_eq!(blank_tag.status, 400);
        assert_eq!(error_of(&blank_tag), "the tag cannot be empty");
        let a_file = srv.dir.join("not-a-folder.txt");
        std::fs::write(&a_file, b"x").unwrap();
        let file_dir = put(
            &srv,
            "/api/files/storage",
            &json!({ "dir": a_file.to_string_lossy() }),
        );
        assert_eq!(file_dir.status, 400);
        assert_eq!(error_of(&file_dir), "that path is a file, not a folder");

        let broken = srv.call_raw("PUT", "/api/files/storage", Some(b"{".to_vec()), &[]);
        assert_eq!(broken.status, 400);
        assert_eq!(error_of(&broken), "invalid JSON body");
    }

    #[test]
    fn zotero_validate_of_an_empty_folder_and_choosing_a_folder_without_a_database() {
        let srv = TestServer::start("files-zotero");
        let empty = srv.dir.join("empty-zotero");
        std::fs::create_dir_all(&empty).unwrap();

        let r = srv.post(
            "/api/files/zotero/validate",
            &json!({ "dir": empty.to_string_lossy() }),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let v = r.json();
        let dir = v["dir"].as_str().expect("dir");
        assert_eq!(Path::new(dir).file_name(), Path::new(&empty).file_name());
        assert_eq!(v["exists"], json!(true));
        assert_eq!(v["hasDatabase"], json!(false));
        assert!(v["databasePath"]
            .as_str()
            .unwrap()
            .ends_with("zotero.sqlite"));
        assert_eq!(v["hasStorageFolder"], json!(false));
        assert_eq!(v["readable"], json!(false));
        for k in [
            "sizeBytes",
            "itemCount",
            "collectionCount",
            "attachmentCount",
            "lastModified",
        ] {
            assert!(v[k].is_null(), "{k} should be null: {v}");
        }
        assert!(v.get("error").is_none());

        let missing = srv.post("/api/files/zotero/validate", &json!({}));
        assert_eq!(missing.status, 400);
        assert_eq!(error_of(&missing), "dir is required");

        let no_db = put(
            &srv,
            "/api/files/zotero",
            &json!({ "dir": empty.to_string_lossy() }),
        );
        assert_eq!(no_db.status, 400);
        assert!(
            error_of(&no_db).starts_with("no zotero.sqlite in "),
            "{}",
            no_db.text()
        );
        let not_text = put(&srv, "/api/files/zotero", &json!({ "dir": 5 }));
        assert_eq!(not_text.status, 400);
        assert_eq!(error_of(&not_text), "dir is required");

        // null resets to automatic and answers the settings view
        let auto = put(&srv, "/api/files/zotero", &json!({ "dir": null }));
        assert_eq!(auto.status, 200, "{}", auto.text());
        assert!(auto.json()["zotero"]["configured"].is_null());
    }

    #[test]
    fn base_dir_modes_and_convert_preview_shape() {
        let srv = TestServer::start("files-basedir");
        let none = put(&srv, "/api/files/base-dir", &json!({ "mode": "none" }));
        assert_eq!(none.status, 200, "{}", none.text());
        assert_eq!(none.json()["baseDir"]["mode"], json!("none"));
        assert!(none.json()["baseDir"]["effective"].is_null());

        for direction in ["relative", "absolute"] {
            let preview = srv.post(
                "/api/files/base-dir/convert",
                &json!({ "direction": direction }),
            );
            assert_eq!(preview.status, 200, "{}", preview.text());
            assert_eq!(
                preview.json(),
                json!({ "direction": direction, "base": null, "count": 0, "outside": 0, "sample": [] })
            );
        }
        let bad = srv.post(
            "/api/files/base-dir/convert",
            &json!({ "direction": "sideways" }),
        );
        assert_eq!(bad.status, 400);
        assert_eq!(error_of(&bad), "direction must be relative or absolute");

        let bad_mode = put(&srv, "/api/files/base-dir", &json!({ "mode": "both" }));
        assert_eq!(bad_mode.status, 400);
        assert_eq!(error_of(&bad_mode), "mode must be zotero, custom or none");
        let missing_path = put(&srv, "/api/files/base-dir", &json!({ "mode": "custom" }));
        assert_eq!(missing_path.status, 400);
        assert_eq!(error_of(&missing_path), "path is required");
        let not_a_folder = srv.dir.join("nope");
        let not_folder = put(
            &srv,
            "/api/files/base-dir",
            &json!({ "mode": "custom", "path": not_a_folder.to_string_lossy() }),
        );
        assert_eq!(not_folder.status, 400);
        assert_eq!(
            error_of(&not_folder),
            format!("{} is not a folder", not_a_folder.to_string_lossy())
        );

        let custom = put(
            &srv,
            "/api/files/base-dir",
            &json!({ "mode": "custom", "path": srv.dir.to_string_lossy() }),
        );
        assert_eq!(custom.status, 200, "{}", custom.text());
        assert_eq!(custom.json()["baseDir"]["mode"], json!("custom"));
        assert!(custom.json()["baseDir"]["configured"].is_string());
        assert_eq!(
            custom.json()["baseDir"]["configured"],
            custom.json()["baseDir"]["effective"]
        );

        // confirming a conversion of nothing converts nothing and answers the settings view too
        let done = srv.post(
            "/api/files/base-dir/convert",
            &json!({ "direction": "relative", "confirm": true }),
        );
        assert_eq!(done.status, 200, "{}", done.text());
        let done = done.json();
        assert_eq!(done["converted"], json!(0));
        assert!(done["library"].is_object() && done["baseDir"].is_object());

        let zotero = put(&srv, "/api/files/base-dir", &json!({ "mode": "zotero" }));
        assert_eq!(zotero.json()["baseDir"]["mode"], json!("zotero"));
    }

    #[test]
    fn base_dir_conversion_round_trip_and_the_guard_against_losing_paths() {
        let srv = TestServer::start("files-convert");
        let base = srv.dir.join("papers-root");
        std::fs::create_dir_all(base.join("sub")).unwrap();
        let file = base.join("sub").join("a.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        let key = make_attachment(&srv, Some(&file), "a.pdf");

        let set = put(
            &srv,
            "/api/files/base-dir",
            &json!({ "mode": "custom", "path": base.to_string_lossy() }),
        );
        assert_eq!(set.status, 200, "{}", set.text());
        assert_eq!(
            set.json()["baseDir"]["stored"],
            json!({ "absolute": 1, "relative": 0 })
        );

        let preview = srv.post(
            "/api/files/base-dir/convert",
            &json!({ "direction": "relative" }),
        );
        assert_eq!(preview.status, 200, "{}", preview.text());
        let p = preview.json();
        assert_eq!(p["count"], json!(1));
        assert_eq!(p["outside"], json!(0));
        assert_eq!(p["sample"][0]["key"], json!(key));
        assert_eq!(p["sample"][0]["to"], json!("attachments:sub/a.pdf"));

        let done = srv.post(
            "/api/files/base-dir/convert",
            &json!({ "direction": "relative", "confirm": true }),
        );
        assert_eq!(done.status, 200, "{}", done.text());
        assert_eq!(done.json()["converted"], json!(1));
        assert_eq!(
            done.json()["baseDir"]["stored"],
            json!({ "absolute": 0, "relative": 1 })
        );

        // dropping the base directory now would lose those paths: refused, and put back
        let refused = put(&srv, "/api/files/base-dir", &json!({ "mode": "none" }));
        assert_eq!(refused.status, 409);
        assert_eq!(
            error_of(&refused),
            "1 linked files are stored relative to the base directory. Convert them to absolute paths first."
        );
        let mode = srv.get("/api/files/settings").json()["baseDir"]["mode"].clone();
        assert_eq!(mode, json!("custom"));

        let back = srv.post(
            "/api/files/base-dir/convert",
            &json!({ "direction": "absolute", "confirm": true }),
        );
        assert_eq!(back.json()["converted"], json!(1));
        let none = put(&srv, "/api/files/base-dir", &json!({ "mode": "none" }));
        assert_eq!(none.status, 200, "{}", none.text());
    }

    #[test]
    fn storage_preset_and_move_preview() {
        let srv = TestServer::start("files-preset");
        // no folder chosen yet
        let early = srv.post("/api/files/storage/move", &json!({}));
        assert_eq!(early.status, 400);
        assert_eq!(
            error_of(&early),
            "choose an attachment storage folder first"
        );
        let no_dir = srv.post("/api/files/storage/preset", &json!({}));
        assert_eq!(no_dir.status, 400);
        assert_eq!(error_of(&no_dir), "dir is required");

        let out = srv.dir.join("zotmoov-out");
        let preset = srv.post(
            "/api/files/storage/preset",
            &json!({ "dir": out.to_string_lossy() }),
        );
        assert_eq!(preset.status, 200, "{}", preset.text());
        let s = preset.json()["storage"].clone();
        assert_eq!(s["auto"], json!(true));
        assert_eq!(s["linked"], json!(true));
        assert_eq!(s["behavior"], json!("move"));
        assert_eq!(s["rename"], json!(true));
        assert_eq!(s["addTag"], json!(true));
        assert_eq!(s["tag"], json!("zotmoov"));
        assert_eq!(s["allowedExt"], json!(["pdf", "epub", "docx", "djvu"]));

        let preview = srv.post("/api/files/storage/move", &json!({}));
        assert_eq!(preview.status, 200, "{}", preview.text());
        let p = preview.json();
        assert_eq!(p["count"], json!(0));
        assert_eq!(p["totalBytes"], json!(0));
        assert_eq!(p["onlineOnly"], json!(0));
        assert_eq!(p["sample"], json!([]));
        assert_eq!(p["skippedByReason"], json!([]));
        assert_eq!(p["skippedSample"], json!([]));
        let dir = p["target"]["dir"].as_str().expect("target.dir");
        assert_eq!(
            Path::new(dir).file_name().and_then(|n| n.to_str()),
            Some("zotmoov-out")
        );
        assert_eq!(p["target"]["linked"], json!(true));
        assert!(p["target"]["subfolder"].is_string());
    }

    #[test]
    fn organize_errors_and_a_real_preview() {
        let srv = TestServer::start("files-organize");
        let unknown = srv.post(
            "/api/files/organize",
            &json!({ "action": "move", "keys": ["NOPE0000"], "preview": true }),
        );
        assert_eq!(unknown.status, 400, "{}", unknown.text());
        assert_eq!(
            error_of(&unknown),
            "none of the selected items has an attachment"
        );
        let unknown_run = srv.post(
            "/api/files/organize",
            &json!({ "action": "copy", "keys": ["NOPE0000"] }),
        );
        assert_eq!(unknown_run.status, 400, "{}", unknown_run.text());

        let bad_action = srv.post(
            "/api/files/organize",
            &json!({ "action": "x", "keys": ["A"] }),
        );
        assert_eq!(bad_action.status, 400);
        assert_eq!(
            error_of(&bad_action),
            "action must be move, copy or to-stored"
        );
        for keys in [json!([]), json!("A"), json!([1])] {
            let r = srv.post(
                "/api/files/organize",
                &json!({ "action": "move", "keys": keys }),
            );
            assert_eq!(r.status, 400);
            assert_eq!(error_of(&r), "keys must be a list of item keys");
        }
        assert_eq!(srv.get("/api/files/organize").status, 404);

        // one linked file, moved into a chosen folder (preview only: nothing is touched)
        let inbox = srv.dir.join("inbox");
        let out = srv.dir.join("out");
        std::fs::create_dir_all(&inbox).unwrap();
        let file = inbox.join("paper.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        let key = make_attachment(&srv, Some(&file), "paper.pdf");
        let set = put(
            &srv,
            "/api/files/storage",
            &json!({ "dir": out.to_string_lossy(), "rename": false, "linked": true }),
        );
        assert_eq!(set.status, 200, "{}", set.text());

        let preview = srv.post(
            "/api/files/organize",
            &json!({ "action": "move", "keys": [key], "preview": true }),
        );
        assert_eq!(preview.status, 200, "{}", preview.text());
        let p = preview.json();
        assert_eq!(p["count"], json!(1), "{p}");
        assert_eq!(p["totalBytes"], json!(8));
        assert_eq!(p["sample"][0]["key"], json!(key));
        assert_eq!(p["skippedByReason"], json!([]));
        let dir = p["target"]["dir"].as_str().expect("target.dir");
        assert_eq!(
            Path::new(dir).file_name().and_then(|n| n.to_str()),
            Some("out")
        );
        assert!(file.is_file(), "a preview must not move the file");
    }

    #[test]
    fn attach_newest_needs_a_folder_and_previews_the_newest_file() {
        let srv = TestServer::start("files-attach");
        let missing = srv.post("/api/files/attach-newest", &json!({}));
        assert_eq!(missing.status, 400);
        assert_eq!(error_of(&missing), "parentKey is required");
        let no_folder = srv.post(
            "/api/files/attach-newest",
            &json!({ "parentKey": "ABCD2345", "preview": true }),
        );
        assert_eq!(no_folder.status, 400);
        assert_eq!(
            error_of(&no_folder),
            "choose the folder to attach files from first (Settings > Files and folders)"
        );

        let inbox = srv.dir.join("downloads");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("new.pdf"), b"%PDF-1.4 test").unwrap();
        let set = put(
            &srv,
            "/api/files/storage",
            &json!({ "attachDir": inbox.to_string_lossy() }),
        );
        assert_eq!(set.status, 200, "{}", set.text());

        let unknown_parent = srv.post(
            "/api/files/attach-newest",
            &json!({ "parentKey": "ABCD2345", "preview": true }),
        );
        assert_eq!(unknown_parent.status, 404, "{}", unknown_parent.text());
        assert_eq!(error_of(&unknown_parent), "item not found");

        let book = srv
            .post(
                "/api/items",
                &json!({ "data": { "itemType": "book", "title": "A Book" } }),
            )
            .json();
        let parent = book["data"]["key"].as_str().expect("key").to_owned();
        let preview = srv.post(
            "/api/files/attach-newest",
            &json!({ "parentKey": parent, "preview": true }),
        );
        assert_eq!(preview.status, 200, "{}", preview.text());
        let p = preview.json();
        let source = p["source"].as_str().expect("source");
        assert_eq!(
            Path::new(source).file_name().and_then(|n| n.to_str()),
            Some("new.pdf")
        );
        assert_eq!(p["size"], json!(13));
        assert!(p["modified"].is_string());
        assert!(p["proposedName"].is_string());
        assert!(p["dir"].is_string());
    }

    #[test]
    fn pick_folder_answers_null_until_the_app_registers_a_dialog() {
        let srv = TestServer::start("files-pick");
        let r = srv.post("/api/files/pick-folder", &json!({}));
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.json(), json!({ "path": null }));

        set_folder_picker(Some(Box::new(|start: Option<&str>| {
            Some(format!("picked:{}", start.unwrap_or("-")))
        })));
        let no_start = srv.post("/api/files/pick-folder", &json!({}));
        assert_eq!(no_start.json(), json!({ "path": "picked:-" }));
        // a start folder that does not exist is not handed to the dialog
        let missing = srv.dir.join("not-there");
        let ignored = srv.post(
            "/api/files/pick-folder",
            &json!({ "start": missing.to_string_lossy() }),
        );
        assert_eq!(ignored.json(), json!({ "path": "picked:-" }));
        let start = srv.dir.to_string_lossy().into_owned();
        let given = srv.post("/api/files/pick-folder", &json!({ "start": start }));
        assert_eq!(given.json(), json!({ "path": format!("picked:{start}") }));

        set_folder_picker(None);
        assert_eq!(
            srv.post("/api/files/pick-folder", &json!({})).json(),
            json!({ "path": null })
        );
    }

    #[test]
    fn reveal_checks_the_location_and_asks_the_opener() {
        let srv = TestServer::start("files-reveal");
        let bad = srv.post("/api/files/reveal", &json!({ "what": "nowhere" }));
        assert_eq!(bad.status, 400);
        assert_eq!(
            error_of(&bad),
            "what must be library, zotero, baseDir or storage"
        );

        let library = srv.post("/api/files/reveal", &json!({ "what": "library" }));
        assert_eq!(library.status, 200, "{}", library.text());
        assert_eq!(library.json(), json!({ "ok": true }));
        assert!(
            lock(&OPENED).iter().any(|(a, t)| *a == OpenAction::Reveal
                && Path::new(t).file_name().and_then(|n| n.to_str()) == Some("library.sqlite")
                && in_library_folder(&srv, t)),
            "the library file was not revealed"
        );

        let none = put(&srv, "/api/files/base-dir", &json!({ "mode": "none" }));
        assert_eq!(none.status, 200);
        let no_base = srv.post("/api/files/reveal", &json!({ "what": "baseDir" }));
        assert_eq!(no_base.status, 404);
        assert_eq!(error_of(&no_base), "that location does not exist yet");

        // the library's own storage folder does not exist until something is stored in it
        let no_storage = srv.post("/api/files/reveal", &json!({ "what": "storage" }));
        assert_eq!(no_storage.status, 404);
        let folder = srv.dir.join("chosen");
        std::fs::create_dir_all(&folder).unwrap();
        let set = put(
            &srv,
            "/api/files/storage",
            &json!({ "dir": folder.to_string_lossy() }),
        );
        assert_eq!(set.status, 200, "{}", set.text());
        let chosen_dir = set.json()["storage"]["dir"].as_str().unwrap().to_owned();
        let storage = srv.post("/api/files/reveal", &json!({ "what": "storage" }));
        assert_eq!(storage.status, 200, "{}", storage.text());
        assert!(was_opened(OpenAction::Reveal, &chosen_dir));
    }

    #[test]
    fn open_url_only_opens_web_and_doi_urls() {
        let srv = TestServer::start("files-open-url");
        for bad in [
            "file:///C:/Windows/notepad.exe",
            "javascript:alert(1)",
            "ftp://example.com/x",
        ] {
            let r = srv.post("/api/open-url", &json!({ "url": bad }));
            assert_eq!(r.status, 400, "{bad}: {}", r.text());
            assert_eq!(
                error_of(&r),
                "only http and https URLs can be opened",
                "{bad}"
            );
        }
        for bad in [
            "",
            "   ",
            "not a url",
            "nonsense",
            "https://exa mple.com/",
            "http://",
        ] {
            let r = srv.post("/api/open-url", &json!({ "url": bad }));
            assert_eq!(r.status, 400, "{bad:?}: {}", r.text());
            assert_eq!(error_of(&r), "invalid url", "{bad:?}");
        }
        let missing = srv.post("/api/open-url", &json!({}));
        assert_eq!(missing.status, 400);
        assert_eq!(error_of(&missing), "url is required");
        let not_text = srv.post("/api/open-url", &json!({ "url": 5 }));
        assert_eq!(error_of(&not_text), "url is required");
        let get = srv.get("/api/open-url");
        assert_eq!(get.status, 405);
        assert_eq!(error_of(&get), "method not allowed");

        let ok = srv.post(
            "/api/open-url",
            &json!({ "url": " HTTPS://Example.com/Path?q=1 " }),
        );
        assert_eq!(ok.status, 200, "{}", ok.text());
        assert_eq!(ok.json(), json!({ "ok": true }));
        assert!(was_opened(
            OpenAction::OpenUrl,
            "https://example.com/Path?q=1"
        ));
        let doi = srv.post("/api/open-url", &json!({ "url": "doi:10.1000/182" }));
        assert_eq!(doi.status, 200, "{}", doi.text());
        assert!(was_opened(
            OpenAction::OpenUrl,
            "https://doi.org/10.1000/182"
        ));
    }

    #[test]
    fn attachment_reveal_and_open_external_guard_programs() {
        let srv = TestServer::start("files-open-attachment");
        let exe = srv.dir.join("tool.exe");
        let pdf = srv.dir.join("paper.pdf");
        std::fs::write(&exe, b"MZ").unwrap();
        std::fs::write(&pdf, b"%PDF-1.4").unwrap();
        let exe_key = make_attachment(&srv, Some(&exe), "tool.exe");
        let pdf_key = make_attachment(&srv, Some(&pdf), "paper.pdf");
        let exe_path = exe.to_string_lossy().into_owned();
        let pdf_path = pdf.to_string_lossy().into_owned();

        // a program is never opened without in-app confirmation, even with caller-supplied confirm flags
        let refused = srv.call(
            "POST",
            &format!("/api/attachments/{exe_key}/open-external"),
            None,
        );
        assert_eq!(refused.status, 409, "{}", refused.text());
        assert_eq!(
            error_of(&refused),
            "this file type can run code; it was not opened. Reveal it in the folder instead, or open it from Zinc to confirm"
        );
        let refused_query = srv.call(
            "POST",
            &format!("/api/attachments/{exe_key}/open-external?confirm=1"),
            None,
        );
        assert_eq!(refused_query.status, 409, "{}", refused_query.text());
        let refused_body = srv.post(
            &format!("/api/attachments/{exe_key}/open-external"),
            &json!({ "confirm": true }),
        );
        assert_eq!(refused_body.status, 409, "{}", refused_body.text());
        assert!(!was_opened(OpenAction::OpenFile, &exe_path));

        // When the Zinc app UI is polling and declines the confirmation prompt, the program is not opened.
        let ui = Arc::clone(srv.server.ui_selection());
        assert!(ui.poll_pending_prompt().is_none());
        let ui_deny = Arc::clone(&ui);
        let deny_worker = std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(PendingPrompt::ProgramOpen(pending)) = ui_deny.poll_pending_prompt() {
                    assert_eq!(pending.title, "tool.exe");
                    assert!(ui_deny.answer_pending_prompt(&pending.id, PromptAnswer::Refuse));
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("timed out waiting for pending program-open confirmation (deny)");
        });
        let denied = srv.call(
            "POST",
            &format!("/api/attachments/{exe_key}/open-external"),
            None,
        );
        deny_worker.join().unwrap();
        assert_eq!(denied.status, 409, "{}", denied.text());
        assert_eq!(error_of(&denied), "opening this program was cancelled in Zinc");
        assert!(!was_opened(OpenAction::OpenFile, &exe_path));

        // When the Zinc app UI approves the confirmation prompt, the program opens.
        let ui_allow = Arc::clone(&ui);
        let allow_worker = std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(PendingPrompt::ProgramOpen(pending)) = ui_allow.poll_pending_prompt() {
                    assert_eq!(pending.title, "tool.exe");
                    assert!(ui_allow.answer_pending_prompt(&pending.id, PromptAnswer::Allow));
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("timed out waiting for pending program-open confirmation (allow)");
        });
        let approved = srv.call(
            "POST",
            &format!("/api/attachments/{exe_key}/open-external"),
            None,
        );
        allow_worker.join().unwrap();
        assert_eq!(approved.status, 200, "{}", approved.text());
        assert_eq!(approved.json(), json!({ "ok": true }));
        assert!(was_opened(OpenAction::OpenFile, &exe_path));

        // revealing shows the file in its folder and never needs a confirm
        let reveal_exe = srv.call("POST", &format!("/api/attachments/{exe_key}/reveal"), None);
        assert_eq!(reveal_exe.status, 200, "{}", reveal_exe.text());
        assert!(was_opened(OpenAction::Reveal, &exe_path));

        // an ordinary document opens straight away
        let open_pdf = srv.call(
            "POST",
            &format!("/api/attachments/{pdf_key}/open-external"),
            None,
        );
        assert_eq!(open_pdf.status, 200, "{}", open_pdf.text());
        assert!(was_opened(OpenAction::OpenFile, &pdf_path));

        // unknown attachment, an attachment without a file, wrong method
        let unknown = srv.call("POST", "/api/attachments/NOPE0000/reveal", None);
        assert_eq!(unknown.status, 404);
        assert_eq!(error_of(&unknown), "attachment not found");
        let no_file_key = make_attachment(&srv, None, "no file");
        let no_file = srv.call(
            "POST",
            &format!("/api/attachments/{no_file_key}/reveal"),
            None,
        );
        assert_eq!(no_file.status, 404);
        assert_eq!(error_of(&no_file), "file not found on disk");
        let wrong_method = srv.get(&format!("/api/attachments/{pdf_key}/open-external"));
        assert_eq!(wrong_method.status, 405);
        assert_eq!(error_of(&wrong_method), "method not allowed");
    }

    #[test]
    fn unknown_files_routes_are_not_found() {
        let srv = TestServer::start("files-unknown");
        let r = srv.get("/api/files/nowhere");
        assert_eq!(r.status, 404);
        assert_eq!(error_of(&r), "not found");
        // one trailing slash is ignored, as before
        assert_eq!(srv.get("/api/files/settings/").status, 200);
        assert_eq!(srv.call("DELETE", "/api/files/settings", None).status, 404);
    }

    fn url_of(input: &str) -> Result<String, (u16, String)> {
        safe_url(input).map_err(|e| (e.status, e.message))
    }

    #[test]
    fn safe_url_normalises_like_the_url_parser() {
        let ok = |input: &str, expected: &str| {
            assert_eq!(url_of(input), Ok(expected.to_owned()), "{input}")
        };
        ok("https://example.com", "https://example.com/");
        ok(
            "HTTP://User@EXAMPLE.com:80/a/../b?x=1#f",
            "http://User@example.com/b?x=1#f",
        );
        ok("http:example.com", "http://example.com/");
        ok("https:\\\\example.com\\a\\b", "https://example.com/a/b");
        ok("https://example.com:8443", "https://example.com:8443/");
        ok("https://example.com:443/x", "https://example.com/x");
        ok("https://[::1]:3000/x", "https://[::1]:3000/x");
        ok("https://example.com/é", "https://example.com/%C3%A9");
        ok("https://example.com?a=1", "https://example.com/?a=1");
        ok("https://example.com/a/b/..", "https://example.com/a/");
        ok("https://example.com/a/./b/", "https://example.com/a/b/");
        ok("https://example.com/%2E%2e/x", "https://example.com/x");
        ok("DOI:10.1000/a?b#c", "https://doi.org/10.1000/a%3Fb%23c");

        let other = (400, "only http and https URLs can be opened".to_owned());
        for s in [
            "file:///x",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "C:\\Windows\\x.exe",
            "foo:bar",
        ] {
            assert_eq!(url_of(s), Err(other.clone()), "{s}");
        }
        let invalid = (400, "invalid url".to_owned());
        for s in [
            "",
            "example.com",
            "//example.com",
            "/path",
            "http://:80/",
            "http://example.com:99999",
            "http://example.com:80a",
            "http://a b",
            "http://[::1",
            "http://[zz]/",
            "http://exa<mple.com",
            "http://@/",
            "1http://x",
        ] {
            assert_eq!(url_of(s), Err(invalid.clone()), "{s:?}");
        }
        assert_eq!(
            url_of(&format!("https://example.com/{}", "a".repeat(4100))),
            Err(invalid)
        );
    }

    #[test]
    fn plan_summary_groups_skipped_files_by_reason_in_first_seen_order() {
        use zn_db::files::storage::{MoveSkip, MoveTarget};
        let skip = |key: &str, reason: &str| MoveSkip {
            key: key.to_owned(),
            path: format!("/x/{key}"),
            reason: reason.to_owned(),
            online_only: None,
            locked: None,
        };
        let mut skipped = vec![
            skip("A", "missing"),
            skip("B", "same place"),
            skip("C", "missing"),
        ];
        for i in 0..20 {
            skipped.push(skip(&format!("K{i}"), "same place"));
        }
        let plan = MovePlan {
            target: MoveTarget {
                dir: "/out".into(),
                subfolder: String::new(),
                linked: true,
            },
            items: Vec::new(),
            count: 0,
            total_bytes: 0,
            skipped,
            online_only: 0,
            sample: Vec::new(),
        };
        let v = plan_summary(&plan);
        assert_eq!(
            v["skippedByReason"],
            json!([{ "reason": "missing", "count": 2 }, { "reason": "same place", "count": 21 }])
        );
        assert_eq!(v["skippedSample"].as_array().unwrap().len(), 15);
        assert_eq!(
            v["skippedSample"][0],
            json!({ "key": "A", "path": "/x/A", "reason": "missing" })
        );
        assert_eq!(
            v["target"],
            json!({ "dir": "/out", "subfolder": "", "linked": true })
        );
    }
}
