//! Zotero-compatible port (`127.0.0.1:23119`) gate, CORS policy, route registry, and request dispatcher.
//!
//! Mirrors `core/src/zport/{index,routes,connector}.ts` cleanly over `SqlBackend` + `FsBackend`.

use zn_base::error::CoreResult;
use zn_base::http::{header, json_response, text_response};
use zn_base::traits::{FsBackend, SqlBackend};
use zn_base::types::{ApiRequest, ApiResponse};
use crate::bbt_rpc::{handle_bbt_request, BbtHost};
use crate::integration::{
    handle_integration_request, IntegrationFormatter, IntegrationState, IntegrationUi,
};
use serde_json::json;

pub const ZOTERO_PORT: u16 = 23119;
pub const ZOTERO_COMPAT_VERSION: &str = "10.0.0";

// -----------------------------------------------------------------------------
// Origin & gate policy (routes.ts)
// -----------------------------------------------------------------------------

pub fn is_extension_origin(origin: Option<&str>) -> bool {
    let Some(orig) = origin else {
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
    scheme_ok && !rest.is_empty() && !rest.contains('/')
}

pub fn env_extra_integration_origins() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var("ZINC_INTEGRATION_ORIGINS").ok()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

fn is_googleusercontent_script_origin(origin: &str) -> bool {
    let lower = origin.to_ascii_lowercase();
    let Some(host) = lower.strip_prefix("https://") else {
        return false;
    };
    let Some(prefix) = host.strip_suffix("-script.googleusercontent.com") else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn is_integration_origin_with(origin: Option<&str>, extra_origins: Option<&str>) -> bool {
    let Some(orig) = origin else {
        return false;
    };
    if matches!(
        orig,
        "https://zotero.github.io" | "https://docs.google.com" | "https://script.google.com"
    ) || is_googleusercontent_script_origin(orig)
    {
        return true;
    }
    if let Some(extra) = extra_origins {
        return extra.split(',').any(|o| o.trim() == orig);
    }
    false
}

pub fn is_integration_origin(origin: Option<&str>) -> bool {
    let extra = env_extra_integration_origins();
    is_integration_origin_with(origin, extra.as_deref())
}

pub fn is_web_request(req: &ApiRequest) -> bool {
    if let Some(orig) = header(req, "origin") {
        return !is_extension_origin(Some(orig));
    }
    let site = header(req, "sec-fetch-site")
        .unwrap_or("")
        .to_ascii_lowercase();
    site == "cross-site" || site == "same-site"
}

pub fn host_is_loopback(req: &ApiRequest) -> bool {
    let raw = header(req, "host").unwrap_or("").trim().to_ascii_lowercase();
    if raw.is_empty() {
        return true;
    }
    let host = if raw.starts_with('[') {
        match raw.find(']') {
            Some(end) => &raw[..=end],
            None => "",
        }
    } else {
        raw.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

pub fn allowed_cors_origin_with(
    req: &ApiRequest,
    pathname: &str,
    extra_origins: Option<&str>,
) -> Option<String> {
    let orig = header(req, "origin")?;
    if is_extension_origin(Some(orig)) {
        return Some(orig.to_owned());
    }
    if pathname.starts_with("/connector/document/")
        && is_integration_origin_with(Some(orig), extra_origins)
    {
        return Some(orig.to_owned());
    }
    None
}

pub fn allowed_cors_origin(req: &ApiRequest, pathname: &str) -> Option<String> {
    let extra = env_extra_integration_origins();
    allowed_cors_origin_with(req, pathname, extra.as_deref())
}

// -----------------------------------------------------------------------------
// CORS & gate (index.ts)
// -----------------------------------------------------------------------------

const CORS_STATIC: &[(&str, &str)] = &[
    ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
    (
        "Access-Control-Allow-Headers",
        "Content-Type, If-None-Match, X-Zotero-Version, X-Zotero-Connector-API-Version, X-Metadata, Zotero-Allowed-Request",
    ),
    ("Access-Control-Expose-Headers", "ETag"),
    ("Access-Control-Max-Age", "600"),
    ("Vary", "Origin"),
    ("X-Zotero-Version", ZOTERO_COMPAT_VERSION),
];

pub fn with_cors(mut res: ApiResponse, allowed_origin: Option<&str>) -> ApiResponse {
    for &(k, v) in CORS_STATIC {
        if k.starts_with("Access-Control-") && allowed_origin.is_none() {
            continue;
        }
        let has = res.headers.keys().any(|hk| hk.eq_ignore_ascii_case(k));
        if !has {
            res.headers.insert(k.to_owned(), v.to_owned());
        }
    }
    if let Some(orig) = allowed_origin {
        res.headers
            .insert("Access-Control-Allow-Origin".to_owned(), orig.to_owned());
    }
    res
}

fn forbidden(why: &str) -> ApiResponse {
    let mut res = text_response(403, "text/plain; charset=utf-8", why);
    res.headers.insert(
        "X-Zotero-Version".to_owned(),
        ZOTERO_COMPAT_VERSION.to_owned(),
    );
    res
}

pub fn gate_with(req: &ApiRequest, extra_origins: Option<&str>) -> Option<ApiResponse> {
    if !host_is_loopback(req) {
        return Some(forbidden("forbidden host"));
    }
    if !is_web_request(req) {
        return None;
    }
    let origin = header(req, "origin");
    if req.path == "/connector/ping"
        && req.method.eq_ignore_ascii_case("GET")
        && header(req, "sec-fetch-mode") == Some("navigate")
        && origin.is_none()
    {
        return None;
    }
    if (req.path.starts_with("/connector/document/") || req.path == "/connector/ping")
        && is_integration_origin_with(origin, extra_origins)
    {
        return None;
    }
    Some(forbidden("web pages may not access this endpoint"))
}

pub fn gate(req: &ApiRequest) -> Option<ApiResponse> {
    let extra = env_extra_integration_origins();
    gate_with(req, extra.as_deref())
}

// -----------------------------------------------------------------------------
// Route registry & dispatcher
// -----------------------------------------------------------------------------

pub enum ZPathMatcher {
    Exact(String),
    Prefix(String),
}

impl ZPathMatcher {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Exact(p) => p == path,
            Self::Prefix(p) => path.starts_with(p.as_str()),
        }
    }
}

pub type ZRouteHandler =
    Box<dyn FnMut(&ApiRequest, &dyn SqlBackend) -> CoreResult<Option<ApiResponse>>>;

pub struct ZRouteEntry {
    pub method: String,
    pub path: ZPathMatcher,
    pub handler: ZRouteHandler,
}

#[derive(Default)]
pub struct ZRouteRegistry {
    pub routes: Vec<ZRouteEntry>,
}

impl ZRouteRegistry {
    pub fn new() -> Self {
        Self { routes: Vec::new() }
    }

    pub fn register_exact(
        &mut self,
        method: &str,
        path: impl Into<String>,
        handler: ZRouteHandler,
    ) {
        self.routes.push(ZRouteEntry {
            method: method.to_ascii_uppercase(),
            path: ZPathMatcher::Exact(path.into()),
            handler,
        });
    }

    pub fn register_prefix(
        &mut self,
        method: &str,
        prefix: impl Into<String>,
        handler: ZRouteHandler,
    ) {
        self.routes.push(ZRouteEntry {
            method: method.to_ascii_uppercase(),
            path: ZPathMatcher::Prefix(prefix.into()),
            handler,
        });
    }
}

pub struct ZRequestContext<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub bbt_host: &'a mut dyn BbtHost,
    pub integration_state: &'a mut IntegrationState,
    pub integration_fmt: &'a dyn IntegrationFormatter,
    pub integration_ui: Option<&'a mut dyn IntegrationUi>,
    pub connector_handler:
        Option<&'a mut dyn FnMut(&ApiRequest, &dyn SqlBackend) -> CoreResult<Option<ApiResponse>>>,
    pub registry: Option<&'a mut ZRouteRegistry>,
    pub raw_query: Option<&'a str>,
    pub now_ms: i64,
    pub extra_integration_origins: Option<&'a str>,
}

/// Dispatch an HTTP request arriving on the Zotero port (23119).
pub fn handle_z_request(req: &ApiRequest, ctx: ZRequestContext<'_>) -> ApiResponse {
    if let Some(refused) = gate_with(req, ctx.extra_integration_origins) {
        return refused;
    }
    let cors = allowed_cors_origin_with(req, &req.path, ctx.extra_integration_origins);
    let method = req.method.to_ascii_uppercase();
    if method == "OPTIONS" {
        return with_cors(
            ApiResponse {
                status: 200,
                headers: Default::default(),
                body: Vec::new(),
            },
            cors.as_deref(),
        );
    }

    // 1. Registered custom routes (first match wins)
    if let Some(reg) = ctx.registry {
        for r in &mut reg.routes {
            let method_ok = r.method == method || (r.method == "GET" && method == "HEAD");
            if !method_ok || !r.path.matches(&req.path) {
                continue;
            }
            match (r.handler)(req, ctx.db) {
                Ok(Some(res)) => return with_cors(res, cors.as_deref()),
                Ok(None) => {}
                Err(e) => {
                    return with_cors(
                        json_response(500, &json!({ "error": e.to_string() })),
                        cors.as_deref(),
                    );
                }
            }
        }
    }

    // 2. Connector handler hook (/connector/* except /connector/document/*)
    if req.path.starts_with("/connector/")
        && !req.path.starts_with("/connector/document/")
        && let Some(handler) = ctx.connector_handler
    {
        match handler(req, ctx.db) {
            Ok(Some(res)) => return with_cors(res, cors.as_deref()),
            Ok(None) => {}
            Err(e) => {
                return with_cors(
                    json_response(500, &json!({ "error": e.to_string() })),
                    cors.as_deref(),
                );
            }
        }
    }

    // 3. Word-processor integration endpoints (/connector/document/*, /zotero-next/integration/*)
    if let Some(res) = handle_integration_request(
        ctx.integration_state,
        ctx.db,
        ctx.integration_fmt,
        ctx.integration_ui,
        req,
        ctx.now_ms,
    ) {
        return with_cors(res, cors.as_deref());
    }

    // 4. Better BibTeX endpoints (/better-bibtex/*)
    if let Some(res) = handle_bbt_request(ctx.db, ctx.fs, ctx.bbt_host, req, ctx.raw_query) {
        return with_cors(res, cors.as_deref());
    }

    with_cors(
        text_response(404, "text/plain; charset=utf-8", "No endpoint found"),
        cors.as_deref(),
    )
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::error::CoreError;
    use crate::bbt_rpc::NoopBbtHost;
    use crate::integration::{
        DocCitationInput, FormatDocumentOutput, Run, StyleInfo,
    };
    use serde_json::{Map, Value};
    use std::collections::BTreeMap;

    struct DummyFs;
    impl FsBackend for DummyFs {
        fn read_bytes(&self, _p: &str) -> CoreResult<Vec<u8>> {
            Err(CoreError::Io("no".into()))
        }
        fn write_bytes(&self, _p: &str, _d: &[u8]) -> CoreResult<()> {
            Ok(())
        }
        fn exists(&self, _p: &str) -> bool {
            false
        }
        fn remove_file(&self, _p: &str) -> CoreResult<()> {
            Ok(())
        }
        fn create_dir_all(&self, _p: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _p: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, _p: &str) -> CoreResult<u64> {
            Ok(0)
        }
    }

    struct DummyFmt;
    impl IntegrationFormatter for DummyFmt {
        fn quick_copy_settings(&self, _db: &dyn SqlBackend) -> (String, String) {
            ("vancouver".into(), "en-US".into())
        }
        fn resolve_style(&self, id: &str) -> CoreResult<StyleInfo> {
            Ok(StyleInfo {
                xml: "<style/>".into(),
                default_locale: None,
                xclass: "in-text".into(),
                title: id.into(),
                has_bibliography: false,
            })
        }
        fn format_document(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &[DocCitationInput],
            _: &BTreeMap<String, Map<String, Value>>,
            _: &[String],
            _: &[String],
            _: &BTreeMap<String, Vec<Run>>,
        ) -> CoreResult<FormatDocumentOutput> {
            Ok(FormatDocumentOutput::default())
        }
        fn format_single(
            &self,
            _: &str,
            _: &str,
            _: &DocCitationInput,
            _: &BTreeMap<String, Map<String, Value>>,
        ) -> CoreResult<Vec<Run>> {
            Ok(Vec::new())
        }
    }

    fn mk_req(method: &str, path: &str) -> ApiRequest {
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        }
    }

    #[test]
    fn origin_and_gate_policy() {
        assert!(is_extension_origin(Some("chrome-extension://abcdef")));
        assert!(is_extension_origin(Some("moz-extension://xyz-123")));
        assert!(!is_extension_origin(Some("chrome-extension://abc/extra")));
        assert!(!is_extension_origin(Some("https://evil.example")));

        assert!(is_integration_origin_with(
            Some("https://docs.google.com"),
            None
        ));
        assert!(is_integration_origin_with(
            Some("https://n-123abc-script.googleusercontent.com"),
            None
        ));
        assert!(is_integration_origin_with(
            Some("https://custom.example"),
            Some("https://a.test, https://custom.example")
        ));
        assert!(!is_integration_origin_with(
            Some("https://evil.example"),
            None
        ));

        let mut evil_host = mk_req("GET", "/connector/ping");
        evil_host
            .headers
            .insert("Host".into(), "evil.example:23119".into());
        assert!(!host_is_loopback(&evil_host));

        let mut web_ping = mk_req("GET", "/better-bibtex/cayw");
        web_ping
            .headers
            .insert("Origin".into(), "https://evil.example".into());
        assert!(is_web_request(&web_ping));
    }

    #[test]
    fn z_request_dispatch_cors_and_404() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = DummyFs;
        let mut bbt_host = NoopBbtHost;
        let mut int_state = IntegrationState::new();
        let fmt = DummyFmt;

        // Web page refused
        let mut web_req = mk_req("GET", "/better-bibtex/cayw");
        web_req
            .headers
            .insert("Origin".into(), "https://evil.example".into());
        let r_forbid = handle_z_request(
            &web_req,
            ZRequestContext {
                db: &db,
                fs: &fs,
                bbt_host: &mut bbt_host,
                integration_state: &mut int_state,
                integration_fmt: &fmt,
                integration_ui: None,
                connector_handler: None,
                registry: None,
                raw_query: Some("probe"),
                now_ms: 0,
                extra_integration_origins: None,
            },
        );
        assert_eq!(r_forbid.status, 403);
        assert_eq!(
            r_forbid.headers.get("X-Zotero-Version").map(String::as_str),
            Some(ZOTERO_COMPAT_VERSION)
        );

        // Extension OPTIONS preflight gets Access-Control-Allow-Origin
        let mut ext_opt = mk_req("OPTIONS", "/connector/saveItems");
        ext_opt
            .headers
            .insert("Origin".into(), "chrome-extension://myext".into());
        let r_opt = handle_z_request(
            &ext_opt,
            ZRequestContext {
                db: &db,
                fs: &fs,
                bbt_host: &mut bbt_host,
                integration_state: &mut int_state,
                integration_fmt: &fmt,
                integration_ui: None,
                connector_handler: None,
                registry: None,
                raw_query: None,
                now_ms: 0,
                extra_integration_origins: None,
            },
        );
        assert_eq!(r_opt.status, 200);
        assert_eq!(
            r_opt
                .headers
                .get("Access-Control-Allow-Origin")
                .map(String::as_str),
            Some("chrome-extension://myext")
        );

        // Integration origin allowed on /connector/document/execCommand
        let mut gdocs = mk_req("POST", "/connector/document/execCommand");
        gdocs
            .headers
            .insert("Origin".into(), "https://docs.google.com".into());
        gdocs.body = Some(br#"{"command":"refresh"}"#.to_vec());
        let r_gdocs = handle_z_request(
            &gdocs,
            ZRequestContext {
                db: &db,
                fs: &fs,
                bbt_host: &mut bbt_host,
                integration_state: &mut int_state,
                integration_fmt: &fmt,
                integration_ui: None,
                connector_handler: None,
                registry: None,
                raw_query: None,
                now_ms: 100,
                extra_integration_origins: None,
            },
        );
        assert_eq!(r_gdocs.status, 200);
        assert_eq!(
            r_gdocs
                .headers
                .get("Access-Control-Allow-Origin")
                .map(String::as_str),
            Some("https://docs.google.com")
        );

        // Unknown route -> 404
        let r_404 = handle_z_request(
            &mk_req("GET", "/nope"),
            ZRequestContext {
                db: &db,
                fs: &fs,
                bbt_host: &mut bbt_host,
                integration_state: &mut int_state,
                integration_fmt: &fmt,
                integration_ui: None,
                connector_handler: None,
                registry: None,
                raw_query: None,
                now_ms: 100,
                extra_integration_origins: None,
            },
        );
        assert_eq!(r_404.status, 404);
    }
}
