//! Wasmtime 50 + Lumen `.wasm` Zotero Web Translator runtime (`translator_js`).
//!
//! Runs untrusted Zotero web, import, export, and search translators inside a
//! fresh per-run Wasmtime 50 `Store` running Lumen (`zn-translator-guest`), featuring:
//! - Strict SSRF URL & DNS guard (`is_safe_public_url`)
//! - Native `html5ever` DOM parsing with binary opcode streaming + JS fallback
//! - Precompiled Lumen AST prelude snapshot (`Zotero.Item`, `Zotero.Utilities` / `ZU`,
//!   `attr`, `text`, `ZW`, `ZT`, `Zotero.done`, `Zotero.debug`, `Zotero.loadTranslator`,
//!   `DOMParser`, `URL`, `TextEncoder`, etc.)
//! - Pure-Rust fast `extract_embedded_metadata_fallback` for `citation_*` / `DC.*` / `og:*`

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
#[cfg(not(target_arch = "wasm32"))]
use sha2::{Digest as _, Sha256};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use crate::translator_metadata::{
    apply_url_identifiers, extract_coins_metadata, extract_json_ld_metadata, merge_item_metadata,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::translator_wasm::{
    TranslatorHostContext, compile_lumen_snapshot, execute_translator_request,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::translators::{TranslatorCatalog, extract_leading_json_object};

/// Translator sandbox linear-memory limit per run (64 MiB).
pub const TRANSLATOR_QJS_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Retained legacy stack-limit constant for public API compatibility (4 MiB).
pub const TRANSLATOR_QJS_STACK_LIMIT_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum HTTP requests allowed per translator run.
pub const DEFAULT_MAX_HTTP_REQUESTS: usize = 25;
/// Maximum sub-translator nesting depth (`Zotero.loadTranslator` chaining guard).
#[cfg(not(target_arch = "wasm32"))]
const MAX_SUBTRANSLATOR_DEPTH: u8 = 4;
/// Maximum wall-clock execution time for a single translator run (enforced via Wasmtime epochs).
#[cfg(not(target_arch = "wasm32"))]
const TRANSLATOR_EXEC_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum HTTP response body size read by the host bridge (4 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum HTTP redirect hops followed by the host bridge.
#[cfg(not(target_arch = "wasm32"))]
const MAX_HTTP_REDIRECTS: usize = 5;
/// User-Agent sent by the translator HTTP bridge.
#[cfg(not(target_arch = "wasm32"))]
const TRANSLATOR_USER_AGENT: &str = "Mozilla/5.0 (compatible; Zinc/1.0; +https://zotero.org)";

/// Choice entry returned when a multi-item web page invokes `Zotero.selectItems(items, cb)`
/// during phase 1 (before the user picks specific items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslatorChoice {
    pub key: String,
    pub title: String,
}

/// Output of executing a Zotero web, import, or search translator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsTranslatorResult {
    pub translator_id: String,
    pub translator_label: String,
    pub detected_type: Option<String>,
    pub items: Vec<Value>,
    #[serde(default)]
    pub choices: Vec<TranslatorChoice>,
    pub logs: Vec<String>,
}

/// Output of executing a Zotero export translator (`doExport`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsExportResult {
    pub translator_id: String,
    pub translator_label: String,
    pub output: String,
    pub logs: Vec<String>,
}

/// Cached HTTP response kept inside [`HttpSessionState`] so GET requests made during
/// multi-item selection phase 1 or sub-translator chaining are not re-fetched.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct CachedHttpResponse {
    pub status: u16,
    pub url: String,
    pub content_type: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// One stored cookie of the per-run jar.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCookie {
    pub value: String,
    /// Set with the `Secure` attribute: only sent over HTTPS.
    pub secure: bool,
}

/// Per-run shared HTTP state: request counter (every request and redirect hop), per-host cookie
/// jar, and GET response cache.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
pub struct HttpSessionState {
    pub request_count: usize,
    pub cookies: HashMap<String, HashMap<String, SessionCookie>>,
    pub get_cache: HashMap<String, CachedHttpResponse>,
}

/// Execution options for QuickJS-NG web, import, export, and search translators.
#[derive(Debug, Clone)]
pub struct TranslatorRunOptions {
    pub allow_network: bool,
    /// When `true` (default), enforces public-internet SSRF protection (blocks loopback/RFC1918).
    /// Tests against a local fixture server may set this to `false`.
    pub public_only: bool,
    /// Maximum HTTP requests allowed per run (default [`DEFAULT_MAX_HTTP_REQUESTS`] = 25).
    pub max_requests: usize,
    /// When `Some(keys)`, `Zotero.selectItems` filters choices to those keys and proceeds.
    /// When `None` and a page presents `> 1` choices, the run pauses and returns `choices`.
    pub selected_keys: Option<Vec<String>>,
    /// Display/export options accessible via `Zotero.getOption(key)`.
    pub display_options: Map<String, Value>,
    /// Optional catalog enabling `Zotero.loadTranslator` to chain into other `.js` translators.
    #[cfg(not(target_arch = "wasm32"))]
    pub catalog: Option<TranslatorCatalog>,
    /// Optional shared HTTP session (cookie jar + GET cache + request budget).
    #[cfg(not(target_arch = "wasm32"))]
    pub http_session: Option<Arc<Mutex<HttpSessionState>>>,
    /// Current sub-translator nesting depth.
    pub depth: u8,
    /// The translator's `.js` file, when it was read from disk: its precompiled QuickJS bytecode
    /// (`<file>.qbc`, written by `zinc-gpui --precompile-js`) is looked up next to it.
    #[cfg(not(target_arch = "wasm32"))]
    pub source_path: Option<PathBuf>,
}

impl Default for TranslatorRunOptions {
    fn default() -> Self {
        Self {
            allow_network: false,
            public_only: true,
            max_requests: DEFAULT_MAX_HTTP_REQUESTS,
            selected_keys: None,
            display_options: Map::new(),
            #[cfg(not(target_arch = "wasm32"))]
            catalog: None,
            #[cfg(not(target_arch = "wasm32"))]
            http_session: None,
            depth: 0,
            #[cfg(not(target_arch = "wasm32"))]
            source_path: None,
        }
    }
}

// ============================================================================
// SSRF Network Guard (ported from core/src/translate/netguard.ts)
// ============================================================================

/// Returns `true` if `raw_url` uses `http` or `https` and targets a syntactically
/// public host (rejecting `localhost`, `*.local`, `*.internal`, loopback, RFC1918
/// private ranges, link-local, CGNAT, IPv6 ULA, multicast/reserved, and numeric
/// IP obfuscation tricks).
pub fn is_safe_public_url(raw_url: &str) -> bool {
    let Some(parsed) = parse_http_url(raw_url) else {
        return false;
    };
    !is_private_host(&parsed.host)
}

#[derive(Debug, Clone)]
struct ParsedHttpUrl {
    scheme: String,
    host: String,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    port: u16,
    origin: String,
}

fn parse_http_url(raw_url: &str) -> Option<ParsedHttpUrl> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'\\')
    {
        return None;
    }

    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80u16,
        "https" => 443u16,
        _ => return None,
    };

    let authority_end = rest
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return None;
    }

    // Strip any userinfo (`user:pass@host`) by taking everything after the last `@`.
    let host_port = match authority.rsplit_once('@') {
        Some((_, after)) => after,
        None => authority,
    };
    if host_port.is_empty() {
        return None;
    }

    let (host_raw, port_str) = if let Some(after_open) = host_port.strip_prefix('[') {
        let close_idx = after_open.find(']')?;
        let ipv6_inner = &after_open[..close_idx];
        let tail = &after_open[close_idx + 1..];
        let port_str = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return None;
        };
        (ipv6_inner, port_str)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        // Reject unbracketed IPv6 literals (multiple colons).
        if h.contains(':') {
            return None;
        }
        (h, Some(p))
    } else {
        (host_port, None)
    };

    let port = match port_str {
        None | Some("") => default_port,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed = p.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            parsed
        }
    };

    let host = normalize_host(host_raw);
    if host.is_empty() {
        return None;
    }

    let origin = if port == default_port {
        if host.contains(':') {
            format!("{scheme}://[{host}]")
        } else {
            format!("{scheme}://{host}")
        }
    } else if host.contains(':') {
        format!("{scheme}://[{host}]:{port}")
    } else {
        format!("{scheme}://{host}:{port}")
    };

    Some(ParsedHttpUrl {
        scheme,
        host,
        port,
        origin,
    })
}

fn normalize_host(host: &str) -> String {
    let trimmed = host.trim().to_ascii_lowercase();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&trimmed);
    unbracketed.trim_end_matches('.').to_owned()
}

fn is_private_name(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
}

/// Detects obfuscated numeric IPv4 forms such as `2130706433`, `0x7f.0.0.1`, `0177.0.0.1`, `127.1`.
fn is_numeric_like(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or("");
    if last.is_empty() {
        return true;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = last.strip_prefix("0x") {
        return hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

fn parse_strict_ipv4(host: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut octets = [0u8; 4];
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        octets[idx] = part.parse::<u8>().ok()?;
    }
    Some(Ipv4Addr::from(octets))
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    a == 0 // 0.0.0.0/8 ("this network")
        || a == 10 // 10.0.0.0/8 RFC1918
        || a == 127 // 127.0.0.0/8 loopback
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 CGNAT
        || (a == 169 && b == 254) // 169.254.0.0/16 link-local / cloud metadata
        || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 RFC1918
        || (a == 192 && b == 168) // 192.168.0.0/16 RFC1918
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 TEST-NET-1
        || (a == 192 && b == 88 && c == 99) // 192.88.99.0/24 deprecated 6to4 relay anycast
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmarking
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 TEST-NET-3
        || a >= 224 // multicast, reserved, broadcast
}

/// Extracts an IPv4 address carried inside an IPv6 address:
/// mapped (`::ffff:a.b.c.d`), compatible (`::a.b.c.d`), SIIT (`::ffff:0:a.b.c.d`),
/// NAT64 (`64:ff9b::/96`), and 6to4 (`2002::/16`).
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let o = ip.octets();
    let zero = |from: usize, to: usize| o[from..to].iter().all(|&x| x == 0);
    if zero(0, 10) && o[10] == 0xff && o[11] == 0xff {
        return Some(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
    }
    if zero(0, 12) {
        return Some(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
    }
    if zero(0, 8) && o[8] == 0xff && o[9] == 0xff && o[10] == 0 && o[11] == 0 {
        return Some(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
    }
    if o[0] == 0 && o[1] == 0x64 && o[2] == 0xff && o[3] == 0x9b && zero(4, 12) {
        return Some(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
    }
    if o[0] == 0x20 && o[1] == 0x02 {
        return Some(Ipv4Addr::new(o[2], o[3], o[4], o[5]));
    }
    None
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    if let Some(v4) = embedded_v4(ip) {
        return is_private_v4(v4);
    }
    let o = ip.octets();
    if (o[0] & 0xfe) == 0xfc {
        return true; // fc00::/7 ULA
    }
    if o[0] == 0xfe && (o[1] & 0x80) != 0 {
        return true; // fe80::/10 link-local & fec0::/10 site-local
    }
    if o[0] == 0xff {
        return true; // ff00::/8 multicast
    }
    if o[0] == 0 && o[1] == 0x64 && o[2] == 0xff && o[3] == 0x9b && o[4] == 0 && o[5] == 1 {
        return true; // 64:ff9b:1::/48 local-use NAT64
    }
    if o[0] == 1 && o[1..8].iter().all(|&x| x == 0) {
        return true; // 100::/64 discard-only
    }
    if o[0] == 0x20 && o[1] == 0x01 && o[2] == 0 && o[3] == 0 {
        return true; // 2001::/32 Teredo (tunnels to an obfuscated IPv4 address)
    }
    if o[0] == 0x20 && o[1] == 0x01 && o[2] == 0x0d && o[3] == 0xb8 {
        return true; // 2001:db8::/32 documentation
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_host(host: &str) -> bool {
    if host.is_empty() {
        return true;
    }
    if host.contains(':') {
        let stripped = host.split('%').next().unwrap_or(host);
        return match Ipv6Addr::from_str(stripped) {
            Ok(v6) => is_private_v6(v6),
            Err(_) => true, // Fail closed on malformed IPv6 literal
        };
    }
    if is_private_name(host) {
        return true;
    }
    if let Some(v4) = parse_strict_ipv4(host) {
        return is_private_v4(v4);
    }
    if is_numeric_like(host) {
        return true;
    }
    // Reject hostnames with invalid characters (percent-encoding, whitespace, quotes, etc.).
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return true;
    }
    false
}

/// DNS lookup used by the SSRF guard: `(host, port)` to socket addresses. Replaceable in tests.
#[cfg(not(target_arch = "wasm32"))]
type DnsLookup = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync;

#[cfg(not(target_arch = "wasm32"))]
fn system_dns_lookup(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let lookup_host = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(lookup_host.to_socket_addrs()?.collect())
}

/// Most addresses ureq keeps from a resolver.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PINNED_ADDRS: usize = 16;

/// A URL that passed the SSRF guard, with the addresses its host resolved to *at check time*.
/// The connection is made to exactly these addresses (see [`PinnedResolver`]), so a DNS server
/// cannot answer the check with a public address and the connect with a private one.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct ValidatedTarget {
    parsed: ParsedHttpUrl,
    addrs: Vec<SocketAddr>,
}

/// Validates URL syntax, private-host rules, and DNS resolution (ensuring every
/// resolved address is globally routable). Returns the checked addresses to connect to.
#[cfg(not(target_arch = "wasm32"))]
fn validate_public_url_with_dns(raw_url: &str, lookup: &DnsLookup) -> Result<ValidatedTarget> {
    let parsed = parse_http_url(raw_url)
        .ok_or_else(|| anyhow!("invalid or disallowed URL scheme/host: {raw_url}"))?;
    if is_private_host(&parsed.host) {
        anyhow::bail!("SSRF guard blocked non-public host: {}", parsed.host);
    }

    // Resolve DNS and verify every returned IP address is public.
    let addrs = lookup(&parsed.host, parsed.port)
        .with_context(|| format!("DNS lookup failed for {}", parsed.host))?;
    if addrs.is_empty() {
        anyhow::bail!("DNS lookup returned no addresses for {}", parsed.host);
    }
    for sock in &addrs {
        if is_private_ip(sock.ip()) {
            anyhow::bail!(
                "SSRF guard blocked {} (resolved to private IP {})",
                parsed.host,
                sock.ip()
            );
        }
    }
    let addrs = addrs
        .into_iter()
        .take(MAX_PINNED_ADDRS)
        .map(|a| SocketAddr::new(a.ip(), parsed.port))
        .collect();
    Ok(ValidatedTarget { parsed, addrs })
}

/// ureq resolver that answers for the validated host with the validated addresses only. TLS
/// SNI and the `Host` header still use the URL's hostname. A configured proxy's own hostname is
/// resolved normally (with an HTTP(S) proxy the proxy resolves the target itself, as before);
/// any other name fails closed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct PinnedResolver {
    host: String,
    port: u16,
    addrs: Vec<SocketAddr>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::resolver::Resolver for PinnedResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().map(normalize_host).unwrap_or_default();
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("https") {
                443
            } else {
                80
            });
        if host == self.host && port == self.port {
            let mut out = self.empty();
            for addr in self.addrs.iter().take(MAX_PINNED_ADDRS) {
                out.push(*addr);
            }
            return if out.is_empty() {
                Err(ureq::Error::HostNotFound)
            } else {
                Ok(out)
            };
        }
        if let Some(proxy) = config.proxy() {
            if normalize_host(proxy.host()) == host && proxy.port() == port {
                return ureq::unversioned::resolver::DefaultResolver::default()
                    .resolve(uri, config, timeout);
            }
        }
        Err(ureq::Error::HostNotFound)
    }
}

/// One agent per hop: with a pin, connections go only to the validated addresses.
#[cfg(not(target_arch = "wasm32"))]
fn translator_agent(pin: Option<PinnedResolver>) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .user_agent(TRANSLATOR_USER_AGENT)
        .http_status_as_error(false)
        .max_redirects(0)
        .build();
    match pin {
        Some(resolver) => ureq::Agent::with_parts(
            config,
            ureq::unversioned::transport::DefaultConnector::default(),
            resolver,
        ),
        None => ureq::Agent::new_with_config(config),
    }
}

fn resolve_redirect_url(base_url: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_owned());
    }
    let parsed = parse_http_url(base_url)?;
    if loc.starts_with("//") {
        return Some(format!("{}:{loc}", parsed.scheme));
    }
    if loc.starts_with('/') {
        return Some(format!("{}{loc}", parsed.origin));
    }
    // Relative path against base directory.
    let without_query = base_url.split(['?', '#']).next().unwrap_or(base_url);
    if let Some(slash) = without_query.rfind('/') {
        if slash > parsed.scheme.len() + 2 {
            return Some(format!("{}/{loc}", &without_query[..slash]));
        }
    }
    Some(format!("{}/{loc}", parsed.origin))
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_http_body(bytes: &[u8], content_type: &str) -> String {
    let ct_lower = content_type.to_ascii_lowercase();
    let wants_latin1 = ct_lower.contains("iso-8859-1")
        || ct_lower.contains("latin1")
        || ct_lower.contains("latin-1")
        || ct_lower.contains("windows-1252")
        || ct_lower.contains("cp1252");
    if !wants_latin1 {
        if let Ok(utf8) = std::str::from_utf8(bytes) {
            return utf8.to_owned();
        }
    }
    // Fallback: decode ISO-8859-1 / Windows-1252 byte-for-byte cleanly instead of U+FFFD spam.
    bytes.iter().map(|&b| b as char).collect()
}

