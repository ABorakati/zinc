//! Whole-document citation formatting over the local API, with persistent per-document sessions
//! so an edit re-formats only what changed (Zotero's word-processor model):
//!
//! - `POST /api/cite/document`              format every cluster of a document. With `docId` the
//!   session stays open for the calls below; without it nothing is kept.
//! - `POST /api/cite/document/update`       insert, edit or move one cluster: `{cluster, pre, post}`
//! - `POST /api/cite/document/remove`       delete clusters: `{ids, order?}`
//! - `POST /api/cite/document/items`        item data changed: `{items | itemKeys}`
//! - `POST /api/cite/document/bibliography` the document's bibliography
//! - `POST /api/cite/document/close`
//! - `POST /api/cite/document/style`        `{style, locale?}`: class (note / in-text), title,
//!   bibliography or not, numbered or not, and the locale a session runs with (no session)
//!
//! With `wantBibliography`, answers carry `bibliography` (one string) and, for citeproc-js and
//! citeproc-rs, `bibliographyDetail: {entries: [{ids, html, trailing?}], params}` (each entry's item ids,
//! the spaces the engine's plain text ends it with, and the style's layout settings) for word
//! processors' bibliography editors. A word processor takes an entry's ending from `trailing`,
//! never from the HTML's indentation.
//!
//! Every request names its session with `docId`, `style`, `locale` and `format` (the same four
//! values as when it was opened). Items come inline (`items`: Zotero or CSL-JSON, `id`/`key` =
//! the id clusters cite) and/or as library keys (`itemKeys`). A cluster is `{id, items: [{id,
//! locator?, label?, prefix?, suffix?, suppress-author?, author-only?}], noteIndex?, unsorted?}`
//! or a bare array of item ids. `pre` / `post` are `[[citationID, noteIndex], ...]`.
//!
//! An update for a session that is not open (evicted, closed, app restarted) or that names
//! citations it does not know answers `409 {code: "session-missing" | "session-stale"}`; the
//! client then sends the whole document to `POST /api/cite/document` again.

use std::collections::BTreeMap;
use std::collections::HashSet;

use serde_json::{Map, Value, json};
use zn_base::traits::SqlBackend;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_cite_format::{CiteCluster, CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::{
    CiteRuntime, CiteSessionErrorKind, CiteSessionKey, CiteSessionUpdate, ClusterRef,
    session_error_kind,
};
use zn_db::db::items::get_item_detail;

const PREFIX: &str = "/api/cite/document";

pub(crate) fn handle_cite_document_api(
    db: &dyn SqlBackend,
    rt: &CiteRuntime,
    req: &ApiRequest,
) -> Option<ApiResponse> {
    let path = req.path.as_str();
    let action = if path == PREFIX {
        ""
    } else {
        path.strip_prefix(PREFIX)?.strip_prefix('/')?
    };
    if !req.method.eq_ignore_ascii_case("POST") {
        return Some(json_resp(405, &json!({ "error": "use POST" })));
    }
    let body: Value = match serde_json::from_slice(req.body.as_deref().unwrap_or(&[])) {
        Ok(Value::Object(m)) => Value::Object(m),
        Ok(_) => return Some(bad("request body must be a JSON object")),
        Err(e) => return Some(bad(&format!("invalid JSON body: {e}"))),
    };
    Some(match action {
        "" => full(db, rt, &body),
        "update" => update(db, rt, &body),
        "remove" => remove(rt, &body),
        "items" => items_changed(db, rt, &body),
        "bibliography" => with_key(&body, true, |key| {
            match (
                rt.session_bibliography(&key),
                rt.session_bibliography_detail(&key),
            ) {
                (Ok(b), Ok(d)) => json_resp(
                    200,
                    &json!({ "bibliography": b, "bibliographyDetail": d }),
                ),
                (Err(e), _) | (_, Err(e)) => session_err(&e),
            }
        }),
        "style" => style(rt, &body),
        "close" => with_key(&body, true, |key| {
            json_resp(200, &json!({ "closed": rt.session_close(&key) }))
        }),
        _ => json_resp(404, &json!({ "error": "not found" })),
    })
}

fn json_resp(status: u16, value: &Value) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/json; charset=utf-8".to_owned(),
    );
    ApiResponse {
        status,
        headers,
        body: serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

fn bad(msg: &str) -> ApiResponse {
    json_resp(400, &json!({ "error": msg }))
}

fn session_err(err: &anyhow::Error) -> ApiResponse {
    match session_error_kind(err) {
        Some(CiteSessionErrorKind::Missing) => json_resp(
            409,
            &json!({ "error": "no citation session for this document", "code": "session-missing" }),
        ),
        Some(CiteSessionErrorKind::Stale) => json_resp(
            409,
            &json!({ "error": format!("{err:#}"), "code": "session-stale" }),
        ),
        Some(CiteSessionErrorKind::Bad) => bad(&format!("{err:#}")),
        None => json_resp(422, &json!({ "error": format!("{err:#}") })),
    }
}

fn str_field<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn session_key(body: &Value, doc_id: &str) -> CiteSessionKey {
    let format = match str_field(body, "format")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("text") => CiteOutputFormat::Text,
        _ => CiteOutputFormat::Html,
    };
    CiteSessionKey::new(
        doc_id,
        str_field(body, "style").unwrap_or("apa"),
        str_field(body, "locale"),
        format,
    )
}

