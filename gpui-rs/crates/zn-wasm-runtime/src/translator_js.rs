//! Native QuickJS-NG Zotero Web Translator runtime (`translator_js`).
//!
//! Replaces the Bun `core/src/translate/` worker with an in-process, SSRF-guarded
//! QuickJS-NG (`rquickjs` 0.9) sandbox featuring:
//! - Strict SSRF URL & DNS guard (`is_safe_public_url`) ported from `netguard.ts`
//! - Lightweight HTML/XML DOM + CSS Selector + XPath shim in JS
//! - Zotero web translator globals (`Zotero.Item`, `Zotero.Utilities` / `ZU`, `attr`, `text`,
//!   `ZW`, `ZT`, `Zotero.done`, `Zotero.debug`, `Zotero.loadTranslator`, `DOMParser`, etc.)
//! - Pure-Rust fast `extract_embedded_metadata_fallback` for `citation_*` / `DC.*` / `og:*`

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::{anyhow, Result};
#[cfg(not(target_arch = "wasm32"))]
use rquickjs::{context::EvalOptions, CatchResultExt, Context, Ctx, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use zn_cite_runtime::js_bytecode;

#[cfg(not(target_arch = "wasm32"))]
use crate::translator_metadata::parse_context_object_kev;
use crate::translator_metadata::{
    apply_url_identifiers, extract_coins_metadata, extract_json_ld_metadata, merge_item_metadata,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::translators::{extract_leading_json_object, TranslatorCatalog};

/// QuickJS-NG heap limit per translator run (64 MiB).
pub const TRANSLATOR_QJS_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// QuickJS-NG stack limit per translator run (4 MiB).
pub const TRANSLATOR_QJS_STACK_LIMIT_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum HTTP requests allowed per translator run (matching Zotero/Bun worker).
pub const DEFAULT_MAX_HTTP_REQUESTS: usize = 25;
/// Maximum sub-translator nesting depth (`Zotero.loadTranslator` chaining guard).
#[cfg(not(target_arch = "wasm32"))]
const MAX_SUBTRANSLATOR_DEPTH: u8 = 4;
/// Maximum wall-clock execution time for a single translator run.
#[cfg(not(target_arch = "wasm32"))]
const TRANSLATOR_EXEC_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum HTTP response body size read by the host bridge (4 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum HTTP redirect hops followed by the host bridge.
#[cfg(not(target_arch = "wasm32"))]
const MAX_HTTP_REDIRECTS: usize = 5;
/// Maximum number of QuickJS microtask/Promise jobs drained per phase.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_JOBS: usize = 10_000;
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
            .unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });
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
    let without_query = base_url
        .split(['?', '#'])
        .next()
        .unwrap_or(base_url);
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
fn host_http_request_json(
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
                let req = with_request_headers(agent.post(&current_url), cookie_hdr.as_deref(), &headers);
                match body_opt.as_deref() {
                    Some(b) => req.send(b.as_bytes()),
                    None => req.send_empty(),
                }
            }
            "HEAD" => {
                with_request_headers(agent.head(&current_url), cookie_hdr.as_deref(), &headers).call()
            }
            _ => with_request_headers(agent.get(&current_url), cookie_hdr.as_deref(), &headers).call(),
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
fn handle_sub_translate(req_json: &str, parent_opts: &TranslatorRunOptions) -> String {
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
// QuickJS-NG Translator Execution Engine (Web, Import, Export, Search)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
const MAX_WARM_RUNTIMES: usize = 4;
#[cfg(not(target_arch = "wasm32"))]
const MAX_RUNS_PER_WARM_RUNTIME: usize = 128;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct ActiveRunHost {
    allow_network: bool,
    public_only: bool,
    max_requests: usize,
    session: Arc<Mutex<HttpSessionState>>,
    sub_opts: TranslatorRunOptions,
    catalog: Option<TranslatorCatalog>,
}

#[cfg(not(target_arch = "wasm32"))]
struct WarmTranslatorRuntime {
    rt: Runtime,
    ctx: Context,
    active_host: Arc<Mutex<Option<ActiveRunHost>>>,
    deadline: Arc<Mutex<Option<Instant>>>,
    vendor_loaded: bool,
    run_count: usize,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static WARM_RUNTIME_POOL: RefCell<Vec<WarmTranslatorRuntime>> = const { RefCell::new(Vec::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
struct WarmRuntimeLease {
    runtime: Option<WarmTranslatorRuntime>,
    healthy: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl WarmRuntimeLease {
    fn acquire(opts: &TranslatorRunOptions) -> Result<Self> {
        DRAIN_TAINTED.with(|t| t.set(false));
        let vendor_hint = opts.catalog.as_ref().and_then(|c| c.source_dir());
        let want_vendor = crate::translator_vendor::vendor_core_bundle_js(vendor_hint).is_some();

        let popped = WARM_RUNTIME_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            pool.iter()
                .rposition(|r| r.vendor_loaded == want_vendor)
                .map(|idx| pool.swap_remove(idx))
        });

        let runtime = match popped {
            Some(rt) => rt,
            None => create_warm_runtime(vendor_hint)?,
        };

        let session = opts
            .http_session
            .clone()
            .unwrap_or_else(|| Arc::new(Mutex::new(HttpSessionState::default())));
        let mut sub_opts = opts.clone();
        sub_opts.http_session = Some(Arc::clone(&session));

        let host = ActiveRunHost {
            allow_network: opts.allow_network,
            public_only: opts.public_only,
            max_requests: opts.max_requests,
            session,
            sub_opts,
            catalog: opts.catalog.clone(),
        };

        if let Ok(mut g) = runtime.active_host.lock() {
            *g = Some(host);
        }
        if let Ok(mut d) = runtime.deadline.lock() {
            *d = Some(Instant::now() + TRANSLATOR_EXEC_TIMEOUT);
        }

        Ok(Self {
            runtime: Some(runtime),
            healthy: false,
        })
    }

    fn rt(&self) -> &Runtime {
        &self.runtime.as_ref().expect("lease active").rt
    }

    fn ctx(&self) -> &Context {
        &self.runtime.as_ref().expect("lease active").ctx
    }

    fn mark_healthy(&mut self) {
        self.healthy = true;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WarmRuntimeLease {
    fn drop(&mut self) {
        let Some(mut runtime) = self.runtime.take() else {
            return;
        };

        if let Ok(mut d) = runtime.deadline.lock() {
            *d = None;
        }
        if let Ok(mut g) = runtime.active_host.lock() {
            *g = None;
        }

        let tainted = DRAIN_TAINTED.with(|t| t.replace(false));
        if !self.healthy || tainted || runtime.run_count >= MAX_RUNS_PER_WARM_RUNTIME {
            return;
        }

        // Scrub per-run JS state and any undeclared globals before returning to pool.
        let cleaned = runtime.ctx.with(|ctx| -> bool {
            let Ok(cleanup) = ctx.globals().get::<_, Function>("__znCleanupAfterRun") else {
                return false;
            };
            cleanup.call::<_, ()>(()).is_ok()
        });
        if !cleaned {
            return;
        }

        runtime.run_count += 1;
        if runtime.run_count % 16 == 0 {
            runtime.rt.run_gc();
        }

        let _ = WARM_RUNTIME_POOL.try_with(|pool| {
            if let Ok(mut pool) = pool.try_borrow_mut() {
                if pool.len() < MAX_WARM_RUNTIMES {
                    pool.push(runtime);
                }
            }
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn create_warm_runtime(vendor_hint: Option<&std::path::Path>) -> Result<WarmTranslatorRuntime> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_memory_limit(TRANSLATOR_QJS_MEMORY_LIMIT_BYTES);
    rt.set_max_stack_size(TRANSLATOR_QJS_STACK_LIMIT_BYTES);

    let deadline: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let deadline_cb = Arc::clone(&deadline);
    rt.set_interrupt_handler(Some(Box::new(move || {
        deadline_cb
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|dl| Instant::now() > dl)
    })));

    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;
    let active_host: Arc<Mutex<Option<ActiveRunHost>>> = Arc::new(Mutex::new(None));

    let vendor_core = crate::translator_vendor::vendor_core_bundle_js(vendor_hint);
    let vendor_loaded = vendor_core.is_some();

    ctx.with(|ctx| -> Result<()> {
        let host_get = Arc::clone(&active_host);
        let http_get_fn = Function::new(ctx.clone(), move |target_url: String| -> String {
            let host = host_get.lock().ok().and_then(|g| g.clone());
            let Some(host) = host else {
                return json!({ "ok": false, "status": 0, "url": target_url, "error": "no active translator host" }).to_string();
            };
            host_http_request_session(
                "GET",
                &target_url,
                None,
                &HashMap::new(),
                host.allow_network,
                host.public_only,
                host.max_requests,
                &host.session,
            )
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_http_get: {e}"))?;

        let host_post = Arc::clone(&active_host);
        let http_post_fn = Function::new(
            ctx.clone(),
            move |target_url: String, body: String, content_type: String| -> String {
                let host = host_post.lock().ok().and_then(|g| g.clone());
                let Some(host) = host else {
                    return json!({ "ok": false, "status": 0, "url": target_url, "error": "no active translator host" }).to_string();
                };
                let mut headers = HashMap::new();
                if !content_type.is_empty() {
                    headers.insert("Content-Type".to_owned(), content_type);
                }
                host_http_request_session(
                    "POST",
                    &target_url,
                    Some(&body),
                    &headers,
                    host.allow_network,
                    host.public_only,
                    host.max_requests,
                    &host.session,
                )
            },
        )
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_http_post: {e}"))?;

        let host_req = Arc::clone(&active_host);
        let http_req_fn = Function::new(ctx.clone(), move |req_json: String| -> String {
            let host = host_req.lock().ok().and_then(|g| g.clone());
            let Some(host) = host else {
                return json!({ "ok": false, "status": 0, "url": "", "error": "no active translator host" }).to_string();
            };
            host_http_request_json(
                &req_json,
                host.allow_network,
                host.public_only,
                host.max_requests,
                &host.session,
            )
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_http_request: {e}"))?;

        let host_sub = Arc::clone(&active_host);
        let sub_translate_fn = Function::new(ctx.clone(), move |req_json: String| -> String {
            let host = host_sub.lock().ok().and_then(|g| g.clone());
            let Some(host) = host else {
                return json!({ "ok": false, "items": [], "error": "no active translator host" }).to_string();
            };
            handle_sub_translate(&req_json, &host.sub_opts)
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_sub_translate: {e}"))?;

        let host_src = Arc::clone(&active_host);
        let read_source_fn = Function::new(ctx.clone(), move |translator_id: String| -> String {
            let catalog = host_src
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|h| h.catalog.clone()));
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
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_read_translator_source: {e}"))?;

        let host_rdf = Arc::clone(&active_host);
        let ensure_rdf_fn = Function::new(ctx.clone(), move |ctx: Ctx<'_>| -> bool {
            let catalog_dir = host_rdf
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|h| h.catalog.as_ref().and_then(|c| c.source_dir().map(std::path::Path::to_path_buf))));
            let Some(rdf_js) = crate::translator_vendor::vendor_rdf_bundle_js(catalog_dir.as_deref()) else {
                return false;
            };
            let mut rdf_opts = EvalOptions::default();
            rdf_opts.global = true;
            rdf_opts.strict = false;
            ctx.eval_with_options::<(), _>(rdf_js, rdf_opts).is_ok()
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_ensure_rdf: {e}"))?;

        let parse_co_fn = Function::new(ctx.clone(), move |kev: String| -> String {
            match parse_context_object_kev(&kev) {
                Some(v) => v.to_string(),
                None => "null".to_owned(),
            }
        })
        .catch(&ctx)
        .map_err(|e| anyhow!("failed to create __zn_parse_context_object: {e}"))?;

        // Fast native HTML parse for the sandbox DOM; returns `null` when the JS parser must run.
        let parse_html_fn = Function::new(ctx.clone(), crate::translator_dom::parse_html_to_js)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to create __zn_parse_html_native: {e}"))?;

        let globals = ctx.globals();
        globals
            .set("__zn_parse_html_native", parse_html_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_parse_html_native: {e}"))?;
        globals
            .set("__zn_http_get", http_get_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_http_get: {e}"))?;
        globals
            .set("__zn_http_post", http_post_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_http_post: {e}"))?;
        globals
            .set("__zn_http_request", http_req_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_http_request: {e}"))?;
        globals
            .set("__zn_sub_translate", sub_translate_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_sub_translate: {e}"))?;
        globals
            .set("__zn_read_translator_source", read_source_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_read_translator_source: {e}"))?;
        globals
            .set("__zn_ensure_rdf", ensure_rdf_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_ensure_rdf: {e}"))?;
        globals
            .set("__zn_parse_context_object", parse_co_fn)
            .catch(&ctx)
            .map_err(|e| anyhow!("failed to register __zn_parse_context_object: {e}"))?;

        let mut eval_opts = EvalOptions::default();
        eval_opts.global = true;
        eval_opts.strict = false;

        let prelude_ok = !bytecode_disabled_for_test()
            && prelude_bytecode(vendor_hint)
                .map(|bc| js_bytecode::eval_global_bytecode(&ctx, bc).is_ok())
                .unwrap_or(false);
        if !prelude_ok {
            ctx.eval_with_options::<(), _>(ZOTERO_SANDBOX_PRELUDE_JS, eval_opts)
                .catch(&ctx)
                .map_err(|e| anyhow!("failed to initialize Zotero JS sandbox prelude: {e}"))?;
        }

        if let Some(vendor_js) = vendor_core {
            // Bytecode skips re-parsing the ~1 MB utilities bundle for every new runtime. A
            // bundle that loads and then throws is an error, as from source (running the source
            // too would run its top-level code twice); one QuickJS rejects falls back to source.
            let mut vendor_loaded_from_bytecode = false;
            if !bytecode_disabled_for_test() {
                if let Some(bc) = vendor_core_bytecode(vendor_hint, vendor_js) {
                    match js_bytecode::eval_global_bytecode_split(&ctx, bc) {
                        Ok(()) => {
                            vendor_loaded_from_bytecode = true;
                            #[cfg(test)]
                            VENDOR_BYTECODE_LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        Err(js_bytecode::BytecodeEvalError::Threw(e)) => {
                            return Err(anyhow!(
                                "failed to initialize vendored Zotero utilities bundle: {e}"
                            ));
                        }
                        Err(js_bytecode::BytecodeEvalError::Rejected(_)) => {}
                    }
                }
            }
            if !vendor_loaded_from_bytecode {
                let mut vendor_opts = EvalOptions::default();
                vendor_opts.global = true;
                vendor_opts.strict = false;
                ctx.eval_with_options::<(), _>(vendor_js, vendor_opts)
                    .catch(&ctx)
                    .map_err(|e| anyhow!("failed to initialize vendored Zotero utilities bundle: {e}"))?;
            }
        }

        let snap: Function = globals
            .get("__znSnapshotGlobals")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znSnapshotGlobals: {e}"))?;
        snap.call::<_, ()>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("__znSnapshotGlobals failed: {e}"))?;

        Ok(())
    })?;

    Ok(WarmTranslatorRuntime {
        rt,
        ctx,
        active_host,
        deadline,
        vendor_loaded,
        run_count: 0,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn load_translator_code_in_ctx(
    ctx: &Ctx<'_>,
    code_body: &str,
    err_prefix: &str,
    translator_id: &str,
    source_path: Option<&Path>,
) -> Result<()> {
    if let Some(path) = source_path {
        if load_translator_bytecode(ctx, path, translator_id, code_body)
            .map_err(|e| anyhow!("{err_prefix}: {e}"))?
        {
            return Ok(());
        }
    }
    let loader: Function = ctx
        .globals()
        .get("__znLoadTranslatorCode")
        .catch(ctx)
        .map_err(|e| anyhow!("missing __znLoadTranslatorCode: {e}"))?;
    loader
        .call::<_, ()>((code_body.to_owned(),))
        .catch(ctx)
        .map_err(|e| anyhow!("{err_prefix}: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Deserialize)]
struct RawCollectedJsResult {
    detected_type: Option<String>,
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    choices: Vec<TranslatorChoice>,
    #[serde(default)]
    export_output: String,
    #[serde(default)]
    logs: Vec<String>,
    error: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_js_result(ctx: &Context) -> Result<RawCollectedJsResult> {
    let payload_json: String = ctx.with(|ctx| -> Result<String> {
        let finalize: Function = ctx
            .globals()
            .get("__znCollectResult")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znCollectResult: {e}"))?;
        finalize
            .call::<_, String>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("__znCollectResult failed: {e}"))
    })?;

    serde_json::from_str(&payload_json)
        .with_context(|| format!("invalid JSON from __znCollectResult: {payload_json}"))
}

/// Executes a Zotero web translator JS source in a memory- and stack-limited
/// QuickJS-NG context against `(url, html)`.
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

/// Like [`run_web_translator_source`], for a translator read from `js_path`: the sandbox prelude
/// and the translator are loaded from QuickJS bytecode when a matching file exists (shipped
/// `<file>.qbc` next to the translator, then the app cache folder), otherwise from source, after
/// which the cache is written in the background. Bytecode never makes a run fail.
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
    let mut lease = WarmRuntimeLease::acquire(&opts)?;

    let selected_json = match &opts.selected_keys {
        Some(keys) => serde_json::to_string(keys)?,
        None => "null".to_owned(),
    };
    let display_opts_json = serde_json::to_string(&opts.display_options)?;

    lease.ctx().with(|ctx| -> Result<()> {
        let globals = ctx.globals();
        let init_fn: Function = globals
            .get("__znInitSession")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znInitSession: {e}"))?;
        init_fn
            .call::<_, ()>((
                translator_id.to_owned(),
                translator_label.to_owned(),
                url.to_owned(),
                html.to_owned(),
                selected_json,
                display_opts_json,
            ))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znInitSession failed: {e}"))?;

        load_translator_code_in_ctx(
            &ctx,
            code_body,
            &format!("translator '{translator_label}' evaluation failed"),
            translator_id,
            opts.source_path.as_deref(),
        )?;
        Ok(())
    })?;

    // Run detectWeb(doc, url) and drain pending Promise jobs.
    lease.ctx().with(|ctx| -> Result<()> {
        let run_detect: Function = ctx
            .globals()
            .get("__znRunDetectWeb")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znRunDetectWeb: {e}"))?;
        run_detect
            .call::<_, ()>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("detectWeb failed in '{translator_label}': {e}"))?;
        Ok(())
    })?;
    drain_quickjs_jobs(lease.rt(), lease.ctx())?;

    // If detectWeb returned a truthy item type, run doWeb(doc, url) and drain Promise jobs.
    let should_run_do_web = lease.ctx().with(|ctx| -> Result<bool> {
        let has_detect: Function = ctx
            .globals()
            .get("__znHasDetectedType")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znHasDetectedType: {e}"))?;
        has_detect
            .call::<_, bool>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("__znHasDetectedType failed: {e}"))
    })?;

    if should_run_do_web {
        lease.ctx().with(|ctx| -> Result<()> {
            let run_do_web: Function = ctx
                .globals()
                .get("__znRunDoWeb")
                .catch(&ctx)
                .map_err(|e| anyhow!("missing __znRunDoWeb: {e}"))?;
            run_do_web
                .call::<_, ()>(())
                .catch(&ctx)
                .map_err(|e| anyhow!("doWeb failed in '{translator_label}': {e}"))?;
            Ok(())
        })?;
        drain_quickjs_jobs(lease.rt(), lease.ctx())?;
    }

    let raw = collect_js_result(lease.ctx())?;
    lease.mark_healthy();
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error {
        if !err_msg.is_empty() {
            logs.push(format!("translator error: {err_msg}"));
        }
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
    if let Some(hdr) = extract_leading_json_object(trimmed) {
        if let Ok(Value::Object(meta_obj)) = serde_json::from_str::<Value>(hdr) {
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
    }
    (min_version, data_mode, display_defaults)
}

/// Executes a Zotero import translator JS source (`detectImport` + `doImport` with `Zotero.read`)
/// in a sandboxed QuickJS-NG context against raw bibliographic `text`.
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
    let mut lease = WarmRuntimeLease::acquire(&opts)?;
    let display_opts_json = serde_json::to_string(&merged_display)?;

    lease.ctx().with(|ctx| -> Result<()> {
        let globals = ctx.globals();
        let init_fn: Function = globals
            .get("__znInitImportSession")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znInitImportSession: {e}"))?;
        init_fn
            .call::<_, ()>((
                translator_id.to_owned(),
                translator_label.to_owned(),
                text.to_owned(),
                display_opts_json,
                min_version,
                data_mode,
            ))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znInitImportSession failed: {e}"))?;

        load_translator_code_in_ctx(
            &ctx,
            code_body,
            &format!("import translator '{translator_label}' evaluation failed"),
            translator_id,
            opts.source_path.as_deref(),
        )?;
        Ok(())
    })?;

    lease.ctx().with(|ctx| -> Result<()> {
        let run_detect: Function = ctx
            .globals()
            .get("__znRunDetectImport")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znRunDetectImport: {e}"))?;
        run_detect
            .call::<_, ()>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("detectImport failed in '{translator_label}': {e}"))?;
        Ok(())
    })?;
    drain_quickjs_jobs(lease.rt(), lease.ctx())?;

    let detected = lease.ctx().with(|ctx| -> Result<bool> {
        let has_detect: Function = ctx
            .globals()
            .get("__znHasDetectedType")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znHasDetectedType: {e}"))?;
        has_detect
            .call::<_, bool>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("__znHasDetectedType failed: {e}"))
    })?;

    if detected {
        lease.ctx().with(|ctx| -> Result<()> {
            let run_do_import: Function = ctx
                .globals()
                .get("__znRunDoImport")
                .catch(&ctx)
                .map_err(|e| anyhow!("missing __znRunDoImport: {e}"))?;
            run_do_import
                .call::<_, ()>(())
                .catch(&ctx)
                .map_err(|e| anyhow!("doImport failed in '{translator_label}': {e}"))?;
            Ok(())
        })?;
        drain_quickjs_jobs(lease.rt(), lease.ctx())?;
    }

    let raw = collect_js_result(lease.ctx())?;
    lease.mark_healthy();
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error {
        if !err_msg.is_empty() {
            logs.push(format!("translator error: {err_msg}"));
        }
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
/// / `Zotero.getOption`) in a sandboxed QuickJS-NG context against `items`.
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
    let mut lease = WarmRuntimeLease::acquire(&opts)?;
    let items_json = serde_json::to_string(items)?;
    let display_opts_json = serde_json::to_string(&merged_display)?;

    lease.ctx().with(|ctx| -> Result<()> {
        let globals = ctx.globals();
        let init_fn: Function = globals
            .get("__znInitExportSession")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znInitExportSession: {e}"))?;
        init_fn
            .call::<_, ()>((
                translator_id.to_owned(),
                translator_label.to_owned(),
                items_json,
                display_opts_json,
                min_version,
                data_mode,
            ))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znInitExportSession failed: {e}"))?;

        load_translator_code_in_ctx(
            &ctx,
            code_body,
            &format!("export translator '{translator_label}' evaluation failed"),
            translator_id,
            opts.source_path.as_deref(),
        )?;

        let run_export: Function = globals
            .get("__znRunDoExport")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znRunDoExport: {e}"))?;
        run_export
            .call::<_, ()>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("doExport failed in '{translator_label}': {e}"))?;
        Ok(())
    })?;
    drain_quickjs_jobs(lease.rt(), lease.ctx())?;

    let raw = collect_js_result(lease.ctx())?;
    lease.mark_healthy();
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error {
        if !err_msg.is_empty() {
            logs.push(format!("translator error: {err_msg}"));
        }
    }

    Ok(JsExportResult {
        translator_id: translator_id.to_owned(),
        translator_label: translator_label.to_owned(),
        output: raw.export_output,
        logs,
    })
}

/// Executes a Zotero search translator JS source (`detectSearch` + `doSearch`)
/// in a sandboxed QuickJS-NG context against a search query item (e.g. `{ "DOI": "...", "ISBN": "..." }`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_search_translator_source(
    source: &str,
    translator_id: &str,
    translator_label: &str,
    search_item: &Value,
    opts: TranslatorRunOptions,
) -> Result<JsTranslatorResult> {
    let code_body = strip_translator_header(source);
    let mut lease = WarmRuntimeLease::acquire(&opts)?;
    let search_json = serde_json::to_string(search_item)?;
    let display_opts_json = serde_json::to_string(&opts.display_options)?;

    lease.ctx().with(|ctx| -> Result<()> {
        let globals = ctx.globals();
        let init_fn: Function = globals
            .get("__znInitSearchSession")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znInitSearchSession: {e}"))?;
        init_fn
            .call::<_, ()>((
                translator_id.to_owned(),
                translator_label.to_owned(),
                search_json,
                display_opts_json,
            ))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znInitSearchSession failed: {e}"))?;

        load_translator_code_in_ctx(
            &ctx,
            code_body,
            &format!("search translator '{translator_label}' evaluation failed"),
            translator_id,
            opts.source_path.as_deref(),
        )?;
        Ok(())
    })?;

    lease.ctx().with(|ctx| -> Result<()> {
        let run_detect: Function = ctx
            .globals()
            .get("__znRunDetectSearch")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znRunDetectSearch: {e}"))?;
        run_detect
            .call::<_, ()>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("detectSearch failed in '{translator_label}': {e}"))?;
        Ok(())
    })?;
    drain_quickjs_jobs(lease.rt(), lease.ctx())?;

    let detected = lease.ctx().with(|ctx| -> Result<bool> {
        let has_detect: Function = ctx
            .globals()
            .get("__znHasDetectedType")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing __znHasDetectedType: {e}"))?;
        has_detect
            .call::<_, bool>(())
            .catch(&ctx)
            .map_err(|e| anyhow!("__znHasDetectedType failed: {e}"))
    })?;

    if detected {
        lease.ctx().with(|ctx| -> Result<()> {
            let run_do_search: Function = ctx
                .globals()
                .get("__znRunDoSearch")
                .catch(&ctx)
                .map_err(|e| anyhow!("missing __znRunDoSearch: {e}"))?;
            run_do_search
                .call::<_, ()>(())
                .catch(&ctx)
                .map_err(|e| anyhow!("doSearch failed in '{translator_label}': {e}"))?;
            Ok(())
        })?;
        drain_quickjs_jobs(lease.rt(), lease.ctx())?;
    }

    let raw = collect_js_result(lease.ctx())?;
    lease.mark_healthy();
    let mut logs = raw.logs;
    if let Some(err_msg) = raw.error {
        if !err_msg.is_empty() {
            logs.push(format!("translator error: {err_msg}"));
        }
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

/// WebAssembly counterparts — QuickJS-NG execution is unavailable on `wasm32-unknown-unknown`.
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
        "QuickJS web translator execution is unavailable on wasm32 ('{translator_label}')"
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
        "QuickJS import translator execution is unavailable on wasm32 ('{translator_label}')"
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
        "QuickJS export translator execution is unavailable on wasm32 ('{translator_label}')"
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
        "QuickJS search translator execution is unavailable on wasm32 ('{translator_label}')"
    ))
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Set when draining a run's promise jobs failed (a timeout, out of memory, an uncaught
    /// async error) or left jobs queued. The run keeps what it completed, but its runtime is not
    /// put back in the warm pool, where those jobs could run against the next translator.
    static DRAIN_TAINTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(not(target_arch = "wasm32"))]
fn drain_quickjs_jobs(rt: &Runtime, ctx: &Context) -> Result<()> {
    // `Ctx::drain_jobs` runs the queue until it is empty and stops at the first job that throws;
    // calling it again continues with the rest. Each failed job is recorded and draining goes on,
    // so items completed before an async rejection are kept. Runaway job chains are cut off by
    // the interrupt handler (`TRANSLATOR_EXEC_TIMEOUT`), which makes every later job throw.
    for _ in 0..MAX_PENDING_JOBS {
        if !rt.is_job_pending() {
            break;
        }
        let done = ctx.with(|ctx| match ctx.drain_jobs() {
            Ok(()) => true,
            Err(err) => {
                let msg = match err.into_value(&ctx) {
                    Ok(caught) => format!("{caught:?}"),
                    Err(e) => format!("{e}"),
                };
                if let Ok(log_fn) = ctx.globals().get::<_, Function>("__znRecordAsyncError") {
                    let _ = log_fn.call::<_, ()>((msg,));
                }
                false
            }
        });
        if !done {
            DRAIN_TAINTED.with(|t| t.set(true));
        }
        if done {
            break;
        }
    }
    if rt.is_job_pending() {
        DRAIN_TAINTED.with(|t| t.set(true));
    }
    Ok(())
}

/// Strips the leading `{ "translatorID": ... }` JSON metadata block from a Zotero `.js`
/// translator file so QuickJS can evaluate the remaining JavaScript body cleanly.
// ============================================================================
// QuickJS bytecode for the sandbox prelude and translators (see `js_bytecode`)
// ============================================================================

/// Test hook: number of translator bodies loaded from bytecode.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static BODY_BYTECODE_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Test hook: number of runtimes whose vendored utilities bundle loaded from bytecode.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static VENDOR_BYTECODE_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) static DISABLE_PRELUDE_BYTECODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
fn bytecode_disabled_for_test() -> bool {
    #[cfg(test)]
    {
        DISABLE_PRELUDE_BYTECODE.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// File name of the shipped prelude bytecode inside the translators folder.
#[cfg(not(target_arch = "wasm32"))]
pub const PRELUDE_BYTECODE_FILE: &str = "_prelude.qbc";

#[cfg(not(target_arch = "wasm32"))]
fn prelude_key() -> String {
    js_bytecode::cache_key(&[ZOTERO_SANDBOX_PRELUDE_JS.as_bytes()])
}

/// Bytecode for [`ZOTERO_SANDBOX_PRELUDE_JS`], resolved once per process: shipped
/// `_prelude.qbc` in the translators folder, then the cache folder, then compiled in-process (and
/// cached). `None` means "use the source".
#[cfg(not(target_arch = "wasm32"))]
fn prelude_bytecode(translators_dir: Option<&Path>) -> Option<&'static Vec<u8>> {
    static PRELUDE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    PRELUDE
        .get_or_init(|| {
            let key = prelude_key();
            resolve_bytecode(
                &key,
                translators_dir.map(|d| d.join(PRELUDE_BYTECODE_FILE)),
                js_bytecode::cache_dir().map(|d| d.join(format!("translator-prelude-{key}.qbc"))),
                ZOTERO_SANDBOX_PRELUDE_JS,
                "zotero_prelude.js",
            )
        })
        .as_ref()
}

/// File name of the shipped bytecode of the vendored Zotero utilities bundle inside the
/// translators folder.
#[cfg(not(target_arch = "wasm32"))]
pub const VENDOR_CORE_BYTECODE_FILE: &str = "_vendor_core.qbc";

/// Cache key of the bytecode of the assembled vendored utilities bundle (`bundle` is the text
/// [`crate::translator_vendor::vendor_core_bundle_js`] returns).
#[cfg(not(target_arch = "wasm32"))]
fn vendor_core_key(bundle: &str) -> String {
    js_bytecode::cache_key(&[b"zinc-vendor-core-v1", bundle.as_bytes()])
}

/// Bytecode for the vendored Zotero utilities bundle, resolved once per process like
/// [`prelude_bytecode`]: shipped `_vendor_core.qbc` in the translators folder, then the cache
/// folder, then compiled in-process (and cached). `None` means "use the source".
#[cfg(not(target_arch = "wasm32"))]
fn vendor_core_bytecode(translators_dir: Option<&Path>, bundle: &str) -> Option<&'static Vec<u8>> {
    static VENDOR_CORE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    VENDOR_CORE
        .get_or_init(|| {
            let key = vendor_core_key(bundle);
            resolve_bytecode(
                &key,
                translators_dir.map(|d| d.join(VENDOR_CORE_BYTECODE_FILE)),
                js_bytecode::cache_dir().map(|d| d.join(format!("translator-vendor-core-{key}.qbc"))),
                bundle,
                "zotero_vendor_core.js",
            )
        })
        .as_ref()
}

/// Compile `source` to bytecode on a thread with a large stack: QuickJS compiles with a stack
/// limit of its own, and the calling thread may have a smaller one.
#[cfg(not(target_arch = "wasm32"))]
fn compile_on_big_stack(source: &str, name: &str) -> Option<Vec<u8>> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("zn-js-bytecode".to_owned())
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, || js_bytecode::compile_global_script(source, name).ok())
            .ok()?
            .join()
            .ok()
            .flatten()
    })
}

/// Bytecode for `source` under `key`: the `shipped` file, then the `cache_file`, then a fresh
/// compile that is written to `cache_file`. `None` means "use the source".
#[cfg(not(target_arch = "wasm32"))]
fn resolve_bytecode(
    key: &str,
    shipped: Option<PathBuf>,
    cache_file: Option<PathBuf>,
    source: &str,
    name: &str,
) -> Option<Vec<u8>> {
    if let Some(bc) = shipped.as_deref().and_then(|f| js_bytecode::read_valid(f, key)) {
        return Some(bc);
    }
    if let Some(bc) = cache_file.as_deref().and_then(|f| js_bytecode::read_valid(f, key)) {
        return Some(bc);
    }
    let bc = compile_on_big_stack(source, name)?;
    if let Some(file) = &cache_file {
        let _ = js_bytecode::write_file_atomic(file, key, &bc);
    }
    Some(bc)
}

#[cfg(not(target_arch = "wasm32"))]
fn translator_key(body: &str) -> String {
    // The version tag invalidates bytecode of the bare body written before translators ran in
    // their own function scope.
    js_bytecode::cache_key(&[b"zinc-translator-scope-v1", body.as_bytes()])
}

/// The global script whose bytecode stands in for `__znLoadTranslatorCode(body)`: the body inside
/// a zero-parameter function (its own scope, as `new Function` gives the source path), whose
/// entry points are handed to the prelude.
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
fn translator_cache_file(translator_id: &str) -> Option<PathBuf> {
    js_bytecode::cache_dir().map(|d| {
        let h = js_bytecode::fnv1a64(&[translator_id.as_bytes()]);
        d.join(format!("translator-{h:016x}.qbc"))
    })
}

/// Evaluate the translator body from shipped or cached bytecode. Returns `false` (nothing run,
/// caller evaluates the source) when no matching bytecode exists or QuickJS rejects it; in that
/// case a cache refresh is started in the background.
#[cfg(not(target_arch = "wasm32"))]
fn load_translator_bytecode(
    ctx: &rquickjs::Ctx<'_>,
    js_path: &Path,
    translator_id: &str,
    body: &str,
) -> Result<bool> {
    let key = translator_key(body);
    let cache_file = translator_cache_file(translator_id);
    let candidates = std::iter::once(js_bytecode::shipped_path(js_path)).chain(cache_file.clone());
    for path in candidates {
        if let Some(bytes) = js_bytecode::read_valid(&path, &key) {
            match js_bytecode::eval_global_bytecode_split(ctx, &bytes) {
                Ok(()) => {
                    #[cfg(test)]
                    BODY_BYTECODE_LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return Ok(true);
                }
                // The translator's own top-level code ran and threw: report it, as the source
                // path would, rather than run it again from the next file or the source.
                Err(js_bytecode::BytecodeEvalError::Threw(e)) => return Err(e),
                Err(js_bytecode::BytecodeEvalError::Rejected(_)) => {}
            }
        }
    }
    if let Some(file) = cache_file {
        let body = body.to_owned();
        let _ = std::thread::Builder::new()
            .name("zn-translator-bytecode".to_owned())
            // QuickJS compiles with a stack limit of its own; give it room so a deeply nested
            // translator fails with a JS error instead of overflowing this thread.
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                if let Ok(bc) =
                    js_bytecode::compile_global_script(&scoped_translator_script(&body), "translator.js")
                {
                    let _ = js_bytecode::write_file_atomic(&file, &translator_key(&body), &bc);
                }
            });
    }
    Ok(false)
}

/// Result of [`precompile_translators`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone)]
pub struct PrecompileReport {
    pub compiled: usize,
    pub failed: Vec<String>,
    pub bytes: u64,
}

/// Packaging step: write `_prelude.qbc` and one `<name>.qbc` per `*.js` translator in `dir`.
/// Translators that do not compile are listed in `failed` (they still run from source).
#[cfg(not(target_arch = "wasm32"))]
pub fn precompile_translators(dir: &Path) -> Result<PrecompileReport> {
    let prelude = js_bytecode::compile_global_script(ZOTERO_SANDBOX_PRELUDE_JS, "zotero_prelude.js")?;
    js_bytecode::write_file_atomic(&dir.join(PRELUDE_BYTECODE_FILE), &prelude_key(), &prelude)
        .with_context(|| format!("failed to write prelude bytecode in {}", dir.display()))?;
    let mut report = PrecompileReport {
        compiled: 1,
        bytes: prelude.len() as u64,
        ..Default::default()
    };
    // The vendored utilities bundle ships next to the prelude; absent when no vendor tree exists.
    if let Some(bundle) = crate::translator_vendor::vendor_core_bundle_js(Some(dir)) {
        match compile_on_big_stack(bundle, "zotero_vendor_core.js") {
            Some(bc) => {
                js_bytecode::write_file_atomic(
                    &dir.join(VENDOR_CORE_BYTECODE_FILE),
                    &vendor_core_key(bundle),
                    &bc,
                )
                .with_context(|| format!("failed to write vendor bytecode in {}", dir.display()))?;
                report.compiled += 1;
                report.bytes += bc.len() as u64;
            }
            None => report
                .failed
                .push(format!("{VENDOR_CORE_BYTECODE_FILE}: vendored utilities bundle")),
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("js"))
        .collect();
    files.sort();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(8);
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
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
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

/// Packaging entry point (`zinc-gpui --precompile-js <vendor-dir>`): precompile every JavaScript
/// file the desktop app ships under `vendor_dir` (`citeproc_commonjs.js`, `translators/*.js`)
/// to keyed `.qbc` bytecode next to it. Errors out when a present file cannot be compiled
/// (broken binary); individual translators that fail are reported and left on the source path.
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
    let bc = js_bytecode::compile_global_script(&scoped_translator_script(body), "translator.js")?;
    let out = js_bytecode::shipped_path(path);
    js_bytecode::write_file_atomic(&out, &translator_key(body), &bc)?;
    Ok(bc.len() as u64)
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
        let all_issn = get_all(&["citation_issn", "citation_eissn", "prism.issn", "prism.eissn"]);
        if all_issn.is_empty() {
            None
        } else {
            Some(all_issn.join(", "))
        }
    };
    for ident in get_all(&["dc.identifier", "dcterms.identifier"]) {
        let lower = ident.to_ascii_lowercase();
        if doi.is_none() && (lower.starts_with("doi:") || lower.starts_with("10.") || lower.contains("doi.org/10.")) {
            doi = Some(clean_doi_str(&ident));
        } else if isbn.is_none() && lower.starts_with("isbn") {
            isbn = Some(ident.trim_start_matches(|c: char| !c.is_ascii_digit()).to_owned());
        } else if issn.is_none() && lower.starts_with("issn") {
            issn = Some(ident.trim_start_matches(|c: char| !c.is_ascii_digit()).to_owned());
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
        if u.is_empty() { None } else { Some(u.to_owned()) }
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
            || !(bytes[after_name].is_ascii_whitespace() || bytes[after_name] == b'/' || bytes[after_name] == b'>')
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
                    map.entry(single_key.to_owned()).or_default().push(v.clone());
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
            let decoded_char = if let Some(num) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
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

// ============================================================================
// QuickJS-NG Zotero Web Translator Sandbox Prelude + HTML/XML DOM + XPath
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
const ZOTERO_SANDBOX_PRELUDE_JS: &str = r####"
(function(global) {
    "use strict";

    // ---------------- Session State ----------------
    const __state = {
        translatorId: "",
        translatorLabel: "",
        url: "",
        html: "",
        doc: null,
        detectedType: null,
        items: [],
        choices: [],
        selectedKeys: null,
        ioBuffer: "",
        ioPos: 0,
        exportItems: [],
        exportCollections: [],
        exportOutput: "",
        displayOptions: {},
        searchItem: null,
        logs: [],
        error: null,
        doneCalled: false,
    };

    function __log(msg) {
        if (__state.logs.length < 200) {
            try {
                __state.logs.push(typeof msg === "string" ? msg.slice(0, 500) : String(msg).slice(0, 500));
            } catch (_) {}
        }
    }

    global.console = {
        log: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        info: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        warn: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        error: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        debug: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
    };

    global.exports = {};

    if (typeof global.TextEncoder !== "function") {
        global.TextEncoder = class TextEncoder {
            encode(input) {
                const str = String(input == null ? "" : input);
                const bytes = [];
                for (let i = 0; i < str.length; i++) {
                    let cp = str.charCodeAt(i);
                    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < str.length) {
                        const lo = str.charCodeAt(++i);
                        cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                    }
                    if (cp < 0x80) bytes.push(cp);
                    else if (cp < 0x800) bytes.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));
                    else if (cp < 0x10000) bytes.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
                    else bytes.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
                }
                return new Uint8Array(bytes);
            }
        };
    }
    if (typeof global.TextDecoder !== "function") {
        global.TextDecoder = class TextDecoder {
            constructor(label) { this.encoding = (label || "utf-8").toLowerCase(); }
            decode(buf) {
                if (!buf) return "";
                const u8 = buf instanceof Uint8Array ? buf : new Uint8Array(buf.buffer || buf);
                if (this.encoding.indexOf("iso-8859-1") !== -1 || this.encoding.indexOf("latin") !== -1) {
                    let s = "";
                    for (let i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]);
                    return s;
                }
                let out = "", i = 0;
                while (i < u8.length) {
                    const b0 = u8[i++];
                    if (b0 < 0x80) out += String.fromCharCode(b0);
                    else if ((b0 & 0xe0) === 0xc0 && i < u8.length) {
                        out += String.fromCharCode(((b0 & 0x1f) << 6) | (u8[i++] & 0x3f));
                    } else if ((b0 & 0xf0) === 0xe0 && i + 1 < u8.length) {
                        out += String.fromCharCode(((b0 & 0x0f) << 12) | ((u8[i++] & 0x3f) << 6) | (u8[i++] & 0x3f));
                    } else if ((b0 & 0xf8) === 0xf0 && i + 2 < u8.length) {
                        const cp = ((b0 & 0x07) << 18) | ((u8[i++] & 0x3f) << 12) | ((u8[i++] & 0x3f) << 6) | (u8[i++] & 0x3f);
                        out += String.fromCodePoint(cp);
                    } else {
                        out += "\ufffd";
                    }
                }
                return out;
            }
        };
    }

    // ---------------- Base64 helpers ----------------
    const B64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";
    global.btoa = function(input) {
        const str = String(input);
        let output = "";
        for (let i = 0; i < str.length; i += 3) {
            const a = str.charCodeAt(i) & 0xff;
            const b = i + 1 < str.length ? (str.charCodeAt(i + 1) & 0xff) : NaN;
            const c = i + 2 < str.length ? (str.charCodeAt(i + 2) & 0xff) : NaN;
            const e1 = a >> 2;
            const e2 = ((a & 3) << 4) | (isNaN(b) ? 0 : (b >> 4));
            const e3 = isNaN(b) ? 64 : (((b & 15) << 2) | (isNaN(c) ? 0 : (c >> 6)));
            const e4 = isNaN(c) ? 64 : (c & 63);
            output += B64_CHARS.charAt(e1) + B64_CHARS.charAt(e2) + B64_CHARS.charAt(e3) + B64_CHARS.charAt(e4);
        }
        return output;
    };
    global.atob = function(input) {
        const str = String(input).replace(/[^A-Za-z0-9+/=]/g, "");
        let output = "";
        for (let i = 0; i < str.length; i += 4) {
            const e1 = B64_CHARS.indexOf(str.charAt(i));
            const e2 = B64_CHARS.indexOf(str.charAt(i + 1));
            const e3 = B64_CHARS.indexOf(str.charAt(i + 2));
            const e4 = B64_CHARS.indexOf(str.charAt(i + 3));
            const a = (e1 << 2) | (e2 >> 4);
            const b = ((e2 & 15) << 4) | (e3 >> 2);
            const c = ((e3 & 3) << 6) | e4;
            output += String.fromCharCode(a);
            if (e3 !== 64 && e3 !== -1) output += String.fromCharCode(b);
            if (e4 !== 64 && e4 !== -1) output += String.fromCharCode(c);
        }
        return output;
    };

    // Immediate timer shims (deterministic in synchronous/microtask execution)
    let __timerSeq = 1;
    global.setTimeout = function(fn) {
        const id = __timerSeq++;
        if (typeof fn === "function") {
            const args = Array.prototype.slice.call(arguments, 2);
            Promise.resolve().then(function() { fn.apply(undefined, args); });
        }
        return id;
    };
    global.clearTimeout = function() {};

    // ---------------- URL & URLSearchParams ----------------
    class URLSearchParams {
        constructor(init) {
            this._entries = [];
            if (typeof init === "string") {
                const s = init.startsWith("?") ? init.slice(1) : init;
                if (s) {
                    const parts = s.split("&");
                    for (let i = 0; i < parts.length; i++) {
                        if (!parts[i]) continue;
                        const eq = parts[i].indexOf("=");
                        const k = eq >= 0 ? parts[i].slice(0, eq) : parts[i];
                        const v = eq >= 0 ? parts[i].slice(eq + 1) : "";
                        this._entries.push([decodeURIComponent(k.replace(/\+/g, " ")), decodeURIComponent(v.replace(/\+/g, " "))]);
                    }
                }
            } else if (init && typeof init === "object") {
                if (Array.isArray(init)) {
                    for (const pair of init) this._entries.push([String(pair[0]), String(pair[1])]);
                } else if (init._entries) {
                    for (const pair of init._entries) this._entries.push([pair[0], pair[1]]);
                } else {
                    for (const k of Object.keys(init)) this._entries.push([k, String(init[k])]);
                }
            }
        }
        get(name) {
            for (const [k, v] of this._entries) if (k === name) return v;
            return null;
        }
        getAll(name) {
            return this._entries.filter(([k]) => k === name).map(([, v]) => v);
        }
        has(name) {
            return this._entries.some(([k]) => k === name);
        }
        set(name, value) {
            let replaced = false;
            this._entries = this._entries.filter(([k]) => {
                if (k !== name) return true;
                if (!replaced) { replaced = true; return true; }
                return false;
            });
            if (replaced) {
                for (const e of this._entries) if (e[0] === name) { e[1] = String(value); break; }
            } else {
                this._entries.push([String(name), String(value)]);
            }
        }
        append(name, value) { this._entries.push([String(name), String(value)]); }
        delete(name) { this._entries = this._entries.filter(([k]) => k !== name); }
        toString() {
            return this._entries.map(([k, v]) => encodeURIComponent(k) + "=" + encodeURIComponent(v)).join("&");
        }
        [Symbol.iterator]() { return this._entries[Symbol.iterator](); }
    }
    global.URLSearchParams = URLSearchParams;

    function parseUrlParts(raw, base) {
        let s = String(raw || "").trim();
        if (base && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s)) {
            const b = parseUrlParts(base);
            if (s.startsWith("//")) {
                s = b.protocol + s;
            } else if (s.startsWith("/")) {
                s = b.origin + s;
            } else if (s.startsWith("?")) {
                s = b.origin + b.pathname + s;
            } else if (s.startsWith("#")) {
                s = b.origin + b.pathname + b.search + s;
            } else {
                const dir = b.pathname.replace(/[^/]*$/, "");
                s = b.origin + (dir.startsWith("/") ? dir : "/" + dir) + s;
            }
        }
        const m = /^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/.exec(s);
        if (!m) {
            return {
                href: s, protocol: "https:", host: "", hostname: "", port: "",
                pathname: s.startsWith("/") ? s : "/" + s, search: "", hash: "", origin: ""
            };
        }
        const protocol = m[1].toLowerCase();
        const auth = m[2] || "";
        const hostPort = auth.includes("@") ? auth.slice(auth.lastIndexOf("@") + 1) : auth;
        let hostname = hostPort;
        let port = "";
        if (hostPort.startsWith("[")) {
            const end = hostPort.indexOf("]");
            if (end > 0) {
                hostname = hostPort.slice(0, end + 1);
                if (hostPort[end + 1] === ":") port = hostPort.slice(end + 2);
            }
        } else {
            const colon = hostPort.lastIndexOf(":");
            if (colon >= 0) {
                hostname = hostPort.slice(0, colon);
                port = hostPort.slice(colon + 1);
            }
        }
        const pathname = m[3] || "/";
        const search = m[4] || "";
        const hash = m[5] || "";
        const host = port ? (hostname + ":" + port) : hostname;
        const origin = protocol + "//" + host;
        return {
            href: origin + pathname + search + hash,
            protocol, host, hostname, port, pathname, search, hash, origin
        };
    }

    class URL {
        constructor(url, base) {
            const p = parseUrlParts(url, base);
            Object.assign(this, p);
            this.searchParams = new URLSearchParams(this.search);
        }
        toString() { return this.href; }
    }
    global.URL = URL;

    function resolveUrl(href, baseUrl) {
        if (!href) return "";
        const h = String(href).trim();
        if (!h || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(h)) return h;
        if (!baseUrl) return h;
        return parseUrlParts(h, baseUrl).href;
    }

    // ---------------- HTML Entity Decoding ----------------
    const NAMED_ENTITIES = {
        amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: "\u00a0",
        ndash: "\u2013", mdash: "\u2014", lsquo: "\u2018", rsquo: "\u2019",
        ldquo: "\u201c", rdquo: "\u201d", copy: "\u00a9", reg: "\u00ae",
        hellip: "\u2026", bull: "\u2022", middot: "\u00b7", times: "\u00d7",
        plusmn: "\u00b1", deg: "\u00b0", micro: "\u00b5", para: "\u00b6",
        sect: "\u00a7", laquo: "\u00ab", raquo: "\u00bb",
    };
    function decodeEntities(str) {
        if (!str || str.indexOf("&") === -1) return String(str || "");
        return String(str).replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);/g, function(m, ent) {
            if (ent[0] === "#") {
                const code = (ent[1] === "x" || ent[1] === "X")
                    ? parseInt(ent.slice(2), 16)
                    : parseInt(ent.slice(1), 10);
                if (!isNaN(code) && code >= 0 && code <= 0x10ffff) {
                    try { return String.fromCodePoint(code); } catch (_) { return m; }
                }
                return m;
            }
            const named = NAMED_ENTITIES[ent];
            return named !== undefined ? named : m;
        });
    }

    function escapeHtml(str) {
        return String(str || "")
            .replace(/&/g, "&amp;")
            .replace(/</g, "&lt;")
            .replace(/>/g, "&gt;")
            .replace(/"/g, "&quot;");
    }

    // ---------------- Lightweight DOM Implementation ----------------
    const NodeFilter = {
        SHOW_ALL: 0xFFFFFFFF,
        SHOW_ELEMENT: 1,
        SHOW_TEXT: 4,
        SHOW_COMMENT: 128,
        FILTER_ACCEPT: 1,
        FILTER_REJECT: 2,
        FILTER_SKIP: 3,
    };
    global.NodeFilter = NodeFilter;

    const XPathResult = {
        ANY_TYPE: 0,
        NUMBER_TYPE: 1,
        STRING_TYPE: 2,
        BOOLEAN_TYPE: 3,
        UNORDERED_NODE_ITERATOR_TYPE: 4,
        ORDERED_NODE_ITERATOR_TYPE: 5,
        UNORDERED_NODE_SNAPSHOT_TYPE: 6,
        ORDERED_NODE_SNAPSHOT_TYPE: 7,
        ANY_UNORDERED_NODE_TYPE: 8,
        FIRST_ORDERED_NODE_TYPE: 9,
    };
    global.XPathResult = XPathResult;

    class ClassList {
        constructor(el) { this._el = el; }
        _list() {
            const c = this._el.getAttribute("class") || "";
            return c.trim() ? c.trim().split(/\s+/) : [];
        }
        get length() { return this._list().length; }
        contains(cls) { return this._list().indexOf(cls) !== -1; }
        add() {
            const list = this._list();
            for (let i = 0; i < arguments.length; i++) {
                const c = String(arguments[i]);
                if (c && list.indexOf(c) === -1) list.push(c);
            }
            this._el.setAttribute("class", list.join(" "));
        }
        remove() {
            let list = this._list();
            for (let i = 0; i < arguments.length; i++) {
                const c = String(arguments[i]);
                list = list.filter(x => x !== c);
            }
            this._el.setAttribute("class", list.join(" "));
        }
        toggle(cls) {
            if (this.contains(cls)) { this.remove(cls); return false; }
            this.add(cls); return true;
        }
        [Symbol.iterator]() { return this._list()[Symbol.iterator](); }
    }

    class Node {
        constructor(nodeType, nodeName, ownerDocument) {
            this.nodeType = nodeType;
            this.nodeName = nodeName;
            this.ownerDocument = ownerDocument || null;
            this.parentNode = null;
            this.childNodes = [];
            this._value = null;
        }
        get parentElement() {
            return (this.parentNode && this.parentNode.nodeType === 1) ? this.parentNode : null;
        }
        get firstChild() { return this.childNodes.length ? this.childNodes[0] : null; }
        get lastChild() { return this.childNodes.length ? this.childNodes[this.childNodes.length - 1] : null; }
        get children() { return this.childNodes.filter(n => n.nodeType === 1); }
        get firstElementChild() {
            for (let i = 0; i < this.childNodes.length; i++) {
                if (this.childNodes[i].nodeType === 1) return this.childNodes[i];
            }
            return null;
        }
        get lastElementChild() {
            for (let i = this.childNodes.length - 1; i >= 0; i--) {
                if (this.childNodes[i].nodeType === 1) return this.childNodes[i];
            }
            return null;
        }
        get nextSibling() {
            if (!this.parentNode) return null;
            const list = this.parentNode.childNodes;
            const idx = list.indexOf(this);
            return (idx >= 0 && idx + 1 < list.length) ? list[idx + 1] : null;
        }
        get previousSibling() {
            if (!this.parentNode) return null;
            const list = this.parentNode.childNodes;
            const idx = list.indexOf(this);
            return idx > 0 ? list[idx - 1] : null;
        }
        get nextElementSibling() {
            let n = this.nextSibling;
            while (n) {
                if (n.nodeType === 1) return n;
                n = n.nextSibling;
            }
            return null;
        }
        get previousElementSibling() {
            let n = this.previousSibling;
            while (n) {
                if (n.nodeType === 1) return n;
                n = n.previousSibling;
            }
            return null;
        }
        get nodeValue() { return this._value; }
        set nodeValue(v) { this._value = v === null || v === undefined ? "" : String(v); }
        get data() { return this._value || ""; }
        set data(v) { this._value = v === null || v === undefined ? "" : String(v); }
        get textContent() {
            if (this.nodeType === 3 || this.nodeType === 2 || this.nodeType === 8) {
                return this._value || "";
            }
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                const c = this.childNodes[i];
                if (c.nodeType !== 8) out += c.textContent;
            }
            return out;
        }
        set textContent(v) {
            if (this.nodeType === 3 || this.nodeType === 2 || this.nodeType === 8) {
                this._value = String(v);
                return;
            }
            this.childNodes = [];
            if (v !== null && v !== undefined && String(v) !== "") {
                const t = new Node(3, "#text", this.ownerDocument || (this.nodeType === 9 ? this : null));
                t._value = String(v);
                t.parentNode = this;
                this.childNodes.push(t);
            }
        }
        get innerText() {
            if (this.nodeType === 3 || this.nodeType === 2) return this._value || "";
            if (this.nodeType === 8) return "";
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                const c = this.childNodes[i];
                if (c.nodeType === 1) {
                    const lt = c.localName;
                    if (lt === "script" || lt === "style" || lt === "noscript") continue;
                    out += c.innerText;
                } else if (c.nodeType === 3) {
                    out += c._value || "";
                }
            }
            return out;
        }
        set innerText(v) { this.textContent = v; }
        _coerceNode(item) {
            if (item && typeof item === "object" && typeof item.nodeType === "number") return item;
            const doc = this.ownerDocument || (this.nodeType === 9 ? this : null);
            const t = new Node(3, "#text", doc);
            t._value = String(item);
            return t;
        }
        appendChild(child) {
            if (child && child.nodeType === 11) {
                const kids = child.childNodes.slice();
                for (let i = 0; i < kids.length; i++) this.appendChild(kids[i]);
                return child;
            }
            if (child.parentNode) child.parentNode.removeChild(child);
            child.parentNode = this;
            this.childNodes.push(child);
            return child;
        }
        insertBefore(newNode, refNode) {
            if (!refNode) return this.appendChild(newNode);
            if (newNode && newNode.nodeType === 11) {
                const kids = newNode.childNodes.slice();
                for (let i = 0; i < kids.length; i++) this.insertBefore(kids[i], refNode);
                return newNode;
            }
            if (newNode.parentNode) newNode.parentNode.removeChild(newNode);
            const idx = this.childNodes.indexOf(refNode);
            if (idx === -1) return this.appendChild(newNode);
            newNode.parentNode = this;
            this.childNodes.splice(idx, 0, newNode);
            return newNode;
        }
        append() {
            for (let i = 0; i < arguments.length; i++) {
                this.appendChild(this._coerceNode(arguments[i]));
            }
        }
        prepend() {
            const first = this.firstChild;
            for (let i = 0; i < arguments.length; i++) {
                this.insertBefore(this._coerceNode(arguments[i]), first);
            }
        }
        before() {
            if (!this.parentNode) return;
            for (let i = 0; i < arguments.length; i++) {
                this.parentNode.insertBefore(this._coerceNode(arguments[i]), this);
            }
        }
        after() {
            if (!this.parentNode) return;
            const ref = this.nextSibling;
            for (let i = 0; i < arguments.length; i++) {
                this.parentNode.insertBefore(this._coerceNode(arguments[i]), ref);
            }
        }
        replaceWith() {
            const parent = this.parentNode;
            if (!parent) return;
            for (let i = 0; i < arguments.length; i++) {
                parent.insertBefore(this._coerceNode(arguments[i]), this);
            }
            parent.removeChild(this);
        }
        removeChild(child) {
            const idx = this.childNodes.indexOf(child);
            if (idx >= 0) {
                this.childNodes.splice(idx, 1);
                child.parentNode = null;
            }
            return child;
        }
        remove() {
            if (this.parentNode) this.parentNode.removeChild(this);
        }
        hasChildNodes() {
            return this.childNodes.length > 0;
        }
        contains(other) {
            let cur = other;
            while (cur) {
                if (cur === this) return true;
                cur = cur.parentNode;
            }
            return false;
        }
        cloneNode(deep) {
            let copy;
            if (this.nodeType === 1) {
                copy = new Element(this._rawTag, this.ownerDocument, this._isXml);
                for (const k of Object.keys(this._attrs)) copy._attrs[k] = this._attrs[k];
            } else {
                copy = new Node(this.nodeType, this.nodeName, this.ownerDocument);
                copy._value = this._value;
            }
            if (deep) {
                for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
            }
            return copy;
        }
    }
    Node.ELEMENT_NODE = 1;
    Node.ATTRIBUTE_NODE = 2;
    Node.TEXT_NODE = 3;
    Node.COMMENT_NODE = 8;
    Node.DOCUMENT_NODE = 9;
    global.Node = Node;

    class AttrNode extends Node {
        constructor(name, value, ownerElement, explicitNs) {
            super(2, name, ownerElement ? ownerElement.ownerDocument : null);
            this.name = name;
            this._value = String(value);
            this.ownerElement = ownerElement || null;
            const colon = name.indexOf(":");
            if (name === "xmlns") {
                this.prefix = null;
                this.localName = "xmlns";
                this.namespaceURI = "http://www.w3.org/2000/xmlns/";
            } else if (colon >= 0) {
                this.prefix = name.slice(0, colon);
                this.localName = name.slice(colon + 1);
                if (this.prefix === "xmlns") {
                    this.namespaceURI = "http://www.w3.org/2000/xmlns/";
                } else if (this.prefix === "xml") {
                    this.namespaceURI = "http://www.w3.org/XML/1998/namespace";
                } else if (explicitNs !== undefined) {
                    this.namespaceURI = explicitNs;
                } else {
                    this.namespaceURI = ownerElement ? ownerElement.lookupNamespaceURI(this.prefix) : null;
                }
            } else {
                this.prefix = null;
                this.localName = name;
                this.namespaceURI = explicitNs !== undefined ? explicitNs : null;
            }
        }
        get value() { return this._value; }
        set value(v) { this._value = String(v); }
    }

    class Element extends Node {
        constructor(rawTag, ownerDocument, isXml, explicitNs) {
            const cleanTag = String(rawTag || "div");
            const colon = cleanTag.indexOf(":");
            const prefix = colon >= 0 ? cleanTag.slice(0, colon) : null;
            const rawLocal = colon >= 0 ? cleanTag.slice(colon + 1) : cleanTag;
            const local = isXml ? rawLocal : rawLocal.toLowerCase();
            const nodeName = isXml ? cleanTag : cleanTag.toUpperCase();
            super(1, nodeName, ownerDocument);
            this._rawTag = cleanTag;
            this._isXml = !!isXml;
            this.tagName = nodeName;
            this.prefix = prefix;
            this.localName = local;
            this._explicitNs = explicitNs !== undefined ? explicitNs : null;
            this._attrs = Object.create(null);
            this._attrNs = Object.create(null);
            this._classList = null;
        }
        get namespaceURI() {
            if (this._explicitNs !== null) return this._explicitNs;
            if (!this._isXml) return "http://www.w3.org/1999/xhtml";
            return this.lookupNamespaceURI(this.prefix);
        }
        set namespaceURI(v) {
            this._explicitNs = v === undefined ? null : v;
        }
        lookupNamespaceURI(prefix) {
            if (prefix === "xml") return "http://www.w3.org/XML/1998/namespace";
            if (prefix === "xmlns") return "http://www.w3.org/2000/xmlns/";
            let cur = this;
            while (cur && cur.nodeType === 1) {
                if (!prefix) {
                    if (Object.prototype.hasOwnProperty.call(cur._attrs, "xmlns")) {
                        return cur._attrs["xmlns"] || null;
                    }
                    if (cur._explicitNs && !cur.prefix) return cur._explicitNs;
                } else {
                    const attrKey = "xmlns:" + prefix;
                    if (Object.prototype.hasOwnProperty.call(cur._attrs, attrKey)) {
                        return cur._attrs[attrKey] || null;
                    }
                    if (cur._explicitNs && cur.prefix === prefix) return cur._explicitNs;
                }
                cur = cur.parentNode;
            }
            return null;
        }
        getAttribute(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            if (Object.prototype.hasOwnProperty.call(this._attrs, key)) return this._attrs[key];
            if (!this._isXml) {
                const lower = String(name).toLowerCase();
                if (Object.prototype.hasOwnProperty.call(this._attrs, lower)) return this._attrs[lower];
            }
            return null;
        }
        setAttribute(name, val) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            this._attrs[key] = String(val);
        }
        hasAttribute(name) {
            return this.getAttribute(name) !== null;
        }
        removeAttribute(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            delete this._attrs[key];
            delete this._attrNs[key];
        }
        getAttributeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = null;
                if (Object.prototype.hasOwnProperty.call(this._attrNs, k)) attrNs = this._attrNs[k];
                else if (k === "xmlns" || pref === "xmlns") attrNs = "http://www.w3.org/2000/xmlns/";
                else if (pref === "xml") attrNs = "http://www.w3.org/XML/1998/namespace";
                else if (pref) attrNs = this.lookupNamespaceURI(pref);
                if (attrNs === wantNs) return this._attrs[k];
            }
            return null;
        }
        hasAttributeNS(ns, localName) {
            return this.getAttributeNS(ns, localName) !== null;
        }
        setAttributeNS(ns, qualifiedName, val) {
            const key = String(qualifiedName);
            this._attrs[key] = String(val);
            this._attrNs[key] = ns || null;
        }
        removeAttributeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = Object.prototype.hasOwnProperty.call(this._attrNs, k)
                    ? this._attrNs[k]
                    : (pref ? this.lookupNamespaceURI(pref) : null);
                if (attrNs === wantNs) {
                    delete this._attrs[k];
                    delete this._attrNs[k];
                    return;
                }
            }
        }
        getAttributeNode(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            if (Object.prototype.hasOwnProperty.call(this._attrs, key)) {
                return new AttrNode(
                    key,
                    this._attrs[key],
                    this,
                    Object.prototype.hasOwnProperty.call(this._attrNs, key) ? this._attrNs[key] : undefined
                );
            }
            return null;
        }
        getAttributeNodeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = null;
                if (Object.prototype.hasOwnProperty.call(this._attrNs, k)) attrNs = this._attrNs[k];
                else if (k === "xmlns" || pref === "xmlns") attrNs = "http://www.w3.org/2000/xmlns/";
                else if (pref === "xml") attrNs = "http://www.w3.org/XML/1998/namespace";
                else if (pref) attrNs = this.lookupNamespaceURI(pref);
                if (attrNs === wantNs) {
                    return new AttrNode(k, this._attrs[k], this, attrNs);
                }
            }
            return null;
        }
        removeAttributeNode(attr) {
            if (attr && attr.name) {
                delete this._attrs[attr.name];
                delete this._attrNs[attr.name];
            }
            return attr;
        }
        getAttributeNames() {
            return Object.keys(this._attrs);
        }
        get attributes() {
            return Object.keys(this._attrs).map(k => new AttrNode(
                k,
                this._attrs[k],
                this,
                Object.prototype.hasOwnProperty.call(this._attrNs, k) ? this._attrNs[k] : undefined
            ));
        }
        get id() { return this.getAttribute("id") || ""; }
        set id(v) { this.setAttribute("id", v); }
        get className() { return this.getAttribute("class") || ""; }
        set className(v) { this.setAttribute("class", v); }
        get classList() {
            if (!this._classList) this._classList = new ClassList(this);
            return this._classList;
        }
        get href() {
            const raw = this.getAttribute("href");
            if (raw === null) return "";
            const base = this.ownerDocument ? this.ownerDocument.URL : "";
            return resolveUrl(raw, base);
        }
        set href(v) { this.setAttribute("href", v); }
        get src() {
            const raw = this.getAttribute("src");
            if (raw === null) return "";
            const base = this.ownerDocument ? this.ownerDocument.URL : "";
            return resolveUrl(raw, base);
        }
        get content() { return this.getAttribute("content") || ""; }
        get contents() { return this.getAttribute("contents") || ""; }
        get name() { return this.getAttribute("name") || ""; }
        get value() { return this.getAttribute("value") || ""; }
        get rel() { return this.getAttribute("rel") || ""; }
        get lang() { return this.getAttribute("lang") || ""; }
        get type() { return this.getAttribute("type") || ""; }
        get title() { return this.getAttribute("title") || ""; }
        get style() {
            const el = this;
            function parseStyle() {
                const map = Object.create(null);
                const raw = el.getAttribute("style") || "";
                const parts = raw.split(";");
                for (let i = 0; i < parts.length; i++) {
                    const idx = parts[i].indexOf(":");
                    if (idx === -1) continue;
                    const k = parts[i].slice(0, idx).trim().toLowerCase();
                    const v = parts[i].slice(idx + 1).trim();
                    if (k) map[k] = v;
                }
                return map;
            }
            function writeStyle(map) {
                const out = [];
                for (const k of Object.keys(map)) {
                    if (map[k] !== "" && map[k] !== null && map[k] !== undefined) {
                        out.push(k + ": " + map[k]);
                    }
                }
                if (out.length) el.setAttribute("style", out.join("; ") + ";");
                else el.removeAttribute("style");
            }
            function toKebab(prop) {
                return String(prop).replace(/[A-Z]/g, m => "-" + m.toLowerCase());
            }
            return new Proxy({}, {
                get: function(_t, prop) {
                    if (prop === "cssText") return el.getAttribute("style") || "";
                    if (prop === "getPropertyValue") return function(p) { return parseStyle()[String(p).toLowerCase()] || ""; };
                    if (prop === "setProperty") return function(p, v) { const m = parseStyle(); m[String(p).toLowerCase()] = String(v); writeStyle(m); };
                    if (prop === "removeProperty") return function(p) { const m = parseStyle(); const old = m[String(p).toLowerCase()] || ""; delete m[String(p).toLowerCase()]; writeStyle(m); return old; };
                    if (typeof prop !== "string") return undefined;
                    return parseStyle()[toKebab(prop)] || "";
                },
                set: function(_t, prop, val) {
                    if (prop === "cssText") { el.setAttribute("style", String(val || "")); return true; }
                    if (typeof prop !== "string") return true;
                    const m = parseStyle();
                    const k = toKebab(prop);
                    if (val === "" || val === null || val === undefined) delete m[k];
                    else m[k] = String(val);
                    writeStyle(m);
                    return true;
                }
            });
        }
        get dataset() {
            const out = {};
            for (const k of Object.keys(this._attrs)) {
                if (k.startsWith("data-")) {
                    const camel = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
                    out[camel] = this._attrs[k];
                }
            }
            return out;
        }
        get innerHTML() {
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                out += serializeNode(this.childNodes[i]);
            }
            return out;
        }
        set innerHTML(html) {
            this.childNodes = [];
            const frag = parseDocument(String(html || ""), "", this._isXml, true);
            for (const c of frag.childNodes.slice()) this.appendChild(c);
        }
        get outerHTML() { return serializeNode(this); }
        matches(selector) { return matchesSelectorList(this, selector); }
        closest(selector) {
            let cur = this;
            while (cur && cur.nodeType === 1) {
                if (matchesSelectorList(cur, selector)) return cur;
                cur = cur.parentNode;
            }
            return null;
        }
        querySelector(selector) { return querySelectorFirst(this, selector); }
        querySelectorAll(selector) { return querySelectorAllNodes(this, selector); }
        getElementById(id) { return findById(this, id); }
        getElementsByTagName(tag) { return findByTagName(this, tag); }
        getElementsByTagNameNS(ns, tag) { return findByTagNameNS(this, ns, tag); }
        getElementsByName(name) { return findByAttr(this, "name", name); }
        getElementsByClassName(cls) { return findByClassName(this, cls); }
    }
    global.Element = Element;
    global.HTMLElement = Element;

    class Document extends Node {
        constructor(url, isXml) {
            super(9, "#document", null);
            this.ownerDocument = this;
            this._isXml = !!isXml;
            this.URL = String(url || "");
            this.documentURI = this.URL;
            this.location = new URL(this.URL || "https://example.org/");
            this.documentElement = null;
            this.head = null;
            this.body = null;
            this.implementation = {
                createDocument: function(ns, qualifiedName) {
                    const d = new Document("", true);
                    if (qualifiedName) {
                        const root = d.createElementNS(ns, qualifiedName);
                        if (ns) {
                            const colon = qualifiedName.indexOf(":");
                            if (colon >= 0) root.setAttribute("xmlns:" + qualifiedName.slice(0, colon), ns);
                            else root.setAttribute("xmlns", ns);
                        }
                        d.appendChild(root);
                        d.documentElement = root;
                    }
                    return d;
                },
                createHTMLDocument: function(title) {
                    return parseDocument("<html><head><title>" + escapeHtml(title || "") + "</title></head><body></body></html>", "", false, false);
                }
            };
        }
        get title() {
            const t = this.querySelector("title");
            return t ? t.textContent.trim() : "";
        }
        set title(v) {
            let t = this.querySelector("title");
            if (!t && this.head) {
                t = this.createElement("title");
                this.head.appendChild(t);
            }
            if (t) t.textContent = String(v);
        }
        lookupNamespaceURI(prefix) {
            return this.documentElement ? this.documentElement.lookupNamespaceURI(prefix) : null;
        }
        createNSResolver(node) {
            const target = node || this.documentElement || this;
            return {
                lookupNamespaceURI: function(prefix) {
                    if (target && typeof target.lookupNamespaceURI === "function") {
                        return target.lookupNamespaceURI(prefix);
                    }
                    return null;
                }
            };
        }
        createElement(tag) { return new Element(tag, this, this._isXml); }
        createElementNS(ns, qualifiedName) { return new Element(qualifiedName, this, true, ns || null); }
        createTextNode(text) {
            const n = new Node(3, "#text", this);
            n._value = String(text);
            return n;
        }
        createComment(text) {
            const n = new Node(8, "#comment", this);
            n._value = String(text);
            return n;
        }
        createDocumentFragment() {
            return new Node(11, "#document-fragment", this);
        }
        importNode(node, deep) {
            const copy = node.cloneNode(!!deep);
            copy.ownerDocument = this;
            return copy;
        }
        querySelector(selector) { return querySelectorFirst(this, selector); }
        querySelectorAll(selector) { return querySelectorAllNodes(this, selector); }
        getElementById(id) { return findById(this, id); }
        getElementsByTagName(tag) { return findByTagName(this, tag); }
        getElementsByTagNameNS(ns, tag) { return findByTagNameNS(this, ns, tag); }
        getElementsByName(name) { return findByAttr(this, "name", name); }
        getElementsByClassName(cls) { return findByClassName(this, cls); }
        evaluate(expr, contextNode, nsResolver, type, _result) {
            return evaluateXPath(this, expr, contextNode || this, nsResolver, type);
        }
        createTreeWalker(root, whatToShow) {
            const show = (whatToShow === undefined || whatToShow === null) ? NodeFilter.SHOW_ALL : whatToShow;
            const list = [];
            function walk(node) {
                for (let i = 0; i < node.childNodes.length; i++) {
                    const c = node.childNodes[i];
                    if ((c.nodeType === 1 && (show & 1)) ||
                        (c.nodeType === 3 && (show & 4)) ||
                        (c.nodeType === 8 && (show & 128))) {
                        list.push(c);
                    }
                    if (c.childNodes && c.childNodes.length) walk(c);
                }
            }
            if (root) walk(root);
            let idx = -1;
            return {
                root: root,
                currentNode: root,
                nextNode: function() {
                    idx++;
                    if (idx < list.length) {
                        this.currentNode = list[idx];
                        return this.currentNode;
                    }
                    return null;
                }
            };
        }
    }
    global.Document = Document;

    const VOID_TAGS = new Set([
        "area","base","br","col","embed","hr","img","input",
        "link","meta","param","source","track","wbr"
    ]);
    const RAW_TEXT_TAGS = new Set(["script", "style", "textarea", "title"]);

    function serializeNode(node, inheritedNs) {
        if (!node) return "";
        if (node.nodeType === 3) return escapeHtml(node._value || "");
        if (node.nodeType === 8) return "<!--" + (node._value || "") + "-->";
        if (node.nodeType === 1) {
            const tag = node._isXml ? node._rawTag : node.localName;
            let s = "<" + tag;
            let nextInherited = inheritedNs || Object.create(null);
            if (node._isXml) {
                nextInherited = Object.assign(Object.create(null), nextInherited);
                const elNs = node.namespaceURI || null;
                const nsAttrKey = node.prefix ? ("xmlns:" + node.prefix) : "xmlns";
                if (elNs && !Object.prototype.hasOwnProperty.call(node._attrs, nsAttrKey) && nextInherited[nsAttrKey] !== elNs) {
                    s += " " + nsAttrKey + '="' + escapeHtml(elNs) + '"';
                    nextInherited[nsAttrKey] = elNs;
                }
                for (const k of Object.keys(node._attrs)) {
                    if (k === "xmlns" || k.startsWith("xmlns:")) {
                        nextInherited[k] = node._attrs[k];
                    }
                }
            }
            for (const k of Object.keys(node._attrs)) {
                s += " " + k + '="' + escapeHtml(node._attrs[k]) + '"';
            }
            if (!node._isXml && VOID_TAGS.has(node.localName)) {
                return s + ">";
            }
            if (node._isXml && node.childNodes.length === 0) {
                return s + "/>";
            }
            s += ">";
            for (let i = 0; i < node.childNodes.length; i++) {
                s += serializeNode(node.childNodes[i], nextInherited);
            }
            return s + "</" + tag + ">";
        }
        let out = "";
        for (let i = 0; i < node.childNodes.length; i++) out += serializeNode(node.childNodes[i], inheritedNs);
        return out;
    }

    global.XMLSerializer = class XMLSerializer {
        serializeToString(node) { return serializeNode(node); }
    };

    // ---------------- Native (html5ever) HTML parse ----------------
    // The host function `__zn_parse_html_native(html)` parses a page with html5ever and transfers
    // `[ops, strings]` directly into QuickJS (zero JSON): `ops` is an `Int32Array` of document-order
    // opcodes and `strings` is a deduplicated string table indexed by `ops`:
    //   1, tagIdx, n, k1Idx, v1Idx, ... kNIdx, vNIdx   open an element
    //   0                                               close the innermost open element
    //   2, textIdx                                      text node
    //   3, commentIdx                                   comment node
    // It returns `null` when it cannot serve the call; the JavaScript parser below then runs.
    const NATIVE_OPS_CACHE_MIN_CHARS = 4096;
    const NATIVE_OPS_CACHE_MAX_CHARS = 2000000;
    // The `[ops, strings]` IR of the last large page. Candidate translators run one after another on
    // the same page, and each new session gets a fresh DOM built from this IR (a translator may
    // mutate its DOM, so DOM objects are never shared between sessions).
    let __nativeOpsCache = null;

    function nativeHtmlOps(src) {
        const host = global.__zn_parse_html_native;
        if (typeof host !== "function") return null;
        if (__nativeOpsCache !== null && __nativeOpsCache.src === src) return __nativeOpsCache.ir;
        let ir = null;
        try {
            const raw = host(src);
            if (Array.isArray(raw) && raw.length === 2 && raw[0] instanceof Int32Array && Array.isArray(raw[1])) {
                ir = raw;
            }
        } catch (_) {
            ir = null;
        }
        if (ir !== null && src.length >= NATIVE_OPS_CACHE_MIN_CHARS && src.length <= NATIVE_OPS_CACHE_MAX_CHARS) {
            __nativeOpsCache = { src: src, ir: ir };
        }
        return ir;
    }

    // Replays `[ops, strings]` as the children of `doc`.
    function replayDomOps(doc, ops, strings) {
        const stack = [doc];
        let top = doc;
        let i = 0;
        const n = ops.length;
        while (i < n) {
            const op = ops[i++];
            if (op === 1) {
                const el = new Element(strings[ops[i++]], doc, false);
                let na = ops[i++];
                const attrs = el._attrs;
                while (na-- > 0) {
                    attrs[strings[ops[i]]] = strings[ops[i + 1]];
                    i += 2;
                }
                el.parentNode = top;
                top.childNodes.push(el);
                stack.push(el);
                top = el;
            } else if (op === 0) {
                stack.pop();
                top = stack[stack.length - 1];
            } else {
                const t = new Node(op === 2 ? 3 : 8, op === 2 ? "#text" : "#comment", doc);
                t._value = strings[ops[i++]];
                t.parentNode = top;
                top.childNodes.push(t);
            }
        }
    }

    // A document whose tree is built from `html` on first use. Everything that reads or writes
    // the tree goes through `childNodes`, `documentElement`, `head` or `body`, so those four are
    // accessors until then; `url`, `location`, `createElement` and the like never parse. A
    // translator whose `detectWeb` only looks at the URL costs no parse at all.
    const LAZY_TREE_KEYS = ["childNodes", "documentElement", "head", "body"];
    function lazyHtmlDocument(html, url) {
        const doc = new Document(url || "", false);
        let pending = true;
        function materialize() {
            if (!pending) return;
            pending = false;
            for (const k of LAZY_TREE_KEYS) delete doc[k];
            doc.childNodes = [];
            doc.documentElement = null;
            doc.head = null;
            doc.body = null;
            parseDocument(html, url, false, false, doc);
        }
        for (const k of LAZY_TREE_KEYS) {
            Object.defineProperty(doc, k, {
                configurable: true,
                enumerable: true,
                get: function() { materialize(); return doc[k]; },
                set: function(v) { materialize(); doc[k] = v; },
            });
        }
        return doc;
    }

    // `<html><head></head><body></body></html>` without going through a parser.
    function blankHtmlDocument() {
        const doc = new Document("", false);
        const htmlEl = doc.createElement("html");
        doc.head = doc.createElement("head");
        doc.body = doc.createElement("body");
        htmlEl.appendChild(doc.head);
        htmlEl.appendChild(doc.body);
        doc.appendChild(htmlEl);
        doc.documentElement = htmlEl;
        return doc;
    }

    // ---------------- Iterative HTML / XML Parser ----------------
    // `intoDoc`: fill this (empty) Document instead of creating one.
    function parseDocument(input, url, isXml, fragmentOnly, intoDoc) {
        const doc = intoDoc || new Document(url || "", isXml);
        const src = String(input || "");
        const len = src.length;
        const stack = [doc];
        let i = 0;

        if (!isXml && !fragmentOnly) {
            const nativeIr = nativeHtmlOps(src);
            if (nativeIr !== null) {
                try {
                    replayDomOps(doc, nativeIr[0], nativeIr[1]);
                    i = len;
                } catch (_) {
                    // Start over with the JavaScript parser on an empty document.
                    doc.childNodes = [];
                }
            }
        }

        while (i < len) {
            const lt = src.indexOf("<", i);
            if (lt === -1) {
                const txt = src.slice(i);
                if (txt) {
                    const tn = doc.createTextNode(decodeEntities(txt));
                    stack[stack.length - 1].appendChild(tn);
                }
                break;
            }
            if (lt > i) {
                const txt = src.slice(i, lt);
                const tn = doc.createTextNode(decodeEntities(txt));
                stack[stack.length - 1].appendChild(tn);
            }
            i = lt;

            // Comments: <!-- ... -->
            if (src.startsWith("<!--", i)) {
                const end = src.indexOf("-->", i + 4);
                const close = end === -1 ? len : end + 3;
                const cn = new Node(8, "#comment", doc);
                cn._value = src.slice(i + 4, end === -1 ? len : end);
                stack[stack.length - 1].appendChild(cn);
                i = close;
                continue;
            }
            // CDATA: <![CDATA[ ... ]]>
            if (src.startsWith("<![CDATA[", i)) {
                const end = src.indexOf("]]>", i + 9);
                const close = end === -1 ? len : end + 3;
                const tn = doc.createTextNode(src.slice(i + 9, end === -1 ? len : end));
                stack[stack.length - 1].appendChild(tn);
                i = close;
                continue;
            }
            // DOCTYPE / XML PI / declarations (handle DOCTYPE internal subset [...])
            if (src[i + 1] === "!" || src[i + 1] === "?") {
                if (src[i + 1] === "?" ) {
                    const endPi = src.indexOf("?>", i + 2);
                    i = endPi === -1 ? len : endPi + 2;
                    continue;
                }
                let k = i + 2;
                let inSubset = false;
                let quote = null;
                while (k < len) {
                    const ch = src[k];
                    if (quote) {
                        if (ch === quote) quote = null;
                    } else if (ch === '"' || ch === "'") {
                        quote = ch;
                    } else if (ch === "[") {
                        inSubset = true;
                    } else if (ch === "]") {
                        inSubset = false;
                    } else if (ch === ">" && !inSubset) {
                        k++;
                        break;
                    }
                    k++;
                }
                i = k;
                continue;
            }
            // Closing tag: </tag>
            if (src[i + 1] === "/") {
                const gt = src.indexOf(">", i + 2);
                const rawClose = src.slice(i + 2, gt === -1 ? len : gt).trim();
                const closeLower = rawClose.toLowerCase();
                let matched = false;
                if (isXml) {
                    for (let s = stack.length - 1; s >= 1; s--) {
                        if (stack[s]._rawTag === rawClose) {
                            stack.length = s;
                            matched = true;
                            break;
                        }
                    }
                }
                if (!matched) {
                    for (let s = stack.length - 1; s >= 1; s--) {
                        const el = stack[s];
                        if (el._rawTag.toLowerCase() === closeLower || el.localName.toLowerCase() === closeLower) {
                            stack.length = s;
                            break;
                        }
                    }
                }
                i = gt === -1 ? len : gt + 1;
                continue;
            }
            // Opening tag: <tag ...>
            let j = i + 1;
            while (j < len && /[A-Za-z0-9_:\-.]/.test(src[j])) j++;
            if (j === i + 1) {
                // Lone '<' not starting a tag
                const tn = doc.createTextNode("<");
                stack[stack.length - 1].appendChild(tn);
                i++;
                continue;
            }
            const tagName = src.slice(i + 1, j);
            const el = new Element(tagName, doc, isXml);

            // Parse attributes up to '>' or '/>'
            let selfClosing = false;
            while (j < len) {
                while (j < len && /\s/.test(src[j])) j++;
                if (j >= len) break;
                if (src[j] === ">") { j++; break; }
                if (src[j] === "/" && src[j + 1] === ">") { selfClosing = true; j += 2; break; }
                const aStart = j;
                while (j < len && !/[\s=\/>]/.test(src[j])) j++;
                const attrName = src.slice(aStart, j);
                if (!attrName) { j++; continue; }
                while (j < len && /\s/.test(src[j])) j++;
                let attrVal = "";
                if (src[j] === "=") {
                    j++;
                    while (j < len && /\s/.test(src[j])) j++;
                    if (src[j] === '"' || src[j] === "'") {
                        const q = src[j++];
                        const vStart = j;
                        while (j < len && src[j] !== q) j++;
                        attrVal = decodeEntities(src.slice(vStart, j));
                        if (j < len) j++;
                    } else {
                        const vStart = j;
                        while (j < len && !/[\s>]/.test(src[j])) j++;
                        attrVal = decodeEntities(src.slice(vStart, j));
                    }
                }
                el.setAttribute(attrName, attrVal);
            }

            const lowerTag = el.localName;
            // Implicitly close <p>, <li>, <dt>, <dd> when sibling opens in HTML mode
            if (!isXml && stack.length > 1) {
                const topTag = stack[stack.length - 1].localName;
                if ((lowerTag === "li" && topTag === "li") ||
                    ((lowerTag === "dt" || lowerTag === "dd") && (topTag === "dt" || topTag === "dd")) ||
                    (lowerTag === "p" && topTag === "p")) {
                    stack.pop();
                }
            }

            stack[stack.length - 1].appendChild(el);
            if (isXml) {
                // Freeze element and attribute namespaceURIs at parse time per W3C DOM spec
                // so mutations (e.g. RDFParser removing xmlns:* attributes) do not erase namespaces.
                el._explicitNs = el.lookupNamespaceURI(el.prefix);
                for (const ak of Object.keys(el._attrs)) {
                    const ac = ak.indexOf(":");
                    if (ak === "xmlns") {
                        el._attrNs[ak] = "http://www.w3.org/2000/xmlns/";
                    } else if (ac >= 0) {
                        const ap = ak.slice(0, ac);
                        if (ap === "xmlns") el._attrNs[ak] = "http://www.w3.org/2000/xmlns/";
                        else if (ap === "xml") el._attrNs[ak] = "http://www.w3.org/XML/1998/namespace";
                        else el._attrNs[ak] = el.lookupNamespaceURI(ap);
                    } else {
                        el._attrNs[ak] = null;
                    }
                }
            }
            i = j;

            if (!selfClosing && (isXml || !VOID_TAGS.has(lowerTag))) {
                if (!isXml && RAW_TEXT_TAGS.has(lowerTag)) {
                    const closeRe = new RegExp("<\\s*\\/\\s*" + lowerTag + "\\s*>", "i");
                    const rest = src.slice(i);
                    const cm = closeRe.exec(rest);
                    if (cm) {
                        const rawContent = rest.slice(0, cm.index);
                        if (rawContent) {
                            const tn = doc.createTextNode(lowerTag === "title" || lowerTag === "textarea" ? decodeEntities(rawContent) : rawContent);
                            el.appendChild(tn);
                        }
                        i += cm.index + cm[0].length;
                    } else {
                        const tn = doc.createTextNode(rest);
                        el.appendChild(tn);
                        i = len;
                    }
                } else {
                    stack.push(el);
                }
            }
        }

        if (!fragmentOnly) {
            if (isXml) {
                doc.documentElement = doc.firstElementChild;
            } else {
                let htmlEl = doc.children.find(c => c.localName === "html");
                if (!htmlEl) {
                    htmlEl = doc.createElement("html");
                    const existing = doc.childNodes.slice();
                    doc.childNodes = [];
                    doc.appendChild(htmlEl);
                    let headEl = null;
                    let bodyEl = null;
                    for (const n of existing) {
                        if (n.nodeType === 1 && n.localName === "head") headEl = n;
                        else if (n.nodeType === 1 && n.localName === "body") bodyEl = n;
                    }
                    if (!headEl) headEl = doc.createElement("head");
                    if (!bodyEl) bodyEl = doc.createElement("body");
                    htmlEl.appendChild(headEl);
                    htmlEl.appendChild(bodyEl);
                    for (const n of existing) {
                        if (n === headEl || n === bodyEl) continue;
                        if (n.nodeType === 1 && (n.localName === "meta" || n.localName === "link" || n.localName === "title" || n.localName === "base")) {
                            headEl.appendChild(n);
                        } else {
                            bodyEl.appendChild(n);
                        }
                    }
                }
                doc.documentElement = htmlEl;
                doc.head = htmlEl.children.find(c => c.localName === "head");
                if (!doc.head) {
                    doc.head = doc.createElement("head");
                    htmlEl.insertBefore(doc.head, htmlEl.firstChild);
                }
                doc.body = htmlEl.children.find(c => c.localName === "body");
                if (!doc.body) {
                    doc.body = doc.createElement("body");
                    htmlEl.appendChild(doc.body);
                }
            }
        }
        return doc;
    }

    global.DOMParser = class DOMParser {
        parseFromString(str, type) {
            const isXml = /xml/i.test(String(type || "")) && !/html/i.test(String(type || ""));
            return parseDocument(str, __state.url, isXml, false);
        }
    };

    // ---------------- DOM Traversal Helpers ----------------
    function walkElements(root, fn) {
        const stack = [];
        for (let i = root.childNodes.length - 1; i >= 0; i--) stack.push(root.childNodes[i]);
        while (stack.length) {
            const n = stack.pop();
            if (n.nodeType === 1) {
                if (fn(n) === false) return;
                for (let i = n.childNodes.length - 1; i >= 0; i--) stack.push(n.childNodes[i]);
            }
        }
    }

    function findById(root, id) {
        let found = null;
        walkElements(root, el => {
            if (el.getAttribute("id") === id) { found = el; return false; }
        });
        return found;
    }

    function findByTagName(root, tag) {
        const raw = String(tag || "");
        const wantLower = raw.toLowerCase();
        const isXml = !!(root && (root._isXml || (root.ownerDocument && root.ownerDocument._isXml)));
        const out = [];
        walkElements(root, el => {
            if (raw === "*") {
                out.push(el);
            } else if (isXml) {
                if (el._rawTag === raw || el.localName === raw) out.push(el);
            } else {
                if (el.localName === wantLower || el._rawTag.toLowerCase() === wantLower) out.push(el);
            }
        });
        return out;
    }

    function findByTagNameNS(root, ns, localName) {
        const wantNs = ns === undefined || ns === "" ? null : ns;
        const wantLocal = String(localName || "*");
        const out = [];
        walkElements(root, el => {
            const nsOk = wantNs === "*" || el.namespaceURI === wantNs;
            const localOk = wantLocal === "*" || el.localName === wantLocal || (!el._isXml && el.localName === wantLocal.toLowerCase());
            if (nsOk && localOk) out.push(el);
        });
        return out;
    }

    function findByAttr(root, attrName, val) {
        const out = [];
        walkElements(root, el => {
            if (el.getAttribute(attrName) === val) out.push(el);
        });
        return out;
    }

    function findByClassName(root, cls) {
        const wanted = String(cls || "").trim().split(/\s+/).filter(Boolean);
        if (!wanted.length) return [];
        const out = [];
        walkElements(root, el => {
            for (let i = 0; i < wanted.length; i++) {
                if (!el.classList.contains(wanted[i])) return;
            }
            out.push(el);
        });
        return out;
    }

    // ---------------- CSS Selector Engine ----------------
    function splitTopLevel(str, sepChar) {
        const out = [];
        let cur = "";
        let depthParen = 0;
        let depthBrack = 0;
        let quote = null;
        for (let i = 0; i < str.length; i++) {
            const ch = str[i];
            if (quote) {
                cur += ch;
                if (ch === "\\" && i + 1 < str.length) { cur += str[++i]; continue; }
                if (ch === quote) quote = null;
            } else {
                if (ch === '"' || ch === "'") { quote = ch; cur += ch; }
                else if (ch === "(") { depthParen++; cur += ch; }
                else if (ch === ")") { depthParen--; cur += ch; }
                else if (ch === "[") { depthBrack++; cur += ch; }
                else if (ch === "]") { depthBrack--; cur += ch; }
                else if (ch === sepChar && depthParen === 0 && depthBrack === 0) {
                    if (cur.trim()) out.push(cur.trim());
                    cur = "";
                } else {
                    cur += ch;
                }
            }
        }
        if (cur.trim()) out.push(cur.trim());
        return out;
    }

    function tokenizeComplexSelector(sel) {
        // Returns array of { compound, combinator } from left to right; last item has combinator = null
        const tokens = [];
        let i = 0;
        const len = sel.length;
        function skipWs() { while (i < len && /\s/.test(sel[i])) i++; }
        skipWs();
        while (i < len) {
            let compound = "";
            let depthParen = 0;
            let depthBrack = 0;
            let quote = null;
            while (i < len) {
                const ch = sel[i];
                if (quote) {
                    compound += ch;
                    if (ch === "\\" && i + 1 < len) { compound += sel[++i]; }
                    else if (ch === quote) quote = null;
                    i++;
                } else {
                    if (ch === '"' || ch === "'") { quote = ch; compound += ch; i++; }
                    else if (ch === "(") { depthParen++; compound += ch; i++; }
                    else if (ch === ")") { depthParen--; compound += ch; i++; }
                    else if (ch === "[") { depthBrack++; compound += ch; i++; }
                    else if (ch === "]") { depthBrack--; compound += ch; i++; }
                    else if (depthParen === 0 && depthBrack === 0 && (/[\s>+~]/.test(ch))) {
                        break;
                    } else {
                        compound += ch;
                        i++;
                    }
                }
            }
            let comb = null;
            let sawWs = false;
            while (i < len && /\s/.test(sel[i])) { sawWs = true; i++; }
            if (i < len && (sel[i] === ">" || sel[i] === "+" || sel[i] === "~")) {
                comb = sel[i++];
                skipWs();
            } else if (sawWs && i < len) {
                comb = " ";
            }
            if (compound) tokens.push({ compound: parseCompound(compound), combinator: comb });
        }
        return tokens;
    }

    function parseCompound(raw) {
        const spec = { tag: null, id: null, classes: [], attrs: [], pseudos: [] };
        let i = 0;
        const len = raw.length;
        if (i < len && !/[#.\[:]/.test(raw[i])) {
            const start = i;
            while (i < len && !/[#.\[:]/.test(raw[i])) i++;
            const t = raw.slice(start, i);
            if (t && t !== "*") spec.tag = t.toLowerCase();
        }
        while (i < len) {
            const ch = raw[i];
            if (ch === "#") {
                i++;
                const start = i;
                while (i < len && !/[#.\[:]/.test(raw[i])) i++;
                spec.id = raw.slice(start, i);
            } else if (ch === ".") {
                i++;
                const start = i;
                while (i < len && !/[#.\[:]/.test(raw[i])) i++;
                spec.classes.push(raw.slice(start, i));
            } else if (ch === "[") {
                i++;
                const start = i;
                let quote = null;
                while (i < len && (quote || raw[i] !== "]")) {
                    if (quote) {
                        if (raw[i] === quote) quote = null;
                    } else if (raw[i] === '"' || raw[i] === "'") {
                        quote = raw[i];
                    }
                    i++;
                }
                const inside = raw.slice(start, i).trim();
                if (raw[i] === "]") i++;
                const m = /^([^\s~|^$*=]+)\s*(?:([~|^$*]?=)\s*(?:"([^"]*)"|'([^']*)'|([^\s\]]+))(?:\s+([iIsS]))?)?$/.exec(inside);
                if (m) {
                    spec.attrs.push({
                        name: m[1],
                        op: m[2] || null,
                        val: m[3] !== undefined ? m[3] : (m[4] !== undefined ? m[4] : (m[5] !== undefined ? m[5] : null)),
                        ci: m[6] && m[6].toLowerCase() === "i",
                    });
                }
            } else if (ch === ":") {
                i++;
                if (raw[i] === ":") i++; // pseudo-element
                const start = i;
                while (i < len && /[A-Za-z0-9_-]/.test(raw[i])) i++;
                const pname = raw.slice(start, i).toLowerCase();
                let arg = null;
                if (raw[i] === "(") {
                    i++;
                    const aStart = i;
                    let depth = 1;
                    while (i < len && depth > 0) {
                        if (raw[i] === "(") depth++;
                        else if (raw[i] === ")") depth--;
                        if (depth > 0) i++;
                    }
                    arg = raw.slice(aStart, i).trim();
                    if (raw[i] === ")") i++;
                }
                spec.pseudos.push({ name: pname, arg });
            } else {
                i++;
            }
        }
        return spec;
    }

    function matchesCompound(el, spec) {
        if (!el || el.nodeType !== 1) return false;
        if (spec.tag !== null && el.localName.toLowerCase() !== spec.tag && el._rawTag.toLowerCase() !== spec.tag) return false;
        if (spec.id !== null && el.getAttribute("id") !== spec.id) return false;
        for (let i = 0; i < spec.classes.length; i++) {
            if (!el.classList.contains(spec.classes[i])) return false;
        }
        for (let i = 0; i < spec.attrs.length; i++) {
            const a = spec.attrs[i];
            const actual = el.getAttribute(a.name);
            if (actual === null) return false;
            if (a.op) {
                const lhs = a.ci ? actual.toLowerCase() : actual;
                const rhs = a.ci ? String(a.val).toLowerCase() : String(a.val);
                if (a.op === "=" && lhs !== rhs) return false;
                if (a.op === "^=" && (!rhs || !lhs.startsWith(rhs))) return false;
                if (a.op === "$=" && (!rhs || !lhs.endsWith(rhs))) return false;
                if (a.op === "*=" && (!rhs || lhs.indexOf(rhs) === -1)) return false;
                if (a.op === "~=" && lhs.split(/\s+/).indexOf(rhs) === -1) return false;
                if (a.op === "|=" && lhs !== rhs && !lhs.startsWith(rhs + "-")) return false;
            }
        }
        for (let i = 0; i < spec.pseudos.length; i++) {
            const p = spec.pseudos[i];
            if (p.name === "not" && p.arg) {
                if (matchesSelectorList(el, p.arg)) return false;
            } else if (p.name === "first-child") {
                if (!el.parentElement || el.parentElement.firstElementChild !== el) return false;
            } else if (p.name === "last-child") {
                if (!el.parentElement || el.parentElement.lastElementChild !== el) return false;
            } else if (p.name === "only-child") {
                if (!el.parentElement || el.parentElement.children.length !== 1) return false;
            } else if (p.name === "empty") {
                if (el.childNodes.length > 0) return false;
            } else if (p.name === "root") {
                if (!el.ownerDocument || el.ownerDocument.documentElement !== el) return false;
            } else if (p.name === "first-of-type") {
                if (!el.parentElement) return false;
                const same = el.parentElement.children.filter(c => c.localName === el.localName);
                if (same[0] !== el) return false;
            } else if (p.name === "last-of-type") {
                if (!el.parentElement) return false;
                const same = el.parentElement.children.filter(c => c.localName === el.localName);
                if (same[same.length - 1] !== el) return false;
            } else if (p.name === "nth-child" && p.arg) {
                if (!el.parentElement) return false;
                const idx = el.parentElement.children.indexOf(el) + 1;
                if (!matchesNth(idx, p.arg)) return false;
            } else if (p.name === "contains" && p.arg) {
                const needle = p.arg.replace(/^["']|["']$/g, "");
                if (el.textContent.indexOf(needle) === -1) return false;
            }
        }
        return true;
    }

    function matchesNth(index, expr) {
        const e = expr.trim().toLowerCase();
        if (e === "odd") return index % 2 === 1;
        if (e === "even") return index % 2 === 0;
        const num = parseInt(e, 10);
        if (!isNaN(num) && String(num) === e) return index === num;
        const m = /^([+-]?\d*)n(?:\s*([+-]\s*\d+))?$/.exec(e);
        if (!m) return false;
        const a = m[1] === "" || m[1] === "+" ? 1 : (m[1] === "-" ? -1 : parseInt(m[1], 10));
        const b = m[2] ? parseInt(m[2].replace(/\s+/g, ""), 10) : 0;
        if (a === 0) return index === b;
        return (index - b) % a === 0 && (index - b) / a >= 0;
    }

    function matchesTokens(el, tokens, idx) {
        if (!matchesCompound(el, tokens[idx].compound)) return false;
        if (idx === 0) return true;
        const comb = tokens[idx - 1].combinator;
        if (comb === ">") {
            return el.parentElement ? matchesTokens(el.parentElement, tokens, idx - 1) : false;
        }
        if (comb === " ") {
            let cur = el.parentElement;
            while (cur) {
                if (matchesTokens(cur, tokens, idx - 1)) return true;
                cur = cur.parentElement;
            }
            return false;
        }
        if (comb === "+") {
            return el.previousElementSibling ? matchesTokens(el.previousElementSibling, tokens, idx - 1) : false;
        }
        if (comb === "~") {
            let cur = el.previousElementSibling;
            while (cur) {
                if (matchesTokens(cur, tokens, idx - 1)) return true;
                cur = cur.previousElementSibling;
            }
            return false;
        }
        return false;
    }

    function matchesSelectorList(el, selector) {
        const parts = splitTopLevel(String(selector || ""), ",");
        for (let i = 0; i < parts.length; i++) {
            const tokens = tokenizeComplexSelector(parts[i]);
            if (tokens.length && matchesTokens(el, tokens, tokens.length - 1)) return true;
        }
        return false;
    }

    function querySelectorFirst(root, selector) {
        const list = splitTopLevel(String(selector || ""), ",").map(tokenizeComplexSelector).filter(t => t.length);
        if (!list.length) return null;
        let found = null;
        walkElements(root, el => {
            for (let i = 0; i < list.length; i++) {
                if (matchesTokens(el, list[i], list[i].length - 1)) {
                    found = el;
                    return false;
                }
            }
        });
        return found;
    }

    function querySelectorAllNodes(root, selector) {
        const list = splitTopLevel(String(selector || ""), ",").map(tokenizeComplexSelector).filter(t => t.length);
        const out = [];
        if (!list.length) return out;
        walkElements(root, el => {
            for (let i = 0; i < list.length; i++) {
                if (matchesTokens(el, list[i], list[i].length - 1)) {
                    out.push(el);
                    return;
                }
            }
        });
        return out;
    }

    // ---------------- XPath Evaluator ----------------
    function splitXPathUnion(expr) {
        return splitTopLevel(expr, "|");
    }

    function parseXPathSteps(branch) {
        const steps = [];
        let i = 0;
        const len = branch.length;
        function skipWs() { while (i < len && /\s/.test(branch[i])) i++; }
        skipWs();
        let fromRoot = false;
        if (branch.startsWith("//", i)) {
            fromRoot = true;
        } else if (branch[i] === "/") {
            fromRoot = true;
        }
        while (i < len) {
            let axis = "child";
            if (branch.startsWith("//", i)) {
                axis = "descendant";
                i += 2;
            } else if (branch[i] === "/") {
                axis = "child";
                i += 1;
            } else if (steps.length === 0) {
                if (branch.startsWith(".//", i)) {
                    axis = "descendant";
                    i += 3;
                } else if (branch.startsWith("./", i)) {
                    axis = "child";
                    i += 2;
                }
            }
            if (i >= len) break;
            if (branch.startsWith("..", i) && (i + 2 === len || branch[i + 2] === "/")) {
                steps.push({ axis: "parent", test: "..", predicates: [] });
                i += 2;
                continue;
            }
            if (branch[i] === "." && (i + 1 === len || branch[i + 1] === "/")) {
                steps.push({ axis: "self", test: ".", predicates: [] });
                i += 1;
                continue;
            }
            // Read node test (up to '/' or '[')
            const tStart = i;
            let depthParen = 0;
            while (i < len) {
                const ch = branch[i];
                if (ch === "(") depthParen++;
                else if (ch === ")") depthParen--;
                else if (depthParen === 0 && (ch === "/" || ch === "[")) break;
                i++;
            }
            let test = branch.slice(tStart, i).trim();
            if (test.includes("::")) {
                const parts = test.split("::");
                axis = parts[0].trim();
                test = parts[1].trim();
            }
            const predicates = [];
            while (i < len && branch[i] === "[") {
                i++;
                const pStart = i;
                let depth = 1;
                let quote = null;
                while (i < len && depth > 0) {
                    const ch = branch[i];
                    if (quote) {
                        if (ch === quote) quote = null;
                    } else {
                        if (ch === '"' || ch === "'") quote = ch;
                        else if (ch === "[") depth++;
                        else if (ch === "]") depth--;
                    }
                    if (depth > 0) i++;
                }
                predicates.push(branch.slice(pStart, i).trim());
                if (branch[i] === "]") i++;
            }
            if (test) steps.push({ axis, test, predicates });
        }
        return { fromRoot, steps };
    }

    function splitLogical(expr, op) {
        const re = new RegExp("\\s+" + op + "\\s+", "i");
        const parts = [];
        let depthParen = 0, depthBrack = 0, quote = null, last = 0;
        for (let i = 0; i < expr.length; i++) {
            const ch = expr[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === "(") depthParen++;
            else if (ch === ")") depthParen--;
            else if (ch === "[") depthBrack++;
            else if (ch === "]") depthBrack--;
            else if (depthParen === 0 && depthBrack === 0 && /\s/.test(ch)) {
                const sub = expr.slice(i);
                const m = re.exec(sub);
                if (m && m.index === 0) {
                    parts.push(expr.slice(last, i).trim());
                    i += m[0].length - 1;
                    last = i + 1;
                }
            }
        }
        parts.push(expr.slice(last).trim());
        return parts;
    }

    function resolveNsPrefix(nsResolver, prefix) {
        if (!prefix || !nsResolver) return null;
        if (typeof nsResolver === "function") return nsResolver(prefix) || null;
        if (typeof nsResolver.lookupNamespaceURI === "function") return nsResolver.lookupNamespaceURI(prefix) || null;
        return nsResolver[prefix] || null;
    }

    function getAttrWithNs(node, attrExpr, nsResolver) {
        if (!node || node.nodeType !== 1) return null;
        const colon = attrExpr.indexOf(":");
        if (colon >= 0) {
            const pref = attrExpr.slice(0, colon);
            const loc = attrExpr.slice(colon + 1);
            const uri = resolveNsPrefix(nsResolver, pref);
            if (uri) return node.getAttributeNS(uri, loc);
            if (pref === "xml") return node.getAttributeNS("http://www.w3.org/XML/1998/namespace", loc);
        }
        return node.getAttribute(attrExpr);
    }

    function evalXPathValues(expr, node, index1, total, nsResolver) {
        const e = expr.trim();
        if ((e.startsWith('"') && e.endsWith('"')) || (e.startsWith("'") && e.endsWith("'"))) {
            return { kind: "string", value: e.slice(1, -1) };
        }
        if (/^-?\d+(?:\.\d+)?$/.test(e)) return { kind: "number", value: Number(e) };
        if (e === "position()") return { kind: "number", value: index1 || 1 };
        if (e === "last()") return { kind: "number", value: total || 1 };
        if (e === "." || e === "text()") return { kind: "string", value: node.textContent || "" };
        if (e === "local-name()") return { kind: "string", value: node.localName || "" };
        if (e === "name()") return { kind: "string", value: node.nodeName || "" };
        if (e === "namespace-uri()") return { kind: "string", value: node.namespaceURI || "" };
        if (e.startsWith("@")) {
            const v = getAttrWithNs(node, e.slice(1), nsResolver);
            return v === null ? { kind: "nodeset", nodes: [] } : { kind: "nodeset", nodes: [new AttrNode(e.slice(1), v, node)] };
        }
        const fnMatch = /^([a-zA-Z_-]+)\(([\s\S]*)\)$/.exec(e);
        if (fnMatch) {
            const fn = fnMatch[1];
            const args = splitTopLevel(fnMatch[2], ",");
            if (fn === "local-name") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].localName || "") : "" };
            }
            if (fn === "name") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].nodeName || "") : "" };
            }
            if (fn === "namespace-uri") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].namespaceURI || "") : "" };
            }
            if (fn === "count") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [];
                return { kind: "number", value: sub.length };
            }
            if (fn === "boolean") {
                return { kind: "boolean", value: args.length ? evalXPathPredicate(args[0], node, index1, total, nsResolver) : false };
            }
            if (fn === "number") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "number", value: Number(s.trim()) };
            }
            if (fn === "normalize-space") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "string", value: s.trim().replace(/\s+/g, " ") };
            }
            if (fn === "string-length") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "number", value: s.length };
            }
            if (fn === "substring") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const start = Math.round(evalXPathMath(args[1] || "1", node, index1, total, nsResolver)) - 1;
                if (args.length >= 3) {
                    const count = Math.round(evalXPathMath(args[2], node, index1, total, nsResolver));
                    return { kind: "string", value: s.substr(Math.max(0, start), Math.max(0, count)) };
                }
                return { kind: "string", value: s.slice(Math.max(0, start)) };
            }
            if (fn === "substring-before") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const idx = s.indexOf(needle);
                return { kind: "string", value: idx === -1 ? "" : s.slice(0, idx) };
            }
            if (fn === "substring-after") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const idx = s.indexOf(needle);
                return { kind: "string", value: idx === -1 ? "" : s.slice(idx + needle.length) };
            }
            if (fn === "translate") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const from = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const to = String(evalXPathScalar(args[2] || "''", node, index1, total, nsResolver));
                let out = "";
                for (let k = 0; k < s.length; k++) {
                    const idx = from.indexOf(s[k]);
                    if (idx === -1) out += s[k];
                    else if (idx < to.length) out += to[idx];
                }
                return { kind: "string", value: out };
            }
            if (fn === "concat") {
                return { kind: "string", value: args.map(a => String(evalXPathScalar(a, node, index1, total, nsResolver))).join("") };
            }
            if (fn === "string") {
                return { kind: "string", value: args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "") };
            }
        }
        // Fallback: evaluate relative XPath union against node
        const branches = splitXPathUnion(e);
        const nodes = [];
        for (let b = 0; b < branches.length; b++) {
            const sub = evalXPathBranch(node.ownerDocument || node, node, branches[b], nsResolver);
            for (let k = 0; k < sub.length; k++) nodes.push(sub[k]);
        }
        return { kind: "nodeset", nodes: nodes };
    }

    function evalXPathScalar(expr, node, index1, total, nsResolver) {
        const res = evalXPathValues(expr, node, index1, total, nsResolver);
        if (res.kind === "nodeset") {
            return res.nodes.length ? (res.nodes[0].textContent || "") : "";
        }
        return res.value;
    }

    function evalXPathMath(expr, node, index1, total, nsResolver) {
        const e = expr.trim();
        let depth = 0, quote = null;
        for (let i = e.length - 1; i >= 1; i--) {
            const ch = e[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === ")") depth++;
            else if (ch === "(") depth--;
            else if (depth === 0 && (ch === "+" || ch === "-")) {
                // Avoid splitting on '-' inside identifier/tag names like `following-sibling` or `string-length`
                const prev = e[i - 1];
                const next = e[i + 1];
                if (ch === "-" && /[A-Za-z0-9_]/.test(prev) && /[A-Za-z_]/.test(next)) continue;
                const lhs = evalXPathMath(e.slice(0, i), node, index1, total, nsResolver);
                const rhs = evalXPathMath(e.slice(i + 1), node, index1, total, nsResolver);
                return ch === "+" ? (lhs + rhs) : (lhs - rhs);
            }
        }
        return Number(evalXPathScalar(e, node, index1, total, nsResolver));
    }

    function compareXPathValues(lhs, rhs, op) {
        function cmpPair(a, b) {
            if (op === "=") return String(a) === String(b);
            if (op === "!=") return String(a) !== String(b);
            const na = Number(a), nb = Number(b);
            if (op === "<") return na < nb;
            if (op === "<=") return na <= nb;
            if (op === ">") return na > nb;
            if (op === ">=") return na >= nb;
            return false;
        }
        if (lhs.kind === "nodeset" && rhs.kind === "nodeset") {
            for (let i = 0; i < lhs.nodes.length; i++) {
                const a = lhs.nodes[i].textContent || "";
                for (let j = 0; j < rhs.nodes.length; j++) {
                    if (cmpPair(a, rhs.nodes[j].textContent || "")) return true;
                }
            }
            return false;
        }
        if (lhs.kind === "nodeset") {
            for (let i = 0; i < lhs.nodes.length; i++) {
                if (cmpPair(lhs.nodes[i].textContent || "", rhs.value)) return true;
            }
            return false;
        }
        if (rhs.kind === "nodeset") {
            for (let j = 0; j < rhs.nodes.length; j++) {
                if (cmpPair(lhs.value, rhs.nodes[j].textContent || "")) return true;
            }
            return false;
        }
        return cmpPair(lhs.value, rhs.value);
    }

    function evalXPathPredicate(pred, node, index1, total, nsResolver) {
        const p = pred.trim();
        if (!p) return true;
        if (/^\d+$/.test(p)) return index1 === parseInt(p, 10);
        if (p === "last()") return index1 === total;

        const orParts = splitLogical(p, "or");
        if (orParts.length > 1) return orParts.some(part => evalXPathPredicate(part, node, index1, total, nsResolver));
        const andParts = splitLogical(p, "and");
        if (andParts.length > 1) return andParts.every(part => evalXPathPredicate(part, node, index1, total, nsResolver));

        if (p.startsWith("(") && p.endsWith(")")) {
            // Only strip outer parens if they match each other (not `(a) and (b)` which was already split, or `(a)=(b)`)
            let d = 0, q = null, wrapsAll = true;
            for (let i = 0; i < p.length - 1; i++) {
                const ch = p[i];
                if (q) { if (ch === q) q = null; continue; }
                if (ch === '"' || ch === "'") { q = ch; continue; }
                if (ch === "(") d++;
                else if (ch === ")") { d--; if (d === 0) { wrapsAll = false; break; } }
            }
            if (wrapsAll) return evalXPathPredicate(p.slice(1, -1), node, index1, total, nsResolver);
        }
        if (/^not\(([\s\S]*)\)$/.test(p)) {
            return !evalXPathPredicate(p.slice(4, -1), node, index1, total, nsResolver);
        }

        // Comparison operators (=, !=, <=, >=, <, >) outside quotes/parens/brackets
        let depthParen = 0, depthBrack = 0, quote = null;
        for (let i = 0; i < p.length; i++) {
            const ch = p[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === "(") depthParen++;
            else if (ch === ")") depthParen--;
            else if (ch === "[") depthBrack++;
            else if (ch === "]") depthBrack--;
            else if (depthParen === 0 && depthBrack === 0) {
                if ((ch === "!" || ch === "<" || ch === ">") && p[i + 1] === "=") {
                    const op = ch + "=";
                    const lhs = evalXPathValues(p.slice(0, i), node, index1, total, nsResolver);
                    const rhs = evalXPathValues(p.slice(i + 2), node, index1, total, nsResolver);
                    return compareXPathValues(lhs, rhs, op);
                }
                if (ch === "=" || ch === "<" || ch === ">") {
                    const lhs = evalXPathValues(p.slice(0, i), node, index1, total, nsResolver);
                    const rhs = evalXPathValues(p.slice(i + 1), node, index1, total, nsResolver);
                    return compareXPathValues(lhs, rhs, ch);
                }
            }
        }

        const fnMatch = /^([a-zA-Z_-]+)\(([\s\S]*)\)$/.exec(p);
        if (fnMatch) {
            const fn = fnMatch[1];
            const args = splitTopLevel(fnMatch[2], ",");
            if (fn === "contains" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.indexOf(needle) !== -1;
            }
            if (fn === "starts-with" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.startsWith(needle);
            }
            if (fn === "ends-with" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.endsWith(needle);
            }
            if (fn === "boolean") {
                return args.length ? evalXPathPredicate(args[0], node, index1, total, nsResolver) : false;
            }
            if (fn === "string-length") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return s.length > 0;
            }
            if (fn === "normalize-space") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return s.trim().length > 0;
            }
        }

        if (p.startsWith("@")) {
            return getAttrWithNs(node, p.slice(1), nsResolver) !== null;
        }

        // Nested sub-path existence test (e.g. `a[contains(@id, "Abstract")]`)
        const matches = evalXPathBranch(node.ownerDocument || node, node, p, nsResolver);
        return matches.length > 0;
    }

    function matchesNodeTest(node, test, nsResolver, isXml) {
        if (test === "node()") return true;
        if (test === "text()") return node.nodeType === 3;
        if (test === "comment()") return node.nodeType === 8;
        if (node.nodeType !== 1) return false;
        if (test === "*") return true;
        const colon = test.indexOf(":");
        if (colon >= 0) {
            const pref = test.slice(0, colon);
            const loc = test.slice(colon + 1);
            const resolvedUri = resolveNsPrefix(nsResolver, pref);
            const localOk = loc === "*" || (isXml ? node.localName === loc : node.localName === loc.toLowerCase());
            if (!localOk) return false;
            if (resolvedUri !== null) {
                return node.namespaceURI === resolvedUri;
            }
            return node.prefix === pref;
        }
        if (isXml) {
            if (node.localName !== test) return false;
            // In XPath 1.0 over XML, unprefixed name tests match elements in no namespace
            return !node.namespaceURI;
        }
        const lower = test.toLowerCase();
        return node.localName === lower || node._rawTag.toLowerCase() === lower;
    }

    function evalXPathBranch(doc, contextNode, branch, nsResolver) {
        const isXml = !!(doc && doc._isXml);
        let expr = String(branch || "").trim();
        let current;
        let steps;

        if (expr.startsWith("(")) {
            // XPath 1.0 FilterExpr: '(' Expr ')' Predicate* (('/' | '//') RelativeLocationPath)?
            let depth = 0, quote = null, closeIdx = -1;
            for (let i = 0; i < expr.length; i++) {
                const ch = expr[i];
                if (quote) { if (ch === quote) quote = null; continue; }
                if (ch === '"' || ch === "'") { quote = ch; continue; }
                if (ch === "(") depth++;
                else if (ch === ")") {
                    depth--;
                    if (depth === 0) { closeIdx = i; break; }
                }
            }
            if (closeIdx > 0) {
                const inner = expr.slice(1, closeIdx).trim();
                const innerBranches = splitXPathUnion(inner);
                current = [];
                const seenInner = new Set();
                for (let b = 0; b < innerBranches.length; b++) {
                    const matched = evalXPathBranch(doc, contextNode, innerBranches[b], nsResolver);
                    for (let m = 0; m < matched.length; m++) {
                        if (!seenInner.has(matched[m])) {
                            seenInner.add(matched[m]);
                            current.push(matched[m]);
                        }
                    }
                }
                let pos = closeIdx + 1;
                while (pos < expr.length) {
                    while (pos < expr.length && /\s/.test(expr[pos])) pos++;
                    if (expr[pos] !== "[") break;
                    let bd = 0, bq = null, endBr = -1;
                    for (let j = pos; j < expr.length; j++) {
                        const ch = expr[j];
                        if (bq) { if (ch === bq) bq = null; continue; }
                        if (ch === '"' || ch === "'") { bq = ch; continue; }
                        if (ch === "[") bd++;
                        else if (ch === "]") {
                            bd--;
                            if (bd === 0) { endBr = j; break; }
                        }
                    }
                    if (endBr < 0) break;
                    const pred = expr.slice(pos + 1, endBr);
                    const total = current.length;
                    const filtered = [];
                    for (let ci = 0; ci < total; ci++) {
                        if (evalXPathPredicate(pred, current[ci], ci + 1, total, nsResolver)) {
                            filtered.push(current[ci]);
                        }
                    }
                    current = filtered;
                    pos = endBr + 1;
                }
                const rest = expr.slice(pos).trim();
                if (!rest) {
                    return current;
                }
                if (rest.startsWith("//")) {
                    steps = parseXPathSteps("." + rest).steps;
                } else if (rest.startsWith("/")) {
                    steps = parseXPathSteps(rest.slice(1)).steps;
                } else {
                    steps = [];
                }
            }
        }

        if (current === undefined) {
            const parsed = parseXPathSteps(expr);
            current = [parsed.fromRoot ? doc : contextNode];
            steps = parsed.steps;
        }

        for (let s = 0; s < steps.length; s++) {
            const step = steps[s];
            const next = [];
            const seen = new Set();

            function addUnique(n) {
                if (!seen.has(n)) { seen.add(n); next.push(n); }
            }

            for (let c = 0; c < current.length; c++) {
                const node = current[c];
                let candidates = [];

                if (step.axis === "parent" || step.test === "..") {
                    if (node.parentNode) candidates.push(node.parentNode);
                } else if (step.axis === "self" || step.test === ".") {
                    candidates.push(node);
                } else if (step.test.startsWith("@") || step.axis === "attribute") {
                    const attrName = step.test.startsWith("@") ? step.test.slice(1) : step.test;
                    if (node.nodeType === 1) {
                        if (attrName === "*") {
                            for (const k of Object.keys(node._attrs)) {
                                if (k === "xmlns" || k.startsWith("xmlns:")) continue;
                                candidates.push(new AttrNode(k, node._attrs[k], node));
                            }
                        } else {
                            const val = getAttrWithNs(node, attrName, nsResolver);
                            if (val !== null) candidates.push(new AttrNode(attrName, val, node));
                        }
                    }
                } else if (step.axis === "descendant" || step.axis === "descendant-or-self") {
                    const stack = [];
                    if (step.axis === "descendant-or-self" && matchesNodeTest(node, step.test, nsResolver, isXml)) {
                        candidates.push(node);
                    }
                    for (let k = node.childNodes.length - 1; k >= 0; k--) stack.push(node.childNodes[k]);
                    while (stack.length) {
                        const cur = stack.pop();
                        if (matchesNodeTest(cur, step.test, nsResolver, isXml)) candidates.push(cur);
                        if (cur.childNodes && cur.childNodes.length) {
                            for (let k = cur.childNodes.length - 1; k >= 0; k--) stack.push(cur.childNodes[k]);
                        }
                    }
                } else if (step.axis === "following-sibling") {
                    let sib = node.nextSibling;
                    while (sib) {
                        if (matchesNodeTest(sib, step.test, nsResolver, isXml)) candidates.push(sib);
                        sib = sib.nextSibling;
                    }
                } else if (step.axis === "preceding-sibling") {
                    let sib = node.previousSibling;
                    while (sib) {
                        if (matchesNodeTest(sib, step.test, nsResolver, isXml)) candidates.push(sib);
                        sib = sib.previousSibling;
                    }
                } else if (step.axis === "ancestor" || step.axis === "ancestor-or-self") {
                    let anc = step.axis === "ancestor-or-self" ? node : node.parentNode;
                    while (anc) {
                        if (matchesNodeTest(anc, step.test, nsResolver, isXml)) candidates.push(anc);
                        anc = anc.parentNode;
                    }
                } else {
                    // child axis
                    for (let k = 0; k < node.childNodes.length; k++) {
                        const child = node.childNodes[k];
                        if (matchesNodeTest(child, step.test, nsResolver, isXml)) candidates.push(child);
                    }
                }

                // Filter candidates through predicates in sequence
                for (let p = 0; p < step.predicates.length; p++) {
                    const pred = step.predicates[p];
                    const total = candidates.length;
                    const filtered = [];
                    for (let ci = 0; ci < total; ci++) {
                        if (evalXPathPredicate(pred, candidates[ci], ci + 1, total, nsResolver)) {
                            filtered.push(candidates[ci]);
                        }
                    }
                    candidates = filtered;
                }

                for (let ci = 0; ci < candidates.length; ci++) addUnique(candidates[ci]);
            }
            current = next;
        }
        return current;
    }

    function evaluateXPath(doc, expr, contextNode, nsResolver, resultType) {
        const trimmed = String(expr || "").trim();
        // Direct scalar/boolean/number XPath expressions (e.g. `count(...)`, `string(...)`, `local-name(...)`)
        if (resultType === XPathResult.NUMBER_TYPE || resultType === XPathResult.STRING_TYPE || resultType === XPathResult.BOOLEAN_TYPE) {
            const ctx = contextNode || doc;
            if (resultType === XPathResult.BOOLEAN_TYPE) {
                const bv = evalXPathPredicate(trimmed, ctx, 1, 1, nsResolver);
                return { resultType, snapshotLength: 0, snapshotItem: () => null, iterateNext: () => null, singleNodeValue: null, stringValue: String(bv), numberValue: bv ? 1 : 0, booleanValue: bv };
            }
            const sv = evalXPathScalar(trimmed, ctx, 1, 1, nsResolver);
            return { resultType, snapshotLength: 0, snapshotItem: () => null, iterateNext: () => null, singleNodeValue: null, stringValue: String(sv), numberValue: Number(sv), booleanValue: Boolean(sv) };
        }
        const branches = splitXPathUnion(trimmed);
        const nodes = [];
        const seen = new Set();
        for (let i = 0; i < branches.length; i++) {
            const matched = evalXPathBranch(doc, contextNode || doc, branches[i], nsResolver);
            for (let j = 0; j < matched.length; j++) {
                if (!seen.has(matched[j])) {
                    seen.add(matched[j]);
                    nodes.push(matched[j]);
                }
            }
        }
        let iterIdx = 0;
        const firstText = nodes.length ? (nodes[0].textContent || "") : "";
        return {
            resultType: resultType || XPathResult.ANY_TYPE,
            snapshotLength: nodes.length,
            snapshotItem: function(i) { return nodes[i] || null; },
            iterateNext: function() { return iterIdx < nodes.length ? nodes[iterIdx++] : null; },
            singleNodeValue: nodes.length ? nodes[0] : null,
            stringValue: firstText,
            numberValue: Number(firstText),
            booleanValue: nodes.length > 0,
        };
    }

    // ---------------- Zotero Utilities & Sandbox Globals ----------------
    const MINOR_WORDS = new Set([
        "a","an","and","as","at","but","by","en","for","if","in","nor","of","on","or","per","the","to","v","vs","via"
    ]);
    const MONTHS = {
        jan: "01", january: "01", feb: "02", february: "02", mar: "03", march: "03",
        apr: "04", april: "04", may: "05", jun: "06", june: "06",
        jul: "07", july: "07", aug: "08", august: "08", sep: "09", sept: "09", september: "09",
        oct: "10", october: "10", nov: "11", november: "11", dec: "12", december: "12",
    };

    function pad2(n) {
        const s = String(n);
        return s.length < 2 ? "0" + s : s;
    }

    function serializeCompletedItem(item) {
        const allowedObjects = { attachments: 1, creators: 1, tags: 1, notes: 1, relations: 1, seeAlso: 1 };
        const out = {};
        for (const k of Object.keys(item)) {
            if (k.startsWith("_")) continue;
            const v = item[k];
            if (typeof v === "function" || v === undefined || v === null || v === false || v === "") continue;
            if (k === "attachments" && Array.isArray(v)) {
                out.attachments = v.filter(Boolean).map(att => {
                    if (!att || typeof att !== "object") return att;
                    const clean = {};
                    for (const ak of Object.keys(att)) {
                        if (ak === "document") {
                            clean.url = clean.url || (att.document && (att.document.documentURI || att.document.URL)) || __state.url;
                            clean.mimeType = clean.mimeType || "text/html";
                            continue;
                        }
                        if (typeof att[ak] !== "function" && att[ak] !== undefined) clean[ak] = att[ak];
                    }
                    if (typeof clean.url === "string" && clean.url && __state.url) {
                        clean.url = resolveUrl(clean.url, __state.url);
                    }
                    return clean;
                });
            } else if (k === "creators" && Array.isArray(v)) {
                out.creators = v.filter(c => c && (c.firstName || c.lastName || c.name));
            } else if (k === "tags" && Array.isArray(v)) {
                const seenTags = Object.create(null);
                const cleanTags = [];
                for (let i = 0; i < v.length; i++) {
                    const t = v[i];
                    if (!t) continue;
                    const tagStr = typeof t === "string" ? t.trim() : (typeof t === "object" && (t.tag || t.name) ? String(t.tag || t.name).trim() : "");
                    if (!tagStr || seenTags[tagStr]) continue;
                    seenTags[tagStr] = true;
                    if (typeof t === "object") {
                        const copy = Object.assign({}, t);
                        copy.tag = tagStr;
                        delete copy.name;
                        cleanTags.push(copy);
                    } else {
                        cleanTags.push({ tag: tagStr });
                    }
                }
                out.tags = cleanTags;
            } else if (k === "notes" && Array.isArray(v)) {
                out.notes = v.filter(Boolean).map(n => typeof n === "object" ? n : { note: String(n) });
            } else if (typeof v === "string") {
                const trimmed = v.trim();
                if (trimmed) out[k] = trimmed;
            } else if (typeof v === "object" && !allowedObjects[k]) {
                const s = String(v).trim();
                if (s) out[k] = s;
            } else {
                out[k] = v;
            }
        }
        if (!out.creators) out.creators = [];
        if (!out.tags) out.tags = [];
        if (!out.notes) out.notes = [];
        if (!out.attachments) out.attachments = [];
        if (!out.seeAlso) out.seeAlso = [];

        if (!out.itemType && __state.mode === "web") {
            out.itemType = "webpage";
        }

        // Schema-driven base-field mapping (e.g. publicationTitle -> bookTitle/proceedingsTitle,
        // publisher -> university/institution, type -> thesisType/reportType) using Zotero.ItemFields.
        if (Zotero.ItemTypes && Zotero.ItemFields && out.itemType) {
            const typeId = Zotero.ItemTypes.getID(out.itemType);
            if (typeId) {
                const keys = Object.keys(out);
                for (let i = 0; i < keys.length; i++) {
                    const k = keys[i];
                    if (k === "itemType" || k === "creators" || k === "tags" || k === "notes" || k === "attachments" || k === "seeAlso" || k === "relations") continue;
                    const fieldId = Zotero.ItemFields.getID(k);
                    if (!fieldId) continue;
                    const mappedId = Zotero.ItemFields.getFieldIDFromTypeAndBase(typeId, fieldId);
                    if (mappedId && Number(mappedId) !== Number(fieldId)) {
                        const mappedName = Zotero.ItemFields.getName(mappedId);
                        if (mappedName) {
                            out[mappedName] = out[k];
                            delete out[k];
                        }
                    }
                }
            }
        }

        if (__state.mode === "web") {
            if (out.libraryCatalog === undefined && out.itemType !== "webpage" && __state.translatorLabel) {
                let valid = true;
                if (Zotero.ItemTypes && Zotero.ItemFields) {
                    const typeId = Zotero.ItemTypes.getID(out.itemType);
                    const fieldId = Zotero.ItemFields.getID("libraryCatalog");
                    if (typeId && fieldId && !Zotero.ItemFields.isValidForType(fieldId, typeId)) {
                        valid = false;
                    }
                }
                if (valid) out.libraryCatalog = __state.translatorLabel;
            }
        }
        return out;
    }

    function ZoteroItem(itemType) {
        this.itemType = itemType;
        this.creators = [];
        this.tags = [];
        this.notes = [];
        this.attachments = [];
        this.seeAlso = [];
    }
    ZoteroItem.prototype.complete = function() {
        __state.items.push(serializeCompletedItem(this));
    };

    const ZU = {
        trim: function(s) { return s == null ? "" : String(s).trim(); },
        trimInternal: function(s) { return s == null ? "" : String(s).trim().replace(/\s+/g, " "); },
        superCleanString: function(s) {
            if (s == null) return "";
            return String(s).replace(/^[\s.,;:/\-()[\]{}'"]+/, "").replace(/[\s.,;:/\-()[\]{}'"]+$/, "").replace(/\s+/g, " ");
        },
        cleanString: function(s) { return ZU.trimInternal(s); },
        unescapeHTML: function(str, stripTags) {
            if (str == null) return "";
            let out = decodeEntities(String(str));
            if (stripTags) out = out.replace(/<[^>]+>/g, "");
            return out;
        },
        capitalizeTitle: function(str) {
            if (!str) return "";
            const words = String(str).split(/(\s+)/);
            let wordIdx = 0;
            const nonSpaceCount = words.filter(w => w.trim()).length;
            let afterColon = false;
            return words.map(token => {
                if (!token.trim()) return token;
                wordIdx++;
                const lower = token.toLowerCase();
                let res;
                if (wordIdx === 1 || wordIdx === nonSpaceCount || afterColon || !MINOR_WORDS.has(lower)) {
                    res = lower.charAt(0).toUpperCase() + lower.slice(1);
                } else {
                    res = lower;
                }
                afterColon = /[:?!.]$/.test(token);
                return res;
            }).join("");
        },
        cleanAuthor: function(author, type, useComma) {
            const role = type || "author";
            if (!author) return { lastName: "", creatorType: role };
            let name = ZU.trimInternal(String(author)).replace(/^by\s+/i, "");
            name = name.replace(/\s*\([^)]*\)\s*/g, " ").trim();
            if (!name) return { lastName: "", creatorType: role };

            let firstName = "";
            let lastName = "";
            if (useComma || name.includes(",")) {
                const parts = name.split(",");
                lastName = ZU.trimInternal(parts[0]);
                firstName = ZU.trimInternal(parts.slice(1).join(" "));
            } else {
                const parts = name.split(/\s+/);
                if (parts.length === 1) {
                    return { lastName: parts[0], creatorType: role, fieldMode: 1 };
                }
                // Check common surname particles like "van", "von", "de", "del", "la"
                let splitIdx = parts.length - 1;
                const particles = new Set(["van", "von", "de", "del", "della", "der", "di", "la", "le", "du", "st", "st."]);
                while (splitIdx > 1 && particles.has(parts[splitIdx - 1].toLowerCase())) {
                    splitIdx--;
                }
                firstName = parts.slice(0, splitIdx).join(" ");
                lastName = parts.slice(splitIdx).join(" ");
            }
            if (!firstName) {
                return { lastName: lastName, creatorType: role, fieldMode: 1 };
            }
            return { firstName: firstName, lastName: lastName, creatorType: role };
        },
        strToISO: function(str) {
            if (!str) return "";
            const s = ZU.trimInternal(String(str));
            // ISO YYYY-MM-DD or YYYY/MM/DD (optionally with T...)
            let m = /\b(\d{4})[-\/](\d{1,2})[-\/](\d{1,2})\b/.exec(s);
            if (m) return m[1] + "-" + pad2(m[2]) + "-" + pad2(m[3]);
            // Month DD, YYYY
            m = /\b([A-Za-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[1].toLowerCase()]) return m[3] + "-" + MONTHS[m[1].toLowerCase()] + "-" + pad2(m[2]);
            // DD Month YYYY
            m = /\b(\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]{3,9})\.?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[2].toLowerCase()]) return m[3] + "-" + MONTHS[m[2].toLowerCase()] + "-" + pad2(m[1]);
            // Month YYYY
            m = /\b([A-Za-z]{3,9})\.?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[1].toLowerCase()]) return m[2] + "-" + MONTHS[m[1].toLowerCase()];
            // YYYY-MM
            m = /\b(\d{4})[-\/](\d{1,2})\b/.exec(s);
            if (m) return m[1] + "-" + pad2(m[2]);
            // YYYY
            m = /\b(1\d{3}|20\d{2})\b/.exec(s);
            if (m) return m[1];
            return s;
        },
        cleanTags: function(tags) {
            if (!tags) return [];
            const arr = Array.isArray(tags) ? tags : String(tags).split(/[;,]/);
            const seen = new Set();
            const out = [];
            for (const t of arr) {
                const raw = typeof t === "string" ? t : (t && t.tag ? t.tag : "");
                const c = ZU.trimInternal(raw);
                if (c && !seen.has(c.toLowerCase())) {
                    seen.add(c.toLowerCase());
                    out.push(c);
                }
            }
            return out;
        },
        cleanDOI: function(doi) {
            if (!doi) return null;
            const m = /\b(10\.\d{4,9}\/[^\s&"'<>]+[^\s&"'<>.,;)])/.exec(String(doi));
            return m ? m[1] : null;
        },
        cleanISBN: function(isbn) {
            if (!isbn) return null;
            const digits = String(isbn).replace(/[^0-9Xx]/g, "");
            return (digits.length === 10 || digits.length === 13) ? digits : null;
        },
        cleanISSN: function(issn) {
            if (!issn) return null;
            const m = /\b(\d{4}-\d{3}[\dXx])\b/.exec(String(issn));
            return m ? m[1].toUpperCase() : null;
        },
        extractIdentifiers: function(str) {
            const text = String(str || "");
            const ids = [];
            const doiRe = /\b(10\.\d{4,9}\/[^\s&"'<>]+[^\s&"'<>.,;)])/g;
            let m;
            while ((m = doiRe.exec(text))) ids.push({ DOI: m[1] });
            const arxivRe = /\barXiv:(\d{4}\.\d{4,5}(?:v\d+)?|[a-z-]+\/\d{7}(?:v\d+)?)\b/gi;
            while ((m = arxivRe.exec(text))) ids.push({ arXiv: m[1] });
            const isbnRe = /\b(?:97[89][-\s]?)?\d{1,5}[-\s]?\d{1,7}[-\s]?\d{1,7}[-\s]?[\dXx]\b/g;
            while ((m = isbnRe.exec(text))) {
                const c = ZU.cleanISBN(m[0]);
                if (c) ids.push({ ISBN: c });
            }
            return ids;
        },
        xpath: function(doc, xpath, ns) {
            const owner = doc && doc.nodeType === 9 ? doc : (doc && doc.ownerDocument ? doc.ownerDocument : __state.doc);
            if (!owner) return [];
            const res = owner.evaluate(xpath, doc || owner, ns || null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
            const out = [];
            for (let i = 0; i < res.snapshotLength; i++) out.push(res.snapshotItem(i));
            return out;
        },
        xpathText: function(doc, xpath, ns, delimiter) {
            const nodes = ZU.xpath(doc, xpath, ns);
            if (!nodes.length) return null;
            const sep = delimiter === undefined ? ", " : delimiter;
            return nodes.map(n => n.textContent || "").join(sep);
        },
        getItemArray: function(doc, elem, urlRe, silentRe) {
            const root = elem || doc;
            const links = root.getElementsByTagName ? root.getElementsByTagName("a") : [];
            const items = {};
            for (let i = 0; i < links.length; i++) {
                const href = links[i].href;
                if (!href) continue;
                if (urlRe && !urlRe.test(href)) continue;
                if (silentRe && silentRe.test(href)) continue;
                const title = ZU.trimInternal(links[i].textContent);
                if (title) items[href] = title;
            }
            return items;
        },
        doGet: function(urls, done, onDone, _dontDelete, headers) {
            const list = Array.isArray(urls) ? urls : [urls];
            const hdrs = (headers && typeof headers === "object") ? headers : {};
            for (let i = 0; i < list.length; i++) {
                const target = resolveUrl(list[i], __state.url);
                const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "GET", url: target, headers: hdrs })));
                if (!raw.ok) {
                    __log("ZU.doGet blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                    continue;
                }
                if (typeof done === "function") {
                    done(raw.body || "", makeXhrLike(raw, target), raw.url || target);
                }
            }
            if (typeof onDone === "function") onDone();
        },
        doPost: function(url, body, done, headers) {
            const target = resolveUrl(url, __state.url);
            const hdrs = Object.assign({ "Content-Type": "application/x-www-form-urlencoded" }, (headers && typeof headers === "object") ? headers : {});
            const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "POST", url: target, body: String(body || ""), headers: hdrs })));
            if (!raw.ok) {
                __log("ZU.doPost blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                return;
            }
            if (typeof done === "function") {
                done(raw.body || "", makeXhrLike(raw, target), raw.url || target);
            }
        },
        processDocuments: function(urls, processor, onDone, onError) {
            const list = Array.isArray(urls) ? urls : [urls];
            for (let i = 0; i < list.length; i++) {
                const target = resolveUrl(list[i], __state.url);
                const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "GET", url: target })));
                if (!raw.ok) {
                    __log("ZU.processDocuments blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                    if (typeof onError === "function") onError(new Error(raw.error || "HTTP error"));
                    continue;
                }
                const doc = parseDocument(raw.body || "", raw.url || target, false, false);
                if (typeof processor === "function") processor(doc, raw.url || target);
            }
            if (typeof onDone === "function") onDone();
        },
        XRegExp: function(pattern, flags) {
            return new RegExp(pattern, flags || "");
        },
        parseContextObject: function(co, item) {
            if (!co) return false;
            const kev = typeof co === "string" ? co : String(co);
            const parsed = JSON.parse(global.__zn_parse_context_object(kev));
            if (!parsed || typeof parsed !== "object") return false;
            if (item && typeof item === "object") {
                for (const k of Object.keys(parsed)) {
                    if (k === "creators" && Array.isArray(parsed.creators)) {
                        if (!Array.isArray(item.creators)) item.creators = [];
                        for (const c of parsed.creators) item.creators.push(c);
                    } else if (k === "tags" || k === "attachments" || k === "notes" || k === "seeAlso") {
                        if (!Array.isArray(item[k])) item[k] = [];
                        for (const v of parsed[k]) item[k].push(v);
                    } else if (parsed[k] !== undefined && parsed[k] !== null && parsed[k] !== "") {
                        item[k] = parsed[k];
                    }
                }
            }
            return true;
        },
        resolveURL: function(url, base) {
            return resolveUrl(url, base || __state.url);
        },
        formatDate: function(dateObj, iso) {
            if (!dateObj || typeof dateObj !== "object") return "";
            const y = dateObj.year !== undefined ? String(dateObj.year) : "";
            const m = dateObj.month !== undefined ? pad2(Number(dateObj.month) + 1) : "";
            const d = dateObj.day !== undefined ? pad2(Number(dateObj.day)) : "";
            if (iso || true) {
                if (y && m && d) return y + "-" + m + "-" + d;
                if (y && m) return y + "-" + m;
                return y;
            }
            return y;
        },
        strToDate: function(str) {
            const iso = ZU.strToISO(str);
            const m = /^(\d{4})(?:-(\d{2})(?:-(\d{2}))?)?$/.exec(iso);
            if (!m) return {};
            const out = { year: parseInt(m[1], 10) };
            if (m[2]) out.month = parseInt(m[2], 10) - 1;
            if (m[3]) out.day = parseInt(m[3], 10);
            return out;
        },
        fieldIsValidForType: function(field, itemType) {
            if (field === "DOI") {
                return ["journalArticle", "conferencePaper", "preprint", "dataset", "book", "bookSection", "report"].indexOf(itemType) !== -1;
            }
            return true;
        },
    };
    ZU.httpGet = ZU.doGet;
    ZU.httpPost = ZU.doPost;

    function makeXhrLike(raw, target) {
        const hdrs = (raw && raw.headers && typeof raw.headers === "object") ? raw.headers : {};
        return {
            status: raw.status || 0,
            responseText: raw.body || "",
            response: raw.body || "",
            responseURL: raw.url || target,
            getResponseHeader: function(name) {
                if (!name) return null;
                const k = String(name).toLowerCase();
                return Object.prototype.hasOwnProperty.call(hdrs, k) ? hdrs[k] : null;
            },
            getAllResponseHeaders: function() {
                return Object.keys(hdrs).map(k => k + ": " + hdrs[k]).join("\r\n");
            },
        };
    }

    function hydrateZoteroItem(rawObj, ItemCtor) {
        const Ctor = (typeof ItemCtor === "function") ? ItemCtor : ZoteroItem;
        const item = new Ctor((rawObj && rawObj.itemType) || "webpage");
        if (rawObj && typeof rawObj === "object") {
            for (const k of Object.keys(rawObj)) {
                if (k === "complete") continue;
                item[k] = rawObj[k];
            }
            if (!Array.isArray(item.creators)) item.creators = [];
            if (!Array.isArray(item.tags)) item.tags = [];
            if (!Array.isArray(item.notes)) item.notes = [];
            if (!Array.isArray(item.attachments)) item.attachments = [];
            if (!Array.isArray(item.seeAlso)) item.seeAlso = [];
        }
        return item;
    }

    function ZoteroCollection() {
        this.type = "collection";
        this.name = "";
        this.children = [];
    }
    ZoteroCollection.prototype.complete = function() {
        // Collections collected cleanly; translators complete items independently.
    };

    // Built-in lightweight Embedded Metadata extractor (for sub-translator delegation)
    function extractEmbeddedItemJs(doc, url) {
        const metas = doc.querySelectorAll("meta");
        const map = Object.create(null);
        for (const m of metas) {
            const key = (m.getAttribute("name") || m.getAttribute("property") || "").trim().toLowerCase();
            const val = m.getAttribute("content") || m.getAttribute("contents") || "";
            if (!key || !val.trim()) continue;
            for (const part of key.split(/\s+/)) {
                if (!map[part]) map[part] = [];
                map[part].push(val.trim());
            }
        }
        const first = (keys) => {
            for (const k of keys) if (map[k] && map[k].length) return ZU.trimInternal(map[k][0]);
            return "";
        };
        let itemType = "webpage";
        if (first(["citation_journal_title"])) itemType = "journalArticle";
        else if (first(["citation_conference_title", "citation_conference"])) itemType = "conferencePaper";
        else if (first(["citation_book_title", "citation_inbook_title"])) itemType = "bookSection";
        else if (first(["citation_dissertation_institution"])) itemType = "thesis";
        else if (first(["citation_technical_report_institution"])) itemType = "report";
        else if (first(["citation_title", "citation_doi"])) itemType = "journalArticle";
        else if (first(["og:type"]).toLowerCase().includes("article")) itemType = "newspaperArticle";

        const item = new ZoteroItem(itemType);
        item.title = first(["citation_title", "dc.title", "dcterms.title", "og:title"]) || doc.title || "";
        const authors = map["citation_author"] || map["dc.creator"] || map["article:author"] || [];
        for (const a of authors) item.creators.push(ZU.cleanAuthor(a, "author"));
        const pub = first(["citation_journal_title", "dc.source", "og:site_name"]);
        if (pub) item.publicationTitle = pub;
        const date = first(["citation_publication_date", "citation_date", "dc.date", "article:published_time", "citation_year"]);
        if (date) item.date = ZU.strToISO(date);
        const doi = first(["citation_doi"]);
        if (doi) item.DOI = doi;
        const vol = first(["citation_volume"]);
        if (vol) item.volume = vol;
        const issue = first(["citation_issue"]);
        if (issue) item.issue = issue;
        const fp = first(["citation_firstpage"]);
        const lp = first(["citation_lastpage"]);
        if (fp) item.pages = lp ? (fp + "-" + lp) : fp;
        const issn = (map["citation_issn"] || []).join(", ");
        if (issn) item.ISSN = issn;
        const abs = first(["citation_abstract", "dc.description", "og:description", "description"]);
        if (abs) item.abstractNote = abs;
        item.url = first(["citation_public_url", "og:url"]) || url || doc.URL;
        const pdf = first(["citation_pdf_url"]);
        if (pdf) item.attachments.push({ title: "Full Text PDF", url: resolveUrl(pdf, item.url), mimeType: "application/pdf" });
        return item;
    }

    // Minimal RDF sub-translator stub (so real Embedded Metadata.js works cleanly!)
    function makeRdfSubTranslator(handlers, ItemCtor) {
        const Ctor = (typeof ItemCtor === "function") ? ItemCtor : ZoteroItem;
        const statements = [];
        return {
            itemType: null,
            defaultUnknownType: "webpage",
            Zotero: {
                RDF: {
                    addStatement: function(subj, pred, obj) {
                        statements.push([subj, pred, obj]);
                    },
                    getTargets: function(subj, pred) {
                        return statements.filter(s => s[0] === subj && s[1] === pred).map(s => s[2]);
                    },
                    getSources: function(pred, obj) {
                        return statements.filter(s => s[1] === pred && s[2] === obj).map(s => s[0]);
                    },
                    getArcsOut: function(subj) {
                        return statements.filter(s => s[0] === subj).map(s => s[1]);
                    },
                }
            },
            getNodes: function() {
                return statements.length ? [statements[0][0]] : [];
            },
            detectType: function() {
                for (const [, pred, val] of statements) {
                    const p = String(pred).toLowerCase();
                    const v = String(val).toLowerCase();
                    if (p.endsWith("type") && v.includes("article")) return "journalArticle";
                    if (p.endsWith("type") && v.includes("book")) return "book";
                }
                return this.defaultUnknownType || "webpage";
            },
            doImport: function() {
                const item = new Ctor(this.itemType || this.defaultUnknownType || "webpage");
                for (const [, pred, val] of statements) {
                    const p = String(pred).toLowerCase();
                    if (p.endsWith("/title") || p.endsWith("#title")) { if (!item.title) item.title = ZU.trimInternal(val); }
                    else if (p.endsWith("/creator") || p.endsWith("#creator")) item.creators.push(ZU.cleanAuthor(val, "author"));
                    else if (p.endsWith("/description") || p.endsWith("#description")) { if (!item.abstractNote) item.abstractNote = ZU.trimInternal(val); }
                    else if (p.endsWith("/date") || p.endsWith("#issued") || p.endsWith("/published_time")) { if (!item.date) item.date = ZU.strToISO(val); }
                    else if (p.endsWith("/publisher")) { if (!item.publisher) item.publisher = ZU.trimInternal(val); }
                    else if (p.endsWith("/language")) { if (!item.language) item.language = ZU.trimInternal(val); }
                    else if (p.endsWith("/url")) { if (!item.url) item.url = ZU.trimInternal(val); }
                    else if (p.endsWith("/site_name")) { if (!item.websiteTitle) item.websiteTitle = ZU.trimInternal(val); }
                }
                if (handlers.itemDone) handlers.itemDone(null, item);
                if (handlers.done) handlers.done(null, true);
            }
        };
    }

    const ZoteroHTTP = {
        request: function(method, url, options) {
            const opts = (options && typeof options === "object") ? options : {};
            const target = resolveUrl(url, __state.url);
            const raw = JSON.parse(global.__zn_http_request(JSON.stringify({
                method: String(method || "GET").toUpperCase(),
                url: target,
                body: opts.body !== undefined ? String(opts.body) : undefined,
                headers: (opts.headers && typeof opts.headers === "object") ? opts.headers : {},
            })));
            const xhr = makeXhrLike(raw, target);
            if (!raw.ok) {
                const err = new Error(raw.error || ("HTTP " + raw.status));
                err.status = raw.status || 0;
                err.xmlhttp = xhr;
                return Promise.reject(err);
            }
            return Promise.resolve(xhr);
        },
        doGet: function(url, onDone, _charset) {
            return ZoteroHTTP.request("GET", url).then(function(xhr) {
                if (typeof onDone === "function") onDone(xhr);
                return xhr;
            });
        },
        doPost: function(url, body, onDone, headers) {
            const hdrs = Object.assign({ "Content-Type": "application/x-www-form-urlencoded" }, headers || {});
            return ZoteroHTTP.request("POST", url, { body: body, headers: hdrs }).then(function(xhr) {
                if (typeof onDone === "function") onDone(xhr);
                return xhr;
            });
        },
        processDocuments: function(urls, processor, onDone, onError) {
            ZU.processDocuments(urls, processor, onDone, onError);
        },
    };

    const ZoteroDate = {
        strToDate: ZU.strToDate,
        strToISO: ZU.strToISO,
        formatDate: ZU.formatDate,
        dateToSQL: function(dateObj) {
            const iso = ZU.formatDate(dateObj, true);
            if (!iso) return "0000-00-00";
            const parts = iso.split("-");
            return (parts[0] || "0000") + "-" + (parts[1] || "00") + "-" + (parts[2] || "00");
        },
    };

    let __baseRdfAjaw = null;
    function __ensureRdfEngine() {
        if (!Zotero.__rdfVendorLoaded && typeof global.__zn_ensure_rdf === "function") {
            global.__zn_ensure_rdf();
            if (Zotero.RDF && Zotero.RDF.AJAW) {
                __baseRdfAjaw = Zotero.RDF.AJAW;
            }
            if (__baseGlobals && Object.prototype.hasOwnProperty.call(global, "$rdf")) {
                __baseGlobals.add("$rdf");
            }
        } else if (Zotero.RDF && Zotero.RDF.AJAW && !__baseRdfAjaw) {
            __baseRdfAjaw = Zotero.RDF.AJAW;
        }
    }

    // Clean-room in-memory RDF triple-store implementing the Zotero.RDF API so RDF-based
    // translators (including Embedded Metadata -> RDF.js) work natively without vendored AGPL RDF code.
    function createCleanRoomRdfStore() {
        const RDF_NS = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        const statements = [];
        const seen = new Set();
        const namespaces = Object.create(null);
        const containerCounts = Object.create(null);
        let blankSeq = 0;

        function RdfSym(uri) {
            this.termType = "symbol";
            this.uri = String(uri);
        }
        RdfSym.prototype.toNT = function() { return "<" + this.uri + ">"; };
        RdfSym.prototype.toString = function() { return this.uri; };

        function RdfBlank(id) {
            this.termType = "bnode";
            this.id = id;
        }
        RdfBlank.prototype.toNT = function() { return "_:b" + this.id; };
        RdfBlank.prototype.toString = function() { return "_:b" + this.id; };

        function toRes(v) {
            if (v && typeof v === "object" && (v.termType === "symbol" || v.termType === "bnode")) {
                return v;
            }
            return new RdfSym(String(v));
        }

        function resKey(v) {
            if (v && typeof v === "object") {
                if (v.termType === "bnode") return "_:b" + v.id;
                if (typeof v.uri === "string") return "<" + v.uri + ">";
                if (typeof v.toNT === "function") return v.toNT();
            }
            return "<" + String(v) + ">";
        }

        function cleanLit(v) {
            return String(v).replace(/[\x00-\x08\x0B\x0C\x0E-\x1F]/g, "");
        }

        const store = {
            addNamespace: function(prefix, uri) {
                namespaces[String(prefix)] = String(uri);
            },
            newResource: function() {
                blankSeq += 1;
                return new RdfBlank(blankSeq);
            },
            addStatement: function(about, relation, value, literal) {
                if (about === null || about === undefined) {
                    throw new Error("about must be defined in Zotero.RDF.addStatement");
                }
                if (relation === null || relation === undefined) {
                    throw new Error("relation must be defined in Zotero.RDF.addStatement");
                }
                if (value === null || value === undefined) {
                    throw new Error("value must be defined in Zotero.RDF.addStatement");
                }
                const s = toRes(about);
                const p = toRes(relation);
                const isLit = Boolean(literal);
                const o = isLit ? cleanLit(value) : toRes(value);
                const key = resKey(s) + "\0" + p.uri + "\0" + (isLit ? ("L:" + o) : ("R:" + resKey(o)));
                if (seen.has(key)) return;
                seen.add(key);
                statements.push({ s: s, p: p, o: o, lit: isLit });
            },
            newContainer: function(type, about) {
                const map = { bag: "Bag", seq: "Seq", alt: "Alt" };
                const kind = map[String(type).toLowerCase()];
                if (!kind) throw new Error("Invalid container type in Zotero.RDF.newContainer");
                const res = toRes(about);
                store.addStatement(res, RDF_NS + "type", RDF_NS + kind, false);
                containerCounts[resKey(res)] = 1;
                return res;
            },
            addContainerElement: function(about, element, literal) {
                const res = toRes(about);
                const k = resKey(res);
                if (!containerCounts[k]) containerCounts[k] = 1;
                const idx = containerCounts[k]++;
                store.addStatement(res, RDF_NS + "_" + idx, element, Boolean(literal));
            },
            getContainerElements: function(about) {
                const liPrefix = RDF_NS + "_";
                const sk = resKey(toRes(about));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (resKey(st.s) !== sk) continue;
                    const uri = st.p.uri || "";
                    if (uri.startsWith(liPrefix)) {
                        const tail = uri.slice(liPrefix.length);
                        const num = parseInt(tail, 10);
                        if (String(num) === tail && num >= 1) {
                            out[num - 1] = st.o;
                        }
                    }
                }
                return out;
            },
            getAllResources: function() {
                const out = [];
                const seenSubj = new Set();
                for (let i = 0; i < statements.length; i++) {
                    const k = resKey(statements[i].s);
                    if (!seenSubj.has(k)) {
                        seenSubj.add(k);
                        out.push(statements[i].s);
                    }
                }
                return out;
            },
            getResourceURI: function(resource) {
                if (typeof resource === "string") return resource;
                if (resource && typeof resource.uri === "string") return resource.uri;
                const vals = store.getStatementsMatching(resource, RDF_NS + "value");
                if (vals && vals.length) return vals[0][2];
                if (resource && typeof resource.toNT === "function") return resource.toNT();
                throw new Error("Zotero.RDF: getResourceURI called on invalid resource");
            },
            getArcsIn: function(resource) {
                const ok = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (!st.lit && resKey(st.o) === ok) out.push(st.p.uri);
                }
                return out.length ? out : false;
            },
            getArcsOut: function(resource) {
                const sk = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    if (resKey(statements[i].s) === sk) out.push(statements[i].p.uri);
                }
                return out.length ? out : false;
            },
            getSources: function(resource, property) {
                const pk = toRes(property).uri;
                const ok = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (st.p.uri === pk && !st.lit && resKey(st.o) === ok) {
                        out.push(st.s);
                    }
                }
                return out.length ? out : false;
            },
            getTargets: function(resource, property) {
                const sk = resKey(toRes(resource));
                const pk = toRes(property).uri;
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (resKey(st.s) === sk && st.p.uri === pk) {
                        out.push(st.o);
                    }
                }
                return out.length ? out : false;
            },
            getStatementsMatching: function(subj, pred, obj, objLiteral, justOne) {
                const sk = (subj !== null && subj !== undefined) ? resKey(toRes(subj)) : null;
                const pk = (pred !== null && pred !== undefined) ? toRes(pred).uri : null;
                const hasObj = (obj !== null && obj !== undefined);
                const objLitStr = hasObj && objLiteral ? cleanLit(obj) : null;
                const objKey = hasObj && !objLiteral ? resKey(toRes(obj)) : null;
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (sk !== null && resKey(st.s) !== sk) continue;
                    if (pk !== null && st.p.uri !== pk) continue;
                    if (hasObj) {
                        if (objLiteral) {
                            if (!st.lit || st.o !== objLitStr) continue;
                        } else if (st.lit || resKey(st.o) !== objKey) {
                            continue;
                        }
                    }
                    out.push([st.s, st.p, st.o]);
                    if (justOne) break;
                }
                return out.length ? out : false;
            },
            serialize: function(dataMode) {
                if (dataMode === "rdf/n3") {
                    return statements.map(st => {
                        const o = st.lit ? JSON.stringify(st.o) : st.o.toNT();
                        return st.s.toNT() + " " + st.p.toNT() + " " + o + " .";
                    }).join("\n");
                }
                const esc = s => String(s)
                    .replace(/&/g, "&amp;")
                    .replace(/</g, "&lt;")
                    .replace(/>/g, "&gt;")
                    .replace(/"/g, "&quot;");
                let xml = '<rdf:RDF xmlns:rdf="' + RDF_NS + '">\n';
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    const aboutAttr = st.s.termType === "bnode"
                        ? ' rdf:nodeID="b' + st.s.id + '"'
                        : ' rdf:about="' + esc(st.s.uri) + '"';
                    xml += '  <rdf:Description' + aboutAttr + '>';
                    if (st.lit) {
                        xml += '<rdf:value>' + esc(st.o) + '</rdf:value>';
                    }
                    xml += '</rdf:Description>\n';
                }
                xml += '</rdf:RDF>\n';
                return xml;
            },
        };
        return store;
    }

    function __initRdfStore(parseInput) {
        __ensureRdfEngine();
        const $rdf = __baseRdfAjaw || (Zotero.RDF && Zotero.RDF.AJAW);
        if (!$rdf || !Zotero.Translate || !Zotero.Translate.IO || !Zotero.Translate.IO._RDFSandbox) {
            Zotero.RDF = createCleanRoomRdfStore();
            return;
        }
        const ds = new $rdf.IndexedFormula();
        const sandbox = new Zotero.Translate.IO._RDFSandbox(ds);
        sandbox.AJAW = $rdf;
        Zotero.RDF = sandbox;
        if (parseInput && __state.ioBuffer && __state.ioBuffer.length > 0) {
            if (__state.dataMode === "rdf/n3") {
                const n3 = new $rdf.N3Parser(ds, ds, "", "", null, null, "", null);
                n3.loadBuf(__state.ioBuffer);
            } else {
                const xml = Zotero.getXML();
                const parser = new $rdf.RDFParser(ds);
                parser.parse(xml, "");
            }
        }
    }

    const Zotero = {
        Item: ZoteroItem,
        Collection: ZoteroCollection,
        Utilities: ZU,
        HTTP: ZoteroHTTP,
        Date: ZoteroDate,
        debug: function(msg) { __log(msg); },
        logError: function(err) { __log(err && err.message ? err.message : String(err)); },
        done: function(val) {
            __state.doneCalled = true;
            if (val !== undefined && val !== null && val !== false && __state.detectedType === null) {
                __state.detectedType = String(val);
            }
        },
        monitorDOMChanges: function() {},
        setCharacterSet: function(_cs) {},
        setProgress: function(_p) {},
        // Import I/O (`detectImport` / `doImport`)
        getXML: function() {
            const raw = String(__state.ioBuffer || "");
            const trimmed = raw.trim();
            if (!trimmed || trimmed[0] !== "<") {
                throw new Error("Invalid XML input");
            }
            const xmlDoc = parseDocument(raw, "", true, false);
            if (!xmlDoc.documentElement) {
                throw new Error("XML document has no root element");
            }
            return xmlDoc;
        },
        read: function(amount) {
            if ((__state.dataMode === "rdf" || __state.dataMode === "rdf/xml" || __state.dataMode === "rdf/n3") && __state.ioBuffer === "" && Zotero.RDF && typeof Zotero.RDF.serialize === "function") {
                __state.ioBuffer = Zotero.RDF.serialize(__state.dataMode);
            }
            const buf = __state.ioBuffer;
            if (__state.ioPos >= buf.length) return false;
            if (amount === undefined || amount === null) {
                // Line-oriented read when no byte/char count is given (matching Zotero's `Zotero.read()`).
                let nl = buf.indexOf("\n", __state.ioPos);
                if (nl === -1) {
                    const rest = buf.slice(__state.ioPos);
                    __state.ioPos = buf.length;
                    return rest.replace(/\r$/, "");
                }
                const line = buf.slice(__state.ioPos, nl).replace(/\r$/, "");
                __state.ioPos = nl + 1;
                return line;
            }
            const n = Math.max(1, Number(amount) || 4096);
            const chunk = buf.slice(__state.ioPos, __state.ioPos + n);
            __state.ioPos += chunk.length;
            return chunk;
        },
        // Export I/O (`doExport`)
        nextItem: function() {
            if (!__state.exportItems || __state.exportItems.length === 0) return false;
            let next = __state.exportItems.shift();
            if (next && typeof next === "object") {
                if (!next.uri && next.key) {
                    next.uri = next.key;
                    delete next.key;
                }
                if (__state.legacyExport) {
                    if (next.dateAdded && Zotero.Date && Zotero.Date.isoToSQL) next.dateAdded = Zotero.Date.isoToSQL(next.dateAdded);
                    if (next.dateModified && Zotero.Date && Zotero.Date.isoToSQL) next.dateModified = Zotero.Date.isoToSQL(next.dateModified);
                    if (next.accessDate && Zotero.Date && Zotero.Date.isoToSQL) next.accessDate = Zotero.Date.isoToSQL(next.accessDate);
                    if (Zotero.Utilities && Zotero.Utilities.Item && Zotero.Utilities.Item.itemToLegacyExportFormat) {
                        next = Zotero.Utilities.Item.itemToLegacyExportFormat(next);
                    }
                }
                if (!Array.isArray(next.creators)) next.creators = [];
                if (!Array.isArray(next.tags)) next.tags = [];
                if (!Array.isArray(next.notes)) next.notes = [];
                if (!Array.isArray(next.attachments)) next.attachments = [];
                if (!Array.isArray(next.seeAlso)) next.seeAlso = [];
                for (let i = 0; i < next.creators.length; i++) {
                    const c = next.creators[i];
                    if (c && c.name) {
                        c.lastName = c.name;
                        c.firstName = "";
                        delete c.name;
                        c.fieldMode = 1;
                    }
                }
                next.itemID = ++__state.nextItemId;
            }
            return next;
        },
        nextCollection: function() {
            if (!__state.exportCollections || __state.exportCollections.length === 0) return false;
            return __state.exportCollections.shift();
        },
        write: function(str) {
            if (str !== undefined && str !== null) {
                __state.exportOutput += String(str);
            }
        },
        getOption: function(opt) {
            if (__state.displayOptions && Object.prototype.hasOwnProperty.call(__state.displayOptions, opt)) {
                return __state.displayOptions[opt];
            }
            return undefined;
        },
        getHiddenOption: function(opt) {
            return Zotero.getOption(opt);
        },
        // Two-phase multi-item selection (`{choices}` on phase 1, filtered subset on phase 2)
        selectItems: function(items, callback) {
            const rawItems = items || {};
            const isArr = Array.isArray(rawItems);
            const entries = isArr
                ? rawItems.map((it, idx) => [String(idx), (it && typeof it === "object") ? (it.title || String(idx)) : String(it)])
                : Object.keys(rawItems).map(k => [String(k), String(rawItems[k])]);

            // Phase 1: multiple items and caller hasn't selected keys yet -> record choices and pause.
            if (__state.selectedKeys === null && entries.length > 1) {
                __state.choices = entries.map(([key, title]) => ({ key: key, title: title }));
                const empty = isArr ? [] : {};
                if (typeof callback === "function") {
                    callback(empty);
                    return;
                }
                return Promise.resolve(empty);
            }

            // Phase 2 (or single-item choice): filter to requested keys.
            let chosen;
            if (__state.selectedKeys !== null) {
                const allow = new Set(__state.selectedKeys.map(String));
                if (isArr) {
                    chosen = rawItems.filter((_, idx) => allow.has(String(idx)));
                } else {
                    chosen = {};
                    for (const k of Object.keys(rawItems)) {
                        if (allow.has(String(k))) chosen[k] = rawItems[k];
                    }
                }
            } else {
                chosen = rawItems;
            }
            if (typeof callback === "function") {
                callback(chosen);
                return;
            }
            return Promise.resolve(chosen);
        },
        loadTranslator: function(type) {
            const parentItemCtor = (this && typeof this.Item === "function") ? this.Item : ZoteroItem;
            const kind = String(type || "import").toLowerCase();
            let targetIds = [];
            let docRef = __state.doc;
            let stringRef = "";
            let searchRef = null;
            const handlers = {};
            const loader = {
                type: kind,
                setTranslator: function(id) {
                    const list = Array.isArray(id) ? id : [id];
                    targetIds = [];
                    for (let i = 0; i < list.length; i++) {
                        const entry = list[i];
                        if (entry && typeof entry === "object" && entry.translatorID) {
                            targetIds.push(String(entry.translatorID));
                        } else if (entry) {
                            targetIds.push(String(entry));
                        }
                    }
                },
                setDocument: function(d) { docRef = d; },
                setString: function(s) { stringRef = String(s == null ? "" : s); },
                setSearch: function(s) { searchRef = s; },
                setHandler: function(ev, fn) { handlers[ev] = fn; },
                getTranslators: function() {
                    const list = targetIds.map(id => ({ translatorID: id }));
                    if (typeof handlers.translators === "function") {
                        handlers.translators(loader, list);
                    }
                    return Promise.resolve(list);
                },
                getTranslatorObject: function(cb) {
                    const targetId = targetIds[0] || "";
                    let srcMeta = null;
                    try {
                        if (typeof global.__zn_read_translator_source === "function" && targetId) {
                            const parsed = JSON.parse(global.__zn_read_translator_source(targetId));
                            if (parsed && parsed.ok && parsed.code) srcMeta = parsed;
                        }
                    } catch (_) {}

                    if (srcMeta) {
                        let subPos = 0;
                        const childZ = Object.create(Zotero);
                        function ChildItem(itemType) {
                            this.itemType = itemType;
                            this.creators = [];
                            this.tags = [];
                            this.notes = [];
                            this.attachments = [];
                            this.seeAlso = [];
                        }
                        ChildItem.prototype.complete = function() {
                            const parentItem = hydrateZoteroItem(serializeCompletedItem(this), parentItemCtor);
                            if (typeof handlers.itemDone === "function") {
                                handlers.itemDone(loader, parentItem);
                            } else {
                                parentItem.complete();
                            }
                        };
                        childZ.Item = ChildItem;
                        childZ.read = function(amount) {
                            const buf = stringRef;
                            if (subPos >= buf.length) return false;
                            if (amount === undefined || amount === null) {
                                const nl = buf.indexOf("\n", subPos);
                                if (nl === -1) {
                                    const rest = buf.slice(subPos);
                                    subPos = buf.length;
                                    return rest.replace(/\r$/, "");
                                }
                                const line = buf.slice(subPos, nl).replace(/\r$/, "");
                                subPos = nl + 1;
                                return line;
                            }
                            const n = Math.max(1, Number(amount) || 4096);
                            const chunk = buf.slice(subPos, subPos + n);
                            subPos += chunk.length;
                            return chunk;
                        };
                        childZ.getXML = function() {
                            const raw = String(stringRef || "");
                            const trimmed = raw.trim();
                            if (!trimmed || trimmed[0] !== "<") throw new Error("Invalid XML input");
                            const xmlDoc = parseDocument(raw, "", true, false);
                            if (!xmlDoc.documentElement) throw new Error("XML document has no root element");
                            return xmlDoc;
                        };
                        if (srcMeta.dataMode === "rdf" || srcMeta.dataMode === "rdf/xml" || srcMeta.dataMode === "rdf/n3" || targetId === "5e3ad958-ac79-463d-812b-a86a9235c28f") {
                            __ensureRdfEngine();
                            const $rdf = __baseRdfAjaw || (Zotero.RDF && Zotero.RDF.AJAW);
                            if ($rdf && Zotero.Translate && Zotero.Translate.IO && Zotero.Translate.IO._RDFSandbox) {
                                const ds = new $rdf.IndexedFormula();
                                const rdfBox = new Zotero.Translate.IO._RDFSandbox(ds);
                                rdfBox.AJAW = $rdf;
                                childZ.RDF = rdfBox;
                                if (stringRef && stringRef.length > 0) {
                                    try {
                                        if (srcMeta.dataMode === "rdf/n3") {
                                            new $rdf.N3Parser(ds, ds, "", "", null, null, "", null).loadBuf(stringRef);
                                        } else {
                                            new $rdf.RDFParser(ds).parse(childZ.getXML(), "");
                                        }
                                    } catch (_) {}
                                }
                            } else {
                                childZ.RDF = createCleanRoomRdfStore();
                            }
                        }

                        // Collect top-level function and var/let/const identifiers to expose as live properties
                        const declNames = [];
                        const seenDecl = Object.create(null);
                        const declRe = /^(?:async\s+)?function\s+([A-Za-z_$][\w$]*)|^(?:var|let|const)\s+([A-Za-z_$][\w$]*)/gm;
                        let dm;
                        while ((dm = declRe.exec(srcMeta.code)) !== null) {
                            const nm = dm[1] || dm[2];
                            if (nm && !seenDecl[nm] && nm !== "testCases" && nm !== "Zotero" && nm !== "Z" && nm !== "ZU") {
                                seenDecl[nm] = true;
                                declNames.push(nm);
                            }
                        }
                        let exportTail = "\nvar __out = { Zotero: Zotero, Z: Z, ZU: ZU };\n";
                        for (let i = 0; i < declNames.length; i++) {
                            const nm = declNames[i];
                            exportTail += "try { Object.defineProperty(__out, " + JSON.stringify(nm) + ", { enumerable: true, configurable: true, get: function(){ return " + nm + "; }, set: function(v){ try { " + nm + " = v; } catch(_){} } }); } catch(_){}\n";
                        }
                        exportTail += "if (typeof exports === 'object' && exports) {\n"
                            + "  for (var __ek in exports) { if (!(__ek in __out)) { (function(k){ Object.defineProperty(__out, k, { enumerable: true, configurable: true, get: function(){ return exports[k]; }, set: function(v){ exports[k] = v; } }); })(__ek); } }\n"
                            + "  return new Proxy(__out, { get: function(t, p) { return (p in t) ? t[p] : exports[p]; }, set: function(t, p, v) { if (p in t) { t[p] = v; } exports[p] = v; return true; } });\n"
                            + "}\n";
                        exportTail += "return __out;\n";

                        try {
                            const factory = new Function(
                                "Zotero", "Z", "ZU", "ZT", "ZW", "attr", "text", "requestText", "requestJSON", "requestDocument",
                                srcMeta.code + exportTail
                            );
                            const childObj = factory(childZ, childZ, Zotero.Utilities, ZT, ZW, attr, text, requestText, requestJSON, requestDocument);
                            if (typeof cb === "function") cb(childObj);
                            return Promise.resolve(childObj);
                        } catch (err) {
                            __log("getTranslatorObject(" + targetId + ") eval failed: " + (err && err.message ? err.message : String(err)));
                        }
                    }

                    if (targetId === "5e3ad958-ac79-463d-812b-a86a9235c28f") {
                        const rdf = makeRdfSubTranslator(handlers, parentItemCtor);
                        if (typeof cb === "function") cb(rdf);
                        return Promise.resolve(rdf);
                    }
                    const proxy = {
                        doWeb: function(d, u) {
                            if (d) docRef = d;
                            return loader.translate(u);
                        },
                        doImport: function() { return loader.translate(); },
                        doSearch: function(s) {
                            if (s) searchRef = s;
                            return loader.translate();
                        },
                        getNodes: function() { return []; },
                    };
                    if (typeof cb === "function") cb(proxy);
                    return Promise.resolve(proxy);
                },
                translate: function(overrideUrl) {
                    const subDoc = docRef || __state.doc;
                    const subUrl = overrideUrl || (subDoc && subDoc.URL) || __state.url || "";
                    const subHtml = (kind === "web")
                        ? (subDoc === __state.doc ? __state.html : (subDoc ? serializeNode(subDoc) : ""))
                        : "";
                    const candidates = targetIds.length ? targetIds : [""];
                    let lastRes = null;
                    let hydrated = [];
                    for (let ci = 0; ci < candidates.length; ci++) {
                        const tid = candidates[ci];
                        const reqPayload = {
                            kind: kind,
                            translator_id: tid,
                            text: stringRef,
                            url: subUrl,
                            html: subHtml,
                            search: searchRef,
                        };
                        let res;
                        try {
                            res = JSON.parse(global.__zn_sub_translate(JSON.stringify(reqPayload)));
                        } catch (err) {
                            res = { ok: false, items: [], error: String(err) };
                        }
                        lastRes = res;
                        if (res && Array.isArray(res.items) && res.items.length > 0) {
                            hydrated = res.items.map(raw => hydrateZoteroItem(raw, parentItemCtor));
                            break;
                        }
                        if (kind === "web" && tid === "951c027d-74ac-47d4-a107-9c3069ab7b48" && subDoc) {
                            hydrated = [hydrateZoteroItem(serializeCompletedItem(extractEmbeddedItemJs(subDoc, subUrl)), parentItemCtor)];
                            break;
                        }
                    }

                    if (hydrated.length > 0) {
                        for (const item of hydrated) {
                            if (typeof handlers.itemDone === "function") {
                                handlers.itemDone(loader, item);
                            } else {
                                item.complete();
                            }
                        }
                        if (typeof handlers.done === "function") handlers.done(loader, true);
                        return Promise.resolve(hydrated);
                    }
                    if (lastRes && lastRes.error) __log("loadTranslator(" + kind + ":" + candidates.join(",") + "): " + lastRes.error);
                    if (typeof handlers.done === "function") handlers.done(loader, false);
                    return Promise.resolve([]);
                }
            };
            return loader;
        },
        getHiddenBrowser: function() { return null; },
        getHiddenPref: function(_pref) { return undefined; },
    };

    function attr(doc, selector, attrName, index) {
        if (!doc || !selector) return "";
        const nodes = doc.querySelectorAll ? doc.querySelectorAll(selector) : [];
        const el = nodes[index || 0];
        if (!el) return "";
        if (attrName === "href") return el.href || "";
        if (attrName === "src") return el.src || "";
        const v = el.getAttribute ? el.getAttribute(attrName) : null;
        return v === null || v === undefined ? "" : v;
    }

    function text(doc, selector, index) {
        if (!doc || !selector) return "";
        const nodes = doc.querySelectorAll ? doc.querySelectorAll(selector) : [];
        const el = nodes[index || 0];
        if (!el) return "";
        return Zotero.Utilities.trimInternal(el.textContent || "");
    }

    function requestRaw(url, options) {
        const opts = (options && typeof options === "object") ? options : {};
        const target = resolveUrl(url, __state.url);
        const method = String(opts.method || "GET").toUpperCase();
        const hdrs = (opts.headers && typeof opts.headers === "object") ? opts.headers : {};
        const raw = JSON.parse(global.__zn_http_request(JSON.stringify({
            method: method,
            url: target,
            body: opts.body !== undefined ? String(opts.body) : undefined,
            headers: hdrs,
        })));
        if (!raw.ok) {
            const err = new Error(raw.error || ("HTTP " + raw.status));
            err.status = raw.status || 0;
            return Promise.reject(err);
        }
        return Promise.resolve({
            status: raw.status || 200,
            responseURL: raw.url || target,
            headers: raw.headers || {},
            body: raw.body || "",
        });
    }

    function requestText(url, options) {
        return requestRaw(url, options).then(r => r.body);
    }

    function requestJSON(url, options) {
        return requestText(url, options).then(t => JSON.parse(t));
    }

    function requestDocument(url, options) {
        const target = resolveUrl(url, __state.url);
        return requestRaw(target, options).then(r => parseDocument(r.body, r.responseURL || target, false, false));
    }

    const ZT = {
        attr: attr,
        text: text,
        getDocument: requestDocument,
        request: requestRaw,
        requestText: requestText,
        requestJSON: requestJSON,
        requestDocument: requestDocument,
    };
    const ZW = {
        attr: attr,
        text: text,
        cleanAuthor: ZU.cleanAuthor,
        strToISO: ZU.strToISO,
        trimInternal: ZU.trimInternal,
    };
    ZU.HTTP = ZoteroHTTP;
    ZU.request = requestRaw;
    ZU.requestText = requestText;
    ZU.requestJSON = requestJSON;
    ZU.requestDocument = requestDocument;
    ZU.Translate = ZT;
    ZU.Web = ZW;

    global.Zotero = Zotero;
    global.Z = Zotero;
    global.ZU = ZU;
    global.ZT = ZT;
    global.ZW = ZW;
    global.attr = attr;
    global.text = text;
    global.requestText = requestText;
    global.requestJSON = requestJSON;
    global.requestDocument = requestDocument;
    global.document = blankHtmlDocument();

    let __baseGlobals = null;
    let __runEntry = null;

    global.__znSnapshotGlobals = function() {
        __baseGlobals = new Set(Object.getOwnPropertyNames(global));
        if (Zotero.RDF && Zotero.RDF.AJAW && !__baseRdfAjaw) {
            __baseRdfAjaw = Zotero.RDF.AJAW;
        }
    };

    // Bytecode of a translator (see `scoped_translator_script`) hands its entry points here.
    global.__znSetRunEntry = function(entry) {
        __runEntry = entry;
    };

    global.__znLoadTranslatorCode = function(code) {
        __runEntry = null;
        // Zero formal parameters so top-level `let`/`const` (e.g. `let text = ...`)
        // never collide with parameter names while staying 100% isolated from globalThis.
        const wrapper = new Function(
            String(code || "") + "\n" +
            "return {\n" +
            "  detectWeb: typeof detectWeb === 'function' ? detectWeb : null,\n" +
            "  doWeb: typeof doWeb === 'function' ? doWeb : null,\n" +
            "  detectImport: typeof detectImport === 'function' ? detectImport : null,\n" +
            "  doImport: typeof doImport === 'function' ? doImport : null,\n" +
            "  doExport: typeof doExport === 'function' ? doExport : null,\n" +
            "  detectSearch: typeof detectSearch === 'function' ? detectSearch : null,\n" +
            "  doSearch: typeof doSearch === 'function' ? doSearch : null\n" +
            "};\n"
        );
        __runEntry = wrapper();
    };

    global.__znCleanupAfterRun = function() {
        __runEntry = null;
        __state.doc = null;
        __state.html = "";
        __state.url = "";
        __state.ioBuffer = "";
        __state.ioPos = 0;
        __state.exportItems = [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        __state.items = [];
        __state.choices = [];
        __state.selectedKeys = null;
        __state.displayOptions = {};
        __state.searchItem = null;
        __state.logs = [];
        __state.error = null;
        __state.rdfInitError = null;
        __state.detectedType = null;
        __state.doneCalled = false;
        global.document = null;
        if (__baseRdfAjaw) {
            Zotero.RDF = { AJAW: __baseRdfAjaw };
        } else {
            delete Zotero.RDF;
        }
        if (__baseGlobals) {
            const names = Object.getOwnPropertyNames(global);
            for (let i = 0; i < names.length; i++) {
                const k = names[i];
                if (!__baseGlobals.has(k)) {
                    try { delete global[k]; } catch (_) {}
                }
            }
        }
    };

    function __resetSession(id, label, displayOptsJson, mode, minVersion, dataMode) {
        __runEntry = null;
        __state.mode = mode || "web";
        __state.translatorId = id || "";
        __state.translatorLabel = label || "";
        __state.minVersion = minVersion || "";
        __state.dataMode = dataMode || "";
        __state.legacyExport = !!(minVersion && Zotero.Utilities && Zotero.Utilities.semverCompare && Zotero.Utilities.semverCompare("4.0.27", minVersion) > 0);
        __state.nextItemId = 0;
        __state.url = "";
        __state.html = "";
        __state.doc = null;
        __state.detectedType = null;
        __state.items = [];
        __state.choices = [];
        __state.selectedKeys = null;
        __state.ioBuffer = "";
        __state.ioPos = 0;
        __state.exportItems = [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        __state.displayOptions = displayOptsJson ? JSON.parse(displayOptsJson) : {};
        __state.searchItem = null;
        __state.logs = [];
        __state.error = null;
        __state.rdfInitError = null;
        __state.doneCalled = false;
        global.document = blankHtmlDocument();
    }

    // ---------------- Host Entrypoints ----------------
    global.__znInitSession = function(id, label, url, html, selectedKeysJson, displayOptsJson) {
        __resetSession(id, label, displayOptsJson, "web", "", "");
        __state.url = url;
        __state.html = html;
        // The page is parsed when a translator first reads the tree (see `lazyHtmlDocument`).
        __state.doc = lazyHtmlDocument(html, url);
        __state.selectedKeys = (selectedKeysJson && selectedKeysJson !== "null") ? JSON.parse(selectedKeysJson) : null;
        global.document = __state.doc;
    };

    global.__znInitImportSession = function(id, label, textInput, displayOptsJson, minVersion, dataMode) {
        __resetSession(id, label, displayOptsJson, "import", minVersion, dataMode);
        __state.ioBuffer = String(textInput == null ? "" : textInput);
        __state.ioPos = 0;
        if (dataMode === "rdf" || dataMode === "rdf/xml" || dataMode === "rdf/n3") {
            try {
                __initRdfStore(true);
            } catch (err) {
                __state.rdfInitError = (err && err.message) ? err.message : String(err);
            }
        }
    };

    global.__znInitExportSession = function(id, label, itemsJson, displayOptsJson, minVersion, dataMode) {
        __resetSession(id, label, displayOptsJson, "export", minVersion, dataMode);
        __state.exportItems = itemsJson ? JSON.parse(itemsJson) : [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        if (dataMode === "rdf" || dataMode === "rdf/xml" || dataMode === "rdf/n3") {
            __initRdfStore(false);
        }
    };

    global.__znInitSearchSession = function(id, label, searchJson, displayOptsJson) {
        __resetSession(id, label, displayOptsJson, "search", "", "");
        __state.searchItem = searchJson ? JSON.parse(searchJson) : {};
    };

    function __getEntry(name) {
        if (__runEntry && typeof __runEntry[name] === "function") return __runEntry[name];
        if (typeof global[name] === "function") return global[name];
        return null;
    }

    global.__znRunDetectWeb = function() {
        const fn = __getEntry("detectWeb");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.doc, __state.url);
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v !== undefined && v !== null && v !== false) {
                            __state.detectedType = String(v);
                        }
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret !== undefined && ret !== null && ret !== false) {
                __state.detectedType = String(ret);
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDetectImport = function() {
        __state.ioPos = 0;
        if (__state.rdfInitError) {
            return;
        }
        const fn = __getEntry("detectImport");
        if (!fn) {
            __state.detectedType = "import";
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v) __state.detectedType = typeof v === "string" ? v : "import";
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret) {
                __state.detectedType = typeof ret === "string" ? ret : "import";
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoImport = function() {
        __state.ioPos = 0;
        const fn = __getEntry("doImport");
        if (!fn) {
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoExport = function() {
        const fn = __getEntry("doExport");
        if (!fn) {
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDetectSearch = function() {
        const fn = __getEntry("detectSearch");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.searchItem);
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v) __state.detectedType = typeof v === "string" ? v : "search";
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret) {
                __state.detectedType = typeof ret === "string" ? ret : "search";
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoSearch = function() {
        const fn = __getEntry("doSearch");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.searchItem);
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znHasDetectedType = function() {
        return typeof __state.detectedType === "string" && __state.detectedType.length > 0;
    };

    global.__znRunDoWeb = function() {
        const fn = __getEntry("doWeb");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.doc, __state.url);
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRecordAsyncError = function(msg) {
        __log("async error: " + msg);
    };

    global.__znCollectResult = function() {
        if (__state.mode === "export" && !__state.error && __state.exportOutput === "" &&
            (__state.dataMode === "rdf" || __state.dataMode === "rdf/xml" || __state.dataMode === "rdf/n3") &&
            Zotero.RDF && typeof Zotero.RDF.serialize === "function") {
            try {
                __state.exportOutput = Zotero.RDF.serialize(__state.dataMode);
            } catch (err) {
                __state.error = (err && err.message) ? err.message : String(err);
            }
        }
        return JSON.stringify({
            detected_type: __state.detectedType,
            items: __state.items,
            choices: __state.choices,
            export_output: __state.exportOutput,
            logs: __state.logs,
            error: __state.error,
        });
    };
})(globalThis);
"####;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod bytecode_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    const TRANSLATOR: &str = r#"{
        "translatorID": "99999999-0000-4000-8000-000000000001",
        "label": "Bytecode Test", "creator": "t", "target": "^https://bc\\.example/",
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
            "Bytecode Test",
            "https://bc.example/a",
            HTML,
            false,
            Some(&dir.join(name)),
        )
        .unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zn-tr-bc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn shipped_bytecode_keeps_global_script_semantics_and_falls_back_safely() {
        let _serial = COUNTER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // No cache folder: only shipped bytecode matters in this test.
        // SAFETY: tests in this module share one process; the variable is set before any run.
        unsafe { std::env::set_var("ZN_JS_CACHE_DIR", "off") };
        let dir = temp("ship");
        std::fs::write(dir.join("t.js"), TRANSLATOR).unwrap();

        let from_source = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(from_source.items[0]["title"], "HELLOlex1");

        let report = precompile_translators(&dir).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(dir.join("t.qbc").is_file() && dir.join(PRELUDE_BYTECODE_FILE).is_file());

        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let from_bc = run(&dir, "t.js", TRANSLATOR);
        assert!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst) > before, "bytecode not used");
        assert_eq!(from_bc.items, from_source.items);
        assert_eq!(from_bc.detected_type, from_source.detected_type);

        // Corrupt shipped file: source is used, result identical.
        let qbc = dir.join("t.qbc");
        let mut bytes = std::fs::read(&qbc).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&qbc, &bytes).unwrap();
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let corrupt = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst), before);
        assert_eq!(corrupt.items, from_source.items);

        // Translator edited after packaging (key mismatch): stale bytecode ignored.
        precompile_translators(&dir).unwrap();
        let edited = TRANSLATOR.replace("lex", "LEX");
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let res = run(&dir, "t.js", &edited);
        assert_eq!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst), before);
        assert_eq!(res.items[0]["title"], "HELLOLEX1");

        // Rejected-by-QuickJS payload with valid header: still falls back.
        let key = translator_key(strip_translator_header(TRANSLATOR));
        js_bytecode::write_file_atomic(&qbc, &key, &[0xabu8; 2048]).unwrap();
        let res = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(res.items, from_source.items);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bytecode_outside_the_app_folder_needs_this_installs_tag() {
        let _serial = COUNTER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by `COUNTER_TESTS`; no other test thread mutates `ZN_JS_CACHE_DIR`.
        unsafe { std::env::set_var("ZN_JS_CACHE_DIR", "off") };
        let dir = temp("foreign");
        std::fs::write(dir.join("t.js"), TRANSLATOR).unwrap();
        let from_source = run(&dir, "t.js", TRANSLATOR);

        // A well-formed `.qbc` (right key, length and digest) made with someone else's secret,
        // dropped next to a translator outside the app's install folder: never loaded.
        let key = translator_key(strip_translator_header(TRANSLATOR));
        let bc = js_bytecode::compile_global_script(
            &scoped_translator_script(strip_translator_header(TRANSLATOR)),
            "translator.js",
        )
        .unwrap();
        let qbc = dir.join("t.qbc");
        js_bytecode::write_file_atomic_with(&qbc, &key, &bc, b"another machine").unwrap();
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let res = run(&dir, "t.js", TRANSLATOR);
        assert_eq!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst), before, "untrusted bytecode loaded");
        assert_eq!(res.items, from_source.items);

        // The same bytes tagged by this install are used.
        js_bytecode::write_file_atomic(&qbc, &key, &bc).unwrap();
        let before = BODY_BYTECODE_LOADS.load(Ordering::SeqCst);
        let res = run(&dir, "t.js", TRANSLATOR);
        assert!(BODY_BYTECODE_LOADS.load(Ordering::SeqCst) > before);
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

    /// Timing only: `cargo test --release -p zn-wasm-runtime --lib translator_run_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn translator_run_timing() {
        // SAFETY: ignored manual timing harness run standalone in a single test process.
        unsafe { std::env::set_var("ZN_JS_CACHE_DIR", "off") };
        let dir = temp("timing");
        std::fs::write(dir.join("t.js"), TRANSLATOR).unwrap();
        let avg = |label: &str, n: usize| {
            let t = std::time::Instant::now();
            for _ in 0..n {
                run(&dir, "t.js", TRANSLATOR);
            }
            println!("{label}: {:.2} ms/run over {n}", t.elapsed().as_secs_f64() * 1e3 / n as f64);
        };
        run(&dir, "t.js", TRANSLATOR); // warm file cache
        avg("source (prelude compiled once in-process)", 30);
        precompile_translators(&dir).unwrap();
        avg("shipped bytecode (prelude + body)", 30);
        // Pre-change behaviour: prelude and body both parsed from source on every run.
        let t = std::time::Instant::now();
        for _ in 0..30 {
            DISABLE_PRELUDE_BYTECODE.store(true, Ordering::SeqCst);
            run_web_translator_source(
                TRANSLATOR,
                "99999999-0000-4000-8000-000000000001",
                "Bytecode Test",
                "https://bc.example/a",
                HTML,
                false,
            )
            .unwrap();
            DISABLE_PRELUDE_BYTECODE.store(false, Ordering::SeqCst);
        }
        println!("all-source baseline: {:.2} ms/run", t.elapsed().as_secs_f64() * 1e3 / 30.0);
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
        let note = res.items[0]["abstractNote"].as_str().unwrap_or_default().to_owned();
        serde_json::from_str(&note).unwrap_or_else(|e| panic!("bad report {note:?}: {e}; logs {:?}", res.logs))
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
        assert_eq!(native["title"], "Deep & shallow learning \u{2013} Journal of Tests");
        assert_eq!(native["lang"], "en");
        assert_eq!(native["bodyTag"], "body");
        assert_eq!(native["authors"], serde_json::json!(["Doe, Jane", "Roe, Richard"]));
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
        assert_eq!(native["jsonld"], "{\"@type\":\"ScholarlyArticle\",\"headline\":\"x < y\"}");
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
        assert_eq!(native_runs(), before, "page parsed although no translator code read it");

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
    use std::sync::atomic::Ordering;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zn-vendor-bc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const BROKEN: &str = "this is not ( javascript";

    #[test]
    fn utilities_bytecode_cache_round_trips() {
        let dir = temp("round-trip");
        let source = "globalThis.__znVendorProbe = (globalThis.__znVendorProbe || 0) + 41 + 1;";
        let key = vendor_core_key(source);
        let cache = dir.join("vendor.qbc");

        // First use compiles and writes the cache file.
        let compiled = resolve_bytecode(&key, None, Some(cache.clone()), source, "probe.js").unwrap();
        assert!(cache.is_file(), "cache file not written");

        // Second use reads it back: the (here unusable) source is never compiled.
        let cached = resolve_bytecode(&key, None, Some(cache.clone()), BROKEN, "probe.js").unwrap();
        assert_eq!(cached, compiled);

        // A shipped file beats the cache folder.
        let shipped = dir.join("shipped.qbc");
        js_bytecode::write_file_atomic(&shipped, &key, &compiled).unwrap();
        let from_shipped = resolve_bytecode(&key, Some(shipped), None, BROKEN, "probe.js").unwrap();
        assert_eq!(from_shipped, compiled);

        // A changed bundle has another key: the stale file is ignored (and is not used to run it).
        let changed = vendor_core_key("globalThis.__znVendorProbe = 1;");
        assert_ne!(changed, key);
        assert!(resolve_bytecode(&changed, None, Some(cache.clone()), BROKEN, "probe.js").is_none());

        // A damaged file is ignored too.
        let mut bytes = std::fs::read(&cache).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&cache, &bytes).unwrap();
        assert!(resolve_bytecode(&key, None, Some(cache.clone()), BROKEN, "probe.js").is_none());
        assert!(resolve_bytecode(&key, None, Some(cache.clone()), source, "probe.js").is_some());
        assert!(js_bytecode::read_valid(&cache, &key).is_some(), "damaged cache file not rewritten");

        // The cached bytes run like the source: global script semantics, same effect.
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            assert!(js_bytecode::eval_global_bytecode_split(&ctx, &cached).is_ok());
            let probe: i32 = ctx.eval("globalThis.__znVendorProbe").unwrap();
            assert_eq!(probe, 42);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_runtimes_load_the_vendored_utilities_from_bytecode() {
        // The vendored Zotero tree is optional in a checkout.
        if crate::translator_vendor::vendor_core_bundle_js(None).is_none() {
            return;
        }
        let probe = "typeof Zotero.Utilities.XRegExp + '/' + typeof Zotero.Schema.init + '/' + typeof ZU.cleanAuthor";
        let eval = |runtime: &WarmTranslatorRuntime| -> String {
            runtime.ctx.with(|ctx| ctx.eval::<String, _>(probe).unwrap())
        };

        let before = VENDOR_BYTECODE_LOADS.load(Ordering::SeqCst);
        let from_bytecode = create_warm_runtime(None).unwrap();
        assert!(VENDOR_BYTECODE_LOADS.load(Ordering::SeqCst) > before, "bytecode not used");

        DISABLE_PRELUDE_BYTECODE.store(true, Ordering::SeqCst);
        let from_source = create_warm_runtime(None);
        DISABLE_PRELUDE_BYTECODE.store(false, Ordering::SeqCst);

        let from_source = from_source.unwrap();
        assert_eq!(eval(&from_bytecode), eval(&from_source));
        assert!(eval(&from_bytecode).starts_with("function/"), "{}", eval(&from_bytecode));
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
            assert!(!is_safe_public_url(&format!("http://{ip}/")), "{ip} URL should be blocked");
        }
        for ip in ["2001:0:4136:e378:8000:63bf:3fff:fdd2", "2001::1", "2001:db8::1", "ff02::1"] {
            assert!(is_private_v6(ip.parse().unwrap()), "{ip} should be blocked");
            assert!(!is_safe_public_url(&format!("http://[{ip}]/")), "[{ip}] URL should be blocked");
        }
        for ip in ["8.8.8.8", "93.184.216.34", "192.0.3.1", "198.51.101.1", "203.0.114.1"] {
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
        assert_eq!(target.addrs, vec!["93.184.216.34:443".parse::<SocketAddr>().unwrap()]);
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
        format!("HTTP/1.1 {status} Moved\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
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
            req.lines().any(|l| l.eq_ignore_ascii_case(&format!("host: rebind.example:{port}"))),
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
        for h in ["authorization", "cookie", "proxy-authorization", "x-api-key"] {
            assert!(has_header(&seen[0], h), "{h} sent to the original origin");
            assert!(!has_header(&seen[1], h), "{h} leaked across origins: {}", seen[1]);
        }
        assert!(has_header(&seen[1], "accept"));
        assert!(has_header(&seen[1], "content-type"));
        assert!(seen[1].ends_with("{\"q\":1}"), "307 keeps the body");
        assert_eq!(session.lock().unwrap().request_count, 2, "redirect hop counted");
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
            v["error"].as_str().unwrap_or("").contains("HTTP request limit exceeded"),
            "{out}"
        );
        assert_eq!(session.lock().unwrap().request_count, 2);
        assert_eq!(seen.lock().unwrap().len(), 2, "no request beyond the budget");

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
        assert!(https.contains("sid=s1") && https.contains("lang=en"), "{https}");
        assert_eq!(build_cookie_header(&session, "pub.example", false).as_deref(), Some("lang=en"));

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
        capture_set_cookies(&session, "pub.example", true, &set_cookies(&["lang=; Max-Age=0"]));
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
        let dir = std::env::temp_dir().join(format!(
            "zn-nested-em-{}-{nanos}",
            std::process::id()
        ));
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
        let dir = std::env::temp_dir().join(format!(
            "zn-clean-rdf-{}-{nanos}",
            std::process::id()
        ));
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
