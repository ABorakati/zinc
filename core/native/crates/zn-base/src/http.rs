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
    let host = host.trim().to_ascii_lowercase();
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let Some((address, suffix)) = rest.split_once(']') else {
            return false;
        };
        let port = if suffix.is_empty() {
            None
        } else if let Some(port) = suffix.strip_prefix(':') {
            Some(port)
        } else {
            return false;
        };
        (address, port)
    } else if let Some((name, port)) = host.split_once(':') {
        if port.contains(':') {
            return false;
        }
        (name, Some(port))
    } else {
        (host.as_str(), None)
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
        && port.map_or(true, |port| !port.is_empty() && port.parse::<u16>().is_ok())
}

fn is_internal_api_path(path: &str) -> bool {
    path == "/api/internal" || path.starts_with("/api/internal/")
}

/// Returns `true` for a browser extension origin (`chrome-extension://<id>`,
/// `moz-extension://<id>`, `safari-web-extension://<id>`, or `ms-browser-extension://<id>`)
/// with a non-empty host and no path or whitespace.
pub fn is_extension_origin(origin: Option<&str>) -> bool {
    let Some(orig) = origin.map(str::trim) else {
        return false;
    };
    let Some((scheme, rest)) = orig.split_once("://") else {
        return false;
    };
    let scheme_ok = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "chrome-extension"
            | "moz-extension"
            | "safari-web-extension"
            | "ms-browser-extension"
    );
    scheme_ok && !rest.is_empty() && !rest.contains('/') && !rest.chars().any(char::is_whitespace)
}