fn with_key(
    body: &Value,
    required: bool,
    f: impl FnOnce(CiteSessionKey) -> ApiResponse,
) -> ApiResponse {
    match str_field(body, "docId") {
        Some(doc) => f(session_key(body, doc)),
        None if required => bad("docId is required"),
        None => f(session_key(body, "")),
    }
}

fn engine(rt: &CiteRuntime, body: &Value) -> CiteRuntimeEngine {
    match str_field(body, "engine")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("hayagriva") => CiteRuntimeEngine::Hayagriva,
        Some("citeproc-rs") | Some("citeproc_rs") => CiteRuntimeEngine::CiteprocRs,
        Some("citeproc-js") | Some("citeproc_js") | Some("citeproc") => CiteRuntimeEngine::CiteprocJs,
        // no engine named (or one we do not know): the app's choice
        _ => rt.document_engine(),
    }
}

fn want_bib(body: &Value, default: bool) -> bool {
    body.get("wantBibliography")
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

/// Inline `items` plus library items for `itemKeys` (a child item resolves to its parent, as
/// `/api/cite/format` does). Library items carry their key as `id`.
fn collect_items(db: &dyn SqlBackend, body: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = body
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen = HashSet::new();
    for k in body
        .get("itemKeys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(k) = k.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Ok(Some(det)) = get_item_detail(db, k) else {
            continue;
        };
        let det = match det
            .data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            Some(pk) => get_item_detail(db, pk).ok().flatten().unwrap_or(det),
            None => det,
        };
        let mut data: Map<String, Value> = det.data;
        // Clusters cite the key the client asked for, so a child (attachment) key still works.
        data.insert("key".to_owned(), Value::String(k.to_owned()));
        data.insert("id".to_owned(), Value::String(k.to_owned()));
        if seen.insert(k.to_owned()) {
            out.push(Value::Object(data));
        }
    }
    out
}

fn parse_cluster(v: &Value, idx: usize) -> Result<CiteCluster, String> {
    match v {
        Value::Array(ids) => {
            let ids: Vec<String> = ids
                .iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            Ok(CiteCluster::from_ids(format!("c{idx}"), &ids))
        }
        Value::Object(_) => {
            let mut c: CiteCluster = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid cluster {idx}: {e}"))?;
            if c.id.is_empty() {
                c.id = format!("c{idx}");
            }
            Ok(c)
        }
        _ => Err(format!("invalid cluster {idx}")),
    }
}

fn parse_refs(v: Option<&Value>, name: &str) -> Result<Vec<ClusterRef>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{name} must be an array"))?;
    arr.iter()
        .map(|e| match e {
            Value::Array(p) => {
                let id = p
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("invalid {name} entry"))?;
                let ni = p.get(1).and_then(Value::as_u64).unwrap_or(0) as u32;
                Ok((id.to_owned(), ni))
            }
            Value::String(id) => Ok((id.clone(), 0)),
            _ => Err(format!("invalid {name} entry")),
        })
        .collect()
}

