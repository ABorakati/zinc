//! UI <-> core bridge for the Connector and the Word sidebar, under `/api/ui/` (`core/src/connector/ui.ts`).

use serde_json::{json, Value};

use crate::connector::state::{current_epoch_ms, is_valid_key_token, ConnectorState, RevealOpen};
use zn_base::error::CoreResult;
use zn_base::http::{json_response, read_json_body};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};

fn content_rank(ct: Option<&str>) -> u8 {
    let lower = ct.unwrap_or("").to_ascii_lowercase();
    if lower.contains("pdf") {
        0
    } else if lower.contains("epub") {
        1
    } else if lower.contains("html") {
        2
    } else {
        9
    }
}

/// The attachment a reader can open: `asked` when it has a file, else the item's first PDF, then EPUB, then HTML snapshot.
fn readable_attachment(
    db: &dyn SqlBackend,
    asked: Option<&str>,
    parent: &str,
) -> CoreResult<Option<RevealOpen>> {
    let rows = db.query_rows(
        "SELECT i.key, i.title, a.content_type FROM items i JOIN attachments a ON a.item_key = i.key
         WHERE i.parent_key = ? AND i.deleted = 0 AND a.link_mode IN ('imported_file', 'imported_url', 'linked_file')",
        &[SqlValue::Text(parent.to_owned())],
    )?;

    struct Candidate {
        key: String,
        title: String,
        rank: u8,
    }

    let mut candidates: Vec<Candidate> = rows
        .into_iter()
        .filter_map(|r| {
            let key = r.get_str("key")?.to_owned();
            if let Some(a) = asked {
                if key != a {
                    return None;
                }
            }
            let rank = content_rank(r.get_str("content_type"));
            if rank >= 9 {
                return None;
            }
            let title = r.get_str("title").unwrap_or("").to_owned();
            Some(Candidate { key, title, rank })
        })
        .collect();

    candidates.sort_by_key(|c| c.rank);
    Ok(candidates.into_iter().next().map(|c| RevealOpen {
        key: c.key,
        title: c.title,
    }))
}

pub fn handle_ui_api_at(
    db: &dyn SqlBackend,
    state: &ConnectorState,
    req: &ApiRequest,
    now_ms: i64,
) -> Option<ApiResponse> {
    let pathname = req.path.split('?').next().unwrap_or(&req.path);
    if pathname != "/api/ui/selection" && pathname != "/api/ui/reveal" {
        return None;
    }

    if pathname == "/api/ui/reveal" {
        if req.method != "POST" {
            return Some(json_response(
                405,
                &json!({ "error": "method not allowed" }),
            ));
        }
        let Ok(body) = read_json_body(req) else {
            return Some(json_response(400, &json!({ "error": "invalid JSON body" })));
        };
        let Some(key) = body.get("key").and_then(Value::as_str) else {
            return Some(json_response(400, &json!({ "error": "key required" })));
        };
        if !is_valid_key_token(key) {
            return Some(json_response(400, &json!({ "error": "key required" })));
        }

        let asked_rows = match db.query_rows(
            "SELECT key, title, parent_key, deleted FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        ) {
            Ok(r) => r,
            Err(e) => return Some(json_response(500, &json!({ "error": e.to_string() }))),
        };
        let Some(asked) = asked_rows.first() else {
            return Some(json_response(404, &json!({ "error": "item not found" })));
        };
        let asked_key = asked.get_str("key").unwrap_or(key).to_owned();
        let asked_parent = asked
            .get_str("parent_key")
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let target_rows = if let Some(ref pk) = asked_parent {
            match db.query_rows(
                "SELECT key, title, parent_key, deleted FROM items WHERE key = ?",
                &[SqlValue::Text(pk.clone())],
            ) {
                Ok(r) => r,
                Err(e) => return Some(json_response(500, &json!({ "error": e.to_string() }))),
            }
        } else {
            asked_rows
        };
        let Some(row) = target_rows.first() else {
            return Some(json_response(404, &json!({ "error": "item not found" })));
        };
        if row.get_i64("deleted").unwrap_or(0) != 0 {
            return Some(json_response(404, &json!({ "error": "item not found" })));
        }

        let row_key = row.get_str("key").unwrap_or("").to_owned();
        let row_title = row.get_str("title").unwrap_or("").to_owned();
        let open = if body.get("open") == Some(&Value::Bool(true)) {
            let asked_child = if asked_parent.is_some() {
                Some(asked_key.as_str())
            } else {
                None
            };
            match readable_attachment(db, asked_child, &row_key) {
                Ok(o) => o,
                Err(e) => return Some(json_response(500, &json!({ "error": e.to_string() }))),
            }
        } else {
            None
        };

        let r = state.request_reveal_at(&row_key, &row_title, open, now_ms);
        return Some(json_response(
            200,
            &json!({
                "ok": true,
                "rev": state.get_rev(),
                "seq": r.seq,
                "opened": r.open.as_ref().map(|o| &o.key),
            }),
        ));
    }

    if req.method == "GET" {
        let ext = db
            .query_rows("PRAGMA data_version", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("data_version")))
            .unwrap_or(0);
        return Some(json_response(
            200,
            &json!({
                "selection": state.get_selection(),
                "rev": state.get_rev(),
                "ext": ext,
                "reveal": state.get_reveal(),
            }),
        ));
    }

    if req.method != "POST" {
        return Some(json_response(
            405,
            &json!({ "error": "method not allowed" }),
        ));
    }
    let Ok(body) = read_json_body(req) else {
        return Some(json_response(400, &json!({ "error": "invalid JSON body" })));
    };
    if !state.set_selection(&body) {
        return Some(json_response(400, &json!({ "error": "invalid selection" })));
    }
    Some(json_response(
        200,
        &json!({ "ok": true, "rev": state.get_rev() }),
    ))
}

