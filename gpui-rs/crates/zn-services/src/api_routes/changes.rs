//! `core/src/changes/api.ts`: the change log and the atomic batch.
//!
//! - `GET  /api/changes?since=N&limit=&library=&wait=ms` -> `{head, cursor, reset, changes[]}`
//! - `GET  /api/changes/head` -> `{head}`
//! - `GET  /api/changes/stream?since=N&library=` -> `text/event-stream`
//! - `POST /api/batch {changes: [{tag, val}], origin?, skipNotify?}` -> `{created, changed}`;
//!   a failure answers `{error, index}` with the HTTP status of the cause.
//!
//! The server answers one request at a time, so a long poll must not hold the thread for the
//! old 30 seconds (it would freeze every other caller, the Word add-in included). `wait` and
//! the event stream hold for at most [`MAX_HOLD_MS`] and then answer as if the wait had run out:
//! an empty page (the contract's own "nothing newer" answer) or a `: ping` event. A client
//! that polls again, or an `EventSource` that reconnects with its `Last-Event-ID`, loses nothing.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{header, json_response};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_db::db::libraries::resolve_library_str;
use zn_db::files::storage::{own_storage_dir, NativeFs};
use zn_ops::changes::{
    change_head, prune_change_log, read_changes_since, run_batch_with_fs, BatchChange,
    BatchOptions, ChangePage,
};

use super::{core_error, error_json, RouteCtx};

/// The longest a `wait` / stream request holds the server thread.
const MAX_HOLD_MS: u64 = 1500;
/// The old contract's cap on `wait`.
const MAX_WAIT_MS: f64 = 30_000.0;
const POLL_EVERY: Duration = Duration::from_millis(50);

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let tail = req.path.strip_prefix("/api/")?;
    let method = req.method.to_ascii_uppercase();
    let res = if tail == "batch" {
        if method != "POST" {
            return Some(error_json(405, "method not allowed"));
        }
        batch(ctx, req)
    } else {
        if method != "GET" {
            return Some(error_json(405, "method not allowed"));
        }
        match tail {
            "changes/head" => library_of(ctx, req)
                .and_then(|_| change_head(ctx.db))
                .map(|head| json_response(200, &json!({ "head": head }))),
            "changes" => changes(ctx, req),
            "changes/stream" => stream(ctx, req),
            _ => Ok(error_json(404, "not found")),
        }
    };
    Some(res.unwrap_or_else(|e| core_error(&e)))
}

/// `?library=` as a local library id; absent = every library.
fn library_of(ctx: &RouteCtx<'_>, req: &ApiRequest) -> CoreResult<Option<i64>> {
    match req.query.get("library") {
        None => Ok(None),
        Some(v) => resolve_library_str(ctx.db, Some(v.as_str())).map(Some),
    }
}

/// A non-negative query number; empty or absent = `default`.
fn num(req: &ApiRequest, key: &str, default: f64) -> CoreResult<f64> {
    match req.query.get(key).map(String::as_str) {
        None | Some("") => Ok(default),
        Some(raw) => match raw.trim().parse::<f64>() {
            Ok(n) if n.is_finite() && n >= 0.0 => Ok(n),
            _ => Err(CoreError::http(400, format!("invalid number: {raw}"))),
        },
    }
}

fn changes(ctx: &RouteCtx<'_>, req: &ApiRequest) -> CoreResult<ApiResponse> {
    let library = library_of(ctx, req)?;
    let since = num(req, "since", 0.0)? as i64;
    let limit = num(req, "limit", 1000.0)? as usize;
    let wait = num(req, "wait", 0.0)?.min(MAX_WAIT_MS) as u64;
    prune_change_log(ctx.db)?;
    let mut page = read_changes_since(ctx.db, since, Some(limit), library)?;
    page = hold_for_changes(page, wait.min(MAX_HOLD_MS), |cursor| {
        let _ = cursor;
        read_changes_since(ctx.db, since, Some(limit), library)
    })?;
    Ok(json_response(200, &page))
}

/// Re-reads the page every 50 ms while it is empty, for at most `hold_ms`.
fn hold_for_changes(
    first: ChangePage,
    hold_ms: u64,
    mut read: impl FnMut(i64) -> CoreResult<ChangePage>,
) -> CoreResult<ChangePage> {
    let mut page = first;
    let until = Instant::now() + Duration::from_millis(hold_ms);
    while hold_ms > 0 && page.changes.is_empty() && !page.reset && Instant::now() < until {
        thread::sleep(POLL_EVERY);
        page = read(page.cursor)?;
    }
    Ok(page)
}