fn update_json(u: &CiteSessionUpdate) -> Value {
    let mut v = serde_json::to_value(u).unwrap_or_else(|_| json!({}));
    if let Some(m) = v.as_object_mut() {
        let engine = match u.engine_used {
            CiteRuntimeEngine::CiteprocJs => "citeproc-js",
            CiteRuntimeEngine::Hayagriva => "hayagriva",
            CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
        };
        m.insert("engine".to_owned(), Value::String(engine.to_owned()));
    }
    v
}

/// `{style, locale?}` -> the style's class (note / in-text), title, whether it has a
/// bibliography, and the locale a session with it runs with.
fn style(rt: &CiteRuntime, body: &Value) -> ApiResponse {
    let id = str_field(body, "style").unwrap_or("apa");
    match rt.style_summary(id, str_field(body, "locale")) {
        Ok(s) => json_resp(200, &serde_json::to_value(s).unwrap_or_else(|_| json!({}))),
        Err(e) => json_resp(
            404,
            &json!({ "error": format!("{e:#}"), "code": "unknown-style" }),
        ),
    }
}

fn full(db: &dyn SqlBackend, rt: &CiteRuntime, body: &Value) -> ApiResponse {
    let clusters: Result<Vec<CiteCluster>, String> = body
        .get("clusters")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, c)| parse_cluster(c, i))
                .collect()
        })
        .unwrap_or_else(|| Ok(Vec::new()));
    let clusters = match clusters {
        Ok(c) => c,
        Err(e) => return bad(&e),
    };
    let uncited: Vec<String> = body
        .get("uncited")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let items = collect_items(db, body);
    let doc = str_field(body, "docId");
    let key = session_key(body, doc.unwrap_or(""));
    let started = std::time::Instant::now();
    let (engine, want) = (engine(rt, body), want_bib(body, true));
    // Without docId nothing is kept, and no open document session is evicted for it.
    let res = match doc {
        Some(_) => rt.session_open(&key, engine, &items, &clusters, &uncited, want),
        None => rt.format_document_once(&key, engine, &items, &clusters, &uncited, want),
    };
    match res {
        Ok(u) => {
            let mut v = update_json(&u);
            if let Some(m) = v.as_object_mut() {
                m.insert("session".to_owned(), Value::Bool(doc.is_some()));
                m.insert(
                    "elapsedMs".to_owned(),
                    json!(started.elapsed().as_secs_f64() * 1e3),
                );
            }
            json_resp(200, &v)
        }
        Err(e) => session_err(&e),
    }
}

fn update(db: &dyn SqlBackend, rt: &CiteRuntime, body: &Value) -> ApiResponse {
    with_key(body, true, |key| {
        let Some(raw) = body.get("cluster") else {
            return bad("cluster is required");
        };
        let cluster = match parse_cluster(raw, 0) {
            Ok(c) if raw.get("id").is_some() => c,
            Ok(_) => return bad("cluster.id is required"),
            Err(e) => return bad(&e),
        };
        let (pre, post) = match (
            parse_refs(body.get("pre"), "pre"),
            parse_refs(body.get("post"), "post"),
        ) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => return bad(&e),
        };
        let items = collect_items(db, body);
        match rt.session_update_citation(&key, &cluster, &pre, &post, &items, want_bib(body, false))
        {
            Ok(u) => json_resp(200, &update_json(&u)),
            Err(e) => session_err(&e),
        }
    })
}

fn remove(rt: &CiteRuntime, body: &Value) -> ApiResponse {
    with_key(body, true, |key| {
        let ids: Vec<String> = body
            .get("ids")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let order = match body.get("order") {
            None | Some(Value::Null) => None,
            Some(v) => match parse_refs(Some(v), "order") {
                Ok(o) => Some(o),
                Err(e) => return bad(&e),
            },
        };
        match rt.session_remove_citations(&key, &ids, order.as_deref(), want_bib(body, false)) {
            Ok(u) => json_resp(200, &update_json(&u)),
            Err(e) => session_err(&e),
        }
    })
}

