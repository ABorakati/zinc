//! Pure HTTP request/response helpers and CSRF/Host/Origin guard shared across Zinc crates.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{CoreError, CoreResult};
use crate::types::{ApiRequest, ApiResponse};
use crate::util::taskpane_cors::is_task_pane_origin;

pub fn header<'a>(req: &'a ApiRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub fn json_response<T: Serialize>(status: u16, body: &T) -> ApiResponse {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), "application/json; charset=utf-8".to_owned());
    ApiResponse {
        status,
        headers,
        body: bytes,
    }
}

pub fn text_response(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), content_type.to_owned());
    ApiResponse {
        status,
        headers,
        body: body.into(),
    }
}

pub fn no_content() -> ApiResponse {
    ApiResponse {
        status: 204,
        headers: BTreeMap::new(),
        body: Vec::new(),
    }
}

pub fn error_response(err: &CoreError) -> ApiResponse {
    match err {
        CoreError::Http { status, code, message } => {
            if let Some(c) = code {
                json_response(*status, &json!({ "error": message, "code": c }))
            } else {
                json_response(*status, &json!({ "error": message }))
            }
        }
        CoreError::InvalidInput(msg) => json_response(400, &json!({ "error": msg })),
        CoreError::Unsupported(msg) => json_response(501, &json!({ "error": msg })),
        other => json_response(500, &json!({ "error": other.to_string() })),
    }
}

pub fn read_json_body(req: &ApiRequest) -> CoreResult<Value> {
    let Some(bytes) = req.body.as_deref() else {
        return Err(CoreError::http(400, "invalid JSON body"));
    };
    serde_json::from_slice(bytes).map_err(|_| CoreError::http(400, "invalid JSON body"))
}

pub fn query_int(req: &ApiRequest, key: &str) -> CoreResult<Option<i64>> {
    let Some(raw) = req.query.get(key) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<i64>()
        .map(Some)
        .map_err(|_| CoreError::http(400, format!("invalid number: {raw}")))
}

pub fn query_bool(req: &ApiRequest, key: &str) -> bool {
    matches!(
        req.query.get(key).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Returns `true` for routes intentionally retained in JS/Bun for upstream Zotero ecosystem compatibility.
pub fn is_js_compat_route(path: &str) -> bool {
    path == "/api/translate"
        || path.starts_with("/api/translate/")
        || path == "/api/cite"
        || path.starts_with("/api/cite/")
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let bare = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(bare, "localhost" | "127.0.0.1" | "::1")
}

/// CSRF / Host / Origin guard matching Zinc's local API server (`core/src/server.ts`).
pub fn api_request_rejected(req: &ApiRequest) -> Option<ApiResponse> {
    if let Some(host) = header(req, "host")
        && !is_loopback_host(host)
    {
        return Some(json_response(403, &json!({ "error": "forbidden host" })));
    }
    if let Some(origin) = header(req, "origin") {
        let lower = origin.to_ascii_lowercase();
        let ok = lower.starts_with("http://localhost:")
            || lower.starts_with("http://127.0.0.1:")
            || lower.starts_with("http://[::1]:")
            || lower == "http://localhost"
            || lower == "http://127.0.0.1"
            || lower.starts_with("chrome-extension://")
            || lower.starts_with("moz-extension://")
            || is_task_pane_origin(Some(origin));
        if !ok {
            return Some(json_response(403, &json!({ "error": "forbidden origin" })));
        }
    }
    let method = req.method.to_ascii_uppercase();
    if matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
        if let Some(ct) = header(req, "content-type") {
            let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if matches!(
                media.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            ) {
                return Some(json_response(
                    415,
                    &json!({ "error": "unsupported content type" }),
                ));
            }
        }
    }
    None
}
