//! Cross-origin access to `/api` for Zinc's Office.js Word add-in (`core/src/taskpane-cors.ts`).
//! Its task pane (`https://localhost:44321` by default) calls the local server on `http://127.0.0.1`.
//! Only those exact origins get CORS headers, only for GET/HEAD/POST, and never `*`.
//! Extra exact origins can be configured via `ZINC_TASKPANE_ORIGINS` (comma-separated).

use std::collections::BTreeMap;

use crate::types::{ApiRequest, ApiResponse};

pub const DEFAULT_ORIGINS: [&str; 3] = [
    "https://localhost:44321",
    "https://127.0.0.1:44321",
    "https://[::1]:44321",
];

fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn is_api_path(path: &str) -> bool {
    let pathname = path.split('?').next().unwrap_or(path);
    pathname == "/api" || pathname.starts_with("/api/")
}

/// Pure origin check against `DEFAULT_ORIGINS` and an optional comma-separated `extra_origins` string.
pub fn is_task_pane_origin_with(origin: Option<&str>, extra_origins: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return false;
    };
    if origin.is_empty() {
        return false;
    }
    if DEFAULT_ORIGINS.contains(&origin) {
        return true;
    }
    extra_origins.is_some_and(|extra| extra.split(',').any(|o| o.trim() == origin))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn env_extra_origins() -> Option<String> {
    std::env::var("ZINC_TASKPANE_ORIGINS").ok()
}

#[cfg(target_arch = "wasm32")]
pub fn env_extra_origins() -> Option<String> {
    None
}

/// Origin check using `ZINC_TASKPANE_ORIGINS` from the environment on native targets.
pub fn is_task_pane_origin(origin: Option<&str>) -> bool {
    let extra = env_extra_origins();
    is_task_pane_origin_with(origin, extra.as_deref())
}

/// The task pane's `Origin` to echo for this `/api` request, or `None` when the request gets no CORS access.
pub fn task_pane_origin_with(req: &ApiRequest, extra_origins: Option<&str>) -> Option<String> {
    let origin = header_ci(&req.headers, "origin")?;
    if !is_task_pane_origin_with(Some(origin), extra_origins) || !is_api_path(&req.path) {
        return None;
    }
    Some(origin.to_string())
}

pub fn task_pane_origin(req: &ApiRequest) -> Option<String> {
    let extra = env_extra_origins();
    task_pane_origin_with(req, extra.as_deref())
}

/// Answer to a browser's CORS preflight (`OPTIONS`) from the task pane, or `None` for any other request.
/// Handles Chromium Private Network Access (`Access-Control-Request-Private-Network: true`).
pub fn task_pane_preflight_with(
    req: &ApiRequest,
    extra_origins: Option<&str>,
) -> Option<ApiResponse> {
    if req.method != "OPTIONS" {
        return None;
    }
    let origin = task_pane_origin_with(req, extra_origins)?;
    let acrm = header_ci(&req.headers, "access-control-request-method")
        .unwrap_or("")
        .to_ascii_uppercase();
    if !matches!(acrm.as_str(), "GET" | "HEAD" | "POST") {
        let mut headers = BTreeMap::new();
        headers.insert("Vary".into(), "Origin".into());
        return Some(ApiResponse {
            status: 403,
            headers,
            body: Vec::new(),
        });
    }

    let mut headers = BTreeMap::new();
    headers.insert("Access-Control-Allow-Origin".into(), origin);
    headers.insert("Access-Control-Allow-Methods".into(), "GET, POST".into());
    headers.insert(
        "Access-Control-Allow-Headers".into(),
        "Content-Type, Authorization, X-Zinc-Token".into(),
    );
    headers.insert("Access-Control-Max-Age".into(), "600".into());
    headers.insert("Vary".into(), "Origin".into());
    if header_ci(&req.headers, "access-control-request-private-network")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        headers.insert("Access-Control-Allow-Private-Network".into(), "true".into());
    }
    Some(ApiResponse {
        status: 204,
        headers,
        body: Vec::new(),
    })
}

pub fn task_pane_preflight(req: &ApiRequest) -> Option<ApiResponse> {
    let extra = env_extra_origins();
    task_pane_preflight_with(req, extra.as_deref())
}

/// Mutate `res` in place to attach CORS headers when `origin` is `Some` and non-empty.
pub fn apply_task_pane_cors(res: &mut ApiResponse, origin: Option<&str>) {
    let Some(origin) = origin else {
        return;
    };
    if origin.is_empty() {
        return;
    }

    // Remove any existing case-insensitive Access-Control-Allow-Origin key before setting.
    let existing_acao: Vec<String> = res
        .headers
        .keys()
        .filter(|k| k.eq_ignore_ascii_case("access-control-allow-origin"))
        .cloned()
        .collect();
    for k in existing_acao {
        res.headers.remove(&k);
    }
    res.headers
        .insert("Access-Control-Allow-Origin".into(), origin.to_string());

    // Append "Origin" to Vary (matching Fetch Headers.append).
    let existing_vary_key = res
        .headers
        .keys()
        .find(|k| k.eq_ignore_ascii_case("vary"))
        .cloned();
    match existing_vary_key {
        Some(k) => {
            if let Some(val) = res.headers.get_mut(&k) {
                if val.is_empty() {
                    *val = "Origin".into();
                } else {
                    val.push_str(", Origin");
                }
            }
        }
        None => {
            res.headers.insert("Vary".into(), "Origin".into());
        }
    }
}