pub fn handle_ui_api(
    db: &dyn SqlBackend,
    state: &ConnectorState,
    req: &ApiRequest,
) -> Option<ApiResponse> {
    handle_ui_api_at(db, state, req, current_epoch_ms())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::Map;
    use std::collections::BTreeMap;
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn ui_req(method: &str, path: &str, body: Option<&[u8]>) -> ApiRequest {
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/json".into());
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers,
            body: body.map(|b| b.to_vec()),
        }
    }

    #[test]
    fn reveal_and_selection_match_ts_tests() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let state = ConnectorState::new();

        // Selection starts without a reveal
        let sel0 = handle_ui_api(&db, &state, &ui_req("GET", "/api/ui/selection", None)).unwrap();
        assert_eq!(sel0.status, 200);
        let j0: Value = serde_json::from_slice(&sel0.body).unwrap();
        assert!(j0.get("reveal").unwrap().is_null());

        let parent_input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "journalArticle",
            "title": "Reveal with open"
        }))
        .unwrap();
        let parent = create_item(&db, &parent_input, None, CreateItemOptions::default()).unwrap();
        let parent_key = parent
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();

        let html_input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "attachment",
            "parentItem": parent_key,
            "title": "Snapshot",
            "linkMode": "imported_url",
            "contentType": "text/html"
        }))
        .unwrap();
        let html = create_item(&db, &html_input, None, CreateItemOptions::default()).unwrap();
        let html_key = html
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();

        let pdf_input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "attachment",
            "parentItem": parent_key,
            "title": "Full Text PDF",
            "linkMode": "imported_file",
            "contentType": "application/pdf"
        }))
        .unwrap();
        let pdf = create_item(&db, &pdf_input, None, CreateItemOptions::default()).unwrap();
        let pdf_key = pdf
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();

        // Reveal with open: true picks PDF
        let r1 = handle_ui_api_at(
            &db,
            &state,
            &ui_req(
                "POST",
                "/api/ui/reveal",
                Some(format!(r#"{{"key":"{parent_key}","open":true}}"#).as_bytes()),
            ),
            12345,
        )
        .unwrap();
        assert_eq!(r1.status, 200);
        let b1: Value = serde_json::from_slice(&r1.body).unwrap();
        assert_eq!(b1["opened"], pdf_key);
        assert_eq!(b1["seq"], 1);

        // Asking specifically for the HTML child opens HTML
        let r2 = handle_ui_api_at(
            &db,
            &state,
            &ui_req(
                "POST",
                "/api/ui/reveal",
                Some(format!(r#"{{"key":"{html_key}","open":true}}"#).as_bytes()),
            ),
            12346,
        )
        .unwrap();
        assert_eq!(r2.status, 200);
        let b2: Value = serde_json::from_slice(&r2.body).unwrap();
        assert_eq!(b2["opened"], html_key);
        assert_eq!(b2["seq"], 2);

        // Errors: 404, 400, 405
        assert_eq!(
            handle_ui_api(
                &db,
                &state,
                &ui_req("POST", "/api/ui/reveal", Some(br#"{"key":"ZZZZZZZZ"}"#))
            )
            .unwrap()
            .status,
            404
        );
        assert_eq!(
            handle_ui_api(
                &db,
                &state,
                &ui_req("POST", "/api/ui/reveal", Some(br#"{"key":"../x"}"#))
            )
            .unwrap()
            .status,
            400
        );
        assert_eq!(
            handle_ui_api(
                &db,
                &state,
                &ui_req("POST", "/api/ui/reveal", Some(b"not json"))
            )
            .unwrap()
            .status,
            400
        );
        assert_eq!(
            handle_ui_api(&db, &state, &ui_req("GET", "/api/ui/reveal", None))
                .unwrap()
                .status,
            405
        );

        // Selection POST
        assert_eq!(
            handle_ui_api(
                &db,
                &state,
                &ui_req("POST", "/api/ui/selection", Some(br#"{"kind":"trash"}"#))
            )
            .unwrap()
            .status,
            200
        );
        assert_eq!(
            handle_ui_api(
                &db,
                &state,
                &ui_req("POST", "/api/ui/selection", Some(br#"{"kind":"bogus"}"#))
            )
            .unwrap()
            .status,
            400
        );
    }
}
