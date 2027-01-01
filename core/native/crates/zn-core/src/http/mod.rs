//! Coarse HTTP request/response router (`ApiRequest -> ApiResponse`) shared by `zn-core-napi` and `zn-core-wasm`.
//! Keeps `/api/translate/*` and `/api/cite/*` in JS/Bun for upstream Zotero translators and `citeproc-js`.

use serde_json::Value;

pub use zn_base::http::*;

use crate::error::{CoreError, CoreResult};
use crate::traits::SqlBackend;
use crate::types::{ApiRequest, ApiResponse};
use crate::util::taskpane_cors::{apply_task_pane_cors, task_pane_origin, task_pane_preflight};

/// Coarse router handling core library API endpoints directly over `SqlBackend`.
/// Returns `None` for non-`/api` paths or routes handled by JS compatibility layers (`/api/translate/*`, `/api/cite/*`).
pub fn route_core_api(db: &dyn SqlBackend, req: &ApiRequest) -> Option<ApiResponse> {
    if !req.path.starts_with("/api/") && req.path != "/api" {
        return None;
    }
    if is_js_compat_route(&req.path) {
        return None;
    }
    if let Some(preflight) = task_pane_preflight(req) {
        return Some(preflight);
    }
    if let Some(rejected) = api_request_rejected(req) {
        return Some(rejected);
    }

    let origin = task_pane_origin(req);
    let mut res = match dispatch_inner(db, req) {
        Ok(Some(r)) => r,
        Ok(None) => return None,
        Err(e) => error_response(&e),
    };
    apply_task_pane_cors(&mut res, origin.as_deref());
    Some(res)
}