/// A finite event stream: `: open`, then one `changes` event (or a ping) after at most
/// [`MAX_HOLD_MS`], with `retry` and `id` so an `EventSource` reconnects where it left off.
fn stream(ctx: &RouteCtx<'_>, req: &ApiRequest) -> CoreResult<ApiResponse> {
    let library = library_of(ctx, req)?;
    let cursor = match header(req, "last-event-id").and_then(|v| v.trim().parse::<i64>().ok()) {
        Some(id) if id >= 0 => id,
        _ => match req.query.get("since") {
            Some(_) => num(req, "since", 0.0)? as i64,
            None => change_head(ctx.db)?,
        },
    };
    let first = read_changes_since(ctx.db, cursor, Some(1000), library)?;
    let page = hold_for_changes(first, MAX_HOLD_MS, |_| {
        read_changes_since(ctx.db, cursor, Some(1000), library)
    })?;
    let mut body = String::from(": open\n\nretry: 250\n\n");
    if !page.changes.is_empty() || page.reset {
        body.push_str(&format!(
            "id: {}\nevent: changes\ndata: {}\n\n",
            page.cursor,
            serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_owned())
        ));
    } else {
        body.push_str(": ping\n\n");
    }
    let mut res = ApiResponse {
        status: 200,
        headers: Default::default(),
        body: body.into_bytes(),
    };
    res.headers
        .insert("content-type".to_owned(), "text/event-stream".to_owned());
    res.headers
        .insert("cache-control".to_owned(), "no-cache".to_owned());
    Ok(res)
}