fn items_changed(db: &dyn SqlBackend, rt: &CiteRuntime, body: &Value) -> ApiResponse {
    with_key(body, true, |key| {
        let items = collect_items(db, body);
        match rt.session_update_items(&key, &items, want_bib(body, false)) {
            Ok(u) => json_resp(200, &update_json(&u)),
            Err(e) => session_err(&e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn post(db: &dyn SqlBackend, rt: &CiteRuntime, path: &str, body: Value) -> (u16, Value) {
        let req = ApiRequest {
            method: "POST".into(),
            path: path.into(),
            query: Default::default(),
            headers: Default::default(),
            body: Some(body.to_string().into_bytes()),
        };
        let res = handle_cite_document_api(db, rt, &req).expect("handled");
        (res.status, serde_json::from_slice(&res.body).unwrap())
    }

    fn library() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").expect("memory library");
        for (key, family, year) in [
            ("AAAA1111", "Smith", "2020"),
            ("BBBB2222", "Jones", "2019"),
            ("CCCC3333", "Smith", "2020"),
        ] {
            let item = json!({
                "itemType": "journalArticle",
                "title": format!("Paper by {family} {key}"),
                "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": family }],
                "date": year,
                "publicationTitle": "Journal",
            });
            create_item(
                &db,
                item.as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    now_iso: Some("2026-01-01T00:00:00Z".into()),
                },
            )
            .expect("create item");
        }
        db
    }

    #[test]
    fn document_sessions_over_the_api() {
        let db = library();
        let rt = CiteRuntime::new();
        let mut engines = vec!["citeproc-rs", "hayagriva"];
        if zn_cite_runtime::discover_citeproc_js().is_some() {
            engines.push("citeproc-js");
        }
        for engine in engines {
            let base = json!({ "docId": format!("doc-{engine}"), "style": "apa", "format": "text", "engine": engine });
            let with = |extra: Value| {
                let mut v = base.clone();
                v.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                v
            };
            // full document (keeps the session because docId is given)
            let (st, full) = post(
                &db,
                &rt,
                "/api/cite/document",
                with(json!({
                    "itemKeys": ["AAAA1111", "BBBB2222", "CCCC3333"],
                    "clusters": [["AAAA1111"], { "id": "c9", "items": [{ "id": "BBBB2222" }] }],
                })),
            );
            assert_eq!(st, 200, "{full}");
            assert_eq!(full["citations"].as_array().unwrap().len(), 2);
            assert!(
                full["bibliography"]
                    .as_str()
                    .unwrap()
                    .contains("Paper by Smith")
            );
            assert_eq!(full["session"], true);

            // one new cluster at the end: only it (and clusters it disambiguates) come back
            let (st, up) = post(
                &db,
                &rt,
                "/api/cite/document/update",
                with(json!({
                    "cluster": { "id": "c3", "items": [{ "id": "CCCC3333" }] },
                    "pre": [["c1", 0], ["c1~2", 0]],
                })),
            );
            assert_eq!(st, 409, "unknown context citation is stale: {up}");
            assert_eq!(up["code"], "session-stale");

            // the stale request dropped the session: a correct update now reports it missing
            let (st, up) = post(
                &db,
                &rt,
                "/api/cite/document/update",
                with(json!({
                    "cluster": { "id": "c3", "items": [{ "id": "CCCC3333" }] },
                    "pre": [["c1", 0], ["c1", 0]],
                })),
            );
            assert_eq!(st, 409, "{up}");
            assert_eq!(up["code"], "session-missing");

            // re-open (the client's fallback), then update incrementally
            let (st, _) = post(
                &db,
                &rt,
                "/api/cite/document",
                with(json!({
                    "itemKeys": ["AAAA1111", "BBBB2222", "CCCC3333"],
                    "clusters": [{ "id": "c1", "items": [{ "id": "AAAA1111" }] }, { "id": "c2", "items": [{ "id": "BBBB2222" }] }],
                })),
            );
            assert_eq!(st, 200);
            let (st, up) = post(
                &db,
                &rt,
                "/api/cite/document/update",
                with(json!({
                    "cluster": { "id": "c3", "items": [{ "id": "CCCC3333" }] },
                    "pre": [["c1", 0], ["c2", 0]],
                    "itemKeys": ["CCCC3333"],
                    "wantBibliography": true,
                })),
            );
            assert_eq!(st, 200, "{up}");
            let changed: Vec<&str> = up["changes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["id"].as_str().unwrap())
                .collect();
            assert!(changed.contains(&"c3"), "{up}");
            // Smith 2020 twice: c1 gains a year suffix (2020a) in citeproc-js
            if engine == "citeproc-js" {
                assert!(
                    changed.contains(&"c1"),
                    "disambiguation re-renders c1: {up}"
                );
                assert_eq!(up["engine"], "citeproc-js");
            }
            assert_eq!(up["citationCount"], 3);
            assert!(up["bibliography"].as_str().unwrap().contains("CCCC3333"));

            let (st, rm) = post(
                &db,
                &rt,
                "/api/cite/document/remove",
                with(json!({ "ids": ["c2"], "order": [["c1", 0], ["c3", 0]] })),
            );
            assert_eq!(st, 200, "{rm}");
            assert_eq!(rm["removed"], json!(["c2"]));
            let (_, bib) = post(&db, &rt, "/api/cite/document/bibliography", base.clone());
            assert!(
                !bib["bibliography"].as_str().unwrap().contains("Jones"),
                "{bib}"
            );
            let (_, closed) = post(&db, &rt, "/api/cite/document/close", base.clone());
            assert_eq!(closed["closed"], true);
            let (st, _) = post(&db, &rt, "/api/cite/document/bibliography", base.clone());
            assert_eq!(st, 409);
        }
        // without docId nothing is kept
        let (st, one) = post(
            &db,
            &rt,
            "/api/cite/document",
            json!({ "style": "apa", "itemKeys": ["AAAA1111"], "clusters": [["AAAA1111"]] }),
        );
        assert_eq!(st, 200);
        assert_eq!(one["session"], false);
        let (st, _) = post(
            &db,
            &rt,
            "/api/cite/document/update",
            json!({ "cluster": { "id": "x", "items": [] } }),
        );
        assert_eq!(st, 400, "docId is required");
    }

    /// Requests without docId format the document without opening a session, so they never
    /// evict the documents that are open (the session cap is 4).
    #[test]
    fn one_off_documents_do_not_evict_open_sessions() {
        let db = library();
        let rt = CiteRuntime::new();
        let doc = |i: usize| json!({ "docId": format!("doc{i}"), "style": "ieee", "format": "text" });
        let with = |base: Value, extra: Value| {
            let mut v = base;
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let cap = zn_cite_runtime::cite_session::DEFAULT_SESSION_CAP;
        for i in 0..cap {
            let (st, out) = post(
                &db,
                &rt,
                "/api/cite/document",
                with(doc(i), json!({ "itemKeys": ["AAAA1111", "BBBB2222"], "clusters": [["AAAA1111"], ["BBBB2222"]] })),
            );
            assert_eq!(st, 200, "{out}");
            assert_eq!(out["session"], true);
        }
        for _ in 0..3 {
            let (st, one) = post(
                &db,
                &rt,
                "/api/cite/document",
                json!({ "style": "ieee", "format": "text", "itemKeys": ["CCCC3333"], "clusters": [["CCCC3333"]] }),
            );
            assert_eq!(st, 200, "{one}");
            assert_eq!(one["session"], false);
            assert_eq!(one["citations"].as_array().unwrap().len(), 1);
        }
        for i in 0..cap {
            let (st, bib) = post(&db, &rt, "/api/cite/document/bibliography", doc(i));
            assert_eq!(st, 200, "doc{i} was evicted: {bib}");
            assert!(bib["bibliography"].as_str().unwrap().contains("Jones"), "{bib}");
        }
    }
}
