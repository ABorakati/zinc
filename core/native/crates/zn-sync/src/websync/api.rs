//! `/api/websync/*` HTTP API router (`core/src/websync/api.ts`).
//!
//! Works over `&dyn SqlBackend`, `&dyn FsBackend`, and `&dyn HttpBackend` for native and wasm32 parity.

use serde_json::{Value, json};

use zn_db::db::libraries::resolve_library;
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{error_response, json_response, read_json_body};
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend};
use zn_base::types::{ApiRequest, ApiResponse};
use crate::websync::service::WebSyncService;
use crate::websync::state::{FilesMode, SyncModeName, set_sync_mode};

fn need_method(req: &ApiRequest, expected: &str) -> CoreResult<()> {
    if !req.method.eq_ignore_ascii_case(expected) {
        return Err(CoreError::http(405, "method not allowed"));
    }
    Ok(())
}

fn read_json_object(req: &ApiRequest) -> CoreResult<serde_json::Map<String, Value>> {
    let val = read_json_body(req)?;
    val.as_object()
        .cloned()
        .ok_or_else(|| CoreError::http(400, "invalid JSON body"))
}

fn need_key(svc: &WebSyncService, db: &dyn SqlBackend) -> CoreResult<()> {
    if svc.status(db)?.account.user_id.is_none() {
        return Err(CoreError::http(400, "set a zotero.org API key first"));
    }
    Ok(())
}

pub fn handle_websync_api(
    svc: &WebSyncService,
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    http: &dyn HttpBackend,
    req: &ApiRequest,
) -> Option<ApiResponse> {
    let route_raw = req.path.strip_prefix("/api/websync/")?;
    let route = route_raw.trim_end_matches('/');
    match dispatch(svc, db, fs, http, req, route) {
        Ok(res) => Some(res),
        Err(err) => Some(error_response(&err)),
    }
}

