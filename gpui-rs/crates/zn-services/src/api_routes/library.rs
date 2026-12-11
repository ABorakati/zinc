//! The old server's library routes that the app's own routes do not answer: libraries with their
//! pending counts, item / collection / saved-search writes, tag colours, attachment files,
//! annotations and view state, duplicates, maintenance, add, import / export, references and
//! full text. The code behind them is the browser host's library router
//! (`zn_connector_host::api::dispatch_api_with_http`); this file only picks the routes and maps
//! its errors the way the old server did.

use serde_json::json;
use zn_base::error::CoreError;
use zn_base::http::{error_response, json_response};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_connector::connector::handlers::is_busy_error;
use zn_connector_host::api::dispatch_api_with_http;

use super::RouteCtx;

const BUSY_MESSAGE: &str =
    "The Zinc library is busy (another program is writing to it). Try again in a moment.";

pub(super) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let tail = req.path.strip_prefix("/api/")?.trim_end_matches('/');
    let parts: Vec<&str> = tail.split('/').collect();
    let method = req.method.to_ascii_uppercase();
    if parts.first() == Some(&"translate") {
        return Some(json_response(
            501,
            &json!({ "error": "web page translators are not available over the local API" }),
        ));
    }
    if !served_here(&method, &parts) {
        return None;
    }
    let res = match dispatch_api_with_http(ctx.db, req, None, ctx.http) {
        Ok(Some(res)) => res,
        Ok(None) => return None,
        Err(e) => host_error(&e),
    };
    Some(if method == "HEAD" {
        ApiResponse {
            body: Vec::new(),
            ..res
        }
    } else {
        res
    })
}

/// True for the routes this file answers. Everything else (item lists and details, the item
/// index, `by-uri`, schema, tags, search, saved-search list and run, UI selection, Better BibTeX,
/// reference lookup) stays with the routes the server already has.
fn served_here(method: &str, parts: &[&str]) -> bool {
    match parts {
        ["libraries"] => method == "GET",
        ["browser", "db"] => method == "GET",
        ["tag-colors"] => true,
        ["attachments", _, "file" | "annotations" | "view-state"] => true,
        ["collections"] => method == "POST",
        ["collections", _] | ["collections", _, "items"] => true,
        ["items"] => method == "POST",
        ["items", "groups"] => true,
        ["items", "index" | "by-uri"] => false,
        ["items", _] => method != "GET",
        ["items", _, "duplicate" | "tags" | "related"] => true,
        ["searches"] => method == "POST",
        ["searches", "run"] => false,
        ["searches", _] => true,
        ["duplicates", ..] | ["maintenance", ..] | ["add", ..] | ["io", ..] | ["fulltext", ..] => {
            true
        }
        ["references", "lookup"] => false,
        ["references", ..] => true,
        _ => false,
    }
}

