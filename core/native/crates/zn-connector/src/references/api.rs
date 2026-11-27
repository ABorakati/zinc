//! HTTP route handler for `/api/references/*` (`core/src/references/api.ts`).

use serde_json::{json, Value};

use zn_base::error::CoreError;
use zn_base::http::{error_response, json_response, query_bool};
use crate::references::sources::{
    add_reference, get_references, lookup_reference, AddReferenceRequest, ResolveOptions,
};
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend};
use zn_base::types::{ApiRequest, ApiResponse};

#[derive(Default)]
pub struct ReferencesHooks<'a> {
    pub extract: Option<&'a mut dyn FnMut(&dyn SqlBackend, &str) -> zn_base::error::CoreResult<()>>,
    pub find_full_text: Option<&'a mut dyn FnMut(&dyn SqlBackend, &str)>,
}

fn decode_uri_component_strict(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'%') {
        return Ok(s.to_owned());
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            let hi = hex(bytes[i + 1]).ok_or(())?;
            let lo = hex(bytes[i + 2]).ok_or(())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn map_ref_error(err: &CoreError) -> ApiResponse {
    if let CoreError::Http {
        status: 409,
        code: Some(key),
        message,
    } = err
    {
        return json_response(409, &json!({ "error": message, "key": key }));
    }
    error_response(err)
}

/// Handle `/api/references/*` routes. Returns `None` for any other path.
pub fn handle_references_api(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: Option<&dyn FsBackend>,
    req: &ApiRequest,
    opts: &ResolveOptions,
    hooks: ReferencesHooks<'_>,
) -> Option<ApiResponse> {
    if !req.path.starts_with("/api/references/") {
        return None;
    }
    let raw_tail = &req.path["/api/references/".len()..];
    let mut parts: Vec<String> = Vec::new();
    for seg in raw_tail.split('/').filter(|s| !s.is_empty()) {
        match decode_uri_component_strict(seg) {
            Ok(dec) => parts.push(dec),
            Err(()) => return Some(json_response(400, &json!({ "error": "malformed URL" }))),
        }
    }

    let method = req.method.to_ascii_uppercase();
    if parts.len() == 1 && parts[0] == "lookup" {
        if method != "GET" {
            return Some(json_response(405, &json!({ "error": "method not allowed" })));
        }
        let doi = req.query.get("doi").map(String::as_str);
        let title = req.query.get("title").map(String::as_str);
        return Some(match lookup_reference(db, http, doi, title, opts) {
            Ok(detail) => json_response(200, &detail),
            Err(e) => map_ref_error(&e),
        });
    }

    if parts.len() == 1 && parts[0] == "add" {
        if method != "POST" {
            return Some(json_response(405, &json!({ "error": "method not allowed" })));
        }
        let val: Value = match req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        {
            Some(v) => v,
            None => return Some(json_response(400, &json!({ "error": "invalid JSON body" }))),
        };
        let Some(obj) = val.as_object() else {
            return Some(json_response(400, &json!({ "error": "body must be an object" })));
        };
        if let Some(ck) = obj.get("collectionKey")
            && !ck.is_null()
            && !ck.is_string()
        {
            return Some(json_response(
                400,
                &json!({ "error": "collectionKey must be a string" }),
            ));
        }
        let parsed: AddReferenceRequest = match serde_json::from_value(val) {
            Ok(r) => r,
            Err(e) => return Some(json_response(400, &json!({ "error": e.to_string() }))),
        };
        return Some(match add_reference(db, http, &parsed, opts, hooks.find_full_text) {
            Ok(detail) => json_response(201, &detail),
            Err(e) => map_ref_error(&e),
        });
    }

    if parts.len() == 1 && !parts[0].is_empty() {
        if method != "GET" {
            return Some(json_response(405, &json!({ "error": "method not allowed" })));
        }
        let mut local_opts = opts.clone();
        local_opts.refresh = opts.refresh || query_bool(req, "refresh");
        return Some(
            match get_references(db, http, fs, &parts[0], &local_opts, hooks.extract) {
                Ok(list) => json_response(200, &list),
                Err(e) => map_ref_error(&e),
            },
        );
    }

    Some(json_response(404, &json!({ "error": "not found" })))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::traits::HttpResponse;
    use std::collections::BTreeMap;

    struct StaticHttp;
    impl HttpBackend for StaticHttp {
        fn send(&self, req: zn_base::traits::HttpRequest) -> zn_base::error::CoreResult<HttpResponse> {
            if req.url.contains("crossref.org/works/10.2000/ch") {
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::to_vec(&json!({
                        "message": {
                            "type": "book-chapter",
                            "title": ["Chapter"],
                            "container-title": ["The Book"],
                            "publisher": "Pub",
                            "page": "1-9",
                            "issued": { "date-parts": [[2015]] }
                        }
                    }))
                    .unwrap(),
                })
            } else {
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                })
            }
        }
    }

    fn req(method: &str, path: &str) -> ApiRequest {
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        }
    }

    #[test]
    fn api_routing_and_error_codes() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Existing", "DOI": "10.1000/aaa" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("LIBDOI01".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let opts = ResolveOptions::default();
        assert!(handle_references_api(
            &db,
            &StaticHttp,
            None,
            &req("GET", "/api/items"),
            &opts,
            ReferencesHooks::default(),
        )
        .is_none());

        let bad_pct = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &req("GET", "/api/references/%E0%A4%A"),
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(bad_pct.status, 400);

        let wrong_method = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &req("POST", "/api/references/lookup"),
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(wrong_method.status, 405);

        let not_found = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &req("GET", "/api/references/a/b"),
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(not_found.status, 404);

        let mut add_req = req("POST", "/api/references/add");
        add_req.body = Some(br#"{"doi":"10.2000/ch"}"#.to_vec());
        let added = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &add_req,
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(added.status, 201);
        let body: Value = serde_json::from_slice(&added.body).unwrap();
        assert_eq!(body["data"]["itemType"], "bookSection");
        assert_eq!(body["data"]["bookTitle"], "The Book");

        let mut dup_req = req("POST", "/api/references/add");
        dup_req.body = Some(br#"{"doi":"10.1000/aaa"}"#.to_vec());
        let dup = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &dup_req,
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(dup.status, 409);
        let dup_body: Value = serde_json::from_slice(&dup.body).unwrap();
        assert_eq!(dup_body["key"], "LIBDOI01");

        let mut ref_only = req("POST", "/api/references/add");
        ref_only.body = Some(
            br#"{"reference":{"index":1,"title":"A reference only paper","authors":["Smith JQ"],"year":2012,"venue":"Old Journal"}}"#
                .to_vec(),
        );
        let r2 = handle_references_api(
            &db,
            &StaticHttp,
            None,
            &ref_only,
            &opts,
            ReferencesHooks::default(),
        )
        .unwrap();
        assert_eq!(r2.status, 201);
        let r2_body: Value = serde_json::from_slice(&r2.body).unwrap();
        assert_eq!(r2_body["data"]["creators"][0]["lastName"], "Smith");
        assert_eq!(r2_body["data"]["creators"][0]["firstName"], "JQ");
    }
}