fn dispatch_inner(db: &dyn SqlBackend, req: &ApiRequest) -> CoreResult<Option<ApiResponse>> {
    let method = req.method.as_str();
    let path = req.path.as_str();

    if method == "GET" && path == "/api/schema" {
        return Ok(Some(json_response(200, crate::schema::get_schema())));
    }
    if method == "GET" && path == "/api/libraries" {
        let libs = crate::db::libraries::list_libraries(db, false)?;
        return Ok(Some(json_response(200, &libs)));
    }
    if method == "GET" && path == "/api/collections" {
        let lib = query_int(req, "library")?.unwrap_or(crate::db::libraries::USER_LIBRARY);
        let cols = crate::db::collections::list_collections(db, lib)?;
        return Ok(Some(json_response(200, &cols)));
    }
    if method == "POST" && path == "/api/collections" {
        let body = read_json_body(req)?;
        let name = body.get("name").and_then(Value::as_str).unwrap_or("");
        let parent_key = body.get("parentKey").and_then(Value::as_str);
        let lib = body.get("libraryId").and_then(Value::as_i64);
        let key = body.get("key").and_then(Value::as_str).map(str::to_owned);
        let c = crate::db::collections::create_collection(
            db,
            name,
            parent_key,
            lib,
            crate::db::collections::CreateCollectionOptions { key },
        )?;
        return Ok(Some(json_response(201, &c)));
    }
    if method == "GET" && path == "/api/tags" {
        let lib = query_int(req, "library")?.unwrap_or(crate::db::libraries::USER_LIBRARY);
        let tags = crate::db::tags::list_tags(db, lib)?;
        return Ok(Some(json_response(200, &tags)));
    }
    if method == "GET" && path == "/api/searches" {
        let list = crate::searches::store::list_saved_searches(db)?;
        return Ok(Some(json_response(200, &list)));
    }
    if method == "GET" && path == "/api/changes" {
        let since = query_int(req, "since")?.unwrap_or(0);
        let limit = query_int(req, "limit")?.map(|n| n.clamp(1, 5000) as usize);
        let lib = query_int(req, "library")?;
        let page = crate::changes::read_changes_since(db, since, limit, lib)?;
        return Ok(Some(json_response(200, &page)));
    }
    if method == "GET" && path == "/api/duplicates" {
        let lib = query_int(req, "library")?.unwrap_or(crate::db::libraries::USER_LIBRARY);
        let list = crate::duplicates::detect_duplicates(
            db,
            crate::duplicates::DetectOptions {
                library: Some(lib),
                ..Default::default()
            },
        )?;
        return Ok(Some(json_response(200, &list)));
    }
    if method == "GET" && path == "/api/search" {
        let q = req.query.get("q").map(String::as_str).unwrap_or("");
        let limit = query_int(req, "limit")?.map(|n| n.clamp(1, 500));
        let offset = query_int(req, "offset")?.map(|n| n.max(0));
        let lib = query_int(req, "library")?.unwrap_or(crate::db::libraries::USER_LIBRARY);
        let res = crate::search::fts::search_items(
            db,
            q,
            crate::search::fts::SearchOpts {
                limit,
                offset,
                library: Some(lib),
                ..Default::default()
            },
        )?;
        return Ok(Some(json_response(200, &res)));
    }
    if method == "GET" && path == "/api/items/lookup" {
        let param = |name: &str| {
            req.query
                .get(name)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        };
        let (url, canonical_url, doi, pmid, arxiv) = (
            param("url"),
            param("canonicalUrl"),
            param("doi"),
            param("pmid"),
            param("arxiv"),
        );
        if url.is_none()
            && canonical_url.is_none()
            && doi.is_none()
            && pmid.is_none()
            && arxiv.is_none()
        {
            return Err(CoreError::http(400, "url, doi, pmid, or arxiv is required"));
        }
        let library_id = match req.query.get("library") {
            Some(v) => Some(crate::db::libraries::resolve_library_str(db, Some(v.as_str()))?),
            None => None,
        };
        let mut item = crate::db::items::lookup_existing_item(
            db,
            &crate::db::items::LookupItemQuery {
                url: url.or(canonical_url),
                doi,
                pmid,
                arxiv,
                library_id,
            },
        )?;
        if item.is_none()
            && url.is_some()
            && let Some(canon) = canonical_url
            && url != Some(canon)
        {
            item = crate::db::items::lookup_existing_item(
                db,
                &crate::db::items::LookupItemQuery {
                    url: Some(canon),
                    doi: None,
                    pmid: None,
                    arxiv: None,
                    library_id,
                },
            )?;
        }
        return Ok(Some(json_response(
            200,
            &serde_json::json!({ "found": item.is_some(), "item": item }),
        )));
    }
    if method == "POST" && (path == "/api/add/url" || path == "/api/add/url/") {
        let body = read_json_body(req)?;
        let lib = match body.get("library") {
            Some(v) if !v.is_null() => {
                let resolved = if let Some(s) = v.as_str() {
                    crate::db::libraries::resolve_library_str(db, Some(s))?
                } else if let Some(n) = v.as_i64() {
                    crate::db::libraries::resolve_library_str(db, Some(&n.to_string()))?
                } else {
                    return Err(CoreError::http(400, "invalid library"));
                };
                Some(resolved)
            }
            _ => None,
        };
        let mut parsed: crate::additems::sources::AddByUrlRequest =
            serde_json::from_value(body).map_err(|e| CoreError::http(400, e.to_string()))?;
        if lib.is_some() {
            parsed.library_id = lib;
        }
        // Core/WASM router has no direct outbound HttpBackend: extract offline from the
        // supplied HTML (or synthesize a minimal stub when saving a bare URL/PDF tab).
        if parsed.html.as_deref().map(str::trim).unwrap_or("").is_empty() {
            let url = parsed
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::http(400, "url or html is required"))?;
            let title = parsed
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(url);
            parsed.html = Some(format!(
                "<!DOCTYPE html><html><head><title>{}</title></head><body></body></html>",
                escape_html_text(title)
            ));
        }
        parsed.enrich = Some(false);
        let res = crate::additems::sources::add_by_url(
            db,
            &crate::connector::handlers::DisabledHttpBackend,
            &parsed,
            None,
            &crate::references::sources::NetOptions::default(),
        )?;
        let status = if res.item.is_some() { 201 } else { 200 };
        return Ok(Some(json_response(status, &res)));
    }
    if method == "POST"
        && (path == "/api/add/identifier"
            || path == "/api/add/identifier/"
            || path == "/api/add/identifiers"
            || path == "/api/add/identifiers/")
    {
        // Core/WASM router has no outbound HttpBackend for Crossref/PubMed/OpenAlex lookup.
        return Ok(Some(json_response(
            501,
            &serde_json::json!({
                "error": "Identifier lookup requires Zinc Desktop or online access"
            }),
        )));
    }
    if method == "POST" && (path == "/api/items" || path == "/api/items/") {
        let body = read_json_body(req)?;
        let Some(obj) = body.as_object() else {
            return Err(CoreError::http(400, "JSON object body required"));
        };
        let Some(Value::Object(data)) = obj.get("data") else {
            return Err(CoreError::http(400, "data is required"));
        };
        let lib = match obj.get("library") {
            Some(Value::String(s)) => Some(crate::db::libraries::resolve_library_str(db, Some(s))?),
            Some(Value::Number(n)) => n.as_i64(),
            _ => None,
        };
        let detail = crate::db::items::create_item(
            db,
            data,
            lib,
            crate::db::items::CreateItemOptions::default(),
        )?;
        if let Some(k) = detail.data.get("key").and_then(Value::as_str) {
            let _ = crate::search::fts::index_item(db, k);
        }
        return Ok(Some(json_response(201, &detail)));
    }
    if let Some(rest) = path.strip_prefix("/api/items/") {
        let trimmed = rest.trim_end_matches('/');
        if method == "PATCH" && !trimmed.is_empty() && !trimmed.contains('/') {
            let body = read_json_body(req)?;
            let Some(obj) = body.as_object() else {
                return Err(CoreError::http(400, "JSON object body required"));
            };
            let data = match obj.get("data") {
                Some(Value::Object(d)) => d,
                _ => return Err(CoreError::http(400, "data is required")),
            };
            let detail = crate::db::items::patch_item(db, trimmed, data)?;
            let _ = crate::search::fts::index_item(db, trimmed);
            return Ok(Some(json_response(200, &detail)));
        }
        if method == "POST"
            && let Some(item_key) = trimmed.strip_suffix("/tags")
            && !item_key.is_empty()
            && !item_key.contains('/')
        {
            let body = read_json_body(req)?;
            let tags: Vec<String> = body
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if !tags.is_empty() {
                crate::db::tags::add_tags(db, item_key, &tags)?;
                let _ = crate::search::fts::index_item(db, item_key);
            }
            let detail = crate::db::items::get_item_detail(db, item_key)?
                .ok_or_else(|| CoreError::http(404, "item not found"))?;
            return Ok(Some(json_response(200, &detail)));
        }
    }
    if method == "POST"
        && let Some(rest) = path.strip_prefix("/api/collections/")
        && let Some(col_key) = rest.trim_end_matches('/').strip_suffix("/items")
        && !col_key.is_empty()
        && !col_key.contains('/')
    {
        let body = read_json_body(req)?;
        // `keys` as in Zinc on the desktop; `itemKeys` is the older name here.
        let keys = body.get("keys").or_else(|| body.get("itemKeys")).and_then(Value::as_array);
        let Some(keys) = keys else {
            return Err(CoreError::http(400, "keys must be an array of item keys"));
        };
        let item_keys: Vec<String> = keys
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !item_keys.is_empty() {
            crate::db::collections::add_items_to_collection(db, col_key, &item_keys)?;
        }
        return Ok(Some(json_response(200, &serde_json::json!({ "ok": true }))));
    }
    Ok(None)
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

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
    fn js_compat_routes_bypass_native_router() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(route_core_api(&db, &req("POST", "/api/translate/url")).is_none());
        assert!(route_core_api(&db, &req("POST", "/api/cite/bibliography")).is_none());
        assert!(route_core_api(&db, &req("GET", "/other")).is_none());
    }

    #[test]
    fn rejects_non_loopback_host_and_csrf_content_type() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut r = req("GET", "/api/schema");
        r.headers.insert("Host".into(), "evil.example.com".into());
        assert_eq!(route_core_api(&db, &r).unwrap().status, 403);

        let mut r2 = req("POST", "/api/collections");
        r2.headers.insert("Content-Type".into(), "text/plain".into());
        r2.body = Some(br#"{"name":"x"}"#.to_vec());
        assert_eq!(route_core_api(&db, &r2).unwrap().status, 415);
    }

    #[test]
    fn routes_schema_and_collections() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let res = route_core_api(&db, &req("GET", "/api/schema")).unwrap();
        assert_eq!(res.status, 200);

        let mut create = req("POST", "/api/collections");
        create
            .headers
            .insert("Content-Type".into(), "application/json".into());
        create.body = Some(br#"{"name":"Reading List"}"#.to_vec());
        let created = route_core_api(&db, &create).unwrap();
        assert_eq!(created.status, 201);

        let list = route_core_api(&db, &req("GET", "/api/collections")).unwrap();
        assert_eq!(list.status, 200);
        let parsed: Value = serde_json::from_slice(&list.body).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 1);
    }

    fn get_lookup(db: &RusqliteBackend, query: &[(&str, &str)]) -> (u16, Value) {
        let mut r = req("GET", "/api/items/lookup");
        for (k, v) in query {
            r.query.insert((*k).to_owned(), (*v).to_owned());
        }
        let res = route_core_api(db, &r).expect("/api/items/lookup must be routed");
        let json: Value = serde_json::from_slice(&res.body).unwrap();
        (res.status, json)
    }

    #[test]
    fn items_lookup_finds_an_existing_item_by_each_identifier() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        crate::db::items::create_item(
            &db,
            serde_json::json!({
                "itemType": "journalArticle",
                "title": "Already saved",
                "DOI": "10.1000/saved.1",
                "url": "https://journal.example/saved",
                "extra": "PMID: 4242\narXiv:2401.01234"
            })
            .as_object()
            .unwrap(),
            None,
            crate::db::items::CreateItemOptions {
                key: Some("SAVED001".into()),
                ..Default::default()
            },
        )
        .unwrap();

        for query in [
            ("doi", "https://doi.org/10.1000/SAVED.1"),
            ("pmid", "PMID:4242"),
            ("arxiv", "https://arxiv.org/abs/2401.01234v2"),
            ("url", "http://www.journal.example/saved/?utm_source=x#top"),
        ] {
            let (st, j) = get_lookup(&db, &[query]);
            assert_eq!(st, 200, "{query:?}");
            assert_eq!(j["found"], true, "{query:?}");
            assert_eq!(j["item"]["key"], "SAVED001", "{query:?}");
        }

        let (st, j) = get_lookup(&db, &[("doi", "10.1000/other")]);
        assert_eq!(st, 200);
        assert_eq!(j, serde_json::json!({ "found": false, "item": null }));
        assert_eq!(get_lookup(&db, &[]).0, 400);
        assert_eq!(get_lookup(&db, &[("doi", "10.1000/saved.1"), ("library", "999")]).0, 404);
    }

    fn post_add_url(db: &RusqliteBackend, payload: Value) -> (u16, Value) {
        let mut r = req("POST", "/api/add/url");
        r.headers
            .insert("Content-Type".into(), "application/json".into());
        r.body = Some(serde_json::to_vec(&payload).unwrap());
        let res = route_core_api(db, &r).expect("/api/add/url must be routed");
        let json: Value = serde_json::from_slice(&res.body).unwrap();
        (res.status, json)
    }

    #[test]
    fn add_url_parses_bbc_wikipedia_and_lancet_html_offline() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        // 1. BBC News (JSON-LD NewsArticle + OpenGraph)
        let bbc_html = r#"<!DOCTYPE html><html><head>
            <title>Breakthrough in battery storage - BBC News</title>
            <meta property="og:site_name" content="BBC News">
            <script type="application/ld+json">{
              "@context": "https://schema.org",
              "@type": "NewsArticle",
              "headline": "Breakthrough in battery storage",
              "author": [{"@type": "Person", "name": "Jane Reporter"}],
              "datePublished": "2026-11-15T09:30:00Z",
              "publisher": {"@type": "Organization", "name": "BBC News"},
              "description": "Engineers announce a new solid-state grid battery."
            }</script>
        </head><body><article><h1>Breakthrough in battery storage</h1></article></body></html>"#;
        let (st, bbc) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://www.bbc.co.uk/news/articles/c1234567890o",
                "html": bbc_html,
                "tags": ["energy", "news"]
            }),
        );
        assert_eq!(st, 201);
        assert_eq!(bbc["item"]["data"]["itemType"], "newspaperArticle");
        assert_eq!(bbc["item"]["data"]["title"], "Breakthrough in battery storage");
        assert_eq!(bbc["item"]["data"]["publicationTitle"], "BBC News");
        assert_eq!(bbc["tagsApplied"], true);

        // 2. Wikipedia (encyclopediaArticle)
        let wiki_html = r#"<!DOCTYPE html><html><head>
            <title>Mitochondrion - Wikipedia</title>
            <link rel="canonical" href="https://en.wikipedia.org/wiki/Mitochondrion">
            <meta property="og:title" content="Mitochondrion">
        </head><body><h1 id="firstHeading">Mitochondrion</h1><p>A mitochondrion is an organelle.</p></body></html>"#;
        let (st, wiki) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://en.wikipedia.org/wiki/Mitochondrion",
                "html": wiki_html
            }),
        );
        assert_eq!(st, 201);
        assert_eq!(wiki["item"]["data"]["itemType"], "encyclopediaArticle");
        assert_eq!(wiki["item"]["data"]["title"], "Mitochondrion");

        // 3. The Lancet (Highwire Press citation_* scholarly metadata)
        let lancet_html = r#"<!DOCTYPE html><html><head>
            <title>Global health outcomes - The Lancet</title>
            <meta name="citation_title" content="Global health outcomes in 2026">
            <meta name="citation_author" content="Smith, Alice">
            <meta name="citation_author" content="Patel, Raj">
            <meta name="citation_journal_title" content="The Lancet">
            <meta name="citation_publication_date" content="2026/05/10">
            <meta name="citation_volume" content="407">
            <meta name="citation_issue" content="10540">
            <meta name="citation_firstpage" content="1200">
            <meta name="citation_lastpage" content="1212">
            <meta name="citation_doi" content="10.1016/S0140-6736(26)00123-4">
            <meta name="citation_pdf_url" content="https://www.thelancet.com/pdfs/journals/lancet/PIIS0140-6736(26)00123-4.pdf">
        </head><body></body></html>"#;
        let (st, lancet) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
                "html": lancet_html
            }),
        );
        assert_eq!(st, 201);
        assert_eq!(lancet["item"]["data"]["itemType"], "journalArticle");
        assert_eq!(lancet["item"]["data"]["title"], "Global health outcomes in 2026");
        assert_eq!(lancet["item"]["data"]["publicationTitle"], "The Lancet");
        assert_eq!(lancet["item"]["data"]["DOI"], "10.1016/s0140-6736(26)00123-4");
        assert_eq!(lancet["item"]["data"]["volume"], "407");
        assert_eq!(lancet["item"]["data"]["pages"], "1200-1212");
        assert_eq!(
            lancet["pdfUrl"],
            "https://www.thelancet.com/pdfs/journals/lancet/PIIS0140-6736(26)00123-4.pdf"
        );
        assert_eq!(lancet["item"]["data"]["creators"].as_array().unwrap().len(), 2);

        // 4. Bare URL/PDF save without HTML succeeds offline using title fallback
        let (st, pdf) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://example.org/paper.pdf",
                "title": "Sample Paper PDF",
                "pdfUrl": "https://example.org/paper.pdf"
            }),
        );
        assert_eq!(st, 201);
        assert_eq!(pdf["item"]["data"]["title"], "Sample Paper PDF");
        assert_eq!(pdf["pdfUrl"], "https://example.org/paper.pdf");

        // 5. Re-saving the same Lancet DOI deduplicates via existingKey (HTTP 200)
        let lancet_key = lancet["item"]["data"]["key"].as_str().unwrap().to_owned();
        let (st, dup) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
                "html": lancet_html
            }),
        );
        assert_eq!(st, 200);
        assert!(dup["item"].is_null());
        assert_eq!(dup["existingKey"], lancet_key);

        // 6. Collection assignment + empty payload validation across route_core_api
        let mut create_col = req("POST", "/api/collections");
        create_col
            .headers
            .insert("Content-Type".into(), "application/json".into());
        create_col.body = Some(br#"{"name":"Reading"}"#.to_vec());
        let col_res = route_core_api(&db, &create_col).unwrap();
        let col_json: Value = serde_json::from_slice(&col_res.body).unwrap();
        let col_key = col_json["key"].as_str().unwrap().to_owned();

        let (st, in_col) = post_add_url(
            &db,
            serde_json::json!({
                "url": "https://en.wikipedia.org/wiki/Ribosome",
                "html": "<!DOCTYPE html><html><head><title>Ribosome - Wikipedia</title></head><body></body></html>",
                "collectionKey": col_key
            }),
        );
        assert_eq!(st, 201);
        assert_eq!(in_col["item"]["data"]["itemType"], "encyclopediaArticle");
        assert_eq!(in_col["item"]["collections"], serde_json::json!([col_key]));

        for (body, status) in [
            (serde_json::json!({ "keys": [lancet_key] }), 200),
            (serde_json::json!({ "itemKeys": [lancet_key] }), 200),
            (serde_json::json!({}), 400),
        ] {
            db.execute("DELETE FROM collection_items", &[]).unwrap();
            let mut add = req("POST", &format!("/api/collections/{col_key}/items"));
            add.headers.insert("Content-Type".into(), "application/json".into());
            add.body = Some(body.to_string().into_bytes());
            assert_eq!(route_core_api(&db, &add).unwrap().status, status, "{body}");
            let added = db.query_rows("SELECT item_key FROM collection_items", &[]).unwrap();
            assert_eq!(added.len(), usize::from(status == 200), "{body}");
        }

        let (st_bad, _) = post_add_url(&db, serde_json::json!({}));
        assert_eq!(st_bad, 400);
    }

    #[test]
    fn add_identifier_returns_501_without_http_backend() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for path in [
            "/api/add/identifier",
            "/api/add/identifier/",
            "/api/add/identifiers",
        ] {
            let mut r = req("POST", path);
            r.headers
                .insert("Content-Type".into(), "application/json".into());
            r.body = Some(br#"{"text":"10.1038/s41586-020-2649-2"}"#.to_vec());
            let res = route_core_api(&db, &r).expect("/api/add/identifier must be routed");
            assert_eq!(res.status, 501, "expected 501 for {path}");
            let json: Value = serde_json::from_slice(&res.body).unwrap();
            assert_eq!(
                json["error"],
                "Identifier lookup requires Zinc Desktop or online access"
            );
        }
    }
}
