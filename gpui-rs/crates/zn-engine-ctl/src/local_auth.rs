//! Per-user access token for Zinc's local HTTP API and MCP server.
//!
//! Loopback TCP ports (`127.0.0.1:23119` and `127.0.0.1:23120`) are reachable by every local OS
//! account on a shared machine and by browser extensions. To prevent another local account or an
//! unpaired browser extension from mutating the library, dumping the SQLite database, calling
//! `/mcp`, or triggering external programs, Zinc generates a 256-bit random token once per user
//! and writes it to `<settings_dir>/api-token` with owner-only permissions (`0600` on Unix;
//! user-profile ACL on Windows).
//!
//! Zotero-compatible routes (`/connector/*`, `/better-bibtex/*`, `/api/users/*`, `/api/groups*`)
//! stay accessible without the Zinc token so upstream Zotero connectors and word-processor
//! plugins keep working. A program that changes the library over `/api/users` or `/api/groups`
//! needs a key that the person gave it (`local_api_keys`).

use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use serde_json::json;
use zn_base::http::{header, is_extension_origin, json_response};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::taskpane_cors::is_task_pane_origin;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::library_location::settings_dir;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::DirInput;

/// Filename inside Zinc's settings directory (`<config_dir>/zotero-next-gpui/api-token`).
pub const API_TOKEN_FILE: &str = "api-token";

/// Environment variable overriding the access token directly (useful for isolated tests/CI).
pub const API_TOKEN_ENV: &str = "ZN_API_TOKEN";

/// Environment variable overriding the token file path.
pub const API_TOKEN_FILE_ENV: &str = "ZN_API_TOKEN_FILE";

/// Alternative HTTP header accepted alongside `Authorization: Bearer <token>`.
pub const API_TOKEN_HEADER: &str = "x-zinc-token";

/// Minimum accepted token length (characters) when reading from disk or environment.
const MIN_TOKEN_LEN: usize = 32;
/// Maximum accepted token length (characters).
const MAX_TOKEN_LEN: usize = 256;

/// Returns `true` when `token` is a non-empty printable ASCII string within length bounds.
pub fn is_valid_token(token: &str) -> bool {
    let trimmed = token.trim();
    trimmed.len() >= MIN_TOKEN_LEN
        && trimmed.len() <= MAX_TOKEN_LEN
        && trimmed.bytes().all(|b| b.is_ascii_graphic())
}

/// Path to the per-user access token file (`ZN_API_TOKEN_FILE`, else `<settings_dir>/api-token`).
pub fn token_file_path() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(explicit) = std::env::var(API_TOKEN_FILE_ENV) {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        PathBuf::from(settings_dir(&DirInput::default())).join(API_TOKEN_FILE)
    }
    #[cfg(target_arch = "wasm32")]
    {
        PathBuf::from(API_TOKEN_FILE)
    }
}

/// Constant-time equality comparison for ASCII/byte secrets.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Verifies `candidate` against `expected` in constant time.
pub fn verify_token(expected: &str, candidate: &str) -> bool {
    let expected = expected.trim();
    let candidate = candidate.trim();
    !expected.is_empty() && constant_time_eq(expected.as_bytes(), candidate.as_bytes())
}