/// Stores `Set-Cookie` values for `host` (host-only cookies; `Domain` is not widened). A cookie
/// marked `Secure` is only accepted from an HTTPS response and only sent over HTTPS; a plain-HTTP
/// response cannot overwrite a `Secure` cookie. `Max-Age<=0` deletes.
#[cfg(not(target_arch = "wasm32"))]
fn capture_set_cookies(
    session: &Arc<Mutex<HttpSessionState>>,
    host: &str,
    https: bool,
    headers: &ureq::http::HeaderMap,
) {
    let mut guard = match session.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let jar = guard.cookies.entry(host.to_ascii_lowercase()).or_default();
    for val in headers.get_all("set-cookie") {
        let Ok(s) = val.to_str() else { continue };
        let mut parts = s.split(';');
        let Some((k, v)) = parts.next().and_then(|p| p.split_once('=')) else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut secure = false;
        let mut expired = false;
        for attr in parts {
            let (name, value) = attr.split_once('=').unwrap_or((attr, ""));
            let name = name.trim();
            if name.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if name.eq_ignore_ascii_case("max-age") {
                expired = value.trim().parse::<i64>().is_ok_and(|n| n <= 0);
            }
        }
        if !https && (secure || jar.get(key).is_some_and(|c| c.secure)) {
            continue;
        }
        if expired {
            jar.remove(key);
        } else {
            jar.insert(
                key.to_owned(),
                SessionCookie {
                    value: v.trim().to_owned(),
                    secure,
                },
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn build_cookie_header(
    session: &Arc<Mutex<HttpSessionState>>,
    host: &str,
    https: bool,
) -> Option<String> {
    let guard = session.lock().ok()?;
    let jar = guard.cookies.get(&host.to_ascii_lowercase())?;
    let joined = jar
        .iter()
        .filter(|(_, c)| https || !c.secure)
        .map(|(k, c)| format!("{k}={}", c.value))
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}

/// Translator-supplied headers that may follow a redirect to another origin. Everything else
/// (`Authorization`, `Cookie`, `Proxy-Authorization`, API-key and other custom headers) is only
/// sent to the origin the translator asked for.
#[cfg(not(target_arch = "wasm32"))]
const CROSS_ORIGIN_SAFE_HEADERS: &[&str] = &["accept", "accept-language", "user-agent"];

/// Headers to send on this hop. Once a redirect has left the original origin, only
/// [`CROSS_ORIGIN_SAFE_HEADERS`] (plus `Content-Type` when a body is re-sent on 307/308) remain.
#[cfg(not(target_arch = "wasm32"))]
fn forwarded_headers<'a>(
    req_headers: &'a HashMap<String, String>,
    crossed_origin: bool,
    has_body: bool,
) -> Vec<(&'a str, &'a str)> {
    req_headers
        .iter()
        .filter(|(k, _)| {
            !crossed_origin
                || CROSS_ORIGIN_SAFE_HEADERS
                    .iter()
                    .any(|safe| k.eq_ignore_ascii_case(safe))
                || (has_body && k.eq_ignore_ascii_case("content-type"))
        })
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

/// A redirect may not move from HTTPS to plain HTTP (cookies, headers and the body would then
/// travel unencrypted).
#[cfg(not(target_arch = "wasm32"))]
fn check_redirect_scheme(previous: Option<&str>, next: &str, next_url: &str) -> Result<()> {
    if previous == Some("https") && next != "https" {
        anyhow::bail!("refused redirect from HTTPS to plain HTTP: {next_url}");
    }
    Ok(())
}

/// Counts one request against the run's budget, or fails when it is spent.
#[cfg(not(target_arch = "wasm32"))]
fn take_request_slot(session: &Arc<Mutex<HttpSessionState>>, max_requests: usize) -> Result<()> {
    let mut guard = session
        .lock()
        .map_err(|_| anyhow!("HTTP session lock poisoned"))?;
    if guard.request_count >= max_requests {
        anyhow::bail!("HTTP request limit exceeded (max {max_requests})");
    }
    guard.request_count += 1;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Deserialize)]
struct HostHttpRequestPayload {
    #[serde(default = "default_get_method")]
    method: String,
    url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn default_get_method() -> String {
    "GET".to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn host_http_request_json(
    req_json: &str,
    allow_network: bool,
    public_only: bool,
    max_requests: usize,
    session: &Arc<Mutex<HttpSessionState>>,
) -> String {
    let req: HostHttpRequestPayload = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(err) => {
            return json!({
                "ok": false,
                "status": 0,
                "url": "",
                "error": format!("invalid host HTTP request JSON: {err}"),
            })
            .to_string();
        }
    };
    host_http_request_session(
        &req.method,
        &req.url,
        req.body.as_deref(),
        &req.headers,
        allow_network,
        public_only,
        max_requests,
        session,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn host_http_request_session(
    method: &str,
    raw_url: &str,
    body: Option<&str>,
    req_headers: &HashMap<String, String>,
    allow_network: bool,
    public_only: bool,
    max_requests: usize,
    session: &Arc<Mutex<HttpSessionState>>,
) -> String {
    if !allow_network {
        return json!({
            "ok": false,
            "status": 0,
            "url": raw_url,
            "error": "network access disabled for this translator run"
        })
        .to_string();
    }

    let method_upper = method.to_ascii_uppercase();
    let cacheable = method_upper == "GET" && req_headers.is_empty();
    if cacheable {
        if let Ok(guard) = session.lock() {
            if let Some(cached) = guard.get_cache.get(raw_url) {
                return json!({
                    "ok": (200..300).contains(&cached.status),
                    "status": cached.status,
                    "url": cached.url,
                    "contentType": cached.content_type,
                    "headers": cached.headers,
                    "body": cached.body,
                    "cached": true,
                })
                .to_string();
            }
        }
    }

    // Enforce per-run HTTP request cap (redirect hops are counted as they happen).
    if let Err(err) = take_request_slot(session, max_requests) {
        return json!({
            "ok": false,
            "status": 0,
            "url": raw_url,
            "error": err.to_string(),
        })
        .to_string();
    }

    match perform_guarded_http_session(
        &method_upper,
        raw_url,
        body,
        req_headers,
        public_only,
        max_requests,
        session,
    ) {
        Ok(resp) => {
            if cacheable && (200..300).contains(&resp.status) {
                if let Ok(mut guard) = session.lock() {
                    guard.get_cache.insert(raw_url.to_owned(), resp.clone());
                }
            }
            json!({
                "ok": (200..300).contains(&resp.status),
                "status": resp.status,
                "url": resp.url,
                "contentType": resp.content_type,
                "headers": resp.headers,
                "body": resp.body,
            })
            .to_string()
        }
        Err(err) => json!({
            "ok": false,
            "status": 0,
            "url": raw_url,
            "error": err.to_string(),
        })
        .to_string(),
    }
}

/// Fetch a public web page and translate it using the same guarded HTTP session.
#[cfg(not(target_arch = "wasm32"))]
pub fn translate_public_page(catalog: &TranslatorCatalog, url: &str) -> Result<JsTranslatorResult> {
    let session = Arc::new(Mutex::new(HttpSessionState::default()));
    take_request_slot(&session, DEFAULT_MAX_HTTP_REQUESTS)?;
    let page = perform_guarded_http_session(
        "GET",
        url,
        None,
        &HashMap::new(),
        true,
        DEFAULT_MAX_HTTP_REQUESTS,
        &session,
    )?;
    anyhow::ensure!((200..300).contains(&page.status), "HTTP {}", page.status);
    catalog.detect_and_translate_page_with_options(
        &page.url,
        &page.body,
        TranslatorRunOptions {
            allow_network: true,
            http_session: Some(session),
            ..TranslatorRunOptions::default()
        },
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn perform_guarded_http_session(
    initial_method: &str,
    initial_url: &str,
    initial_body: Option<&str>,
    req_headers: &HashMap<String, String>,
    public_only: bool,
    max_requests: usize,
    session: &Arc<Mutex<HttpSessionState>>,
) -> Result<CachedHttpResponse> {
    perform_guarded_http_session_with(
        initial_method,
        initial_url,
        initial_body,
        req_headers,
        public_only,
        max_requests,
        session,
        &system_dns_lookup,
    )
}

/// Applies the cookie jar value and the forwarded translator headers to one request.
#[cfg(not(target_arch = "wasm32"))]
fn with_request_headers<B>(
    mut req: ureq::RequestBuilder<B>,
    cookie: Option<&str>,
    headers: &[(&str, &str)],
) -> ureq::RequestBuilder<B> {
    if let Some(c) = cookie {
        req = req.header("Cookie", c);
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req
}

/// The first request was already counted by the caller; every redirect hop takes another slot
/// from the run's budget. Each hop is re-validated and pinned to its checked addresses, an
/// HTTPS -> HTTP downgrade is refused, and translator headers are trimmed once the chain leaves
/// the original origin.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn perform_guarded_http_session_with(
    initial_method: &str,
    initial_url: &str,
    initial_body: Option<&str>,
    req_headers: &HashMap<String, String>,
    public_only: bool,
    max_requests: usize,
    session: &Arc<Mutex<HttpSessionState>>,
    lookup: &DnsLookup,
) -> Result<CachedHttpResponse> {
    let mut current_url = initial_url.to_owned();
    let mut method = initial_method.to_ascii_uppercase();
    let mut body_opt = initial_body.map(str::to_owned);
    let initial_origin = parse_http_url(initial_url).map(|p| p.origin);
    let mut crossed_origin = false;
    let mut previous_scheme: Option<String> = None;

    for hop in 0..=MAX_HTTP_REDIRECTS {
        if hop > 0 {
            take_request_slot(session, max_requests)?;
        }
        let (parsed, pin) = if public_only {
            let target = validate_public_url_with_dns(&current_url, lookup)?;
            let pin = PinnedResolver {
                host: target.parsed.host.clone(),
                port: target.parsed.port,
                addrs: target.addrs,
            };
            (target.parsed, Some(pin))
        } else {
            let parsed = parse_http_url(&current_url)
                .ok_or_else(|| anyhow!("invalid HTTP(S) URL: {current_url}"))?;
            (parsed, None)
        };
        check_redirect_scheme(previous_scheme.as_deref(), &parsed.scheme, &current_url)?;
        crossed_origin |= !initial_origin
            .as_deref()
            .is_some_and(|o| o.eq_ignore_ascii_case(&parsed.origin));
        let https = parsed.scheme == "https";
        let cookie_hdr = build_cookie_header(session, &parsed.host, https);
        let headers = forwarded_headers(req_headers, crossed_origin, body_opt.is_some());
        let agent = translator_agent(pin);

        let mut response = match method.as_str() {
            "POST" => {
                let req =
                    with_request_headers(agent.post(&current_url), cookie_hdr.as_deref(), &headers);
                match body_opt.as_deref() {
                    Some(b) => req.send(b.as_bytes()),
                    None => req.send_empty(),
                }
            }
            "HEAD" => {
                with_request_headers(agent.head(&current_url), cookie_hdr.as_deref(), &headers)
                    .call()
            }
            _ => with_request_headers(agent.get(&current_url), cookie_hdr.as_deref(), &headers)
                .call(),
        }
        .map_err(|e| anyhow!("HTTP request failed: {e}"))?;

        capture_set_cookies(session, &parsed.host, https, response.headers());

        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
            {
                if hop >= MAX_HTTP_REDIRECTS {
                    anyhow::bail!("too many HTTP redirects");
                }
                let next_url = resolve_redirect_url(&current_url, loc)
                    .ok_or_else(|| anyhow!("invalid redirect Location: {loc}"))?;
                if status == 303 || ((status == 301 || status == 302) && method == "POST") {
                    method = "GET".to_owned();
                    body_opt = None;
                }
                previous_scheme = Some(parsed.scheme.clone());
                current_url = next_url;
                continue;
            }
        }

        let mut resp_headers = HashMap::new();
        for (k, v) in response.headers() {
            if let Ok(vs) = v.to_str() {
                resp_headers.insert(k.as_str().to_ascii_lowercase(), vs.to_owned());
            }
        }
        let content_type = resp_headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();

        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_HTTP_BODY_BYTES as u64)
            .read_to_vec()
            .map_err(|e| anyhow!("failed reading HTTP body: {e}"))?;
        let text = decode_http_body(&bytes, &content_type);
        return Ok(CachedHttpResponse {
            status,
            url: current_url,
            content_type,
            headers: resp_headers,
            body: text,
        });
    }

    anyhow::bail!("too many HTTP redirects")
}

// ============================================================================
// Sub-Translator Chaining Bridge (Native `zn-io` Fast Path + QuickJS Fallback)
// ============================================================================

/// Known Zotero import translator UUIDs backed natively by pure-Rust `zn-io`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_native_import_by_uuid(translator_id: &str, text: &str) -> Option<Vec<Value>> {
    let raw_json = match translator_id.trim() {
        // RIS
        "32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7" => zn_io::ris::parse_ris_json(text),
        // BibTeX & BibLaTeX
        "9cb70025-a888-4a29-a210-93ec52da40d4" | "b6e39b57-8942-4d11-8259-342c46ce395f" => {
            zn_io::bibtex::parse_bibtex_json(text)
        }
        // CSL JSON
        "bc03b4fe-436d-4a1f-ba59-de4d2d7a63f7" => zn_io::csljson::parse_csl_json(text),
        // EndNote XML
        "eb4b9a69-1457-46c0-828b-909100a23989" => zn_io::endnote::parse_endnote_xml_json(text),
        // PubMed / MEDLINE NBIB
        "3d827651-6044-456d-85f0-6c99335c39f9" | "fcf41bed-0cbc-3704-85c7-8062a0068a7a" => {
            zn_io::pubmed::parse_nbib_json(text)
        }
        // Zotero RDF
        "14763d24-8ba0-45df-8f52-b8d1108e7ac9" => zn_io::rdf::parse_zotero_rdf_json(text),
        // MODS
        "0e2235e7-babf-413c-9acf-f27cce5f059c" => zn_io::mods::parse_mods_json(text),
        // Unspecified UUID: auto-detect with zn-io
        "" => match zn_io::detect::detect_format(text)? {
            "ris" => zn_io::ris::parse_ris_json(text),
            "bibtex" => zn_io::bibtex::parse_bibtex_json(text),
            "csljson" => zn_io::csljson::parse_csl_json(text),
            "endnote-xml" => zn_io::endnote::parse_endnote_xml_json(text),
            "pubmed-nbib" => zn_io::pubmed::parse_nbib_json(text),
            "rdf" => zn_io::rdf::parse_zotero_rdf_json(text),
            "mods" => zn_io::mods::parse_mods_json(text),
            "enw" => zn_io::enw::parse_enw_json(text),
            "csv" => zn_io::csv::parse_csv_json(text),
            _ => return None,
        },
        _ => return None,
    };

    flatten_zn_io_result(&raw_json)
}

/// Converts `zn-io`'s `{ "items": [{ "data": {...}, "notes": [...], "attachments": [...] }] }`
/// envelope into flat Zotero translator item objects (`item.title`, `item.creators`, `item.tags`,
/// `item.notes`, `item.attachments`).
#[cfg(not(target_arch = "wasm32"))]
fn flatten_zn_io_result(raw_json: &str) -> Option<Vec<Value>> {
    let parsed: Value = serde_json::from_str(raw_json).ok()?;
    let entries = parsed.get("items")?.as_array()?;
    let mut out = Vec::with_capacity(entries.len());

    for entry in entries {
        let mut flat = if let Some(data) = entry.get("data").and_then(Value::as_object) {
            data.clone()
        } else if let Some(obj) = entry.as_object() {
            obj.clone()
        } else {
            continue;
        };

        // Merge top-level `notes` / `attachments` arrays if present alongside `data`.
        if let Some(notes) = entry.get("notes").and_then(Value::as_array) {
            if !notes.is_empty() {
                let normalized: Vec<Value> = notes
                    .iter()
                    .map(|n| match n {
                        Value::String(s) => json!({ "note": s }),
                        Value::Object(m) => {
                            if let Some(text) = m.get("note").or_else(|| m.get("text")) {
                                json!({ "note": text })
                            } else {
                                Value::Object(m.clone())
                            }
                        }
                        other => other.clone(),
                    })
                    .collect();
                flat.insert("notes".to_owned(), Value::Array(normalized));
            }
        }
        if let Some(atts) = entry.get("attachments").and_then(Value::as_array) {
            if !atts.is_empty() {
                flat.insert("attachments".to_owned(), Value::Array(atts.clone()));
            }
        }
        // Normalize tags to `[{ "tag": "..." }]`.
        if let Some(tags) = flat.get("tags").and_then(Value::as_array).cloned() {
            let norm_tags: Vec<Value> = tags
                .into_iter()
                .filter_map(|t| match t {
                    Value::String(s) if !s.trim().is_empty() => Some(json!({ "tag": s })),
                    Value::Object(m) if m.contains_key("tag") => Some(Value::Object(m)),
                    _ => None,
                })
                .collect();
            flat.insert("tags".to_owned(), Value::Array(norm_tags));
        }

        flat.entry("itemType".to_owned())
            .or_insert_with(|| json!("journalArticle"));
        flat.entry("creators".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        flat.entry("tags".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        flat.entry("notes".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        flat.entry("attachments".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        flat.entry("seeAlso".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));

        out.push(Value::Object(flat));
    }

    Some(out)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Deserialize)]
struct SubTranslateRequest {
    kind: String,
    #[serde(default)]
    translator_id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    html: String,
    #[serde(default)]
    search: Option<Value>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn handle_sub_translate(req_json: &str, parent_opts: &TranslatorRunOptions) -> String {
    if parent_opts.depth >= MAX_SUBTRANSLATOR_DEPTH {
        return json!({
            "ok": false,
            "items": [],
            "error": format!("sub-translator nesting depth limit exceeded ({MAX_SUBTRANSLATOR_DEPTH})")
        })
        .to_string();
    }

    let req: SubTranslateRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(err) => {
            return json!({
                "ok": false,
                "items": [],
                "error": format!("invalid sub-translate request: {err}")
            })
            .to_string();
        }
    };

    let mut child_opts = parent_opts.clone();
    child_opts.depth = parent_opts.depth.saturating_add(1);
    child_opts.selected_keys = None;
    child_opts.source_path = None;

    match req.kind.as_str() {
        "import" => {
            // 1. Prefer the real JS import translator from the catalog for 100% Zotero parity.
            if let Some(catalog) = child_opts.catalog.clone() {
                if !req.translator_id.is_empty() {
                    if let (Some(meta), Ok(source)) = (
                        catalog.find_by_id(&req.translator_id),
                        catalog.read_source(&req.translator_id),
                    ) {
                        match run_import_translator_source(
                            &source,
                            &meta.translator_id,
                            &meta.label,
                            &req.text,
                            child_opts,
                        ) {
                            Ok(res) => {
                                return json!({ "ok": !res.items.is_empty(), "items": res.items, "logs": res.logs }).to_string();
                            }
                            Err(err) => {
                                return json!({ "ok": false, "items": [], "error": err.to_string() }).to_string();
                            }
                        }
                    }
                }
            }
            // 2. Fallback: native `zn-io` parser when catalog is absent or translator ID is omitted.
            if let Some(items) = try_native_import_by_uuid(&req.translator_id, &req.text) {
                if !items.is_empty() {
                    return json!({ "ok": true, "items": items }).to_string();
                }
            }
            json!({ "ok": false, "items": [], "error": format!("no import sub-translator available for '{}'", req.translator_id) }).to_string()
        }
        "web" => {
            // Embedded Metadata fast path if catalog doesn't have the JS file.
            let is_embedded = req.translator_id == "951c027d-74ac-47d4-a107-9c3069ab7b48";
            let is_coins = req.translator_id == "05d07af9-105a-4572-99f6-a8e231c0daef";
            if let Some(catalog) = child_opts.catalog.clone() {
                if !req.translator_id.is_empty() {
                    if let (Some(meta), Ok(source)) = (
                        catalog.find_by_id(&req.translator_id),
                        catalog.read_source(&req.translator_id),
                    ) {
                        if let Ok(res) = run_web_translator_with_options(
                            &source,
                            &meta.translator_id,
                            &meta.label,
                            &req.url,
                            &req.html,
                            child_opts,
                        ) {
                            if !res.items.is_empty() {
                                return json!({ "ok": true, "items": res.items, "logs": res.logs }).to_string();
                            }
                        }
                    }
                }
            }
            if is_coins {
                if let Some(item) = extract_coins_metadata(&req.url, &req.html) {
                    return json!({ "ok": true, "items": [item] }).to_string();
                }
            }
            if is_embedded || req.translator_id.is_empty() {
                if let Some(item) = extract_embedded_metadata_fallback(&req.url, &req.html) {
                    return json!({ "ok": true, "items": [item] }).to_string();
                }
            }
            json!({ "ok": false, "items": [] }).to_string()
        }
        "search" => {
            let search_item = req.search.unwrap_or_else(|| json!({}));
            if let Some(catalog) = child_opts.catalog.clone() {
                if !req.translator_id.is_empty() {
                    if let (Some(meta), Ok(source)) = (
                        catalog.find_by_id(&req.translator_id),
                        catalog.read_source(&req.translator_id),
                    ) {
                        match run_search_translator_source(
                            &source,
                            &meta.translator_id,
                            &meta.label,
                            &search_item,
                            child_opts,
                        ) {
                            Ok(res) => {
                                return json!({ "ok": !res.items.is_empty(), "items": res.items, "logs": res.logs }).to_string();
                            }
                            Err(err) => {
                                return json!({ "ok": false, "items": [], "error": err.to_string() }).to_string();
                            }
                        }
                    }
                }
            }
            json!({ "ok": false, "items": [], "error": format!("no search sub-translator available for '{}'", req.translator_id) }).to_string()
        }
        other => json!({ "ok": false, "items": [], "error": format!("unsupported sub-translator kind: {other}") }).to_string(),
    }
}

// ============================================================================
// Wasmtime + Lumen Translator Execution Engine (Web, Import, Export, Search)
// ============================================================================

/// Reads a sub-translator's source from the catalog for `getTranslatorObject`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_translator_source_json(
    catalog: Option<&TranslatorCatalog>,
    translator_id: &str,
) -> String {
    let Some(catalog) = catalog else {
        return json!({ "ok": false }).to_string();
    };
    let id = translator_id.trim();
    if id.is_empty() {
        return json!({ "ok": false }).to_string();
    }
    if let (Some(meta), Ok(source)) = (catalog.find_by_id(id), catalog.read_source(id)) {
        let (min_version, data_mode, _) = extract_header_config(&source);
        let code = strip_translator_header(&source);
        return json!({
            "ok": true,
            "id": meta.translator_id,
            "label": meta.label,
            "code": code,
            "minVersion": min_version,
            "dataMode": data_mode,
        })
        .to_string();
    }
    json!({ "ok": false }).to_string()
}

#[cfg(not(target_arch = "wasm32"))]
fn build_host_context(
    opts: &TranslatorRunOptions,
    code_body: &str,
    translator_id: &str,
) -> TranslatorHostContext {
    let session = opts
        .http_session
        .clone()
        .unwrap_or_else(|| Arc::new(Mutex::new(HttpSessionState::default())));
    let mut sub_opts = opts.clone();
    sub_opts.http_session = Some(Arc::clone(&session));

    let vendor_hint = opts
        .catalog
        .as_ref()
        .and_then(|c| c.source_dir())
        .map(Path::to_path_buf);
    let vendor_core_source =
        crate::translator_vendor::vendor_core_bundle_js(vendor_hint.as_deref());
    let vendor_core_snapshot = if !snapshot_disabled_for_test() {
        vendor_core_source
            .and_then(|bundle| vendor_core_snapshot_bytes(vendor_hint.as_deref(), bundle).cloned())
    } else {
        None
    };
    let translator_snapshot = if !snapshot_disabled_for_test() {
        opts.source_path
            .as_deref()
            .and_then(|path| load_translator_snapshot(path, translator_id, code_body))
    } else {
        None
    };

    TranslatorHostContext {
        allow_network: opts.allow_network,
        public_only: opts.public_only,
        max_requests: opts.max_requests,
        session,
        sub_opts,
        catalog: opts.catalog.clone(),
        vendor_hint,
        vendor_core_source,
        vendor_core_snapshot,
        translator_snapshot,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn record_snapshot_telemetry(used_vendor: bool, used_translator: bool) {
    #[cfg(test)]
    {
        if used_vendor {
            VENDOR_BYTECODE_LOADS.fetch_add(1, AtomicOrdering::SeqCst);
        }
        if used_translator {
            BODY_BYTECODE_LOADS.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }
    #[cfg(not(test))]
    {
        let _ = (used_vendor, used_translator);
    }
}

/// Executes a Zotero web translator JS source in a memory- and timeout-limited
/// Wasmtime + Lumen sandbox against `(url, html)`.
pub fn run_web_translator_source(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    url: &str,
    html: &str,
    allow_network: bool,
) -> Result<JsTranslatorResult> {
    let mut opts = TranslatorRunOptions::default();
    opts.allow_network = allow_network;
    run_web_translator_with_options(source, translator_id, translator_label, url, html, opts)
}

/// Like [`run_web_translator_source`], for a translator read from `js_path`: a precompiled Lumen
/// AST snapshot (`<file>.lsnap` next to the translator, then the app cache folder) is loaded when
/// present and valid; otherwise the translator runs from source and the cache is populated in the
/// background. Snapshots never make a run fail.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_web_translator_source_at(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    url: &str,
    html: &str,
    allow_network: bool,
    js_path: Option<&Path>,
) -> Result<JsTranslatorResult> {
    let mut opts = TranslatorRunOptions::default();
    opts.allow_network = allow_network;
    opts.source_path = js_path.map(Path::to_path_buf);
    run_web_translator_with_options(source, translator_id, translator_label, url, html, opts)
}

/// Executes a Zotero web translator JS source with full [`TranslatorRunOptions`]
/// (supporting catalog-backed `Zotero.loadTranslator` chaining, two-phase multi-item
/// `Zotero.selectItems` choices, cookie jar, GET cache, and configurable SSRF/request limits).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_web_translator_with_options(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    url: &str,
    html: &str,
    opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    let code_body = strip_translator_header(source);
    let selected_json = match &opts.selected_keys {
        Some(keys) => serde_json::to_string(keys)?,
        None => "null".to_owned(),
    };
    let display_opts_json = serde_json::to_string(&opts.display_options)?;
    let host_ctx = build_host_context(&opts, code_body, translator_id);

    let req_json = json!({
        "mode": "web",
        "translator_id": translator_id,
        "translator_label": translator_label,
        "url": url,
        "html": html,
        "code": code_body,
        "selected_keys_json": selected_json,
        "display_opts_json": display_opts_json,
    })
    .to_string();

    let outcome = execute_translator_request(&req_json, host_ctx, TRANSLATOR_EXEC_TIMEOUT)?;
    record_snapshot_telemetry(
        outcome.used_vendor_snapshot,
        outcome.used_translator_snapshot,
    );

    let raw = outcome.collected;
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error
        && !err_msg.is_empty()
    {
        logs.push(format!("translator error: {err_msg}"));
    }

    Ok(JsTranslatorResult {
        translator_id: translator_id.to_owned(),
        translator_label: translator_label.to_owned(),
        detected_type: raw.detected_type,
        items: raw.items,
        choices: raw.choices,
        logs,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_header_config(source: &str) -> (String, String, Map<String, Value>) {
    let mut min_version = String::new();
    let mut data_mode = String::new();
    let mut display_defaults = Map::new();
    let trimmed = source.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if let Some(hdr) = extract_leading_json_object(trimmed)
        && let Ok(Value::Object(meta_obj)) = serde_json::from_str::<Value>(hdr)
    {
        if let Some(mv) = meta_obj.get("minVersion").and_then(Value::as_str) {
            min_version = mv.to_owned();
        }
        if let Some(dm) = meta_obj
            .get("configOptions")
            .and_then(|c| c.get("dataMode"))
            .and_then(Value::as_str)
        {
            data_mode = dm.to_owned();
        }
        if let Some(Value::Object(defaults)) = meta_obj.get("displayOptions") {
            for (k, v) in defaults {
                display_defaults.insert(k.clone(), v.clone());
            }
        }
    }
    (min_version, data_mode, display_defaults)
}

/// Executes a Zotero import translator JS source (`detectImport` + `doImport` with `Zotero.read`)
/// in a sandboxed Wasmtime + Lumen context against raw bibliographic `text`.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_import_translator_source(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    text: &str,
    opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    let (min_version, data_mode, mut merged_display) = extract_header_config(source);
    for (k, v) in &opts.display_options {
        merged_display.insert(k.clone(), v.clone());
    }
    let code_body = strip_translator_header(source);
    let display_opts_json = serde_json::to_string(&merged_display)?;
    let host_ctx = build_host_context(&opts, code_body, translator_id);

    let req_json = json!({
        "mode": "import",
        "translator_id": translator_id,
        "translator_label": translator_label,
        "text": text,
        "code": code_body,
        "display_opts_json": display_opts_json,
        "min_version": min_version,
        "data_mode": data_mode,
    })
    .to_string();

    let outcome = execute_translator_request(&req_json, host_ctx, TRANSLATOR_EXEC_TIMEOUT)?;
    record_snapshot_telemetry(
        outcome.used_vendor_snapshot,
        outcome.used_translator_snapshot,
    );

    let raw = outcome.collected;
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error
        && !err_msg.is_empty()
    {
        logs.push(format!("translator error: {err_msg}"));
    }

    Ok(JsTranslatorResult {
        translator_id: translator_id.to_owned(),
        translator_label: translator_label.to_owned(),
        detected_type: raw.detected_type,
        items: raw.items,
        choices: Vec::new(),
        logs,
    })
}

/// Executes a Zotero export translator JS source (`doExport` with `Zotero.nextItem` / `Zotero.write`
/// / `Zotero.getOption`) in a sandboxed Wasmtime + Lumen context against `items`.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_export_translator_source(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    items: &[Value],
    opts: TranslatorRunOptions,
) -> Result<JsExportResult> {
    let (min_version, data_mode, mut merged_display) = extract_header_config(source);
    for (k, v) in &opts.display_options {
        merged_display.insert(k.clone(), v.clone());
    }

    let code_body = strip_translator_header(source);
    let items_json = serde_json::to_string(items)?;
    let display_opts_json = serde_json::to_string(&merged_display)?;
    let host_ctx = build_host_context(&opts, code_body, translator_id);

    let req_json = json!({
        "mode": "export",
        "translator_id": translator_id,
        "translator_label": translator_label,
        "items_json": items_json,
        "code": code_body,
        "display_opts_json": display_opts_json,
        "min_version": min_version,
        "data_mode": data_mode,
    })
    .to_string();

    let outcome = execute_translator_request(&req_json, host_ctx, TRANSLATOR_EXEC_TIMEOUT)?;
    record_snapshot_telemetry(
        outcome.used_vendor_snapshot,
        outcome.used_translator_snapshot,
    );

    let raw = outcome.collected;
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error
        && !err_msg.is_empty()
    {
        logs.push(format!("translator error: {err_msg}"));
    }

    Ok(JsExportResult {
        translator_id: translator_id.to_owned(),
        translator_label: translator_label.to_owned(),
        output: raw.export_output,
        logs,
    })
}

/// Executes a Zotero search translator JS source (`detectSearch` + `doSearch`)
/// in a sandboxed Wasmtime + Lumen context against a search query item
/// (e.g. `{ "DOI": "...", "ISBN": "..." }`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_search_translator_source(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    search_item: &Value,
    opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    let code_body = strip_translator_header(source);
    let search_json = serde_json::to_string(search_item)?;
    let display_opts_json = serde_json::to_string(&opts.display_options)?;
    let host_ctx = build_host_context(&opts, code_body, translator_id);

    let req_json = json!({
        "mode": "search",
        "translator_id": translator_id,
        "translator_label": translator_label,
        "search_json": search_json,
        "code": code_body,
        "display_opts_json": display_opts_json,
    })
    .to_string();

    let outcome = execute_translator_request(&req_json, host_ctx, TRANSLATOR_EXEC_TIMEOUT)?;
    record_snapshot_telemetry(
        outcome.used_vendor_snapshot,
        outcome.used_translator_snapshot,
    );

    let raw = outcome.collected;
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error
        && !err_msg.is_empty()
    {
        logs.push(format!("translator error: {err_msg}"));
    }

    Ok(JsTranslatorResult {
        translator_id: translator_id.to_owned(),
        translator_label: translator_label.to_owned(),
        detected_type: raw.detected_type,
        items: raw.items,
        choices: Vec::new(),
        logs,
    })
}

/// WebAssembly counterparts — Wasmtime translator execution is unavailable on `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub fn run_web_translator_with_options(
    _source: &str,
    _translator_id: &str,
    translator_label: &str,
    _url: &str,
    _html: &str,
    _opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    Err(anyhow!(
        "WASM translator sandbox execution is unavailable on wasm32 ('{translator_label}')"
    ))
}

#[cfg(target_arch = "wasm32")]
pub fn run_import_translator_source(
    _source: &str,
    _translator_id: &str,
    translator_label: &str,
    _text: &str,
    _opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    Err(anyhow!(
        "WASM import translator execution is unavailable on wasm32 ('{translator_label}')"
    ))
}

#[cfg(target_arch = "wasm32")]
pub fn run_export_translator_source(
    _source: &str,
    _translator_id: &str,
    translator_label: &str,
    _items: &[Value],
    _opts: TranslatorRunOptions,
) -> Result<JsExportResult> {
    Err(anyhow!(
        "WASM export translator execution is unavailable on wasm32 ('{translator_label}')"
    ))
}

#[cfg(target_arch = "wasm32")]
pub fn run_search_translator_source(
    _source: &str,
    _translator_id: &str,
    translator_label: &str,
    _search_item: &Value,
    _opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    Err(anyhow!(
        "WASM search translator execution is unavailable on wasm32 ('{translator_label}')"
    ))
}

// ============================================================================
// Lumen AST Snapshot Cache (`.lsnap`) for Translators & Vendored Utilities
// ============================================================================

/// Test hook: number of translator bodies loaded from precompiled Lumen snapshots.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static BODY_BYTECODE_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Test hook: number of runs whose vendored utilities bundle loaded from a Lumen snapshot.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static VENDOR_BYTECODE_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static DISABLE_PRELUDE_BYTECODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_disabled_for_test() -> bool {
    #[cfg(test)]
    {
        DISABLE_PRELUDE_BYTECODE.load(AtomicOrdering::SeqCst)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Retained filename constant for packaging compatibility (the prelude snapshot itself is
/// embedded directly inside `translator_guest.wasm.gz`).
#[cfg(not(target_arch = "wasm32"))]
pub const PRELUDE_BYTECODE_FILE: &str = "_prelude.lsnap";

/// File name of the shipped Lumen AST snapshot of the vendored Zotero utilities bundle inside
/// the translators folder.
#[cfg(not(target_arch = "wasm32"))]
pub const VENDOR_CORE_BYTECODE_FILE: &str = "_vendor_core.lsnap";

/// Envelope magic for keyed Lumen AST snapshot files:
/// `MAGIC (8) | key_sha256 (32) | payload_len (u32 LE) | payload_sha256 (32) | payload`.
#[cfg(not(target_arch = "wasm32"))]
const SNAPSHOT_FILE_MAGIC: &[u8; 8] = b"ZLSN0001";
#[cfg(not(target_arch = "wasm32"))]
const SNAPSHOT_HEADER_BYTES: usize = 8 + 32 + 4 + 32;
#[cfg(not(target_arch = "wasm32"))]
static SNAPSHOT_TMP_NONCE: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
fn sha256_bytes(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

#[cfg(not(target_arch = "wasm32"))]
fn sha256_hex_16(parts: &[&[u8]]) -> String {
    let digest = sha256_bytes(parts);
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_cache_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("ZN_JS_CACHE_DIR") {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("0")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    crate::translator_wasm::translator_cache_dir()
}

#[cfg(not(target_arch = "wasm32"))]
fn shipped_snapshot_path(js_path: &Path) -> PathBuf {
    js_path.with_extension("lsnap")
}

#[cfg(not(target_arch = "wasm32"))]
fn read_valid_snapshot(path: &Path, key: &[u8; 32]) -> Option<Vec<u8>> {
    let raw = std::fs::read(path).ok()?;
    if raw.len() < SNAPSHOT_HEADER_BYTES {
        return None;
    }
    if &raw[0..8] != SNAPSHOT_FILE_MAGIC {
        return None;
    }
    if &raw[8..40] != key {
        return None;
    }
    let payload_len = u32::from_le_bytes(raw[40..44].try_into().ok()?) as usize;
    if raw.len() != SNAPSHOT_HEADER_BYTES.checked_add(payload_len)? {
        return None;
    }
    let payload = &raw[SNAPSHOT_HEADER_BYTES..];
    let expected_hash = sha256_bytes(&[payload]);
    if raw[44..76] != expected_hash {
        return None;
    }
    Some(payload.to_vec())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_snapshot_atomic(path: &Path, key: &[u8; 32], payload: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create snapshot dir {}", parent.display()))?;
    }
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| anyhow!("snapshot payload exceeds u32::MAX"))?;
    let payload_hash = sha256_bytes(&[payload]);

    let mut buf = Vec::with_capacity(SNAPSHOT_HEADER_BYTES + payload.len());
    buf.extend_from_slice(SNAPSHOT_FILE_MAGIC);
    buf.extend_from_slice(key);
    buf.extend_from_slice(&payload_len.to_le_bytes());
    buf.extend_from_slice(&payload_hash);
    buf.extend_from_slice(payload);

    let pid = std::process::id();
    let nonce = SNAPSHOT_TMP_NONCE.fetch_add(1, AtomicOrdering::Relaxed);
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("snap");
    let tmp = path.with_file_name(format!(".{fname}.{pid}.{nonce}.tmp"));
    std::fs::write(&tmp, &buf)
        .with_context(|| format!("failed to write temp snapshot {}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        if let Err(rm_err) = std::fs::remove_file(path) {
            log::debug!(
                "remove existing snapshot {} failed: {rm_err}",
                path.display()
            );
        }
        if let Err(err2) = std::fs::rename(&tmp, path) {
            if let Err(rm_err) = std::fs::remove_file(&tmp) {
                log::debug!("cleanup temp snapshot {} failed: {rm_err}", tmp.display());
            }
            return Err(err2).with_context(|| {
                format!("failed to rename snapshot into {} ({err})", path.display())
            });
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn vendor_core_key(bundle: &str) -> [u8; 32] {
    sha256_bytes(&[b"zinc-lumen-vendor-core-v1", bundle.as_bytes()])
}

#[cfg(not(target_arch = "wasm32"))]
fn translator_key(body: &str) -> [u8; 32] {
    sha256_bytes(&[b"zinc-lumen-translator-scope-v1", body.as_bytes()])
}

/// Global script whose Lumen AST snapshot stands in for `__znLoadTranslatorCode(body)`: the body
/// inside a zero-parameter function (its own scope, as `new Function` gives the source path),
/// whose entry points are handed to the prelude.
#[cfg(not(target_arch = "wasm32"))]
fn scoped_translator_script(body: &str) -> String {
    format!(
        "__znSetRunEntry((function () {{\n{body}\nreturn {{\n\
  detectWeb: typeof detectWeb === 'function' ? detectWeb : null,\n\
  doWeb: typeof doWeb === 'function' ? doWeb : null,\n\
  detectImport: typeof detectImport === 'function' ? detectImport : null,\n\
  doImport: typeof doImport === 'function' ? doImport : null,\n\
  doExport: typeof doExport === 'function' ? doExport : null,\n\
  detectSearch: typeof detectSearch === 'function' ? detectSearch : null,\n\
  doSearch: typeof doSearch === 'function' ? doSearch : null\n\
}};\n}})());\n"
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_snapshot(
    key: &[u8; 32],
    shipped: Option<PathBuf>,
    cache_file: Option<PathBuf>,
    source: &str,
) -> Option<Vec<u8>> {
    if let Some(snap) = shipped.as_deref().and_then(|f| read_valid_snapshot(f, key)) {
        return Some(snap);
    }
    if let Some(snap) = cache_file
        .as_deref()
        .and_then(|f| read_valid_snapshot(f, key))
    {
        return Some(snap);
    }
    let snap = compile_lumen_snapshot(source).ok()?;
    if let Some(file) = &cache_file {
        let _ = write_snapshot_atomic(file, key, &snap);
    }
    Some(snap)
}

/// Precompiled Lumen AST snapshot for the vendored Zotero utilities bundle, resolved once per
/// process: shipped `_vendor_core.lsnap`, then the cache folder, then compiled via the WASM guest.
#[cfg(not(target_arch = "wasm32"))]
fn vendor_core_snapshot_bytes(
    translators_dir: Option<&Path>,
    bundle: &str,
) -> Option<&'static Vec<u8>> {
    static VENDOR_CORE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    VENDOR_CORE
        .get_or_init(|| {
            let key = vendor_core_key(bundle);
            let key_short = sha256_hex_16(&[&key]);
            resolve_snapshot(
                &key,
                translators_dir.map(|d| d.join(VENDOR_CORE_BYTECODE_FILE)),
                snapshot_cache_dir()
                    .map(|d| d.join(format!("translator-vendor-core-{key_short}.lsnap"))),
                bundle,
            )
        })
        .as_ref()
}

#[cfg(not(target_arch = "wasm32"))]
fn translator_cache_file(translator_id: &str) -> Option<PathBuf> {
    snapshot_cache_dir().map(|d| {
        let h = sha256_hex_16(&[translator_id.as_bytes()]);
        d.join(format!("translator-{h}.lsnap"))
    })
}

/// Looks up a valid precompiled Lumen snapshot for a translator body (shipped `<file>.lsnap`
/// next to `js_path`, then the app cache folder). On cache miss, starts a background compile so
/// subsequent runs load the precompiled AST snapshot directly.
#[cfg(not(target_arch = "wasm32"))]
fn load_translator_snapshot(js_path: &Path, translator_id: &str, body: &str) -> Option<Vec<u8>> {
    let key = translator_key(body);
    let cache_file = translator_cache_file(translator_id);
    let candidates = std::iter::once(shipped_snapshot_path(js_path)).chain(cache_file.clone());
    for path in candidates {
        if let Some(bytes) = read_valid_snapshot(&path, &key) {
            return Some(bytes);
        }
    }
    if let Some(file) = cache_file {
        let body = body.to_owned();
        let _ = std::thread::Builder::new()
            .name("zn-translator-snapshot".to_owned())
            .spawn(move || {
                if let Ok(snap) = compile_lumen_snapshot(&scoped_translator_script(&body)) {
                    let _ = write_snapshot_atomic(&file, &translator_key(&body), &snap);
                }
            });
    }
    None
}

/// Result of [`precompile_translators`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone)]
pub struct PrecompileReport {
    pub compiled: usize,
    pub failed: Vec<String>,
    pub bytes: u64,
}

/// Packaging step: precompile `_vendor_core.lsnap` (when the vendored utilities tree is present)
/// and one `<name>.lsnap` Lumen AST snapshot per `*.js` translator in `dir`.
/// Translators that do not compile are listed in `failed` (they still run from source).
#[cfg(not(target_arch = "wasm32"))]
pub fn precompile_translators(dir: &Path) -> Result<PrecompileReport> {
    let mut report = PrecompileReport::default();

    if let Some(bundle) = crate::translator_vendor::vendor_core_bundle_js(Some(dir)) {
        match compile_lumen_snapshot(bundle) {
            Ok(snap) => {
                write_snapshot_atomic(
                    &dir.join(VENDOR_CORE_BYTECODE_FILE),
                    &vendor_core_key(bundle),
                    &snap,
                )
                .with_context(|| format!("failed to write vendor snapshot in {}", dir.display()))?;
                report.compiled += 1;
                report.bytes += snap.len() as u64;
            }
            Err(err) => report
                .failed
                .push(format!("{VENDOR_CORE_BYTECODE_FILE}: {err}")),
        }
    }

    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("js"))
        .collect();
    files.sort();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(4);
    let chunk = files.len().div_ceil(threads.max(1)).max(1);
    let results: Vec<(PathBuf, Result<u64>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|path| (path.clone(), compile_one_translator(path)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    for (path, res) in results {
        match res {
            Ok(n) => {
                report.compiled += 1;
                report.bytes += n;
            }
            Err(err) => report.failed.push(format!("{}: {err}", path.display())),
        }
    }
    Ok(report)
}

/// Packaging entry point (`zinc-gpui --precompile-js <vendor-dir>`): precompile shipped JavaScript
/// under `vendor_dir` (`citeproc_commonjs.js` via `zn-cite-runtime`, `translators/*.js` to Lumen
/// `.lsnap` AST snapshots). Errors out when nothing is present to precompile.
#[cfg(not(target_arch = "wasm32"))]
pub fn precompile_vendor_js(vendor_dir: &Path) -> Result<String> {
    let mut summary = String::new();
    let citeproc = vendor_dir.join("citeproc_commonjs.js");
    if citeproc.is_file() {
        summary.push_str(&zn_cite_runtime::precompile_citeproc_files(&citeproc)?);
    }
    let translators = vendor_dir.join("translators");
    if translators.is_dir() {
        let report = precompile_translators(&translators)?;
        summary.push_str(&format!(
            "translators: {} compiled, {} failed, {} bytes\n",
            report.compiled,
            report.failed.len(),
            report.bytes
        ));
        for f in &report.failed {
            summary.push_str(&format!("  not precompiled: {f}\n"));
        }
    }
    if summary.is_empty() {
        anyhow::bail!("nothing to precompile in {}", vendor_dir.display());
    }
    Ok(summary)
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_one_translator(path: &Path) -> Result<u64> {
    let source = std::fs::read_to_string(path)?;
    let body = strip_translator_header(&source);
    let snap = compile_lumen_snapshot(&scoped_translator_script(body))?;
    let out = shipped_snapshot_path(path);
    write_snapshot_atomic(&out, &translator_key(body), &snap)?;
    Ok(snap.len() as u64)
}

#[cfg(not(target_arch = "wasm32"))]
fn strip_translator_header(source: &str) -> &str {
    let trimmed = source.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if let Some(header) = extract_leading_json_object(trimmed) {
        &trimmed[header.len()..]
    } else {
        source
    }
}

// ============================================================================
// Pure-Rust Fast Embedded Metadata Extractor (HighWire / Dublin Core / OG)
// ============================================================================

/// Fast, zero-JS fallback extractor combining:
/// 1. HighWire / Google Scholar `citation_*`, PRISM, Dublin Core `DC.*`, OpenGraph `og:*`, `<title>`
/// 2. Schema.org JSON-LD (`<script type="application/ld+json">`)
/// 3. COinS / OpenURL KEV (`<span class="Z3988" title="...">`)
/// 4. URL-embedded scholarly identifiers (DOI, arXiv, PMID, PMCID)
///
/// Returns `Some(item_json)` whenever a title or scholarly metadata is present, or
/// `None` if the HTML has no extractable metadata at all.
pub fn extract_embedded_metadata_fallback(url: &str, html: &str) -> Option<Value> {
    let mut primary = extract_meta_tag_item(url, html);
    let json_ld = extract_json_ld_metadata(url, html);
    let coins = extract_coins_metadata(url, html);

    for candidate in [json_ld, coins].into_iter().flatten() {
        match &mut primary {
            Some(base) => merge_item_metadata(base, candidate),
            None => primary = Some(candidate),
        }
    }

    if let Some(ref mut item) = primary {
        apply_url_identifiers(item, url);
    }
    primary
}

fn extract_meta_tag_item(url: &str, html: &str) -> Option<Value> {
    let metas = extract_meta_tags(html);
    let page_title = extract_html_title(html);
    let canonical_url = extract_canonical_link(html);

    if metas.is_empty() && page_title.is_none() {
        return None;
    }

    let get_first = |keys: &[&str]| -> Option<String> {
        for &k in keys {
            if let Some(vals) = metas.get(k) {
                if let Some(v) = vals.iter().find(|s| !s.trim().is_empty()) {
                    return Some(collapse_ws(v));
                }
            }
        }
        None
    };

    let get_all = |keys: &[&str]| -> Vec<String> {
        let mut out = Vec::new();
        for &k in keys {
            if let Some(vals) = metas.get(k) {
                for v in vals {
                    let cleaned = collapse_ws(v);
                    if !cleaned.is_empty() {
                        out.push(cleaned);
                    }
                }
            }
        }
        out
    };

    // Infer itemType from HighWire / Dublin Core / OpenGraph signals.
    let mut item_type = "webpage";
    if get_first(&["citation_journal_title", "prism.publicationname"]).is_some() {
        item_type = "journalArticle";
    } else if get_first(&["citation_conference_title", "citation_conference"]).is_some() {
        item_type = "conferencePaper";
    } else if get_first(&["citation_book_title", "citation_inbook_title"]).is_some() {
        item_type = "bookSection";
    } else if get_first(&["citation_dissertation_institution"]).is_some() {
        item_type = "thesis";
    } else if get_first(&["citation_technical_report_institution"]).is_some() {
        item_type = "report";
    } else if get_first(&["citation_arxiv_id"]).is_some() {
        item_type = "preprint";
    } else if get_first(&["citation_isbn"]).is_some() {
        item_type = "book";
    } else if get_first(&["citation_title", "citation_doi"]).is_some() {
        item_type = "journalArticle";
    } else if let Some(dc_type) = get_first(&["dc.type", "dcterms.type", "og:type"]) {
        let lower = dc_type.to_ascii_lowercase();
        if lower.contains("article") || lower.contains("journal") {
            item_type = "journalArticle";
        } else if lower.contains("book") {
            item_type = "book";
        } else if lower.contains("preprint") {
            item_type = "preprint";
        } else if lower.contains("thesis") || lower.contains("dissertation") {
            item_type = "thesis";
        } else if lower.contains("report") {
            item_type = "report";
        } else if lower.contains("conference") || lower.contains("proceeding") {
            item_type = "conferencePaper";
        }
    }

    let title = get_first(&[
        "citation_title",
        "dc.title",
        "dcterms.title",
        "og:title",
        "twitter:title",
    ])
    .or(page_title)?;

    let mut item = Map::new();
    item.insert("itemType".to_owned(), json!(item_type));
    item.insert("title".to_owned(), json!(title));

    // Creators (authors + editors).
    let mut creators = Vec::new();
    let raw_authors = {
        let hw = get_all(&["citation_author", "citation_authors"]);
        if !hw.is_empty() {
            hw
        } else {
            let dc = get_all(&["dc.creator", "dcterms.creator"]);
            if !dc.is_empty() {
                dc
            } else {
                get_all(&["article:author", "author"])
            }
        }
    };
    for raw in raw_authors {
        for part in split_author_list(&raw) {
            if let Some(c) = parse_creator_rust(&part, "author") {
                creators.push(c);
            }
        }
    }
    for raw in get_all(&["citation_editor", "citation_editors"]) {
        for part in split_author_list(&raw) {
            if let Some(c) = parse_creator_rust(&part, "editor") {
                creators.push(c);
            }
        }
    }
    item.insert("creators".to_owned(), Value::Array(creators));

    // Publication venue fields.
    if let Some(journal) = get_first(&[
        "citation_journal_title",
        "prism.publicationname",
        "dc.source",
        "dc.relation.ispartof",
    ]) {
        item.insert("publicationTitle".to_owned(), json!(journal));
    } else if item_type == "webpage" {
        if let Some(site) = get_first(&["og:site_name"]) {
            item.insert("websiteTitle".to_owned(), json!(site));
        }
    }
    if let Some(abbrev) = get_first(&["citation_journal_abbrev"]) {
        item.insert("journalAbbreviation".to_owned(), json!(abbrev));
    }
    if let Some(book_title) = get_first(&["citation_book_title", "citation_inbook_title"]) {
        item.insert("bookTitle".to_owned(), json!(book_title));
    }
    if let Some(conf) = get_first(&["citation_conference_title", "citation_conference"]) {
        item.insert("conferenceName".to_owned(), json!(conf));
    }
    if let Some(univ) = get_first(&["citation_dissertation_institution"]) {
        item.insert("university".to_owned(), json!(univ));
    }
    if let Some(inst) = get_first(&["citation_technical_report_institution"]) {
        item.insert("institution".to_owned(), json!(inst));
    }
    if let Some(series) = get_first(&["citation_series_title"]) {
        item.insert("series".to_owned(), json!(series));
    }
    if let Some(publisher) = get_first(&["citation_publisher", "dc.publisher", "dcterms.publisher"])
    {
        item.insert("publisher".to_owned(), json!(publisher));
    }

    // Bibliographic locator fields.
    if let Some(vol) = get_first(&["citation_volume", "prism.volume"]) {
        item.insert("volume".to_owned(), json!(vol));
    }
    if let Some(issue) = get_first(&["citation_issue", "prism.number"]) {
        item.insert("issue".to_owned(), json!(issue));
    }
    let first_page = get_first(&["citation_firstpage", "prism.startingpage"]);
    let last_page = get_first(&["citation_lastpage", "prism.endingpage"]);
    match (first_page, last_page) {
        (Some(fp), Some(lp)) if !fp.contains('-') => {
            item.insert("pages".to_owned(), json!(format!("{fp}-{lp}")));
        }
        (Some(fp), _) => {
            item.insert("pages".to_owned(), json!(fp));
        }
        (None, Some(lp)) => {
            item.insert("pages".to_owned(), json!(lp));
        }
        (None, None) => {}
    }

    // Date.
    if let Some(date) = get_first(&[
        "citation_publication_date",
        "citation_date",
        "citation_cover_date",
        "citation_online_date",
        "dc.date",
        "dcterms.issued",
        "dc.date.issued",
        "article:published_time",
        "prism.publicationdate",
        "citation_year",
    ]) {
        item.insert("date".to_owned(), json!(normalize_date_str(&date)));
    }

    // Identifiers: DOI, ISSN, ISBN, arXiv, PMID.
    let mut doi = get_first(&["citation_doi", "prism.doi"]).map(|d| clean_doi_str(&d));
    let mut isbn = get_first(&["citation_isbn", "prism.isbn"]);
    let mut issn = {
        let all_issn = get_all(&[
            "citation_issn",
            "citation_eissn",
            "prism.issn",
            "prism.eissn",
        ]);
        if all_issn.is_empty() {
            None
        } else {
            Some(all_issn.join(", "))
        }
    };
    for ident in get_all(&["dc.identifier", "dcterms.identifier"]) {
        let lower = ident.to_ascii_lowercase();
        if doi.is_none()
            && (lower.starts_with("doi:")
                || lower.starts_with("10.")
                || lower.contains("doi.org/10."))
        {
            doi = Some(clean_doi_str(&ident));
        } else if isbn.is_none() && lower.starts_with("isbn") {
            isbn = Some(
                ident
                    .trim_start_matches(|c: char| !c.is_ascii_digit())
                    .to_owned(),
            );
        } else if issn.is_none() && lower.starts_with("issn") {
            issn = Some(
                ident
                    .trim_start_matches(|c: char| !c.is_ascii_digit())
                    .to_owned(),
            );
        }
    }
    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        item.insert("DOI".to_owned(), json!(d));
    }
    if let Some(s) = issn.filter(|s| !s.is_empty()) {
        item.insert("ISSN".to_owned(), json!(s));
    }
    if let Some(b) = isbn.filter(|s| !s.is_empty()) {
        item.insert("ISBN".to_owned(), json!(b));
    }

    let mut extra_lines = Vec::new();
    if let Some(arxiv) = get_first(&["citation_arxiv_id"]) {
        extra_lines.push(format!("arXiv:{arxiv}"));
    }
    if let Some(pmid) = get_first(&["citation_pmid"]) {
        extra_lines.push(format!("PMID: {pmid}"));
    }
    if !extra_lines.is_empty() {
        item.insert("extra".to_owned(), json!(extra_lines.join("\n")));
    }

    // Abstract, language, rights.
    if let Some(abs) = get_first(&[
        "citation_abstract",
        "dc.description",
        "dcterms.abstract",
        "og:description",
        "description",
    ]) {
        item.insert("abstractNote".to_owned(), json!(abs));
    }
    if let Some(lang) = get_first(&["citation_language", "dc.language", "dcterms.language"]) {
        item.insert("language".to_owned(), json!(lang));
    }
    if let Some(rights) = get_first(&["dc.rights", "dcterms.rights"]) {
        item.insert("rights".to_owned(), json!(rights));
    }

    // URL.
    let resolved_url = get_first(&[
        "citation_public_url",
        "citation_abstract_html_url",
        "citation_fulltext_html_url",
        "og:url",
    ])
    .or(canonical_url)
    .or_else(|| {
        let u = url.trim();
        if u.is_empty() {
            None
        } else {
            Some(u.to_owned())
        }
    });
    if let Some(u) = resolved_url {
        item.insert("url".to_owned(), json!(u));
    }

    // Tags.
    let mut tags = Vec::new();
    let mut seen_tags = std::collections::HashSet::new();
    for raw_kw in get_all(&["citation_keywords", "dc.subject", "article:tag", "keywords"]) {
        for part in raw_kw.split([';', ',']) {
            let t = part.trim();
            if !t.is_empty() && seen_tags.insert(t.to_ascii_lowercase()) {
                tags.push(json!({ "tag": t }));
            }
        }
    }
    item.insert("tags".to_owned(), Value::Array(tags));

    // Attachments (PDF link if advertised).
    let mut attachments = Vec::new();
    if let Some(pdf_url) = get_first(&["citation_pdf_url"]) {
        let abs_pdf = resolve_redirect_url(url, &pdf_url).unwrap_or(pdf_url);
        attachments.push(json!({
            "title": "Full Text PDF",
            "url": abs_pdf,
            "mimeType": "application/pdf",
        }));
    }
    item.insert("attachments".to_owned(), Value::Array(attachments));
    item.insert("notes".to_owned(), Value::Array(Vec::new()));
    item.insert("seeAlso".to_owned(), Value::Array(Vec::new()));

    Some(Value::Object(item))
}

fn extract_meta_tags(html: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find("<meta") {
        let start = pos + rel;
        let after_name = start + 5;
        if after_name >= bytes.len()
            || !(bytes[after_name].is_ascii_whitespace()
                || bytes[after_name] == b'/'
                || bytes[after_name] == b'>')
        {
            pos = after_name;
            continue;
        }
        let Some(tag_end_rel) = find_tag_end(&html[after_name..]) else {
            break;
        };
        let attrs_raw = &html[after_name..after_name + tag_end_rel];
        pos = after_name + tag_end_rel + 1;

        let attrs = parse_html_attributes(attrs_raw);
        let key = attrs
            .get("name")
            .or_else(|| attrs.get("property"))
            .map(|s| s.trim().to_ascii_lowercase());
        let val = attrs
            .get("content")
            .or_else(|| attrs.get("contents"))
            .map(|s| decode_html_entities(s));

        if let (Some(k), Some(v)) = (key, val) {
            if !k.is_empty() && !v.trim().is_empty() {
                for single_key in k.split_whitespace() {
                    map.entry(single_key.to_owned())
                        .or_default()
                        .push(v.clone());
                }
            }
        }
    }
    map
}

fn extract_canonical_link(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<link") {
        let start = pos + rel + 5;
        let Some(end_rel) = find_tag_end(&html[start..]) else {
            break;
        };
        let attrs = parse_html_attributes(&html[start..start + end_rel]);
        pos = start + end_rel + 1;
        if attrs.get("rel").is_some_and(|r| {
            r.split_whitespace()
                .any(|w| w.eq_ignore_ascii_case("canonical"))
        }) {
            if let Some(href) = attrs.get("href").filter(|s| !s.trim().is_empty()) {
                return Some(decode_html_entities(href).trim().to_owned());
            }
        }
    }
    None
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = html[start_tag..].find('>')? + start_tag + 1;
    let end_tag = lower[after_open..].find("</title")? + after_open;
    let decoded = decode_html_entities(&html[after_open..end_tag]);
    let cleaned = collapse_ws(&decoded);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in s.bytes().enumerate() {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(idx),
                _ => {}
            },
        }
    }
    None
}

fn parse_html_attributes(raw: &str) -> HashMap<String, String> {
    let mut attrs = HashMap::new();
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = raw[name_start..i].to_ascii_lowercase();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }
            let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let slice = &raw[v_start..i];
                if i < len {
                    i += 1;
                }
                slice.to_owned()
            } else {
                let v_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                raw[v_start..i].to_owned()
            };
            if !name.is_empty() {
                attrs.insert(name, val);
            }
        } else if !name.is_empty() {
            attrs.insert(name, String::new());
        }
    }
    attrs
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&n| n > 0 && n <= 12) {
            let ent = &after[..semi];
            let decoded_char =
                if let Some(num) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                    u32::from_str_radix(num, 16).ok().and_then(char::from_u32)
                } else if let Some(num) = ent.strip_prefix('#') {
                    num.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    match ent {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some(' '),
                        "ndash" => Some('\u{2013}'),
                        "mdash" => Some('\u{2014}'),
                        "lsquo" => Some('\u{2018}'),
                        "rsquo" => Some('\u{2019}'),
                        "ldquo" => Some('\u{201C}'),
                        "rdquo" => Some('\u{201D}'),
                        "copy" => Some('\u{00A9}'),
                        "hellip" => Some('\u{2026}'),
                        _ => None,
                    }
                };
            if let Some(ch) = decoded_char {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_doi_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(idx) = trimmed.find("10.") {
        trimmed[idx..]
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ' '))
            .to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn normalize_date_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 10 {
        let prefix = &trimmed[..10];
        let b = prefix.as_bytes();
        if b[0..4].iter().all(u8::is_ascii_digit)
            && (b[4] == b'-' || b[4] == b'/')
            && b[5..7].iter().all(u8::is_ascii_digit)
            && (b[7] == b'-' || b[7] == b'/')
            && b[8..10].iter().all(u8::is_ascii_digit)
        {
            return format!("{}-{}-{}", &prefix[0..4], &prefix[5..7], &prefix[8..10]);
        }
    }
    trimmed.replace('/', "-")
}

fn split_author_list(raw: &str) -> Vec<String> {
    if raw.contains(';') {
        return raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    vec![raw.trim().to_owned()]
}

fn parse_creator_rust(raw: &str, role: &str) -> Option<Value> {
    let name = collapse_ws(raw);
    if name.is_empty() {
        return None;
    }
    if let Some((last, first)) = name.split_once(',') {
        let last = last.trim();
        let first = first.trim();
        if !last.is_empty() {
            return Some(json!({
                "creatorType": role,
                "firstName": first,
                "lastName": last,
            }));
        }
    }
    if let Some((first, last)) = name.rsplit_once(' ') {
        Some(json!({
            "creatorType": role,
            "firstName": first.trim(),
            "lastName": last.trim(),
        }))
    } else {
        Some(json!({
            "creatorType": role,
            "lastName": name,
            "fieldMode": 1,
        }))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod bytecode_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    const TRANSLATOR: &str = r#"{
        "translatorID": "99999999-0000-4000-8000-000000000001",
        "label": "Snapshot Test", "creator": "t", "target": "^https://bc\\.example/",
        "minVersion": "5.0", "maxVersion": "", "priority": 100, "inRepository": false,
        "translatorType": 4, "lastUpdated": "2025-01-01 00:00:00"
    }
    var counter = 0;
    let lexical = "lex";
    function helper(s) { counter++; return s.toUpperCase() + lexical; }
    function detectWeb(doc, url) { return "journalArticle"; }
    function doWeb(doc, url) {
        var item = new Zotero.Item("journalArticle");
        item.title = helper(doc.title || "none") + counter;
        item.complete();
    }
    "#;
    const HTML: &str = "<html><head><title>hello</title></head><body></body></html>";

    /// Tests that read `BODY_BYTECODE_LOADS` run one at a time.
    static COUNTER_TESTS: Mutex<()> = Mutex::new(());

    fn run(dir: &Path, name: &str, src: &str) -> JsTranslatorResult {
        run_web_translator_source_at(
            src,
            "99999999-0000-4000-8000-000000000001",
            "Snapshot Test",
            "https://bc.example/a",
            HTML,
            false,
            Some(&dir.join(name)),
        )
        .unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zn-tr-snap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn shipped_snapshot_keeps_global_script_semantics_and_falls_back_safely() {
        let _serial = COUNTER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: tests in this module share one process and are serialized by `COUNTER_TESTS`.
        unsafe { std::env::set_var("ZN_JS_CACHE_DIR", "off") };
        let dir = temp("ship");
        std::fs::write(dir.join("t.js"), TRANSLATOR).unwrap();

        let from_source = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(from_source.items[0]["title"], "HELLOlex1");

        let report = precompile_translators(&dir).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(dir.join("t.lsnap").is_file());

        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let from_snap = run(&dir, "t.js", TRANSLATOR);
        assert!(
            BODY_BYTECODE_LOADS.load(Ordering::SeqCst) > before,
            "snapshot not used"
        );
        assert_eq!(from_snap.items, from_source.items);
        assert_eq!(from_snap.detected_type, from_source.detected_type);

        // Corrupt shipped file: source is used, result identical.
        let snap = dir.join("t.lsnap");
        let mut bytes = std::fs::read(&snap).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&snap, &bytes).unwrap();
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let corrupt = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst), before);
        assert_eq!(corrupt.items, from_source.items);

        // Translator edited after packaging (key mismatch): stale snapshot ignored.
        precompile_translators(&dir).unwrap();
        let edited = TRANSLATOR.replace("lex", "LEX");
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let res = run(&dir, "t.js", &edited);
        assert_eq!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst), before);
        assert_eq!(res.items[0]["title"], "HELLOLEX1");

        // Rejected-by-Lumen payload with valid envelope: still falls back cleanly.
        let key = translator_key(strip_translator_header(TRANSLATOR));
        write_snapshot_atomic(&snap, &key, &[0xabu8; 256]).unwrap();
        let res = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(res.items, from_source.items);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_do_web_items_complete_after_promise_jobs() {
        const ASYNC_TRANSLATOR: &str = r#"
        function detectWeb(doc, url) { return "journalArticle"; }
        async function doWeb(doc, url) {
            Promise.reject(new Error("ignored side rejection"));
            for (var i = 0; i < 50; i++) { await Promise.resolve(i); }
            var item = new Zotero.Item("journalArticle");
            item.title = "async " + doc.title;
            item.complete();
        }
        "#;
        let res = run_web_translator_source(
            ASYNC_TRANSLATOR,
            "99999999-0000-4000-8000-000000000002",
            "Async Test",
            "https://bc.example/a",
            HTML,
            false,
        )
        .unwrap();
        assert_eq!(res.items.len(), 1, "logs: {:?}", res.logs);
        assert_eq!(res.items[0]["title"], "async hello");
    }

    #[test]
    fn precompile_vendor_js_reports_missing_inputs() {
        let dir = temp("empty");
        assert!(precompile_vendor_js(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod native_dom_tests {
    use super::*;
    use crate::translator_dom::{DISABLE_NATIVE_DOM, NATIVE_PARSE_RUNS};
    use std::sync::atomic::Ordering;

    /// Tests that flip `DISABLE_NATIVE_DOM` or read `NATIVE_PARSE_RUNS` run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    const HEADER: &str = r#"{
        "translatorID": "99999999-0000-4000-8000-0000000000d0",
        "label": "DOM Test", "creator": "t", "target": "^https://dom\\.example/",
        "minVersion": "5.0", "maxVersion": "", "priority": 100, "inRepository": false,
        "translatorType": 4, "lastUpdated": "2025-01-01 00:00:00"
    }
    "#;

    /// A scholarly article page, padded past the size where the sandbox memoizes the parse.
    fn article_html(marker: &str) -> String {
        let filler = "<p>Lorem ipsum dolor sit amet, consectetur adipiscing elit.</p>\n".repeat(90);
        format!(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Deep &amp; shallow learning &#8211; Journal of Tests</title>
<meta name="citation_title" content="Deep &amp; shallow learning">
<meta name="citation_author" content="Doe, Jane">
<meta name="citation_author" content="Roe, Richard">
<meta name="citation_doi" content="10.1234/jt.2024.001">
<meta property="og:title" content="Deep learning">
<link rel="canonical" href="https://dom.example/article/1">
<script type="application/ld+json">{{"@type":"ScholarlyArticle","headline":"x < y"}}</script>
</head>
<body class="article">
<header><h1 class="title">Deep <em>and</em> shallow learning</h1></header>
<section id="abstract"><h2>Abstract</h2><p>We study <b>depth</b>.</p></section>
<section class="body"><div class="sec"><p>Intro with <span class="em">nested <i>markup</i></span> inside.</p></div></section>
<figure id="fig1" data-src="img/f1.png"><img src="img/f1.png" alt="Figure 1"><figcaption>Fig. 1</figcaption></figure>
<ol class="refs">
<li><a href="https://doi.org/10.1/a">Ref A</a></li>
<li><a href="/rel/b?x=1&amp;y=2">Ref B</a></li>
</ol>
{filler}<!-- {marker} -->
</body>
</html>"#
        )
    }

    fn run(body: &str, html: &str) -> JsTranslatorResult {
        let source = format!("{HEADER}{body}");
        run_web_translator_source(
            &source,
            "99999999-0000-4000-8000-0000000000d0",
            "DOM Test",
            "https://dom.example/article/1",
            html,
            false,
        )
        .unwrap()
    }

    fn native_runs() -> usize {
        NATIVE_PARSE_RUNS.with(|n| n.get())
    }

    const PARITY: &str = r##"
    function detectWeb(doc, url) { return "journalArticle"; }
    function doWeb(doc, url) {
        var text = function (sel) {
            var el = doc.querySelector(sel);
            return el ? el.textContent.replace(/\s+/g, " ").trim() : null;
        };
        var report = {
            title: doc.title,
            lang: doc.documentElement.getAttribute("lang"),
            rootTag: doc.documentElement.localName,
            bodyTag: doc.body.localName,
            headMeta: doc.head.querySelectorAll("meta").length,
            citationTitle: doc.querySelector('meta[name="citation_title"]').getAttribute("content"),
            authors: Array.from(doc.querySelectorAll('meta[name="citation_author"]')).map(function (m) { return m.getAttribute("content"); }),
            doi: doc.querySelector('meta[name="citation_doi"]').content,
            og: doc.querySelector('meta[property="og:title"]').getAttribute("content"),
            canonical: doc.querySelector('link[rel="canonical"]').getAttribute("href"),
            jsonld: doc.querySelector('script[type="application/ld+json"]').textContent,
            h1: text("h1.title"),
            h1Em: text("h1.title em"),
            abstract: text("#abstract p"),
            nested: text("section.body div.sec span.em"),
            nestedItalic: text("span.em > i"),
            refs: Array.from(doc.querySelectorAll("ol.refs > li a")).map(function (a) { return a.getAttribute("href") + "|" + a.textContent; }),
            refHref: doc.querySelectorAll("ol.refs li")[1].querySelector("a").href,
            counts: {
                meta: doc.querySelectorAll("meta").length,
                li: doc.querySelectorAll("li").length,
                a: doc.getElementsByTagName("a").length,
                p: doc.getElementsByTagName("p").length
            },
            figSrc: doc.getElementById("fig1").getAttribute("data-src"),
            figImgAlt: doc.querySelector("#fig1 img").getAttribute("alt"),
            bodyClass: doc.body.className,
            missing: doc.querySelector(".nope"),
            parentOfEm: doc.querySelector("h1 em").parentNode.localName
        };
        var item = new Zotero.Item("journalArticle");
        item.title = "parity";
        item.abstractNote = JSON.stringify(report);
        item.complete();
    }
    "##;

    fn parity_report(html: &str) -> Value {
        let res = run(PARITY, html);
        assert_eq!(res.items.len(), 1, "logs: {:?}", res.logs);
        let note = res.items[0]["abstractNote"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        serde_json::from_str(&note)
            .unwrap_or_else(|e| panic!("bad report {note:?}: {e}; logs {:?}", res.logs))
    }

    #[test]
    fn native_dom_answers_queries_like_the_javascript_parser() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

        DISABLE_NATIVE_DOM.store(false, Ordering::SeqCst);
        let before = native_runs();
        let native = parity_report(&article_html("native"));
        assert!(native_runs() > before, "native parser was not used");

        DISABLE_NATIVE_DOM.store(true, Ordering::SeqCst);
        let js = parity_report(&article_html("javascript"));
        DISABLE_NATIVE_DOM.store(false, Ordering::SeqCst);

        assert_eq!(native, js);
        // Both are right, not both empty.
        assert_eq!(
            native["title"],
            "Deep & shallow learning \u{2013} Journal of Tests"
        );
        assert_eq!(native["lang"], "en");
        assert_eq!(native["bodyTag"], "body");
        assert_eq!(
            native["authors"],
            serde_json::json!(["Doe, Jane", "Roe, Richard"])
        );
        assert_eq!(native["doi"], "10.1234/jt.2024.001");
        assert_eq!(native["h1"], "Deep and shallow learning");
        assert_eq!(native["h1Em"], "and");
        assert_eq!(native["abstract"], "We study depth.");
        assert_eq!(native["nested"], "nested markup");
        assert_eq!(native["nestedItalic"], "markup");
        assert_eq!(
            native["refs"],
            serde_json::json!(["https://doi.org/10.1/a|Ref A", "/rel/b?x=1&y=2|Ref B"])
        );
        assert_eq!(native["counts"]["li"], 2);
        assert_eq!(native["figSrc"], "img/f1.png");
        assert_eq!(
            native["jsonld"],
            "{\"@type\":\"ScholarlyArticle\",\"headline\":\"x < y\"}"
        );
        assert_eq!(native["missing"], Value::Null);
        assert_eq!(native["parentOfEm"], "h1");
    }

    #[test]
    fn page_is_not_parsed_until_a_translator_reads_the_tree() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        DISABLE_NATIVE_DOM.store(false, Ordering::SeqCst);

        // detectWeb looks at the URL only; doWeb never reads the page.
        let url_only = r#"
        function detectWeb(doc, url) { return /\/article\//.test(url) ? "journalArticle" : false; }
        function doWeb(doc, url) {
            var item = new Zotero.Item("journalArticle");
            item.title = "from " + url;
            item.complete();
        }
        "#;
        let before = native_runs();
        let res = run(url_only, &article_html("lazy-url-only"));
        assert_eq!(res.items[0]["title"], "from https://dom.example/article/1");
        assert_eq!(res.detected_type.as_deref(), Some("journalArticle"));
        assert_eq!(
            native_runs(),
            before,
            "page parsed although no translator code read it"
        );

        // A detectWeb that bails out before touching `doc` costs nothing either.
        let early_exit = r#"
        function detectWeb(doc, url) {
            if (!/\/nope\//.test(url)) return false;
            return doc.title ? "journalArticle" : false;
        }
        function doWeb(doc, url) { throw new Error("must not run"); }
        "#;
        let before = native_runs();
        let res = run(early_exit, &article_html("lazy-early-exit"));
        assert_eq!(res.detected_type, None);
        assert_eq!(native_runs(), before);

        // `url`, `location` and `createElement` do not need the tree either.
        let no_tree = r#"
        function detectWeb(doc, url) {
            doc.createElement("div");
            return doc.URL === url && doc.location.pathname === "/article/1" ? "journalArticle" : false;
        }
        function doWeb(doc, url) {
            var item = new Zotero.Item("journalArticle");
            item.title = doc.location.hostname;
            item.complete();
        }
        "#;
        let before = native_runs();
        let res = run(no_tree, &article_html("lazy-no-tree"));
        assert_eq!(res.items[0]["title"], "dom.example");
        assert_eq!(native_runs(), before);
    }

    const READS_TREE: &str = r#"
    function detectWeb(doc, url) { return doc.title ? "journalArticle" : false; }
    function doWeb(doc, url) {
        var item = new Zotero.Item("journalArticle");
        item.title = doc.querySelector("h1.title").textContent;
        item.complete();
    }
    "#;

    #[test]
    fn detect_and_do_web_share_one_parse_and_candidates_share_the_decoded_page() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        DISABLE_NATIVE_DOM.store(false, Ordering::SeqCst);
        let html = article_html("memo");

        // detectWeb and doWeb both read the page: one native parse for the run.
        let before = native_runs();
        let first = run(READS_TREE, &html);
        assert_eq!(first.items[0]["title"], "Deep and shallow learning");
        assert_eq!(native_runs(), before + 1);

        // The next candidate for the same page reuses the decoded tree description.
        let second = run(READS_TREE, &html);
        assert_eq!(second.items, first.items);
        assert_eq!(native_runs(), before + 1, "same page parsed again");

        // Candidates never share DOM objects: a translator that edits its DOM leaves the next
        // one a pristine page.
        let mutating = r#"
        function detectWeb(doc, url) { return "journalArticle"; }
        function doWeb(doc, url) {
            doc.querySelector("h1").remove();
            var item = new Zotero.Item("journalArticle");
            item.title = "h1 left: " + doc.querySelectorAll("h1").length;
            item.complete();
        }
        "#;
        let edited = run(mutating, &html);
        assert_eq!(edited.items[0]["title"], "h1 left: 0");
        let third = run(READS_TREE, &html);
        assert_eq!(third.items, first.items);
        assert_eq!(native_runs(), before + 1);

        // A different page is parsed afresh.
        let other = run(READS_TREE, &article_html("memo-other"));
        assert_eq!(other.items, first.items);
        assert_eq!(native_runs(), before + 2);
    }

    #[test]
    fn dom_parser_and_request_style_documents_use_the_native_parser() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        DISABLE_NATIVE_DOM.store(false, Ordering::SeqCst);
        let body = r#"
        function detectWeb(doc, url) { return "journalArticle"; }
        function doWeb(doc, url) {
            var d = new DOMParser().parseFromString("<p>one<p>two<div>three</div>", "text/html");
            var item = new Zotero.Item("journalArticle");
            item.title = d.querySelectorAll("p").length + ":" + d.querySelector("div").parentNode.localName;
            item.complete();
        }
        "#;
        let before = native_runs();
        let res = run(body, "<html><head></head><body></body></html>");
        // The HTML5 algorithm closes an open <p> at <div>, so the div is a body child.
        assert_eq!(res.items[0]["title"], "2:body");
        assert_eq!(native_runs(), before + 1);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod vendor_bytecode_tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zn-vendor-snap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const BROKEN: &str = "this is not ( javascript";

    #[test]
    fn utilities_snapshot_cache_round_trips() {
        let dir = temp("round-trip");
        let source = "globalThis.__znVendorProbe = (globalThis.__znVendorProbe || 0) + 41 + 1;";
        let key = vendor_core_key(source);
        let cache = dir.join("vendor.lsnap");

        // First use compiles and writes the cache file.
        let compiled = resolve_snapshot(&key, None, Some(cache.clone()), source).unwrap();
        assert!(cache.is_file(), "cache file not written");

        // Second use reads it back: the (here unusable) source is never compiled.
        let cached = resolve_snapshot(&key, None, Some(cache.clone()), BROKEN).unwrap();
        assert_eq!(cached, compiled);

        // A shipped file beats the cache folder.
        let shipped = dir.join("shipped.lsnap");
        write_snapshot_atomic(&shipped, &key, &compiled).unwrap();
        let from_shipped = resolve_snapshot(&key, Some(shipped), None, BROKEN).unwrap();
        assert_eq!(from_shipped, compiled);

        // A changed bundle has another key: the stale file is ignored.
        let changed = vendor_core_key("globalThis.__znVendorProbe = 1;");
        assert_ne!(changed, key);
        assert!(resolve_snapshot(&changed, None, Some(cache.clone()), BROKEN).is_none());

        // A damaged file is ignored and rewritten on valid compile.
        let mut bytes = std::fs::read(&cache).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&cache, &bytes).unwrap();
        assert!(resolve_snapshot(&key, None, Some(cache.clone()), BROKEN).is_none());
        assert!(resolve_snapshot(&key, None, Some(cache.clone()), source).is_some());
        assert!(
            read_valid_snapshot(&cache, &key).is_some(),
            "damaged cache file not rewritten"
        );

        // The cached Lumen AST snapshot executes in a fresh VM with identical semantics.
        let probe = crate::translator_wasm::eval_snapshot_with_probe(
            &cached,
            "String(globalThis.__znVendorProbe)",
        )
        .unwrap();
        assert_eq!(probe["ok"], Value::Bool(true), "{probe}");
        assert_eq!(probe["value"], "42");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod net_guard_tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn blocklist_covers_special_purpose_ranges() {
        for ip in [
            "0.1.2.3",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.2.10",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "239.255.255.250",
            "255.255.255.255",
        ] {
            assert!(is_private_v4(ip.parse().unwrap()), "{ip} should be blocked");
            assert!(
                !is_safe_public_url(&format!("http://{ip}/")),
                "{ip} URL should be blocked"
            );
        }
        for ip in [
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001::1",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(is_private_v6(ip.parse().unwrap()), "{ip} should be blocked");
            assert!(
                !is_safe_public_url(&format!("http://[{ip}]/")),
                "[{ip}] URL should be blocked"
            );
        }
        for ip in [
            "8.8.8.8",
            "93.184.216.34",
            "192.0.3.1",
            "198.51.101.1",
            "203.0.114.1",
        ] {
            assert!(!is_private_v4(ip.parse().unwrap()), "{ip} is public");
        }
        for ip in ["2606:4700:4700::1111", "2001:4860:4860::8888", "2001:1::1"] {
            assert!(!is_private_v6(ip.parse().unwrap()), "{ip} is public");
        }
    }

    #[test]
    fn dns_is_checked_once_and_the_checked_answer_is_pinned() {
        // A rebinding DNS server: public answer for the check, loopback afterwards.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let lookup = move |_host: &str, port: u16| -> std::io::Result<Vec<SocketAddr>> {
            let n = calls_in.fetch_add(1, Ordering::SeqCst);
            let ip = if n == 0 { "93.184.216.34" } else { "127.0.0.1" };
            Ok(vec![SocketAddr::new(ip.parse().unwrap(), port)])
        };
        let target = validate_public_url_with_dns("https://rebind.example/a", &lookup).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            target.addrs,
            vec!["93.184.216.34:443".parse::<SocketAddr>().unwrap()]
        );
        // A second validation (next redirect hop) sees the rebound answer and is refused.
        let err = validate_public_url_with_dns("https://rebind.example/b", &lookup).unwrap_err();
        assert!(err.to_string().contains("private IP"), "{err}");

        // Mixed answers are refused outright.
        let mixed = |_h: &str, port: u16| -> std::io::Result<Vec<SocketAddr>> {
            Ok(vec![
                SocketAddr::new("93.184.216.34".parse().unwrap(), port),
                SocketAddr::new("169.254.169.254".parse().unwrap(), port),
            ])
        };
        assert!(validate_public_url_with_dns("http://mixed.example/", &mixed).is_err());
    }

    /// Minimal HTTP/1.1 fixture: records each request (head + body) and answers via `respond`.
    fn serve(
        respond: impl Fn(&str, u16) -> String + Send + 'static,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = stream.read(&mut chunk) else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
                seen_srv.lock().unwrap().push(req);
                let _ = stream.write_all(respond(&path, port).as_bytes());
            }
        });
        (port, seen)
    }

    fn redirect(to: &str, status: u16) -> String {
        format!(
            "HTTP/1.1 {status} Moved\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn has_header(req: &str, name: &str) -> bool {
        req.lines().any(|l| {
            l.split_once(':')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        })
    }

    #[test]
    fn pinned_agent_connects_to_checked_address_and_keeps_the_hostname() {
        let (port, seen) = serve(|_, _| ok("pinned"));
        let pin = PinnedResolver {
            host: "rebind.example".to_owned(),
            port,
            addrs: vec![SocketAddr::new("127.0.0.1".parse().unwrap(), port)],
        };
        let config = ureq::Agent::config_builder().proxy(None).build();
        let agent = ureq::Agent::with_parts(
            config,
            ureq::unversioned::transport::DefaultConnector::default(),
            pin,
        );
        let mut resp = agent
            .get(&format!("http://rebind.example:{port}/x"))
            .call()
            .expect("request to the pinned address");
        assert_eq!(resp.body_mut().read_to_string().unwrap(), "pinned");
        let req = seen.lock().unwrap()[0].clone();
        assert!(
            req.lines()
                .any(|l| l.eq_ignore_ascii_case(&format!("host: rebind.example:{port}"))),
            "Host header must stay the original name: {req}"
        );
        // Any other name is not resolved at all (no proxy configured).
        let other = agent.get(&format!("http://other.example:{port}/x")).call();
        assert!(other.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn cross_origin_redirect_drops_sensitive_headers() {
        // 127.0.0.1 -> localhost is a different origin (same server).
        let (port, seen) = serve(|path, port| match path {
            "/start" => redirect(&format!("http://localhost:{port}/landing"), 307),
            _ => ok("landed"),
        });
        let session = Arc::new(Mutex::new(HttpSessionState::default()));
        let headers: HashMap<String, String> = [
            ("Authorization", "Bearer secret"),
            ("Cookie", "sid=secret"),
            ("Proxy-Authorization", "Basic c2VjcmV0"),
            ("X-Api-Key", "secret"),
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let out = host_http_request_session(
            "POST",
            &format!("http://127.0.0.1:{port}/start"),
            Some("{\"q\":1}"),
            &headers,
            true,
            false,
            10,
            &session,
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["body"], "landed", "{out}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for h in [
            "authorization",
            "cookie",
            "proxy-authorization",
            "x-api-key",
        ] {
            assert!(has_header(&seen[0], h), "{h} sent to the original origin");
            assert!(
                !has_header(&seen[1], h),
                "{h} leaked across origins: {}",
                seen[1]
            );
        }
        assert!(has_header(&seen[1], "accept"));
        assert!(has_header(&seen[1], "content-type"));
        assert!(seen[1].ends_with("{\"q\":1}"), "307 keeps the body");
        assert_eq!(
            session.lock().unwrap().request_count,
            2,
            "redirect hop counted"
        );
    }

    #[test]
    fn redirect_hops_count_against_the_request_budget() {
        let (port, seen) = serve(|path, _| match path {
            "/r1" => redirect("/r2", 302),
            "/r2" => redirect("/r3", 302),
            "/r3" => redirect("/final", 302),
            _ => ok("final"),
        });
        let session = Arc::new(Mutex::new(HttpSessionState::default()));
        let out = host_http_request_session(
            "GET",
            &format!("http://127.0.0.1:{port}/r1"),
            None,
            &HashMap::new(),
            true,
            false,
            2,
            &session,
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains("HTTP request limit exceeded"),
            "{out}"
        );
        assert_eq!(session.lock().unwrap().request_count, 2);
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "no request beyond the budget"
        );

        // With room in the budget the chain completes and every hop is counted.
        let session = Arc::new(Mutex::new(HttpSessionState::default()));
        let out = host_http_request_session(
            "GET",
            &format!("http://127.0.0.1:{port}/r1"),
            None,
            &HashMap::new(),
            true,
            false,
            10,
            &session,
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["body"], "final", "{out}");
        assert_eq!(session.lock().unwrap().request_count, 4);
    }

    #[test]
    fn https_to_http_redirect_is_refused() {
        assert!(check_redirect_scheme(Some("https"), "http", "http://x.example/").is_err());
        assert!(check_redirect_scheme(Some("https"), "https", "https://x.example/").is_ok());
        assert!(check_redirect_scheme(Some("http"), "https", "https://x.example/").is_ok());
        assert!(check_redirect_scheme(Some("http"), "http", "http://x.example/").is_ok());
        assert!(check_redirect_scheme(None, "http", "http://x.example/").is_ok());
    }

    fn set_cookies(values: &[&str]) -> ureq::http::HeaderMap {
        let mut map = ureq::http::HeaderMap::new();
        for v in values {
            map.append("set-cookie", v.parse().unwrap());
        }
        map
    }

    #[test]
    fn secure_cookies_stay_on_https() {
        let session = Arc::new(Mutex::new(HttpSessionState::default()));
        capture_set_cookies(
            &session,
            "Pub.Example",
            true,
            &set_cookies(&["sid=s1; Path=/; Secure; HttpOnly", "lang=en"]),
        );
        let https = build_cookie_header(&session, "pub.example", true).unwrap();
        assert!(
            https.contains("sid=s1") && https.contains("lang=en"),
            "{https}"
        );
        assert_eq!(
            build_cookie_header(&session, "pub.example", false).as_deref(),
            Some("lang=en")
        );

        // Plain HTTP can neither set a Secure cookie nor overwrite one.
        capture_set_cookies(
            &session,
            "pub.example",
            false,
            &set_cookies(&["tok=t; Secure", "sid=evil"]),
        );
        let https = build_cookie_header(&session, "pub.example", true).unwrap();
        assert!(https.contains("sid=s1") && !https.contains("tok=") && !https.contains("evil"));

        // Max-Age=0 deletes.
        capture_set_cookies(
            &session,
            "pub.example",
            true,
            &set_cookies(&["lang=; Max-Age=0"]),
        );
        assert_eq!(build_cookie_header(&session, "pub.example", false), None);
        // Other hosts get nothing.
        assert_eq!(build_cookie_header(&session, "other.example", true), None);
    }

    #[test]
    fn nested_get_translator_object_forwards_exports_and_item_done() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("zn-nested-em-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // Synthetic Embedded Metadata translator using `exports.itemType` + nested RDF sub-translator.
        std::fs::write(
            dir.join("EmbeddedMetadata.js"),
            concat!(
                "{\n",
                "  \"translatorID\": \"951c027d-74ac-47d4-a107-9c3069ab7b48\",\n",
                "  \"label\": \"Embedded Metadata\",\n",
                "  \"target\": \"\",\n",
                "  \"priority\": 310,\n",
                "  \"translatorType\": 4\n",
                "}\n",
                "var exports = {};\n",
                "function doWeb(doc, url) {\n",
                "  var rdfTr = Zotero.loadTranslator(\"import\");\n",
                "  rdfTr.setTranslator(\"5e3ad958-ac79-463d-812b-a86a9235c28f\");\n",
                "  rdfTr.setHandler(\"itemDone\", function(obj, newItem) {\n",
                "    newItem.title = doc.querySelector(\"title\").textContent;\n",
                "    newItem.complete();\n",
                "  });\n",
                "  rdfTr.getTranslatorObject(function(rdf) {\n",
                "    rdf.itemType = exports.itemType || \"webpage\";\n",
                "    rdf.doImport();\n",
                "  });\n",
                "}\n",
            ),
        )
        .expect("write embedded metadata stub");

        // Synthetic site translator (like Slate / Wired / The New Yorker) chaining into Embedded Metadata.
        std::fs::write(
            dir.join("MagazineSite.js"),
            concat!(
                "{\n",
                "  \"translatorID\": \"33333333-4444-5555-6666-777777777777\",\n",
                "  \"label\": \"Magazine Site\",\n",
                "  \"target\": \"^https?://mag\\\\.example\\\\.test/\",\n",
                "  \"priority\": 100,\n",
                "  \"translatorType\": 4\n",
                "}\n",
                "function detectWeb(doc, url) { return \"magazineArticle\"; }\n",
                "function doWeb(doc, url) {\n",
                "  var tr = Zotero.loadTranslator(\"web\");\n",
                "  tr.setTranslator(\"951c027d-74ac-47d4-a107-9c3069ab7b48\");\n",
                "  tr.setDocument(doc);\n",
                "  tr.setHandler(\"itemDone\", function(obj, item) {\n",
                "    item.publicationTitle = \"Example Magazine\";\n",
                "    item.ISSN = \"1234-5678\";\n",
                "    item.complete();\n",
                "  });\n",
                "  tr.getTranslatorObject(function(trans) {\n",
                "    trans.itemType = \"magazineArticle\";\n",
                "    trans.doWeb(doc, url);\n",
                "  });\n",
                "}\n",
            ),
        )
        .expect("write site translator");

        let catalog = TranslatorCatalog::from_dir(&dir);
        let res = catalog
            .run_web_translator(
                "33333333-4444-5555-6666-777777777777",
                "https://mag.example.test/story/1",
                "<html><head><title>Deep Feature Story</title></head><body></body></html>",
                false,
            )
            .expect("run nested translator");

        assert_eq!(res.items.len(), 1, "expected 1 item, got {:?}", res.items);
        let item = &res.items[0];
        assert_eq!(item["itemType"], "magazineArticle");
        assert_eq!(item["title"], "Deep Feature Story");
        assert_eq!(item["publicationTitle"], "Example Magazine");
        assert_eq!(item["ISSN"], "1234-5678");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_room_rdf_store_powers_real_rdf_subtranslator_without_vendored_ajaw() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("zn-clean-rdf-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // A real-structure RDF.js translator file (triggers `srcMeta` evaluation path rather than fallback stub).
        std::fs::write(
            dir.join("RDF.js"),
            concat!(
                "{\n",
                "  \"translatorID\": \"5e3ad958-ac79-463d-812b-a86a9235c28f\",\n",
                "  \"label\": \"RDF\",\n",
                "  \"priority\": 100,\n",
                "  \"translatorType\": 1,\n",
                "  \"configOptions\": { \"dataMode\": \"rdf\" }\n",
                "}\n",
                "var exports = { itemType: null };\n",
                "function getNodes() {\n",
                "  return Zotero.RDF.getAllResources();\n",
                "}\n",
                "function doImport() {\n",
                "  var nodes = Zotero.RDF.getAllResources();\n",
                "  var n = nodes[0];\n",
                "  var uri = Zotero.RDF.getResourceURI(n);\n",
                "  var arcsOut = Zotero.RDF.getArcsOut(n);\n",
                "  var titles = Zotero.RDF.getTargets(n, \"http://purl.org/dc/elements/1.1/title\");\n",
                "  var seq = Zotero.RDF.getTargets(n, \"http://purl.org/dc/elements/1.1/creator\");\n",
                "  var authors = seq ? Zotero.RDF.getContainerElements(seq[0]) : [];\n",
                "  var arcsIn = seq ? Zotero.RDF.getArcsIn(seq[0]) : false;\n",
                "  var sources = seq ? Zotero.RDF.getSources(seq[0], \"http://purl.org/dc/elements/1.1/creator\") : false;\n",
                "  var matches = Zotero.RDF.getStatementsMatching(n, \"http://purl.org/dc/elements/1.1/title\", null, false, true);\n",
                "  var item = new Zotero.Item(exports.itemType || \"book\");\n",
                "  item.title = titles ? titles[0] : \"\";\n",
                "  item.url = uri;\n",
                "  item.extra = \"arcsOut=\" + (arcsOut ? arcsOut.length : 0) + \";arcsIn=\" + (arcsIn ? arcsIn.length : 0) + \";sources=\" + (sources ? sources.length : 0) + \";matches=\" + (matches ? matches.length : 0);\n",
                "  for (var i = 0; i < authors.length; i++) {\n",
                "    item.creators.push(ZU.cleanAuthor(authors[i], \"author\"));\n",
                "  }\n",
                "  item.complete();\n",
                "}\n",
            ),
        )
        .expect("write RDF.js");

        // Site translator chaining into RDF.js via `getTranslatorObject` + `Zotero.RDF.*`.
        std::fs::write(
            dir.join("PressBook.js"),
            concat!(
                "{\n",
                "  \"translatorID\": \"44444444-5555-6666-7777-888888888888\",\n",
                "  \"label\": \"Press Book\",\n",
                "  \"target\": \"^https?://press\\\\.example\\\\.test/\",\n",
                "  \"priority\": 100,\n",
                "  \"translatorType\": 4\n",
                "}\n",
                "function detectWeb() { return \"book\"; }\n",
                "function doWeb(doc, url) {\n",
                "  var tr = Zotero.loadTranslator(\"import\");\n",
                "  tr.setTranslator(\"5e3ad958-ac79-463d-812b-a86a9235c28f\");\n",
                "  tr.setHandler(\"itemDone\", function(obj, item) {\n",
                "    item.publisher = \"University Press\";\n",
                "    item.complete();\n",
                "  });\n",
                "  tr.getTranslatorObject(function(rdf) {\n",
                "    rdf.itemType = \"book\";\n",
                "    rdf.Zotero.RDF.addStatement(url, \"http://purl.org/dc/elements/1.1/title\", \"English Verb Classes\", true);\n",
                "    var seq = rdf.Zotero.RDF.newContainer(\"seq\", rdf.Zotero.RDF.newResource());\n",
                "    rdf.Zotero.RDF.addContainerElement(seq, \"Beth Levin\", true);\n",
                "    rdf.Zotero.RDF.addStatement(url, \"http://purl.org/dc/elements/1.1/creator\", seq, false);\n",
                "    rdf.doImport();\n",
                "  });\n",
                "}\n",
            ),
        )
        .expect("write PressBook.js");

        let catalog = TranslatorCatalog::from_dir(&dir);
        let res = catalog
            .run_web_translator(
                "44444444-5555-6666-7777-888888888888",
                "https://press.example.test/book/1",
                "<html><head><title>English Verb Classes</title></head></html>",
                false,
            )
            .expect("run PressBook with clean-room RDF store");

        assert_eq!(res.items.len(), 1, "logs: {:?}", res.logs);
        let item = &res.items[0];
        assert_eq!(item["itemType"], "book");
        assert_eq!(item["title"], "English Verb Classes");
        assert_eq!(item["publisher"], "University Press");
        assert_eq!(item["creators"][0]["lastName"], "Levin");
        assert_eq!(item["extra"], "arcsOut=2;arcsIn=1;sources=1;matches=1");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