fn batch(ctx: &RouteCtx<'_>, req: &ApiRequest) -> CoreResult<ApiResponse> {
    let body: Value = req
        .body
        .as_deref()
        .and_then(|b| serde_json::from_slice(b).ok())
        .ok_or_else(|| CoreError::http(400, "invalid JSON body"))?;
    let Some(raw) = body.get("changes").and_then(Value::as_array) else {
        return Err(CoreError::http(400, "changes must be an array"));
    };
    let mut changes = Vec::with_capacity(raw.len());
    for (i, c) in raw.iter().enumerate() {
        let change: BatchChange = serde_json::from_value(c.clone()).map_err(|_| {
            CoreError::http(400, format!("change {i} must be an object with a tag"))
        })?;
        changes.push(change);
    }
    let opts = BatchOptions {
        origin: body
            .get("origin")
            .and_then(Value::as_str)
            .map(str::to_owned),
        skip_notify: body.get("skipNotify").and_then(Value::as_bool) == Some(true),
        own_storage_dir: own_storage_dir(ctx.db_path),
        ..Default::default()
    };
    match run_batch_with_fs(ctx.db, Some(&NativeFs), &changes, &opts) {
        Ok(result) => Ok(json_response(200, &result)),
        Err(e) => {
            let mut out = json!({ "error": e.message });
            if let Some(index) = e.index {
                out["index"] = json!(index);
            }
            Ok(json_response(e.status, &out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_routes::test_support::TestServer;

    fn seed(srv: &TestServer, origin: &str) -> Value {
        let res = srv.post(
            "/api/batch",
            &json!({
                "origin": origin,
                "changes": [
                    { "tag": "create-collection", "val": { "key": "COLL0001", "name": "Batch" } },
                    { "tag": "create-item", "val": { "key": "ITEM0001", "data": {
                        "itemType": "journalArticle", "title": "Batch Paper",
                        "collections": ["COLL0001"] } } }
                ]
            }),
        );
        assert_eq!(res.status, 200, "{}", res.text());
        res.json()
    }

    #[test]
    fn batch_creates_atomically_and_reports_created_keys() {
        let srv = TestServer::start("batch");
        let out = seed(&srv, "plugin:test");
        assert_eq!(out["created"], json!(["COLL0001", "ITEM0001"]));
        assert_eq!(out["changed"], json!(2));
        let detail = srv.get("/api/items/ITEM0001").json();
        assert_eq!(detail["data"]["title"], json!("Batch Paper"));
        assert_eq!(detail["collections"], json!(["COLL0001"]));
    }

    #[test]
    fn batch_errors_carry_status_and_index() {
        let srv = TestServer::start("batch-err");
        seed(&srv, "plugin:test");
        // an item may only be erased from the trash: second change fails, first is rolled back
        let res = srv.post(
            "/api/batch",
            &json!({ "changes": [
                { "tag": "create-collection", "val": { "key": "COLL0002", "name": "Never" } },
                { "tag": "erase-items", "val": ["ITEM0001"] }
            ] }),
        );
        assert_eq!(res.status, 409, "{}", res.text());
        let body = res.json();
        assert_eq!(body["index"], json!(1));
        assert!(body["error"].as_str().unwrap().contains("not in the trash"));
        let cols = srv.get("/api/collections").json();
        assert!(
            cols.as_array()
                .unwrap()
                .iter()
                .all(|c| c["key"] != json!("COLL0002")),
            "the whole batch rolls back"
        );
        let bad = srv.post("/api/batch", &json!({ "changes": "nope" }));
        assert_eq!(bad.status, 400);
        assert_eq!(bad.json()["error"], json!("changes must be an array"));
        assert_eq!(srv.get("/api/batch").status, 405);
    }

    #[test]
    fn changes_pages_head_and_origin() {
        let srv = TestServer::start("changes");
        let empty = srv.get("/api/changes").json();
        assert_eq!(empty["head"], json!(0));
        assert_eq!(empty["reset"], json!(false));
        assert_eq!(empty["changes"], json!([]));

        seed(&srv, "plugin:test");
        let head = srv.get("/api/changes/head").json();
        let head_n = head["head"].as_i64().unwrap();
        assert!(head_n >= 3, "{head}");

        let page = srv.get("/api/changes?since=0").json();
        assert_eq!(page["head"], json!(head_n));
        assert_eq!(page["cursor"], json!(head_n));
        let changes = page["changes"].as_array().unwrap();
        assert!(!changes.is_empty());
        for c in changes {
            assert_eq!(c["origin"], json!("plugin:test"));
            assert_eq!(c["silent"], json!(false));
            assert!(c["seq"].is_number() && c["object"].is_string() && c["kind"].is_string());
        }
        let limited = srv.get("/api/changes?since=0&limit=1").json();
        assert_eq!(limited["changes"].as_array().unwrap().len(), 1);

        // a cursor ahead of the log asks the client to start over
        let ahead = srv
            .get(&format!("/api/changes?since={}", head_n + 10))
            .json();
        assert_eq!(ahead["reset"], json!(true));

        assert_eq!(srv.get("/api/changes?since=abc").status, 400);
        assert_eq!(srv.get("/api/changes?since=-1").status, 400);
        assert_eq!(
            srv.call("POST", "/api/changes", Some(&json!({}))).status,
            405
        );
        assert_eq!(srv.get("/api/changes/nope").status, 404);
    }

    #[test]
    fn long_poll_returns_an_empty_page_when_nothing_is_newer() {
        let srv = TestServer::start("poll");
        seed(&srv, "plugin:test");
        let head = srv.get("/api/changes/head").json()["head"]
            .as_i64()
            .unwrap();
        let started = Instant::now();
        let page = srv
            .get(&format!("/api/changes?since={head}&wait=300"))
            .json();
        assert_eq!(page["changes"], json!([]));
        assert!(started.elapsed() >= Duration::from_millis(250));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn event_stream_sends_changes_with_an_id_and_pings_when_idle() {
        let srv = TestServer::start("stream");
        seed(&srv, "plugin:test");
        let res = srv.get("/api/changes/stream?since=0");
        assert_eq!(res.status, 200);
        assert!(res
            .header("content-type")
            .unwrap_or("")
            .starts_with("text/event-stream"));
        let text = res.text();
        assert!(text.starts_with(": open\n\n"), "{text}");
        assert!(text.contains("event: changes\ndata: {"), "{text}");
        assert!(text.contains("\nid: "), "{text}");

        let head = srv.get("/api/changes/head").json()["head"]
            .as_i64()
            .unwrap();
        let last_id = head.to_string();
        let idle = srv.call_raw(
            "GET",
            "/api/changes/stream",
            None,
            &[("last-event-id", last_id.as_str())],
        );
        assert!(idle.text().contains(": ping"), "{}", idle.text());
    }
}
