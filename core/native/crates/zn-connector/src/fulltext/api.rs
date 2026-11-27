//! Find Full Text HTTP API router (`core/src/fulltext/api.ts`).
//!
//! Routes `/api/fulltext/*` requests (`ApiRequest -> Option<ApiResponse>`) over
//! `FulltextService`, `SqlBackend`, `FsBackend`, `HttpBackend`, and `Clock`.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use zn_base::error::{CoreError, CoreResult};
use crate::fulltext::login::BrowserBridge;
use crate::fulltext::service::{FullTextJob, FulltextService};
use zn_base::http::{error_response, json_response, read_json_body};
use zn_base::traits::{Clock, FsBackend, HttpBackend, SqlBackend};
use zn_base::types::{ApiRequest, ApiResponse};

pub const MAX_KEYS: usize = 5000;

pub struct FulltextApiCtx<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub http: Option<&'a dyn HttpBackend>,
    pub clock: &'a dyn Clock,
    pub bridge: Option<&'a dyn BrowserBridge>,
    pub open_external: Option<&'a dyn Fn(&str)>,
}

/// Format one SSE snapshot event matching `core/src/fulltext/api.ts`.
pub fn format_sse_event(job: &FullTextJob) -> String {
    let payload = serde_json::to_string(job).unwrap_or_else(|_| "{}".to_owned());
    format!("data: {payload}\n\n")
}

/// Route `/api/fulltext/*` requests. Returns `None` for any other path.
pub fn handle_fulltext_api(
    req: &ApiRequest,
    svc: &mut FulltextService,
    ctx: &FulltextApiCtx<'_>,
) -> Option<ApiResponse> {
    if !req.path.starts_with("/api/fulltext/") {
        return None;
    }
    Some(match dispatch(req, svc, ctx) {
        Ok(res) => res,
        Err(err) => error_response(&err),
    })
}

fn decode_segments(path: &str) -> CoreResult<Vec<String>> {
    let raw: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let tail = if raw.len() >= 2 { &raw[2..] } else { &[] };
    let mut out = Vec::with_capacity(tail.len());
    for seg in tail {
        out.push(percent_decode(seg)?);
    }
    Ok(out)
}