/// A core error the way the old server answered it: the cause's status, a busy library as 503.
fn host_error(err: &CoreError) -> ApiResponse {
    if is_busy_error(err) {
        return json_response(503, &json!({ "error": BUSY_MESSAGE }));
    }
    error_response(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_routes::test_support::TestServer;

    #[test]
    fn route_table_leaves_the_servers_own_routes_alone() {
        assert!(served_here("POST", &["items"]));
        assert!(!served_here("GET", &["items"]));
        assert!(served_here("PATCH", &["items", "ABCD2345"]));
        assert!(!served_here("GET", &["items", "ABCD2345"]));
        assert!(!served_here("GET", &["items", "index"]));
        assert!(!served_here("POST", &["items", "by-uri"]));
        assert!(served_here("DELETE", &["items", "ABCD2345", "tags"]));
        assert!(served_here("GET", &["libraries"]));
        assert!(!served_here("GET", &["searches"]));
        assert!(!served_here("POST", &["searches", "run"]));
        assert!(served_here("PATCH", &["searches", "ABCD2345"]));
        assert!(served_here("GET", &["maintenance", "trash"]));
        assert!(!served_here("GET", &["references", "lookup"]));
        assert!(!served_here("GET", &["schema"]));
    }

    #[test]
    fn collections_create_rename_reparent_delete_and_membership() {
        let srv = TestServer::start("collections");
        let created = srv.post("/api/collections", &json!({ "name": "New" }));
        assert_eq!(created.status, 201, "{}", created.text());
        let created = created.json();
        let key = created["key"].as_str().expect("key").to_owned();
        assert_eq!(key.len(), 8);
        assert!(created["parentKey"].is_null());

        let sub = srv.post(
            "/api/collections",
            &json!({ "name": "Sub", "parentKey": key }),
        );
        assert_eq!(sub.status, 201);
        assert_eq!(sub.json()["parentKey"], json!(key));

        let renamed = srv.call(
            "PATCH",
            &format!("/api/collections/{key}"),
            Some(&json!({ "name": "Renamed", "parentKey": null })),
        );
        assert_eq!(renamed.status, 200);
        assert_eq!(renamed.json()["name"], json!("Renamed"));

        // an empty name is a client error
        assert_eq!(
            srv.post("/api/collections", &json!({ "name": " " })).status,
            400
        );

        let item = srv.post(
            "/api/items",
            &json!({ "data": { "itemType": "book", "title": "In a collection" } }),
        );
        assert_eq!(item.status, 201, "{}", item.text());
        let item_key = item.json()["data"]["key"].as_str().unwrap().to_owned();
        let added = srv.post(
            &format!("/api/collections/{key}/items"),
            &json!({ "keys": [item_key] }),
        );
        assert_eq!(added.status, 200);
        assert_eq!(added.json(), json!({ "ok": true }));
        let detail = srv.get(&format!("/api/items/{item_key}")).json();
        assert_eq!(detail["collections"], json!([key]));
        assert_eq!(detail["data"]["collections"], json!([key]));
        let removed = srv.call(
            "DELETE",
            &format!("/api/collections/{key}/items"),
            Some(&json!({ "keys": [item_key] })),
        );
        assert_eq!(removed.status, 200);
        let detail = srv.get(&format!("/api/items/{item_key}")).json();
        assert_eq!(detail["collections"], json!([]));

        assert_eq!(
            srv.call("DELETE", &format!("/api/collections/{key}"), None)
                .json(),
            json!({ "ok": true })
        );
        assert_eq!(
            srv.call("DELETE", &format!("/api/collections/{key}"), None)
                .status,
            404
        );
    }

    #[test]
    fn items_create_patch_tags_related_and_duplicate() {
        let srv = TestServer::start("items");
        assert_eq!(srv.post("/api/items", &json!({})).status, 400);
        let a = srv.post(
            "/api/items",
            &json!({ "data": { "itemType": "journalArticle", "title": "Quantum Gravity",
                "creators": [{ "creatorType": "author", "lastName": "Hawking" }] } }),
        );
        assert_eq!(a.status, 201, "{}", a.text());
        let a = a.json();
        let ak = a["data"]["key"].as_str().unwrap().to_owned();
        assert_eq!(a["data"]["title"], json!("Quantum Gravity"));

        let patched = srv.call(
            "PATCH",
            &format!("/api/items/{ak}"),
            Some(&json!({ "data": { "title": "Renamed", "date": "1999" } })),
        );
        assert_eq!(patched.status, 200, "{}", patched.text());
        assert_eq!(patched.json()["data"]["title"], json!("Renamed"));
        assert_eq!(
            srv.call("PATCH", &format!("/api/items/{ak}"), Some(&json!({})))
                .status,
            400
        );
        assert_eq!(
            srv.call(
                "PATCH",
                "/api/items/NOPE0000",
                Some(&json!({ "data": { "title": "x" } }))
            )
            .status,
            404
        );

        let tagged = srv.post(
            &format!("/api/items/{ak}/tags"),
            &json!({ "tags": ["alpha", "beta"] }),
        );
        assert_eq!(tagged.json(), json!({ "ok": true }));
        let detail = srv.get(&format!("/api/items/{ak}")).json();
        let tags: Vec<&str> = detail["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["tag"].as_str().unwrap())
            .collect();
        assert_eq!(tags, vec!["alpha", "beta"]);
        srv.call(
            "DELETE",
            &format!("/api/items/{ak}/tags"),
            Some(&json!({ "tags": ["alpha"] })),
        );
        let detail = srv.get(&format!("/api/items/{ak}")).json();
        assert_eq!(detail["tags"].as_array().unwrap().len(), 1);

        let b = srv
            .post(
                "/api/items",
                &json!({ "data": { "itemType": "book", "title": "Other" } }),
            )
            .json();
        let bk = b["data"]["key"].as_str().unwrap().to_owned();
        let related = srv.post(
            &format!("/api/items/{ak}/related"),
            &json!({ "keys": [bk] }),
        );
        assert_eq!(related.status, 200, "{}", related.text());

        let dup = srv.call("POST", &format!("/api/items/{ak}/duplicate"), None);
        assert_eq!(dup.status, 201, "{}", dup.text());
        assert_ne!(dup.json()["data"]["key"], json!(ak));
    }

    #[test]
    fn libraries_list_reports_pending_counts() {
        let srv = TestServer::start("libraries");
        let libs = srv.get("/api/libraries");
        assert_eq!(libs.status, 200);
        let libs = libs.json();
        let first = &libs["libraries"][0];
        assert_eq!(first["id"], json!(1));
        assert!(first["pending"].is_number());
    }

    #[test]
    fn saved_searches_create_patch_delete_and_maintenance_reads() {
        let srv = TestServer::start("searches");
        let created = srv.post(
            "/api/searches",
            &json!({ "name": "  Books  ", "options": { "match": "all" }, "conditions": [
                { "field": "tag", "operator": "is", "value": "imaging" } ] }),
        );
        assert_eq!(created.status, 201, "{}", created.text());
        let key = created.json()["key"].as_str().unwrap().to_owned();
        let patched = srv.call(
            "PATCH",
            &format!("/api/searches/{key}"),
            Some(&json!({ "name": "Only books" })),
        );
        assert_eq!(patched.status, 200, "{}", patched.text());
        assert_eq!(patched.json()["name"], json!("Only books"));
        assert_eq!(
            srv.call("DELETE", &format!("/api/searches/{key}"), None)
                .status,
            200
        );
        assert_eq!(srv.get(&format!("/api/searches/{key}")).status, 404);

        let trash = srv.get("/api/maintenance/trash");
        assert_eq!(trash.status, 200, "{}", trash.text());
        let colours = srv.get("/api/tag-colors");
        assert_eq!(colours.status, 200);

        let snap = srv.get("/api/browser/db");
        assert_eq!(snap.status, 200);
        assert!(snap.body.starts_with(&[0x1f, 0x8b]));
    }
}