/// Return `res` with task-pane CORS headers attached when `origin` is `Some` and non-empty.
pub fn with_task_pane_cors(mut res: ApiResponse, origin: Option<&str>) -> ApiResponse {
    apply_task_pane_cors(&mut res, origin);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANE: &str = "https://localhost:44321";

    fn make_req(method: &str, path: &str, headers: &[(&str, &str)]) -> ApiRequest {
        let mut map = BTreeMap::new();
        for (k, v) in headers {
            map.insert((*k).to_string(), (*v).to_string());
        }
        ApiRequest {
            method: method.to_string(),
            path: path.to_string(),
            query: BTreeMap::new(),
            headers: map,
            body: None,
        }
    }

    #[test]
    fn origin_allowlist_and_extra_origins() {
        assert!(is_task_pane_origin_with(Some(PANE), None));
        assert!(is_task_pane_origin_with(Some("https://127.0.0.1:44321"), None));
        assert!(is_task_pane_origin_with(Some("https://[::1]:44321"), None));
        assert!(!is_task_pane_origin_with(None, None));
        assert!(!is_task_pane_origin_with(Some(""), None));
        assert!(!is_task_pane_origin_with(Some("https://evil.example"), None));
        assert!(is_task_pane_origin_with(
            Some("https://localhost:3000"),
            Some("https://example.org, https://localhost:3000")
        ));
        assert!(!is_task_pane_origin_with(Some(""), Some(",")));
    }

    #[test]
    fn task_pane_origin_checks_api_path() {
        let ok = make_req("GET", "/api/libraries", &[("Origin", PANE)]);
        assert_eq!(task_pane_origin_with(&ok, None).as_deref(), Some(PANE));

        let root_api = make_req("GET", "/api", &[("origin", PANE)]);
        assert_eq!(task_pane_origin_with(&root_api, None).as_deref(), Some(PANE));

        let not_api = make_req("GET", "/apiv2/foo", &[("Origin", PANE)]);
        assert_eq!(task_pane_origin_with(&not_api, None), None);

        let evil = make_req("GET", "/api/libraries", &[("Origin", "https://evil.example")]);
        assert_eq!(task_pane_origin_with(&evil, None), None);
    }

    #[test]
    fn preflight_handles_methods_pna_and_unknown_origins() {
        let ok = make_req(
            "OPTIONS",
            "/api/items/by-uri",
            &[
                ("Origin", PANE),
                ("Access-Control-Request-Method", "POST"),
                ("Access-Control-Request-Headers", "content-type"),
                ("Access-Control-Request-Private-Network", "true"),
            ],
        );
        let res = task_pane_preflight_with(&ok, None).unwrap();
        assert_eq!(res.status, 204);
        assert_eq!(res.headers.get("Access-Control-Allow-Origin").map(String::as_str), Some(PANE));
        assert_eq!(res.headers.get("Access-Control-Allow-Methods").map(String::as_str), Some("GET, POST"));
        assert_eq!(
            res.headers.get("Access-Control-Allow-Headers").map(String::as_str),
            Some("Content-Type, Authorization, X-Zinc-Token")
        );
        assert_eq!(res.headers.get("Access-Control-Max-Age").map(String::as_str), Some("600"));
        assert_eq!(res.headers.get("Access-Control-Allow-Private-Network").map(String::as_str), Some("true"));
        assert_eq!(res.headers.get("Vary").map(String::as_str), Some("Origin"));

        let no_pna = make_req(
            "OPTIONS",
            "/api/items/by-uri",
            &[("Origin", PANE), ("Access-Control-Request-Method", "GET")],
        );
        let res_no_pna = task_pane_preflight_with(&no_pna, None).unwrap();
        assert_eq!(res_no_pna.status, 204);
        assert!(!res_no_pna.headers.contains_key("Access-Control-Allow-Private-Network"));

        let del = make_req(
            "OPTIONS",
            "/api/items/by-uri",
            &[("Origin", PANE), ("Access-Control-Request-Method", "DELETE")],
        );
        let res_del = task_pane_preflight_with(&del, None).unwrap();
        assert_eq!(res_del.status, 403);
        assert_eq!(res_del.headers.get("Vary").map(String::as_str), Some("Origin"));

        let other = make_req(
            "OPTIONS",
            "/api/items/by-uri",
            &[("Origin", "https://evil.example"), ("Access-Control-Request-Method", "POST")],
        );
        assert!(task_pane_preflight_with(&other, None).is_none());

        let non_options = make_req("POST", "/api/items/by-uri", &[("Origin", PANE)]);
        assert!(task_pane_preflight_with(&non_options, None).is_none());
    }

    #[test]
    fn with_task_pane_cors_attaches_and_appends_vary() {
        let base = ApiResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        let unchanged = with_task_pane_cors(base.clone(), None);
        assert!(unchanged.headers.is_empty());

        let cors = with_task_pane_cors(base, Some(PANE));
        assert_eq!(cors.headers.get("Access-Control-Allow-Origin").map(String::as_str), Some(PANE));
        assert_eq!(cors.headers.get("Vary").map(String::as_str), Some("Origin"));

        let mut with_vary = ApiResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        with_vary.headers.insert("Vary".into(), "Accept-Encoding".into());
        let cors2 = with_task_pane_cors(with_vary, Some(PANE));
        assert_eq!(
            cors2.headers.get("Vary").map(String::as_str),
            Some("Accept-Encoding, Origin")
        );
    }
}