/// CSRF / Host / Origin guard matching Zinc's local API server (`core/src/server.ts`). It covers
/// every path, known or not. Only the headers and whether there is a body are looked at, so a
/// server can run it before it reads the body.
pub fn api_request_rejected(req: &ApiRequest) -> Option<ApiResponse> {
    // A browser puts the name it looked up into `Host`, so this is what stops a web page whose
    // name was re-pointed at 127.0.0.1 (DNS rebinding).
    if let Some(host) = header(req, "host")
        && !is_loopback_host(host)
    {
        return Some(json_response(403, &json!({ "error": "forbidden host" })));
    }

    // Connector handlers apply their stricter extension-origin browser guard after this
    // host check. Keep their supported extension origins available to that guard.
    if req.path == "/connector" || req.path.starts_with("/connector/") {
        return None;
    }

    let method = req.method.to_ascii_uppercase();
    let safe_method = matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS");
    if let Some(origin) = header(req, "origin") {
        let same_origin = header(req, "host")
            .map(|host| format!("http://{host}").eq_ignore_ascii_case(origin.trim()))
            .unwrap_or(false);
        let api_non_internal =
            (req.path == "/api" || req.path.starts_with("/api/")) && !is_internal_api_path(&req.path);
        let task_pane_post = method == "POST"
            && api_non_internal
            && is_task_pane_origin(Some(origin));
        let extension_write = matches!(method.as_str(), "POST" | "PATCH")
            && api_non_internal
            && is_extension_origin(Some(origin));
        if !safe_method && !same_origin && !task_pane_post && !extension_write {
            return Some(json_response(403, &json!({ "error": "forbidden origin" })));
        }
    }

    if matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
        && req.body.is_some()
    {
        let media = header(req, "content-type")
            .and_then(|value| value.split(';').next())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media != "application/json" {
            return Some(json_response(
                415,
                &json!({ "error": "unsupported content type" }),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, host: &str, origin: Option<&str>, content_type: Option<&str>) -> ApiRequest {
        let mut headers = BTreeMap::new();
        headers.insert("host".to_owned(), host.to_owned());
        if let Some(origin) = origin {
            headers.insert("origin".to_owned(), origin.to_owned());
        }
        if let Some(content_type) = content_type {
            headers.insert("content-type".to_owned(), content_type.to_owned());
        }
        ApiRequest {
            method: method.to_owned(),
            path: "/api/items".to_owned(),
            query: BTreeMap::new(),
            headers,
            body: (method != "GET").then(|| b"{}".to_vec()),
        }
    }
    #[test]
    fn rejects_lookalike_hosts_on_each_protected_route_family() {
        for path in [
            "/api/items",
            "/mcp",
            "/connector/saveItems",
            "/better-bibtex/rpc",
        ] {
            let mut req = request("GET", "localhost.evil.example:23120", None, None);
            req.path = path.to_owned();
            assert_eq!(
                api_request_rejected(&req).unwrap().status,
                403,
                "route family {path}"
            );
        }
    }

    #[test]
    fn rejects_lookalike_hosts_on_routes_outside_the_api_too() {
        for path in [
            "/reader/snapshot",
            "/reader/asset",
            "/zotero-next/integration/dialogs",
            "/no-such-route",
        ] {
            let mut req = request("GET", "attacker.example:23119", None, None);
            req.path = path.to_owned();
            assert_eq!(api_request_rejected(&req).map(|r| r.status), Some(403), "{path}");
        }
    }

    #[test]
    fn rejects_lookalike_hosts_and_foreign_origin_ports() {
        let lookalike = request("GET", "localhost.evil.example:23120", None, None);
        assert_eq!(api_request_rejected(&lookalike).unwrap().status, 403);

        let foreign_port = request(
            "POST",
            "127.0.0.1:23120",
            Some("http://127.0.0.1:3000"),
            Some("application/json"),
        );
        assert_eq!(api_request_rejected(&foreign_port).unwrap().status, 403);
    }

    #[test]
    fn requires_json_for_mutating_bodies_and_allows_same_origin() {
        let form = request(
            "POST",
            "127.0.0.1:23120",
            Some("http://127.0.0.1:23120"),
            Some("application/x-www-form-urlencoded"),
        );
        assert_eq!(api_request_rejected(&form).unwrap().status, 415);

        let json = request(
            "POST",
            "127.0.0.1:23120",
            Some("http://127.0.0.1:23120"),
            Some("application/json; charset=utf-8"),
        );
        assert!(api_request_rejected(&json).is_none());
    }

    #[test]
    fn allows_extension_origin_posts_on_public_api_but_blocks_internal_and_web_origins() {
        for origin in [
            "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol",
            "moz-extension://1234-5678-abcd",
            "safari-web-extension://zinc-safari",
            "ms-browser-extension://zinc-edge",
        ] {
            let mut add_url = request(
                "POST",
                "127.0.0.1:23119",
                Some(origin),
                Some("application/json"),
            );
            add_url.path = "/api/add/url".to_owned();
            assert!(
                api_request_rejected(&add_url).is_none(),
                "POST /api/add/url should allow extension origin {origin}"
            );

            let mut patch_item = request(
                "PATCH",
                "127.0.0.1:23119",
                Some(origin),
                Some("application/json"),
            );
            patch_item.path = "/api/items/ABC12345".to_owned();
            assert!(
                api_request_rejected(&patch_item).is_none(),
                "PATCH /api/items should allow extension origin {origin}"
            );

            let mut internal = request(
                "POST",
                "127.0.0.1:23119",
                Some(origin),
                Some("application/json"),
            );
            internal.path = "/api/internal/handoff".to_owned();
            assert_eq!(
                api_request_rejected(&internal).unwrap().status,
                403,
                "POST /api/internal/handoff must reject extension origin {origin}"
            );

            let mut delete_req = request(
                "DELETE",
                "127.0.0.1:23119",
                Some(origin),
                None,
            );
            delete_req.path = "/api/items/ABC12345".to_owned();
            assert_eq!(
                api_request_rejected(&delete_req).unwrap().status,
                403,
                "DELETE /api/items must reject cross-origin extension {origin}"
            );
        }

        // Malformed extension origin with trailing path or normal web origin stays blocked.
        for bad_origin in [
            "chrome-extension://eppaficedmefeepfigmgilmbfkdhcdol/evil",
            "chrome-extension://",
            "https://evil.example",
        ] {
            let mut req = request(
                "POST",
                "127.0.0.1:23119",
                Some(bad_origin),
                Some("application/json"),
            );
            req.path = "/api/add/url".to_owned();
            assert_eq!(
                api_request_rejected(&req).unwrap().status,
                403,
                "POST /api/add/url must reject {bad_origin}"
            );
        }
    }
}