/// Extracts a caller-supplied access token from `Authorization: Bearer <token>` or `X-Zinc-Token`.
pub fn extract_request_token(req: &ApiRequest) -> Option<&str> {
    if let Some(auth) = header(req, "authorization") {
        let trimmed = auth.trim();
        if let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace)
            && scheme.eq_ignore_ascii_case("bearer")
        {
            let token = rest.trim();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    if let Some(tok) = header(req, API_TOKEN_HEADER) {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

/// Whether `path` belongs to Zotero's local API. Its writes need a key from `local_api_keys`,
/// not this token.
pub fn is_zotero_local_api_path(path: &str) -> bool {
    path == "/api/users"
        || path.starts_with("/api/users/")
        || path == "/api/groups"
        || path.starts_with("/api/groups/")
        || path == "/api/local/authorize"
}

/// Is `path` (with or without a query) the address of Zinc's tools for AI apps?
pub fn is_mcp_path(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    path == "/mcp" || path.starts_with("/mcp/")
}

/// Returns `true` when `req` must carry a valid per-user access token.
///
/// Protected routes:
/// - `/mcp` (all methods)
/// - `/api/browser/db` (all methods — dumps the full SQLite library)
/// - `/zotero-next/integration/*` (internal dialog queue & dialog secrets)
/// - Every write (`POST`, `PUT`, `PATCH`, `DELETE`) under `/api/*`, except:
///   - Zotero 10 Local Web API v3 (`/api/users/*`, `/api/groups*`, `/api/local/authorize`), whose
///     writes need a key of their own
///   - In-app confirmed pairing (`/api/auth/pair`)
///
/// Unprotected routes (kept compatible with Zotero connectors, word-processor plugins, CORS
/// preflight, embedded reader webviews, and liveness probes):
/// - `OPTIONS` preflight
/// - `/connector/*` and `/better-bibtex/*`
/// - `/api/users/*`, `/api/groups`, `/api/groups/*`
/// - `/reader/*`
/// - Read-only `GET`/`HEAD` endpoints under `/api/*` other than `/api/browser/db`
pub fn requires_access_token(req: &ApiRequest) -> bool {
    let path = req.path.split(['?', '#']).next().unwrap_or(&req.path);
    let method = req.method.to_ascii_uppercase();

    if method == "OPTIONS" {
        return false;
    }
    if is_mcp_path(path) {
        return true;
    }
    if path == "/api/browser/db" {
        return true;
    }
    if path == "/zotero-next/integration" || path.starts_with("/zotero-next/integration/") {
        return true;
    }
    if path == "/connector"
        || path.starts_with("/connector/")
        || path == "/better-bibtex"
        || path.starts_with("/better-bibtex/")
        || path == "/reader"
        || path.starts_with("/reader/")
        || path == "/api/auth/pair"
        || is_zotero_local_api_path(path)
    {
        return false;
    }
    if (path == "/api" || path.starts_with("/api/"))
        && matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
    {
        return true;
    }
    false
}

fn build_unauthorized_response(payload: serde_json::Value) -> ApiResponse {
    let mut res = json_response(401, &payload);
    res.headers.insert(
        "WWW-Authenticate".to_owned(),
        "Bearer realm=\"Zinc Local API\"".to_owned(),
    );
    res
}

/// Standard `401 Unauthorized` JSON response for missing or invalid access tokens.
pub fn unauthorized_response() -> ApiResponse {
    build_unauthorized_response(json!({
        "error": "access token required",
        "code": "AUTH_REQUIRED"
    }))
}

/// `401 Unauthorized` JSON response tailored to the calling client so older (0.8.0) clients
/// without access-token support display an actionable plain-language update message in `error`,
/// while preserving `code: "AUTH_REQUIRED"` and `WWW-Authenticate` for updated clients'
/// auto-pairing and retry logic.
pub fn unauthorized_response_for(req: &ApiRequest) -> ApiResponse {
    let path = req.path.split(['?', '#']).next().unwrap_or(&req.path);
    let origin = header(req, "origin").map(str::trim);

    if is_mcp_path(path) {
        return build_unauthorized_response(json!({
            "error": "Access token required for Zinc MCP. Copy the Authorization: Bearer header from Zinc Settings > AI > Other AI apps.",
            "code": "AUTH_REQUIRED",
            "client": "mcp"
        }));
    }

    if is_extension_origin(origin) || path == "/api/browser/db" {
        return build_unauthorized_response(json!({
            "error": "This version of Zinc requires an updated browser extension. Update the Zinc browser extension (or pair it in extension settings) to match this version of Zinc.",
            "code": "AUTH_REQUIRED",
            "updateRequired": true,
            "client": "browser-extension"
        }));
    }

    if is_task_pane_origin(origin)
        || path == "/api/cite/document"
        || path.starts_with("/api/cite/document/")
        || path == "/zotero-next/integration"
        || path.starts_with("/zotero-next/integration/")
    {
        return build_unauthorized_response(json!({
            "error": "This version of Zinc requires an updated Word or LibreOffice add-in. Update it from Zinc Settings > Integrations to match this version of Zinc.",
            "code": "AUTH_REQUIRED",
            "updateRequired": true,
            "client": "word-addin"
        }));
    }

    build_unauthorized_response(json!({
        "error": "This version of Zinc requires a local access token. Update your Zinc Word add-in, LibreOffice extension, browser extension, or browser connector host from Zinc Settings > Integrations.",
        "code": "AUTH_REQUIRED",
        "updateRequired": true,
        "client": "local-client"
    }))
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(windows)]
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut std::ffi::c_void,
            buffer: *mut u8,
            len: u32,
            flags: u32,
        ) -> i32;
    }

    #[cfg(windows)]
    fn fill_os_random(buf: &mut [u8]) -> std::io::Result<()> {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let len = u32::try_from(buf.len())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "buffer too large"))?;
        // SAFETY: `buf.as_mut_ptr()` is valid for `len` writable bytes and `algorithm` is null
        // as required when `BCRYPT_USE_SYSTEM_PREFERRED_RNG` is set.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(std::io::Error::other(format!(
                "BCryptGenRandom failed with NTSTATUS 0x{:08x}",
                status as u32
            )));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn fill_os_random(buf: &mut [u8]) -> std::io::Result<()> {
        use std::io::Read as _;
        let mut f = fs::File::open("/dev/urandom")?;
        f.read_exact(buf)
    }

    #[cfg(all(not(windows), not(unix)))]
    fn fill_os_random(_buf: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "no OS CSPRNG available on this platform",
        ))
    }

    fn hex_encode(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
        out
    }

    /// Generate a fresh 256-bit (64 lowercase hex characters) random token using the OS CSPRNG.
    pub fn generate_token() -> anyhow::Result<String> {
        let mut raw = [0u8; 32];
        fill_os_random(&mut raw)
            .map_err(|e| anyhow::anyhow!("failed to generate random access token: {e}"))?;
        Ok(hex_encode(&raw))
    }

    fn restrict_to_owner(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(meta) = fs::metadata(path) {
                let mut perms = meta.permissions();
                if (perms.mode() & 0o777) != 0o600 {
                    perms.set_mode(0o600);
                    let _ = fs::set_permissions(path, perms);
                }
            }
        }
        let _ = path;
    }

    fn create_owner_dir(dir: &Path) -> std::io::Result<()> {
        if dir.as_os_str().is_empty() || dir.exists() {
            return Ok(());
        }
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    /// Replaces `path` in one step with a file that only this user can read.
    pub(crate) fn write_owner_only_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        create_owner_dir(parent)?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(API_TOKEN_FILE);
        let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));

        let _ = fs::remove_file(&tmp);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        let write_res = file.write_all(data).and_then(|_| file.sync_all());
        drop(file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        restrict_to_owner(&tmp);
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        restrict_to_owner(path);
        Ok(())
    }

    /// Reads an existing valid access token from `path` (tightening Unix mode to `0600` if needed).
    pub fn load_token_from_file(path: &Path) -> Option<String> {
        let raw = fs::read_to_string(path).ok()?;
        let trimmed = raw.trim();
        if !is_valid_token(trimmed) {
            return None;
        }
        restrict_to_owner(path);
        Some(trimmed.to_owned())
    }

    /// Loads an existing valid token at `path`, or atomically creates one with owner-only access.
    pub fn load_or_create_token_at(path: &Path) -> anyhow::Result<String> {
        if let Some(existing) = load_token_from_file(path) {
            return Ok(existing);
        }
        let token = generate_token()?;
        // Race-safe creation: if another Zinc process created a valid file concurrently,
        // `hard_link` sees AlreadyExists and we adopt the existing file instead of clobbering it.
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        create_owner_dir(parent)
            .map_err(|e| anyhow::anyhow!("failed to create token directory {}: {e}", parent.display()))?;

        // If a broken/short file already sits at `path`, replace it atomically; otherwise try
        // non-clobbering link first and fall back to atomic rename.
        if path.exists() {
            write_owner_only_atomic(path, token.as_bytes()).map_err(|e| {
                anyhow::anyhow!("failed to write access token {}: {e}", path.display())
            })?;
            return Ok(token);
        }

        static LINK_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = LINK_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(API_TOKEN_FILE);
        let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| anyhow::anyhow!("failed to create temp token file {}: {e}", tmp.display()))?;
        let write_res = file.write_all(token.as_bytes()).and_then(|_| file.sync_all());
        drop(file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(anyhow::anyhow!("failed to write temp token file: {err}"));
        }
        restrict_to_owner(&tmp);

        match fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                restrict_to_owner(path);
                Ok(token)
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                if let Some(existing) = load_token_from_file(path) {
                    return Ok(existing);
                }
                write_owner_only_atomic(path, token.as_bytes()).map_err(|e| {
                    anyhow::anyhow!("failed to replace invalid access token {}: {e}", path.display())
                })?;
                Ok(token)
            }
            Err(_) => {
                if let Err(err) = fs::rename(&tmp, path) {
                    let _ = fs::remove_file(&tmp);
                    return Err(anyhow::anyhow!(
                        "failed to install access token {}: {err}",
                        path.display()
                    ));
                }
                restrict_to_owner(path);
                Ok(token)
            }
        }
    }

    /// Loads the current user's access token from `ZN_API_TOKEN` or the token file (does not create).
    pub fn load_token() -> Option<String> {
        if let Ok(env_val) = std::env::var(API_TOKEN_ENV) {
            let trimmed = env_val.trim();
            if is_valid_token(trimmed) {
                return Some(trimmed.to_owned());
            }
        }
        load_token_from_file(&token_file_path())
    }

    /// Loads the current user's access token from `ZN_API_TOKEN` or `<settings_dir>/api-token`,
    /// creating the file with owner-only permissions when missing.
    pub fn load_or_create_token() -> anyhow::Result<String> {
        if let Ok(env_val) = std::env::var(API_TOKEN_ENV) {
            let trimmed = env_val.trim();
            if is_valid_token(trimmed) {
                return Ok(trimmed.to_owned());
            }
        }
        load_or_create_token_at(&token_file_path())
    }

    /// Resolves the active server token, falling back to an in-memory random token if the config
    /// folder is not writable.
    pub fn resolve_server_token() -> String {
        match load_or_create_token() {
            Ok(token) => token,
            Err(err) => {
                log::warn!(
                    "zn-services: could not persist local access token ({err}); using ephemeral token"
                );
                generate_token().unwrap_or_else(|gen_err| {
                    log::error!("zn-services: OS randomness failed ({gen_err})");
                    // Last-resort fallback only if the OS CSPRNG itself errors.
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    format!("{:032x}{:032x}", nanos, u128::from(std::process::id()))
                })
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::write_owner_only_atomic;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    generate_token, load_or_create_token, load_or_create_token_at, load_token,
    load_token_from_file, resolve_server_token,
};

#[cfg(target_arch = "wasm32")]
pub fn load_token() -> Option<String> {
    None
}

#[cfg(target_arch = "wasm32")]
pub fn resolve_server_token() -> String {
    String::new()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn mk_req(method: &str, path: &str, headers: &[(&str, &str)]) -> ApiRequest {
        let mut map = BTreeMap::new();
        for &(k, v) in headers {
            map.insert(k.to_ascii_lowercase(), v.to_owned());
        }
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: map,
            body: None,
        }
    }

    #[test]
    fn generates_distinct_64_hex_tokens_and_persists_with_owner_only_perms() {
        let a = generate_token().expect("token a");
        let b = generate_token().expect("token b");
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert_ne!(a, b);
        assert!(is_valid_token(&a));
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));

        let dir = std::env::temp_dir().join(format!(
            "zn-local-auth-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("api-token");
        let first = load_or_create_token_at(&path).expect("create token");
        assert_eq!(first.len(), 64);
        let second = load_or_create_token_at(&path).expect("reload token");
        assert_eq!(first, second);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // A corrupt/short token file is replaced cleanly.
        std::fs::write(&path, "too-short").unwrap();
        assert_eq!(load_token_from_file(&path), None);
        let replaced = load_or_create_token_at(&path).expect("replace short token");
        assert_eq!(replaced.len(), 64);
        assert_ne!(replaced, "too-short");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_tokens_in_constant_time_and_extracts_headers() {
        let tok = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(verify_token(tok, tok));
        assert!(verify_token(tok, &format!("  {tok}\n")));
        assert!(!verify_token(tok, "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde0"));
        assert!(!verify_token(tok, "short"));
        assert!(!verify_token("", ""));

        let bearer = mk_req("POST", "/mcp", &[("Authorization", &format!("bearer {tok}"))]);
        assert_eq!(extract_request_token(&bearer), Some(tok));

        let custom = mk_req("POST", "/mcp", &[("X-Zinc-Token", tok)]);
        assert_eq!(extract_request_token(&custom), Some(tok));

        let basic = mk_req("POST", "/mcp", &[("Authorization", "Basic dXNlcjpwYXNz")]);
        assert_eq!(extract_request_token(&basic), None);
    }

    #[test]
    fn route_classification_protects_api_writes_mcp_and_db_dump_while_keeping_zotero_compat() {
        // Must require token:
        for (method, path) in [
            ("POST", "/mcp"),
            ("GET", "/mcp"),
            ("GET", "/api/browser/db"),
            ("HEAD", "/api/browser/db?raw=1"),
            ("POST", "/api/items"),
            ("PATCH", "/api/items/ABCD1234"),
            ("DELETE", "/api/collections/COL12345"),
            ("POST", "/api/add/file"),
            ("POST", "/api/attachments/ATT12345/open-external"),
            ("POST", "/api/attachments/ATT12345/reveal"),
            ("PUT", "/api/attachments/ATT12345/file"),
            ("POST", "/api/open-url"),
            ("POST", "/api/integrations/word/install"),
            ("POST", "/api/ui/reveal"),
            ("POST", "/api/ui/selection"),
            ("POST", "/api/internal/handoff"),
            ("POST", "/api/internal/show-window"),
            ("POST", "/api/cite/document"),
            ("POST", "/api/cite/format"),
            ("POST", "/api/bbt/rpc"),
            ("POST", "/api/maintenance/empty-trash"),
            ("GET", "/zotero-next/integration/dialogs"),
            ("POST", "/zotero-next/integration/dialogs/abc123"),
        ] {
            assert!(
                requires_access_token(&mk_req(method, path, &[])),
                "{method} {path} must require access token"
            );
        }

        // Must stay accessible without Zinc token (Zotero-compat, preflight, reader, liveness, pairing):
        for (method, path) in [
            ("GET", "/connector/ping"),
            ("POST", "/connector/ping"),
            ("POST", "/connector/saveItems"),
            ("POST", "/connector/saveSnapshot"),
            ("POST", "/connector/document/execCommand"),
            ("POST", "/connector/document/respond"),
            ("GET", "/better-bibtex/export/library"),
            ("POST", "/better-bibtex/json-rpc"),
            ("GET", "/api/users/0/items"),
            ("POST", "/api/users/0/items"),
            ("GET", "/api/groups"),
            ("GET", "/api/groups/42/items"),
            ("GET", "/reader/snapshot"),
            ("GET", "/reader/epub"),
            ("OPTIONS", "/api/cite/document"),
            ("OPTIONS", "/mcp"),
            ("GET", "/api/ui/selection"),
            ("GET", "/api/internal/role"),
            ("GET", "/api/library"),
            ("GET", "/api/items"),
            ("GET", "/api/collections"),
            ("POST", "/api/auth/pair"),
        ] {
            assert!(
                !requires_access_token(&mk_req(method, path, &[])),
                "{method} {path} must NOT require Zinc access token"
            );
        }
    }

    #[test]
    fn unauthorized_response_for_tailors_messages_for_080_clients_while_preserving_auth_headers() {
        let parse = |res: &ApiResponse| -> serde_json::Value {
            assert_eq!(res.status, 401);
            assert_eq!(
                res.headers.get("WWW-Authenticate").map(String::as_str),
                Some("Bearer realm=\"Zinc Local API\"")
            );
            let parsed: serde_json::Value =
                serde_json::from_slice(&res.body).expect("valid JSON 401 body");
            assert_eq!(parsed["code"], "AUTH_REQUIRED");
            parsed
        };

        // Browser extension via Chrome/Firefox Origin or /api/browser/db
        for req in [
            mk_req(
                "POST",
                "/api/add/url",
                &[("Origin", "chrome-extension://oldext080")],
            ),
            mk_req(
                "POST",
                "/api/items",
                &[("Origin", "moz-extension://oldext080")],
            ),
            mk_req("GET", "/api/browser/db?raw=1", &[]),
        ] {
            let body = parse(&unauthorized_response_for(&req));
            assert_eq!(body["client"], "browser-extension");
            assert_eq!(body["updateRequired"], true);
            assert_eq!(
                body["error"],
                "This version of Zinc requires an updated browser extension. Update the Zinc browser extension (or pair it in extension settings) to match this version of Zinc."
            );
        }

        // Word / LibreOffice add-in via taskpane Origin, /api/cite/document*, or /zotero-next/integration/*
        for req in [
            mk_req(
                "POST",
                "/api/items/by-uri",
                &[("Origin", "https://localhost:44321")],
            ),
            mk_req("POST", "/api/cite/document", &[]),
            mk_req("POST", "/api/cite/document/update", &[]),
            mk_req("GET", "/zotero-next/integration/dialogs", &[]),
        ] {
            let body = parse(&unauthorized_response_for(&req));
            assert_eq!(body["client"], "word-addin");
            assert_eq!(body["updateRequired"], true);
            assert_eq!(
                body["error"],
                "This version of Zinc requires an updated Word or LibreOffice add-in. Update it from Zinc Settings > Integrations to match this version of Zinc."
            );
        }

        // MCP
        for req in [mk_req("POST", "/mcp", &[]), mk_req("GET", "/mcp/", &[])] {
            let body = parse(&unauthorized_response_for(&req));
            assert_eq!(body["client"], "mcp");
            assert_eq!(
                body["error"],
                "Access token required for Zinc MCP. Copy the Authorization: Bearer header from Zinc Settings > AI > Other AI apps."
            );
        }

        // Other /api/* writes without Origin (e.g. 0.8.0 native host or Word COM /api/ui/reveal)
        let reveal = parse(&unauthorized_response_for(&mk_req("POST", "/api/ui/reveal", &[])));
        assert_eq!(reveal["client"], "local-client");
        assert_eq!(reveal["updateRequired"], true);
        assert_eq!(
            reveal["error"],
            "This version of Zinc requires a local access token. Update your Zinc Word add-in, LibreOffice extension, browser extension, or browser connector host from Zinc Settings > Integrations."
        );
    }
}
