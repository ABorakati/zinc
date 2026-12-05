//! `core/src/sync/api.ts` and `core/src/websync/api.ts`: syncing with the local Zotero
//! (`/api/sync/*`) and with zotero.org (`/api/websync/*`).
//!
//! The route logic is `zn_sync::sync::api::handle_sync_api` and
//! `zn_sync::websync::api::handle_websync_api`. Their services keep progress in memory, and the
//! server thread answers every request, so each service is created once per server thread and
//! library file and kept for the next request.

use std::cell::RefCell;

use zn_base::http::json_response;
use zn_base::traits::HttpBackend;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_db::files::storage::{configured_zotero_data_dir, NativeFs};
use zn_sync::sync::api::{create_sync_service, handle_sync_api, SyncService};
use zn_sync::websync::api::handle_websync_api;
use zn_sync::websync::service::{WebSyncOptions, WebSyncService};
use zn_sync::zotero_db::names::is_zotero_process_running;

use super::RouteCtx;
use crate::http_client::UreqHttpBackend;

thread_local! {
    static LOCAL: RefCell<Option<(String, SyncService)>> = const { RefCell::new(None) };
    static WEB: RefCell<Option<(String, WebSyncService)>> = const { RefCell::new(None) };
    /// Zotero's web API needs redirects handled by the sync code itself, so it gets its own client.
    static WEB_HTTP: UreqHttpBackend = UreqHttpBackend::zotero_api();
}

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let key = ctx.db_path.unwrap_or(":memory:").to_owned();
    if req.path.starts_with("/api/sync/") {
        return LOCAL.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_none_or(|(k, _)| *k != key) {
                let data_dir = ctx
                    .db_path
                    .and_then(|f| configured_zotero_data_dir(f, None));
                let svc = create_sync_service(
                    ctx.db,
                    data_dir.as_deref(),
                    Some(is_zotero_process_running),
                );
                *slot = Some((key.clone(), svc));
            }
            let svc = slot.as_ref().map(|(_, s)| s);
            handle_sync_api(ctx.db, req, svc)
        });
    }
    if req.path.starts_with("/api/websync/") {
        return WEB.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_none_or(|(k, _)| *k != key) {
                let svc = WebSyncService::new(ctx.db, WebSyncOptions::default());
                *slot = Some((key.clone(), svc));
            }
            let (_, svc) = slot.as_ref()?;
            // The status answer reads only the library, so it works offline; every other route
            // either talks to zotero.org or starts a sync.
            let status_only = req.method.eq_ignore_ascii_case("GET")
                && req.path.trim_end_matches('/') == "/api/websync/status";
            if !status_only && std::env::var("ZN_OFFLINE").as_deref() == Ok("1") {
                return Some(offline_answer());
            }
            WEB_HTTP.with(|http| {
                let http: &dyn HttpBackend = http;
                handle_websync_api(svc, ctx.db, &NativeFs, http, req)
            })
        });
    }
    None
}

fn offline_answer() -> ApiResponse {
    json_response(
        503,
        &serde_json::json!({ "error": "Zinc is running offline; zotero.org sync is switched off" }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_routes::test_support::TestServer;
    use serde_json::json;

    #[test]
    fn local_sync_status_enable_and_conflicts() {
        let srv = TestServer::start("sync");
        let st = srv.get("/api/sync/status");
        assert_eq!(st.status, 200, "{}", st.text());
        let st = st.json();
        assert_eq!(st["enabled"], json!(false));
        assert!(st["zotero"].is_string());
        assert!(st["dataDir"].is_string());
        assert!(st["pending"].is_number());
        assert!(st["conflicts"].is_number());
        assert_eq!(st["busy"], json!(false));

        let bad = srv.post("/api/sync/enable", &json!({}));
        assert_eq!(bad.status, 400);
        assert_eq!(bad.json()["error"], json!("enabled must be a boolean"));

        let conflicts = srv.get("/api/sync/conflicts");
        assert_eq!(conflicts.json(), json!({ "conflicts": [] }));
        let bad_id = srv.call("DELETE", "/api/sync/conflicts?id=abc", None);
        assert_eq!(bad_id.status, 400);
        assert_eq!(bad_id.json()["error"], json!("invalid id"));
        let cleared = srv.call("DELETE", "/api/sync/conflicts", None);
        assert_eq!(cleared.json(), json!({ "ok": true }));

        assert_eq!(srv.get("/api/sync/bogus").status, 404);
        assert_eq!(srv.get("/api/sync/now").status, 405);
    }

    #[test]
    fn websync_status_modes_and_key_requirements() {
        let srv = TestServer::start("websync");
        let st = srv.get("/api/websync/status");
        assert_eq!(st.status, 200, "{}", st.text());
        let st = st.json();
        assert_eq!(st["mode"], json!("zotero-local"));
        assert!(st["account"].is_object());

        // zotero.org routes need a key first; no key is stored on this machine's test library
        let bad_mode = srv.post("/api/websync/mode", &json!({ "mode": "sideways" }));
        assert_eq!(bad_mode.status, 400);
        assert_eq!(
            bad_mode.json()["error"],
            json!("mode must be zotero-local, zotero-org or off")
        );
        let bad_opt = srv.post("/api/websync/options", &json!({ "files": "bogus" }));
        assert_eq!(bad_opt.status, 400);
        let bad_key = srv.post("/api/websync/key", &json!({ "apiKey": 5 }));
        assert_eq!(bad_key.status, 400);
        assert_eq!(
            srv.post("/api/websync/account/reset", &json!({ "confirm": false }))
                .status,
            400
        );
        assert_eq!(srv.get("/api/websync/nope").status, 404);
        assert_eq!(srv.get("/api/websync/now").status, 405);
    }
}