fn percent_decode(s: &str) -> CoreResult<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(CoreError::http(400, "malformed URL"));
            }
            let hi = hex_val(bytes[i + 1]).ok_or_else(|| CoreError::http(400, "malformed URL"))?;
            let lo = hex_val(bytes[i + 2]).ok_or_else(|| CoreError::http(400, "malformed URL"))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| CoreError::http(400, "malformed URL"))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn dispatch(
    req: &ApiRequest,
    svc: &mut FulltextService,
    ctx: &FulltextApiCtx<'_>,
) -> CoreResult<ApiResponse> {
    let parts = decode_segments(&req.path)?;
    let m = req.method.to_ascii_uppercase();

    if parts.len() == 1 && parts[0] == "find" {
        if m != "POST" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let body = read_json_body(req)?;
        let Some(arr) = body.get("keys").and_then(Value::as_array) else {
            return Err(CoreError::http(400, "keys must be an array of strings"));
        };
        let mut keys = Vec::with_capacity(arr.len());
        let mut seen = HashSet::with_capacity(arr.len());
        for v in arr {
            let Some(k) = v.as_str() else {
                return Err(CoreError::http(400, "keys must be an array of strings"));
            };
            if seen.insert(k.to_owned()) {
                keys.push(k.to_owned());
            }
        }
        if arr.is_empty() {
            return Err(CoreError::http(400, "keys must not be empty"));
        }
        if arr.len() > MAX_KEYS {
            return Err(CoreError::http(
                400,
                format!("at most {MAX_KEYS} items per request"),
            ));
        }
        let oa_only = body
            .get("openAccessOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let job_id = svc.start(ctx.db, ctx.fs, ctx.clock, ctx.bridge, &keys, oa_only)?;
        return Ok(json_response(202, &json!({ "jobId": job_id })));
    }

    if !parts.is_empty() && parts[0] == "sign-in" {
        if parts.len() == 1 {
            if m != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let res = svc.sign_in(ctx.fs, ctx.clock, ctx.bridge, ctx.open_external)?;
            return Ok(json_response(200, &res));
        }
        if parts.len() == 2 && parts[1] == "status" {
            if m != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let status = svc.sign_in_status(ctx.fs, ctx.clock, ctx.bridge);
            return Ok(json_response(200, &status));
        }
    }

    if parts.len() == 1 && parts[0] == "institutions" {
        if m != "GET" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let q = req.query.get("q").map(String::as_str).unwrap_or("");
        let hits = svc.search_institutions(q, ctx.http);
        return Ok(json_response(200, &hits));
    }

    if parts.len() == 1 && parts[0] == "settings" {
        if m == "GET" {
            return Ok(json_response(200, &svc.settings_view(ctx.fs, ctx.bridge)));
        }
        if m != "PUT" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let body = read_json_body(req)?;
        let view = svc.update_settings(ctx.fs, ctx.bridge, &body)?;
        return Ok(json_response(200, &view));
    }

    if parts.len() >= 2 && parts[0] == "jobs" && !parts[1].is_empty() {
        let id = &parts[1];
        if parts.len() == 2 {
            if m != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let Some(job) = svc.get_job(id) else {
                return Err(CoreError::http(404, "job not found"));
            };
            return Ok(json_response(200, &job));
        }
        if parts.len() == 3 && parts[2] == "events" {
            if m != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let Some(job) = svc.get_job(id) else {
                return Err(CoreError::http(404, "job not found"));
            };
            let mut headers = BTreeMap::new();
            headers.insert(
                "content-type".to_owned(),
                "text/event-stream; charset=utf-8".to_owned(),
            );
            headers.insert(
                "cache-control".to_owned(),
                "no-cache, no-transform".to_owned(),
            );
            headers.insert("connection".to_owned(), "keep-alive".to_owned());
            return Ok(ApiResponse {
                status: 200,
                headers,
                body: format_sse_event(&job).into_bytes(),
            });
        }
        if parts.len() == 3 && parts[2] == "cancel" {
            if m != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            if !svc.cancel(id) {
                return Err(CoreError::http(404, "job not found"));
            }
            return Ok(json_response(200, &json!({ "ok": true })));
        }
    }

    Ok(json_response(404, &json!({ "error": "not found" })))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use crate::fulltext::wasm::{EngineBridgeError, FulltextEngineBackend, WasmHost};
    use zn_base::traits::{HttpRequest, HttpResponse};

    struct TestClock(i64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0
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
        steps: VecDeque<String>,
    }
    impl FulltextEngineBackend for StubEngine {
        fn step_json(&mut self, _: &str) -> Result<String, EngineBridgeError> {
            Ok(self
                .steps
                .pop_front()
                .unwrap_or_else(|| r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#.to_owned()))
        }
        fn inspect_json(&mut self, _: &str, _: &[u8]) -> Result<String, EngineBridgeError> {
            Ok(r#"{"ok":{"expect":"pdf"}}"#.to_owned())
        }
        fn login_state_json(&mut self, _: &str, _: &str) -> Result<String, EngineBridgeError> {
            Ok(r#"{"ok":{"state":"pending"}}"#.to_owned())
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

    struct DummyHttp;
    impl HttpBackend for DummyHttp {
        fn send(&self, _req: HttpRequest) -> CoreResult<HttpResponse> {
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    fn req(method: &str, path: &str, body: Option<Value>) -> ApiRequest {
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body.map(|v| serde_json::to_vec(&v).unwrap()),
        }
    }

    #[test]
    fn routes_find_job_events_cancel_settings_and_validation() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::default();
        let http = DummyHttp;
        let clock = TestClock(1_700_000_000_000);
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
             VALUES('ITEM0040', 'journalArticle', NULL, 1, 'Paper', '{\"title\":\"Paper\",\"DOI\":\"10.1/1\"}', '2024-01-01', '2024-01-01')",
            &[],
        )
        .unwrap();

        let mut svc = FulltextService::new(
            &fs,
            "/mem/ft",
            None,
            None,
            None,
            Some(WasmHost::new(Box::new(StubEngine {
                steps: VecDeque::new(),
            }))),
        );
        let ctx = FulltextApiCtx {
            db: &db,
            fs: &fs,
            http: Some(&http),
            clock: &clock,
            bridge: None,
            open_external: None,
        };

        // Non-fulltext routes return None
        assert!(handle_fulltext_api(&req("GET", "/api/items", None), &mut svc, &ctx).is_none());

        // Validation & 404/405
        assert_eq!(
            handle_fulltext_api(&req("POST", "/api/fulltext/find", Some(json!({"keys":"nope"}))), &mut svc, &ctx)
                .unwrap()
                .status,
            400
        );
        assert_eq!(
            handle_fulltext_api(&req("POST", "/api/fulltext/find", Some(json!({"keys":[]}))), &mut svc, &ctx)
                .unwrap()
                .status,
            400
        );
        assert_eq!(
            handle_fulltext_api(&req("GET", "/api/fulltext/find", None), &mut svc, &ctx)
                .unwrap()
                .status,
            405
        );
        assert_eq!(
            handle_fulltext_api(&req("GET", "/api/fulltext/jobs/nope", None), &mut svc, &ctx)
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            handle_fulltext_api(&req("GET", "/api/fulltext/jobs/nope/events", None), &mut svc, &ctx)
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            handle_fulltext_api(&req("POST", "/api/fulltext/jobs/nope/cancel", None), &mut svc, &ctx)
                .unwrap()
                .status,
            404
        );

        // Find -> job -> events -> cancel
        let start_res = handle_fulltext_api(
            &req("POST", "/api/fulltext/find", Some(json!({"keys":["ITEM0040"],"openAccessOnly":true}))),
            &mut svc,
            &ctx,
        )
        .unwrap();
        assert_eq!(start_res.status, 202);
        let start_body: Value = serde_json::from_slice(&start_res.body).unwrap();
        let job_id = start_body["jobId"].as_str().unwrap().to_owned();

        let job_res = handle_fulltext_api(&req("GET", &format!("/api/fulltext/jobs/{job_id}"), None), &mut svc, &ctx).unwrap();
        assert_eq!(job_res.status, 200);

        let sse_res = handle_fulltext_api(&req("GET", &format!("/api/fulltext/jobs/{job_id}/events"), None), &mut svc, &ctx).unwrap();
        assert_eq!(sse_res.status, 200);
        assert_eq!(
            sse_res.headers.get("content-type").map(String::as_str),
            Some("text/event-stream; charset=utf-8")
        );
        assert!(String::from_utf8_lossy(&sse_res.body).starts_with("data: "));

        let cancel_res = handle_fulltext_api(&req("POST", &format!("/api/fulltext/jobs/{job_id}/cancel"), None), &mut svc, &ctx).unwrap();
        assert_eq!(cancel_res.status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&cancel_res.body).unwrap(), json!({"ok": true}));

        // Settings GET/PUT + sign-in/status + institutions
        let s_get = handle_fulltext_api(&req("GET", "/api/fulltext/settings", None), &mut svc, &ctx).unwrap();
        assert_eq!(s_get.status, 200);
        let s_put = handle_fulltext_api(
            &req("PUT", "/api/fulltext/settings", Some(json!({"institution":{"id":"ucl"},"concurrency":3}))),
            &mut svc,
            &ctx,
        )
        .unwrap();
        assert_eq!(s_put.status, 200);
        let s_body: Value = serde_json::from_slice(&s_put.body).unwrap();
        assert_eq!(s_body["institution"]["id"], "ucl");
        assert_eq!(s_body["concurrency"], 3);

        let status_res = handle_fulltext_api(&req("GET", "/api/fulltext/sign-in/status", None), &mut svc, &ctx).unwrap();
        assert_eq!(status_res.status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&status_res.body).unwrap()["available"], false);

        let signin_res = handle_fulltext_api(&req("POST", "/api/fulltext/sign-in", None), &mut svc, &ctx).unwrap();
        assert_eq!(signin_res.status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&signin_res.body).unwrap()["result"], "unavailable");

        let mut inst_req = req("GET", "/api/fulltext/institutions", None);
        inst_req.query.insert("q".into(), "ucl".into());
        let inst_res = handle_fulltext_api(&inst_req, &mut svc, &ctx).unwrap();
        assert_eq!(inst_res.status, 200);
        let inst_arr: Vec<Value> = serde_json::from_slice(&inst_res.body).unwrap();
        assert!(inst_arr.iter().any(|x| x["id"] == "ucl"));
    }
}