fn dispatch(
    svc: &WebSyncService,
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    http: &dyn HttpBackend,
    req: &ApiRequest,
    route: &str,
) -> CoreResult<ApiResponse> {
    let method = req.method.to_ascii_uppercase();
    match route {
        "status" => {
            need_method(req, "GET")?;
            Ok(json_response(200, &svc.status(db)?))
        }
        "key" => {
            if method == "DELETE" {
                return Ok(json_response(200, &svc.clear_key(db)?));
            }
            need_method(req, "POST")?;
            let b = read_json_object(req)?;
            let Some(api_key) = b.get("apiKey").and_then(Value::as_str) else {
                return Err(CoreError::http(400, "apiKey must be a string"));
            };
            Ok(json_response(200, &svc.set_key(db, http, api_key)?))
        }
        "account/reset" => {
            need_method(req, "POST")?;
            let b = read_json_object(req)?;
            if b.get("confirm").and_then(Value::as_bool) != Some(true) {
                return Err(CoreError::http(
                    400,
                    "confirm must be true: this unlinks the zotero.org account (no library data is deleted)",
                ));
            }
            Ok(json_response(200, &svc.reset_account(db)?))
        }
        "mode" => {
            need_method(req, "POST")?;
            let b = read_json_object(req)?;
            let mode_str = b.get("mode").and_then(Value::as_str).unwrap_or("");
            let mode: SyncModeName = mode_str
                .parse()
                .map_err(|_| CoreError::http(400, "mode must be zotero-local, zotero-org or off"))?;
            if mode == SyncModeName::ZoteroOrg {
                need_key(svc, db)?;
                set_sync_mode(db, mode)?;
                svc.start();
            } else {
                svc.stop();
                set_sync_mode(db, mode)?;
            }
            Ok(json_response(200, &svc.status(db)?))
        }
        "options" => {
            need_method(req, "POST")?;
            let b = read_json_object(req)?;
            let push = match b.get("push") {
                None => None,
                Some(Value::Bool(v)) => Some(*v),
                Some(_) => return Err(CoreError::http(400, "push must be a boolean")),
            };
            let files = match b.get("files") {
                None => None,
                Some(Value::String(s)) => Some(
                    s.parse::<FilesMode>()
                        .map_err(|_| CoreError::http(400, "files must be off, download or sync"))?,
                ),
                Some(_) => return Err(CoreError::http(400, "files must be off, download or sync")),
            };
            Ok(json_response(200, &svc.set_options(db, push, files)?))
        }
        "now" => {
            need_method(req, "POST")?;
            need_key(svc, db)?;
            Ok(json_response(200, &svc.sync_now(db, fs, http)?))
        }
        "files/check" => {
            need_method(req, "POST")?;
            need_key(svc, db)?;
            let lib_id = if let Some(q) = req.query.get("library") {
                resolve_library(db, Some(&Value::String(q.clone())))?
            } else if req.body.as_ref().is_some_and(|b| !b.is_empty()) {
                let b = read_json_object(req)?;
                resolve_library(db, b.get("library"))?
            } else {
                zn_db::db::libraries::USER_LIBRARY
            };
            Ok(json_response(200, &svc.check_files(db, fs, http, lib_id)?))
        }
        "files/download-missing" => {
            need_method(req, "POST")?;
            need_key(svc, db)?;
            Ok(json_response(200, &svc.download_missing(db, fs, http)?))
        }
        _ => Ok(json_response(404, &json!({ "error": "not found" }))),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_base::traits::{HttpRequest, HttpResponse};
    use crate::websync::keystore::MemoryKeyStore;
    use crate::websync::service::WebSyncOptions;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    struct ApiTestHttp;
    impl HttpBackend for ApiTestHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            let key = req.headers.get("Zotero-API-Key").map(String::as_str).unwrap_or("");
            if key != "valid-key" {
                return Ok(HttpResponse {
                    status: 403,
                    headers: BTreeMap::new(),
                    body: b"Forbidden".to_vec(),
                });
            }
            if req.url.ends_with("/keys/current") {
                return Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::to_vec(&json!({
                        "userID": 42,
                        "username": "tester",
                        "access": {"user": {"library": true, "write": true, "files": true}, "groups": {"all": {"library": true, "write": true}}}
                    }))
                    .unwrap(),
                });
            }
            if req.url.contains("/groups") || req.url.contains("/collections") {
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), "5".into());
                return Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: b"{}".to_vec(),
                });
            }
            if req.url.contains("/items") && req.url.contains("format=versions") {
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), "5".into());
                return Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: br#"{"ITEM0001":5}"#.to_vec(),
                });
            }
            if req.url.contains("itemKey=") {
                let mut h = BTreeMap::new();
                h.insert("Last-Modified-Version".into(), "5".into());
                return Ok(HttpResponse {
                    status: 200,
                    headers: h,
                    body: serde_json::to_vec(&json!([
                        {"key": "ITEM0001", "version": 5, "data": {"key": "ITEM0001", "version": 5, "itemType": "journalArticle", "title": "One"}}
                    ]))
                    .unwrap(),
                });
            }
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    fn mk_req(method: &str, path: &str, body: Option<Value>) -> ApiRequest {
        ApiRequest {
            method: method.into(),
            path: path.into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body.map(|v| serde_json::to_vec(&v).unwrap()),
        }
    }

    #[test]
    fn api_key_validation_routes_and_account_reset() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ks = Arc::new(MemoryKeyStore::new(None));
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(Arc::clone(&ks) as Arc<dyn crate::websync::keystore::KeyStore>),
                ..Default::default()
            },
        );
        let http = ApiTestHttp;

        assert!(handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("GET", "/api/items", None)).is_none());

        let r_status = handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("GET", "/api/websync/status", None)).unwrap();
        assert_eq!(r_status.status, 200);
        let s: Value = serde_json::from_slice(&r_status.body).unwrap();
        assert_eq!(s["mode"], "zotero-local");
        assert_eq!(s["account"]["keySet"], false);

        // Routes require a key first
        for p in ["/api/websync/now", "/api/websync/files/check", "/api/websync/files/download-missing"] {
            let res = handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("POST", p, None)).unwrap();
            assert_eq!(res.status, 400);
        }

        // Rejected key -> 400
        let bad = handle_websync_api(
            &svc,
            &db,
            &NativeFs,
            &http,
            &mk_req("POST", "/api/websync/key", Some(json!({"apiKey": "wrong"}))),
        )
        .unwrap();
        assert_eq!(bad.status, 400);
        assert_eq!(ks.value(), None);

        // Valid key -> 200 and never leaked in response
        let good = handle_websync_api(
            &svc,
            &db,
            &NativeFs,
            &http,
            &mk_req("POST", "/api/websync/key", Some(json!({"apiKey": "valid-key"}))),
        )
        .unwrap();
        assert_eq!(good.status, 200);
        let body_str = String::from_utf8(good.body.clone()).unwrap();
        assert!(!body_str.contains("valid-key"));
        let good_json: Value = serde_json::from_str(&body_str).unwrap();
        assert_eq!(good_json["account"]["userId"], 42);

        // Mode switch
        let mode_res = handle_websync_api(
            &svc,
            &db,
            &NativeFs,
            &http,
            &mk_req("POST", "/api/websync/mode", Some(json!({"mode": "zotero-org"}))),
        )
        .unwrap();
        assert_eq!(mode_res.status, 200);
        assert!(svc.running());

        // Options & now
        let opt_bad = handle_websync_api(
            &svc,
            &db,
            &NativeFs,
            &http,
            &mk_req("POST", "/api/websync/options", Some(json!({"files": "bogus"}))),
        )
        .unwrap();
        assert_eq!(opt_bad.status, 400);

        let now_res = handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("POST", "/api/websync/now", None)).unwrap();
        assert_eq!(now_res.status, 200);
        let now_json: Value = serde_json::from_slice(&now_res.body).unwrap();
        assert_eq!(now_json["libraryVersion"], 5);

        // 404 & 405
        assert_eq!(
            handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("GET", "/api/websync/nope", None))
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            handle_websync_api(&svc, &db, &NativeFs, &http, &mk_req("GET", "/api/websync/now", None))
                .unwrap()
                .status,
            405
        );

        // Reset requires confirm: true
        assert_eq!(
            handle_websync_api(
                &svc,
                &db,
                &NativeFs,
                &http,
                &mk_req("POST", "/api/websync/account/reset", Some(json!({"confirm": false}))),
            )
            .unwrap()
            .status,
            400
        );
        let reset = handle_websync_api(
            &svc,
            &db,
            &NativeFs,
            &http,
            &mk_req("POST", "/api/websync/account/reset", Some(json!({"confirm": true}))),
        )
        .unwrap();
        assert_eq!(reset.status, 200);
        assert_eq!(ks.value(), None);
    }
}
