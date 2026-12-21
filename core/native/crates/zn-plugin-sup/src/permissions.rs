//! Pure-Rust permission evaluator, risk-tier classifier, net-host allowlist
//! matcher, and install/upgrade permission differ.
//!
//! Mirrors `plugin-host/src/permissions/` (`ids.ts`, `risk.ts`, `check.ts`,
//! `store.ts`), `plugin-host/src/imports/data/nethosts.ts`,
//! `core/src/translate/netguard.ts`, and `plugin-host/src/package/installer.ts`
//! + `semver.ts`, deriving all capability IDs and `x-risk` tiers directly from
//! the embedded `plugin-api/manifest.schema.json`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use zn_base::error::{CoreError, CoreResult};

/// Embedded canonical manifest JSON Schema (`plugin-api/manifest.schema.json`).
pub const MANIFEST_SCHEMA_JSON: &str =
    include_str!("../../../../../plugin-api/manifest.schema.json");

/// Prefix used to encode network host entries as unified permission IDs.
pub const NET_PREFIX: &str = "net.hosts:";

/// Risk tier of a plugin capability or network host rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskTier {
    None,
    Low,
    Medium,
    High,
}

impl RiskTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

struct CapabilityRegistry {
    tiers: HashMap<String, RiskTier>,
    ordered: Vec<String>,
}

fn registry() -> &'static CapabilityRegistry {
    static REGISTRY: OnceLock<CapabilityRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let schema: Value = serde_json::from_str(MANIFEST_SCHEMA_JSON)
            .expect("embedded plugin-api/manifest.schema.json must be valid JSON");
        let x_risk = schema
            .pointer("/$defs/capability/x-risk")
            .and_then(Value::as_object)
            .expect("manifest.schema.json must define $defs.capability.x-risk");

        let mut tiers = HashMap::new();
        let mut ordered = Vec::new();
        for (tier_key, tier_val) in [
            ("low", RiskTier::Low),
            ("medium", RiskTier::Medium),
            ("high", RiskTier::High),
        ] {
            if let Some(arr) = x_risk.get(tier_key).and_then(Value::as_array) {
                for entry in arr {
                    if let Some(id) = entry.as_str() {
                        if tiers.insert(id.to_string(), tier_val).is_none() {
                            ordered.push(id.to_string());
                        }
                    }
                }
            }
        }
        CapabilityRegistry { tiers, ordered }
    })
}

/// Every capability ID known to the host, derived from `manifest.schema.json`.
pub fn known_capabilities() -> &'static [String] {
    &registry().ordered
}

/// Returns `true` iff `id` is a known capability ID in `manifest.schema.json`.
pub fn is_known_capability(id: &str) -> bool {
    registry().tiers.contains_key(id)
}

/// Returns the risk tier of a capability ID, or `None` if unknown.
pub fn capability_tier(id: &str) -> Option<RiskTier> {
    registry().tiers.get(id).copied()
}

// ---------------------------------------------------------------------------
// Host normalization, IP parsing, and private-destination classification
// (matches `core/src/translate/netguard.ts` & `imports/data/nethosts.ts`)
// ---------------------------------------------------------------------------

/// Lower case, no outer brackets, no trailing dots.
pub fn normalize_host(host: &str) -> String {
    let trimmed = host.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix('[').unwrap_or(&trimmed);
    let stripped = stripped.strip_suffix(']').unwrap_or(stripped);
    stripped.trim_end_matches('.').to_string()
}

/// Strict dotted-quad IPv4 parser (no leading zeroes, each octet 0..=255).
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if p.len() > 1 && p.starts_with('0') {
            return None;
        }
        let val: u16 = p.parse().ok()?;
        if val > 255 {
            return None;
        }
        *slot = val as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

fn parse_whatwg_ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        if hex.is_empty() {
            return Some(0);
        }
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if part.len() > 1 && part.starts_with('0') {
        if !part.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        return u64::from_str_radix(part, 8).ok();
    }
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// WHATWG URL IPv4 parser (accepts decimal, octal, hex, and 1..=4 part forms
/// such as `0x7f.1` and `2130706433`).
fn parse_whatwg_ipv4(host: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        nums.push(parse_whatwg_ipv4_number(p)?);
    }
    let last_idx = nums.len() - 1;
    for &n in &nums[..last_idx] {
        if n > 255 {
            return None;
        }
    }
    let last_limit: u64 = 1u64 << (8 * (5 - nums.len()));
    if nums[last_idx] >= last_limit {
        return None;
    }
    let mut ipv4 = nums[last_idx];
    for (i, &n) in nums[..last_idx].iter().enumerate() {
        ipv4 += n << (8 * (3 - i));
    }
    Some((ipv4 as u32).to_be_bytes())
}

/// 16-byte IPv6 parser accepting `::` compression, dotted IPv4 tails, and `%zone` suffixes.
pub fn parse_ipv6(input: &str) -> Option<[u8; 16]> {
    let base = input.split('%').next().unwrap_or(input);
    if !base.contains(':') {
        return None;
    }
    let owned: String;
    let s: &str = if base.contains('.') {
        let c = base.rfind(':')?;
        let v4 = parse_ipv4(&base[c + 1..])?;
        let hi = ((v4[0] as u16) << 8) | (v4[1] as u16);
        let lo = ((v4[2] as u16) << 8) | (v4[3] as u16);
        owned = format!("{}{hi:x}:{lo:x}", &base[..=c]);
        &owned
    } else {
        base
    };

    let halves: Vec<&str> = s.split("::").collect();
    if halves.len() > 2 {
        return None;
    }
    fn split_groups(p: &str) -> Vec<&str> {
        if p.is_empty() {
            Vec::new()
        } else {
            p.split(':').collect()
        }
    }
    let head = split_groups(halves[0]);
    let tail = if halves.len() == 2 {
        split_groups(halves[1])
    } else {
        Vec::new()
    };
    let total_present = head.len() + tail.len();
    if total_present > 8 {
        return None;
    }
    let fill = 8 - total_present;
    if halves.len() == 2 {
        if fill < 1 {
            return None;
        }
    } else if fill != 0 {
        return None;
    }

    let mut out = [0u8; 16];
    let mut idx = 0usize;
    let parse_group = |g: &str| -> Option<u16> {
        if g.is_empty() || g.len() > 4 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(g, 16).ok()
    };
    for g in head {
        let n = parse_group(g)?;
        out[idx] = (n >> 8) as u8;
        out[idx + 1] = (n & 0xff) as u8;
        idx += 2;
    }
    if halves.len() == 2 {
        idx += fill * 2;
    }
    for g in tail {
        let n = parse_group(g)?;
        out[idx] = (n >> 8) as u8;
        out[idx + 1] = (n & 0xff) as u8;
        idx += 2;
    }
    Some(out)
}

/// Returns `true` if `host` is an IPv4 or IPv6 address literal.
pub fn is_ip_literal(host: &str) -> bool {
    let h = normalize_host(host);
    h.contains(':') || parse_ipv4(&h).is_some()
}

/// Returns `true` when the last dot-separated label looks like a decimal or hex number.
fn is_numeric_like(host: &str) -> bool {
    let h = normalize_host(host);
    let last = h.rsplit('.').next().unwrap_or("");
    if last.is_empty() {
        return false;
    }
    if let Some(hex) = last.strip_prefix("0x") {
        return hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    last.bytes().all(|b| b.is_ascii_digit())
}

fn is_private_name(host: &str) -> bool {
    let h = normalize_host(host);
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || [".lan", ".home.arpa", ".corp", ".intranet", ".localdomain"]
            .iter()
            .any(|s| h.ends_with(s))
}

fn private_v4(b: [u8; 4]) -> bool {
    let [a, c, d, _] = b;
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&c))
        || (a == 169 && c == 254)
        || (a == 172 && (16..=31).contains(&c))
        || (a == 192 && c == 168)
        || (a == 192 && c == 0 && d == 0)
        || (a == 198 && (c == 18 || c == 19))
        || (a == 192 && c == 0 && d == 2)
        || (a == 198 && c == 51 && d == 100)
        || (a == 203 && c == 0 && d == 113)
        || a >= 224
}

fn embedded_v4(b: [u8; 16]) -> Option<[u8; 4]> {
    let all_zero = |slice: &[u8]| slice.iter().all(|&x| x == 0);
    // ::ffff:a.b.c.d (IPv4-mapped)
    if all_zero(&b[0..10]) && b[10] == 0xff && b[11] == 0xff {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    // ::a.b.c.d (IPv4-compatible, also covers :: and ::1)
    if all_zero(&b[0..12]) {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    // ::ffff:0:a.b.c.d (SIIT)
    if all_zero(&b[0..8]) && b[8] == 0xff && b[9] == 0xff && b[10] == 0 && b[11] == 0 {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    // 64:ff9b::/96 (well-known NAT64)
    if b[0] == 0 && b[1] == 0x64 && b[2] == 0xff && b[3] == 0x9b && all_zero(&b[4..12]) {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    // 2002::/16 (6to4)
    if b[0] == 0x20 && b[1] == 0x02 {
        return Some([b[2], b[3], b[4], b[5]]);
    }
    None
}

fn private_v6(b: [u8; 16]) -> bool {
    if let Some(v4) = embedded_v4(b) {
        return private_v4(v4);
    }
    // fc00::/7 unique local
    if (b[0] & 0xfe) == 0xfc {
        return true;
    }
    // fe80::/10 link-local and fec0::/10 site-local
    if b[0] == 0xfe && (b[1] & 0x80) != 0 {
        return true;
    }
    // ff00::/8 multicast
    if b[0] == 0xff {
        return true;
    }
    // 64:ff9b:1::/48 local-use NAT64
    if b[0] == 0 && b[1] == 0x64 && b[2] == 0xff && b[3] == 0x9b && b[4] == 0 && b[5] == 1 {
        return true;
    }
    // 100::/64 discard-only
    if b[0] == 1 && b[1..8].iter().all(|&x| x == 0) {
        return true;
    }
    false
}

/// Returns `true` if `address` is a non-global IP literal (unparseable values fail closed).
pub fn is_private_address(address: &str) -> bool {
    let h = normalize_host(address);
    if let Some(v4) = parse_ipv4(&h) {
        return private_v4(v4);
    }
    match parse_ipv6(&h) {
        Some(v6) => private_v6(v6),
        None => true,
    }
}

/// Classifies a host from a URL or manifest entry as private/local/non-global.
///
/// This is a purely syntactic check on the name: a public-looking name can still
/// resolve to a private address. Callers that connect must re-check the resolved
/// IP (with [`is_private_address`]) on every hop, including redirects.
/// Single-label (dotless) names are treated as private (they resolve through
/// search domains / intranet DNS).
pub fn is_private_host(host: &str) -> bool {
    let h = normalize_host(host);
    if h.contains(':') {
        return is_private_address(&h);
    }
    if is_private_name(&h) {
        return true;
    }
    if let Some(v4) = parse_ipv4(&h) {
        return private_v4(v4);
    }
    !h.contains('.') || is_numeric_like(&h)
}

// ---------------------------------------------------------------------------
// Net host entry parser & URL matcher
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// Parsed form of a manifest `permissions.net.hosts` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedHostEntry {
    pub scheme: Scheme,
    /// Lower-case, no `*.`, no brackets, no trailing dot; exact numeric IPv4 forms are canonicalized.
    pub host: String,
    pub port: Option<u16>,
    /// `true` when the entry began with `*.`.
    pub subdomains: bool,
    /// `true` when the entry is `*` (any public host over HTTPS).
    pub any: bool,
}

/// Result of a successful `match_net_host` match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetHostMatch {
    /// The granted allowlist entry that matched the URL.
    pub entry: String,
    /// `true` when the destination host is private/loopback/link-local (matched by an exact entry).
    pub private_host: bool,
}

/// Parses a single `permissions.net.hosts` entry following `plugin-host/src/imports/data/nethosts.ts`.
pub fn parse_host_entry(entry: &str) -> CoreResult<ParsedHostEntry> {
    if entry == "*" {
        return Ok(ParsedHostEntry {
            scheme: Scheme::Https,
            host: String::new(),
            port: None,
            subdomains: false,
            any: true,
        });
    }

    let bad = || CoreError::InvalidInput(format!("bad net host entry \"{entry}\""));

    let (scheme, rest) = if let Some(r) = entry.strip_prefix("https://") {
        (Scheme::Https, r)
    } else if let Some(r) = entry.strip_prefix("http://") {
        (Scheme::Http, r)
    } else {
        (Scheme::Https, entry)
    };

    let (subdomains, rest) = match rest.strip_prefix("*.") {
        Some(r) => (true, r),
        None => (false, rest),
    };

    let (host_raw, port) = match rest.split_once(':') {
        Some((h, p_str)) => {
            if p_str.is_empty() || p_str.len() > 5 || !p_str.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            let p: u32 = p_str.parse().map_err(|_| bad())?;
            if !(1..=65535).contains(&p) {
                return Err(bad());
            }
            (h, Some(p as u16))
        }
        None => (rest, None),
    };

    if host_raw.is_empty()
        || !host_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(bad());
    }

    let mut host = normalize_host(host_raw);
    if !subdomains {
        if let Some(v4) = parse_whatwg_ipv4(&host) {
            host = format!("{}.{}.{}.{}", v4[0], v4[1], v4[2], v4[3]);
        } else if is_numeric_like(&host) {
            return Err(bad());
        }
    }

    if host.is_empty() {
        return Err(bad());
    }

    Ok(ParsedHostEntry {
        scheme,
        host,
        port,
        subdomains,
        any: false,
    })
}

/// Returns `true` if the entry targets a private host or is a wildcard on a
/// private or numeric suffix (which can never match a public hostname).
pub fn entry_is_private(p: &ParsedHostEntry) -> bool {
    if p.any {
        return false;
    }
    if p.subdomains {
        let probe = format!("x.{}", p.host);
        is_private_host(&probe)
    } else {
        is_private_host(&p.host)
    }
}

/// Heuristic (no embedded PSL): `true` when `host` is a bare TLD, a second-level
/// public suffix under a country code (`co.uk`, `ac.uk`, `com.au`), or a well-known
/// multi-tenant hosting suffix. A `*.` wildcard over such a suffix would grant every
/// unrelated registrant under it.
fn is_public_suffix_like(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    match labels.as_slice() {
        [_] => true,
        [sld, tld] => {
            const SLDS: &[&str] = &[
                "co", "com", "ac", "org", "net", "gov", "edu", "or", "ne", "go", "gob", "nom",
                "mil", "sch", "ltd", "plc",
            ];
            const MULTI_TENANT: &[&str] = &[
                "github.io",
                "gitlab.io",
                "herokuapp.com",
                "appspot.com",
                "pages.dev",
                "workers.dev",
                "netlify.app",
                "vercel.app",
                "web.app",
                "firebaseapp.com",
                "blogspot.com",
                "cloudfront.net",
                "azurewebsites.net",
                "amazonaws.com",
                "s3.amazonaws.com",
                "onrender.com",
                "fly.dev",
                "glitch.me",
                "repl.co",
            ];
            (tld.len() == 2 && SLDS.contains(sld)) || MULTI_TENANT.contains(&host)
        }
        _ => {
            const MULTI_TENANT: &[&str] = &["s3.amazonaws.com", "compute.amazonaws.com"];
            MULTI_TENANT.contains(&host)
        }
    }
}

/// Risk tier of a single `permissions.net.hosts` entry: `high` for `*`, private
/// destinations, or private/numeric wildcards; `medium` for named public hosts.
pub fn net_host_tier(entry: &str) -> CoreResult<RiskTier> {
    let p = parse_host_entry(entry)?;
    let broad_wildcard = p.subdomains && !is_ip_literal(&p.host) && is_public_suffix_like(&p.host);
    Ok(if p.any || broad_wildcard || entry_is_private(&p) {
        RiskTier::High
    } else {
        RiskTier::Medium
    })
}

/// Risk tier of a unified permission ID (a capability ID or `"net.hosts:<entry>"`).
pub fn permission_tier(id: &str) -> Option<RiskTier> {
    if let Some(entry) = id.strip_prefix(NET_PREFIX) {
        return net_host_tier(entry).ok();
    }
    capability_tier(id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpUrl {
    scheme: Scheme,
    host: String,
    port: u16,
}

fn parse_http_url(input: &str) -> Option<ParsedHttpUrl> {
    let trimmed = input.trim();
    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = if scheme_raw.eq_ignore_ascii_case("https") {
        Scheme::Https
    } else if scheme_raw.eq_ignore_ascii_case("http") {
        Scheme::Http
    } else {
        return None;
    };

    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return None;
    }

    // Strip optional userinfo (`user:pass@`), taking the segment after the last `@`.
    let hostport = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    if hostport.is_empty() || hostport.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }

    let (host, port) = if let Some(after_open) = hostport.strip_prefix('[') {
        let close = after_open.find(']')?;
        let v6_raw = &after_open[..close];
        // Validate IPv6 syntax.
        parse_ipv6(v6_raw)?;
        let tail = &after_open[close + 1..];
        let port = parse_optional_url_port(tail, scheme)?;
        (normalize_host(v6_raw), port)
    } else {
        let (raw_host, port) = match hostport.split_once(':') {
            Some((h, p_str)) => {
                if p_str.contains(':') {
                    // Unbracketed IPv6 literal is invalid in URLs.
                    return None;
                }
                let port = parse_url_port_digits(p_str, scheme)?;
                (h, port)
            }
            None => (hostport, scheme.default_port()),
        };

        if raw_host.is_empty()
            || raw_host.bytes().any(|b| {
                matches!(
                    b,
                    b' ' | b'\t'
                        | b'\r'
                        | b'\n'
                        | b'/'
                        | b'\\'
                        | b'?'
                        | b'#'
                        | b'@'
                        | b'['
                        | b']'
                        | b'%'
                )
            })
        {
            return None;
        }

        let mut normalized = normalize_host(raw_host);
        if normalized.is_empty() {
            return None;
        }
        if let Some(v4) = parse_whatwg_ipv4(&normalized) {
            normalized = format!("{}.{}.{}.{}", v4[0], v4[1], v4[2], v4[3]);
        } else if is_numeric_like(&normalized) {
            return None;
        }
        (normalized, port)
    };

    Some(ParsedHttpUrl { scheme, host, port })
}

fn parse_optional_url_port(tail: &str, scheme: Scheme) -> Option<u16> {
    if tail.is_empty() {
        return Some(scheme.default_port());
    }
    let p_str = tail.strip_prefix(':')?;
    parse_url_port_digits(p_str, scheme)
}

fn parse_url_port_digits(p_str: &str, scheme: Scheme) -> Option<u16> {
    if p_str.is_empty() {
        return Some(scheme.default_port());
    }
    if p_str.len() > 5 || !p_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let p: u32 = p_str.parse().ok()?;
    if p > 65535 {
        return None;
    }
    Some(p as u16)
}

fn entry_matches_url(p: &ParsedHostEntry, u: &ParsedHttpUrl, priv_host: bool) -> Option<bool> {
    if p.any {
        if u.scheme == Scheme::Https && !priv_host {
            return Some(false);
        }
        return None;
    }
    let expected_port = p.port.unwrap_or_else(|| p.scheme.default_port());
    if p.scheme != u.scheme || expected_port != u.port {
        return None;
    }
    if p.subdomains {
        if !priv_host
            && !is_ip_literal(&u.host)
            && !entry_is_private(p)
            && u.host.len() > p.host.len() + 1
            && u.host.ends_with(&p.host)
            && u.host.as_bytes()[u.host.len() - p.host.len() - 1] == b'.'
        {
            return Some(false);
        }
        None
    } else if u.host == p.host {
        Some(priv_host)
    } else {
        None
    }
}

/// Static allowlist check for a single `permissions.net.hosts` pattern against a URL.
pub fn host_pattern_matches(pattern: &str, url: &str) -> bool {
    let Ok(p) = parse_host_entry(pattern) else {
        return false;
    };
    let Some(u) = parse_http_url(url) else {
        return false;
    };
    let priv_host = is_private_host(&u.host);
    entry_matches_url(&p, &u, priv_host).is_some()
}

/// Matches `url` against an ordered list of granted `permissions.net.hosts` entries.
pub fn match_net_host(entries: &[String], url: &str) -> Option<NetHostMatch> {
    let u = parse_http_url(url)?;
    let priv_host = is_private_host(&u.host);
    for entry in entries {
        let Ok(p) = parse_host_entry(entry) else {
            continue;
        };
        if let Some(private_host) = entry_matches_url(&p, &u, priv_host) {
            return Some(NetHostMatch {
                entry: entry.clone(),
                private_host,
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Manifest structures, semver comparison, grant checks, and install diffing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestNetPermissions {
    #[serde(default)]
    pub hosts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestShellPermissions {
    #[serde(default)]
    pub schemes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPermissions {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub net: Option<ManifestNetPermissions>,
    #[serde(default)]
    pub shell: Option<ManifestShellPermissions>,
}

/// Subset of `manifest.json` needed for permission evaluation and install diffing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub permissions: Option<ManifestPermissions>,
    #[serde(default)]
    pub optional_permissions: Option<ManifestPermissions>,
    #[serde(default)]
    pub permission_reasons: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grants {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub net_hosts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredPermissions {
    pub capabilities: Vec<String>,
    pub net_hosts: Vec<String>,
    pub optional_capabilities: Vec<String>,
    pub optional_net_hosts: Vec<String>,
    pub shell_schemes: Vec<String>,
}

pub fn declared_permissions(m: &PluginManifest) -> DeclaredPermissions {
    let req = m.permissions.as_ref();
    let opt = m.optional_permissions.as_ref();
    DeclaredPermissions {
        capabilities: req.map(|p| p.capabilities.clone()).unwrap_or_default(),
        net_hosts: req
            .and_then(|p| p.net.as_ref())
            .map(|n| n.hosts.clone())
            .unwrap_or_default(),
        optional_capabilities: opt.map(|p| p.capabilities.clone()).unwrap_or_default(),
        optional_net_hosts: opt
            .and_then(|p| p.net.as_ref())
            .map(|n| n.hosts.clone())
            .unwrap_or_default(),
        shell_schemes: req
            .and_then(|p| p.shell.as_ref())
            .map(|s| s.schemes.clone())
            .unwrap_or_default(),
    }
}

/// All required permission IDs of a manifest: capabilities followed by `"net.hosts:<entry>"`.
pub fn required_ids(d: &DeclaredPermissions) -> Vec<String> {
    let mut out = Vec::with_capacity(d.capabilities.len() + d.net_hosts.len());
    out.extend(d.capabilities.iter().cloned());
    for h in &d.net_hosts {
        out.push(format!("{NET_PREFIX}{h}"));
    }
    out
}

/// All optional permission IDs of a manifest: optional capabilities followed by `"net.hosts:<entry>"`.
pub fn optional_ids(d: &DeclaredPermissions) -> Vec<String> {
    let mut out = Vec::with_capacity(d.optional_capabilities.len() + d.optional_net_hosts.len());
    out.extend(d.optional_capabilities.iter().cloned());
    for h in &d.optional_net_hosts {
        out.push(format!("{NET_PREFIX}{h}"));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionState {
    Granted,
    Denied,
    Optional,
    Undeclared,
}

/// Evaluates whether a plugin's live granted permission list satisfies `required`.
///
/// Unknown capability IDs always fail closed (`false`).
pub fn evaluate_permission_check(granted: &[String], required: &str) -> bool {
    if required == "net.hosts" {
        return granted
            .iter()
            .any(|g| g == "net.hosts" || g.starts_with(NET_PREFIX));
    }
    if let Some(entry) = required.strip_prefix(NET_PREFIX) {
        if parse_host_entry(entry).is_err() {
            return false;
        }
        return granted.iter().any(|g| g == required);
    }
    if !is_known_capability(required) {
        return false;
    }
    granted.iter().any(|g| g == required)
}

/// Computes `permissions.check` state for one permission ID (`granted | denied | optional | undeclared`).
pub fn permission_state(m: &PluginManifest, grants: &Grants, permission: &str) -> PermissionState {
    let d = declared_permissions(m);
    if permission == "net.hosts" {
        if !grants.net_hosts.is_empty() {
            return PermissionState::Granted;
        }
        if !d.net_hosts.is_empty() {
            return PermissionState::Denied;
        }
        return if !d.optional_net_hosts.is_empty() {
            PermissionState::Optional
        } else {
            PermissionState::Undeclared
        };
    }
    if let Some(entry) = permission.strip_prefix(NET_PREFIX) {
        if grants.net_hosts.iter().any(|h| h == entry) {
            return PermissionState::Granted;
        }
        if d.net_hosts.iter().any(|h| h == entry) {
            return PermissionState::Denied;
        }
        return if d.optional_net_hosts.iter().any(|h| h == entry) {
            PermissionState::Optional
        } else {
            PermissionState::Undeclared
        };
    }
    if grants.capabilities.iter().any(|c| c == permission) {
        return PermissionState::Granted;
    }
    if d.capabilities.iter().any(|c| c == permission) {
        return PermissionState::Denied;
    }
    if d.optional_capabilities.iter().any(|c| c == permission) {
        PermissionState::Optional
    } else {
        PermissionState::Undeclared
    }
}

/// Computes `permissions.list-permissions`: every declared ID paired with its current state.
pub fn list_permissions(m: &PluginManifest, grants: &Grants) -> Vec<(String, PermissionState)> {
    let d = declared_permissions(m);
    let mut ids = required_ids(&d);
    ids.extend(optional_ids(&d));
    ids.into_iter()
        .map(|id| {
            let st = permission_state(m, grants, &id);
            (id, st)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptItem {
    pub id: String,
    pub tier: RiskTier,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptGroup {
    pub tier: RiskTier,
    pub items: Vec<PromptItem>,
}

/// Groups a manifest's declared required and optional permissions by risk tier
/// (`low`, `medium`, `high`), mirroring `describePermissions` in `risk.ts`.
pub fn describe_permissions(m: &PluginManifest, only: Option<&[String]>) -> Vec<PromptGroup> {
    let d = declared_permissions(m);
    let only_set: Option<HashSet<&str>> =
        only.map(|slice| slice.iter().map(String::as_str).collect());
    let mut items = Vec::new();
    let mut push_item = |id: String, optional: bool| {
        if let Some(ref filter) = only_set {
            if !filter.contains(id.as_str()) {
                return;
            }
        }
        let tier = permission_tier(&id).unwrap_or(RiskTier::High);
        let reason = m.permission_reasons.get(&id).cloned().or_else(|| {
            if id.starts_with(NET_PREFIX) {
                m.permission_reasons.get("net.hosts").cloned()
            } else {
                None
            }
        });
        items.push(PromptItem {
            id,
            tier,
            reason,
            optional,
        });
    };

    for id in required_ids(&d) {
        push_item(id, false);
    }
    for id in optional_ids(&d) {
        push_item(id, true);
    }

    [RiskTier::Low, RiskTier::Medium, RiskTier::High]
        .into_iter()
        .filter_map(|tier| {
            let tier_items: Vec<PromptItem> =
                items.iter().filter(|i| i.tier == tier).cloned().collect();
            if tier_items.is_empty() {
                None
            } else {
                Some(PromptGroup {
                    tier,
                    items: tier_items,
                })
            }
        })
        .collect()
}

/// Semver 2.0 comparison mirroring `plugin-host/src/package/semver.ts`.
pub fn semver_compare(a: &str, b: &str) -> Ordering {
    fn parse(v: &str) -> (Vec<u64>, Vec<&str>) {
        let trimmed = v.trim();
        let no_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let no_build = no_v.split('+').next().unwrap_or(no_v);
        let (core, pre) = match no_build.split_once('-') {
            Some((c, p)) => (c, p.split('.').collect()),
            None => (no_build, Vec::new()),
        };
        let mut nums: Vec<u64> = core
            .split('.')
            .map(|p| {
                if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                    p.parse::<u64>().unwrap_or(0)
                } else {
                    0
                }
            })
            .collect();
        while nums.len() < 3 {
            nums.push(0);
        }
        (nums, pre)
    }

    let (x_nums, x_pre) = parse(a);
    let (y_nums, y_pre) = parse(b);
    let n = x_nums.len().max(y_nums.len());
    for i in 0..n {
        let xv = x_nums.get(i).copied().unwrap_or(0);
        let yv = y_nums.get(i).copied().unwrap_or(0);
        match xv.cmp(&yv) {
            Ordering::Equal => {}
            non_eq => return non_eq,
        }
    }
    match (x_pre.is_empty(), y_pre.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    let m = x_pre.len().max(y_pre.len());
    for i in 0..m {
        let (Some(&p), Some(&q)) = (x_pre.get(i), y_pre.get(i)) else {
            return if x_pre.get(i).is_none() {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        };
        let pn = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        let qn = !q.is_empty() && q.bytes().all(|b| b.is_ascii_digit());
        match (pn, qn) {
            (true, true) => {
                let pv = p.parse::<u128>().unwrap_or(0);
                let qv = q.parse::<u128>().unwrap_or(0);
                if pv != qv {
                    return pv.cmp(&qv);
                }
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {
                if p != q {
                    return p.cmp(q);
                }
            }
        }
    }
    Ordering::Equal
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallAction {
    Install,
    Upgrade,
    Downgrade,
    Reinstall,
}

/// Output of `diff_install_permissions` describing the install/update action,
/// newly added capabilities & net hosts, removed permissions, and risk-grouped
/// prompt items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDiff {
    pub action: InstallAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub next_version: String,
    pub added_required_capabilities: Vec<String>,
    pub added_required_net_hosts: Vec<String>,
    pub added_optional_capabilities: Vec<String>,
    pub added_optional_net_hosts: Vec<String>,
    pub required: Vec<String>,
    pub optional: Vec<String>,
    pub removed: Vec<String>,
    pub needs_approval: bool,
    pub groups: Vec<PromptGroup>,
}

/// Computes the install/upgrade permission diff, counting the ids the user was already shown
/// (`seen`, from `grants.json`) so an update only asks about what it really added.
pub fn diff_install_permissions_with_seen(
    prev_manifest: Option<&PluginManifest>,
    next_manifest: &PluginManifest,
    seen_override: Option<&[String]>,
) -> ApprovalDiff {
    let action = match prev_manifest {
        None => InstallAction::Install,
        Some(prev) => match semver_compare(&next_manifest.version, &prev.version) {
            Ordering::Greater => InstallAction::Upgrade,
            Ordering::Less => InstallAction::Downgrade,
            Ordering::Equal => InstallAction::Reinstall,
        },
    };
    let previous_version = prev_manifest.map(|p| p.version.clone());

    let next_decl = declared_permissions(next_manifest);
    let next_req_ids = required_ids(&next_decl);
    let next_opt_ids = optional_ids(&next_decl);
    let next_all_set: HashSet<&str> = next_req_ids
        .iter()
        .chain(next_opt_ids.iter())
        .map(String::as_str)
        .collect();

    let (prev_req_set, prev_all_set, removed): (HashSet<String>, HashSet<String>, Vec<String>) =
        match prev_manifest {
            None => (HashSet::new(), HashSet::new(), Vec::new()),
            Some(prev) => {
                let prev_decl = declared_permissions(prev);
                let prev_req = required_ids(&prev_decl);
                let prev_opt = optional_ids(&prev_decl);
                let mut req_set: HashSet<String> = prev_req.iter().cloned().collect();
                let mut all_set: HashSet<String> =
                    prev_req.iter().chain(prev_opt.iter()).cloned().collect();
                if let Some(seen) = seen_override {
                    for s in seen {
                        req_set.insert(s.clone());
                        all_set.insert(s.clone());
                    }
                }
                let removed = prev_req
                    .into_iter()
                    .chain(prev_opt)
                    .filter(|id| !next_all_set.contains(id.as_str()))
                    .collect();
                (req_set, all_set, removed)
            }
        };

    let added_required_capabilities: Vec<String> = next_decl
        .capabilities
        .iter()
        .filter(|cap| !prev_req_set.contains(cap.as_str()))
        .cloned()
        .collect();
    let added_required_net_hosts: Vec<String> = next_decl
        .net_hosts
        .iter()
        .filter(|host| !prev_req_set.contains(&format!("{NET_PREFIX}{host}")))
        .cloned()
        .collect();
    let added_optional_capabilities: Vec<String> = next_decl
        .optional_capabilities
        .iter()
        .filter(|cap| !prev_all_set.contains(cap.as_str()))
        .cloned()
        .collect();
    let added_optional_net_hosts: Vec<String> = next_decl
        .optional_net_hosts
        .iter()
        .filter(|host| !prev_all_set.contains(&format!("{NET_PREFIX}{host}")))
        .cloned()
        .collect();

    let mut required =
        Vec::with_capacity(added_required_capabilities.len() + added_required_net_hosts.len());
    required.extend(added_required_capabilities.iter().cloned());
    for h in &added_required_net_hosts {
        required.push(format!("{NET_PREFIX}{h}"));
    }

    let mut optional =
        Vec::with_capacity(added_optional_capabilities.len() + added_optional_net_hosts.len());
    optional.extend(added_optional_capabilities.iter().cloned());
    for h in &added_optional_net_hosts {
        optional.push(format!("{NET_PREFIX}{h}"));
    }

    let needs_approval = !required.is_empty();
    let groups = if prev_manifest.is_none() {
        describe_permissions(next_manifest, None)
    } else {
        let mut only = required.clone();
        only.extend(optional.iter().cloned());
        if only.is_empty() {
            Vec::new()
        } else {
            describe_permissions(next_manifest, Some(&only))
        }
    };

    ApprovalDiff {
        action,
        previous_version,
        next_version: next_manifest.version.clone(),
        added_required_capabilities,
        added_required_net_hosts,
        added_optional_capabilities,
        added_optional_net_hosts,
        required,
        optional,
        removed,
        needs_approval,
        groups,
    }
}

/// Computes the install/upgrade/downgrade/reinstall permission diff between an
/// optional previous manifest and the next manifest.
pub fn diff_install_permissions(
    prev_manifest: Option<&PluginManifest>,
    next_manifest: &PluginManifest,
) -> ApprovalDiff {
    diff_install_permissions_with_seen(prev_manifest, next_manifest, None)
}

/// JSON request payload for `diff_plugin_permissions_json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffPermissionsRequest {
    #[serde(
        default,
        alias = "prev_manifest",
        alias = "previousManifest",
        alias = "previous_manifest"
    )]
    pub prev_manifest: Option<PluginManifest>,
    #[serde(alias = "next_manifest")]
    pub next_manifest: PluginManifest,
    #[serde(default)]
    pub seen: Option<Vec<String>>,
}

/// Coarse JSON entry point for computing an install/upgrade permission diff.
pub fn diff_plugin_permissions_json(req_json: &str) -> CoreResult<String> {
    let req: DiffPermissionsRequest = serde_json::from_str(req_json)?;
    let diff = diff_install_permissions_with_seen(
        req.prev_manifest.as_ref(),
        &req.next_manifest,
        req.seen.as_deref(),
    );
    Ok(serde_json::to_string(&diff)?)
}

/// Coarse JSON entry point checking whether a URL is permitted by a JSON array
/// of `permissions.net.hosts` patterns.
pub fn check_net_host_allowed(patterns_json: &str, url: &str) -> CoreResult<bool> {
    let patterns: Vec<String> = serde_json::from_str(patterns_json)?;
    Ok(match_net_host(&patterns, url).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_capabilities_and_tiers_match_manifest_schema() {
        assert_eq!(known_capabilities().len(), 37);
        assert!(is_known_capability("library.read"));
        assert!(is_known_capability("mcp.expose"));
        assert!(!is_known_capability("nope.nope"));
        assert!(!is_known_capability("net.hosts"));

        assert_eq!(capability_tier("library.read"), Some(RiskTier::Low));
        // A URL can carry library data out without any `net.hosts` grant.
        assert_eq!(capability_tier("shell.open-url"), Some(RiskTier::Medium));
        assert_eq!(capability_tier("library.write"), Some(RiskTier::Medium));
        assert_eq!(capability_tier("mcp.expose"), Some(RiskTier::Medium));
        assert_eq!(capability_tier("clipboard.read"), Some(RiskTier::High));
        assert_eq!(capability_tier("library.erase"), Some(RiskTier::High));
        assert_eq!(capability_tier("ui.webview"), Some(RiskTier::High));
        assert_eq!(capability_tier("unknown.cap"), None);
    }

    #[test]
    fn private_host_classifier_parity() {
        let private_hosts = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.0.9",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.8",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "[::1]",
            "[fe80::1]",
            "::ffff:127.0.0.1",
            "::ffff:7f00:1",
            "[::ffff:7f00:1]",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::127.0.0.1",
            "2002:7f00:1::",
            "::ffff:0:7f00:1",
            "localhost",
            "LOCALHOST",
            "localhost.",
            "foo.localhost",
            "printer.local",
            "svc.internal",
            "0.0.1",
            "254.169.254",
            // dotless (single-label) names resolve via intranet search domains
            "notlocalhost",
        ];
        for h in private_hosts {
            assert!(is_private_host(h), "expected private: {h}");
        }

        let public_hosts = [
            "8.8.8.8",
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.169.0.1",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "2606:4700::1111",
            "2001:db8::1",
            "::ffff:8.8.8.8",
            "::ffff:808:808",
            "64:ff9b::808:808",
            "2002:808:808::1",
            "example.com",
            "api.example.org",
            "localhost.example.com",
            "example.internal.com",
        ];
        for h in public_hosts {
            assert!(!is_private_host(h), "expected public: {h}");
        }
    }

    #[test]
    fn net_host_glob_and_security_edge_cases() {
        // Wildcard subdomains & suffix spoofing
        assert!(host_pattern_matches(
            "*.example.org",
            "https://api.example.org/v1"
        ));
        assert!(host_pattern_matches(
            "*.example.org",
            "https://a.b.example.org/v1"
        ));
        assert!(!host_pattern_matches(
            "*.example.org",
            "https://example.org/v1"
        ));
        assert!(!host_pattern_matches(
            "*.example.org",
            "https://evil-example.org/v1"
        ));
        assert!(!host_pattern_matches(
            "*.example.org",
            "http://api.example.org/v1"
        ));
        assert!(!host_pattern_matches(
            "*.example.org",
            "https://api.example.org:8443/v1"
        ));

        // Wildcard never matches IP literals or private suffixes
        assert!(!host_pattern_matches("*.0.0.1", "https://127.0.0.1/"));
        assert!(!host_pattern_matches(
            "http://*.0.0.1:8080",
            "http://127.0.0.1:8080/"
        ));
        assert!(!host_pattern_matches("*.8.8", "https://8.8.8.8/"));
        assert!(!host_pattern_matches("*.localhost", "https://a.localhost/"));
        assert!(!host_pattern_matches("*.local", "https://a.local/"));
        assert!(!host_pattern_matches("*.internal", "https://a.internal/"));

        // `*` allows public HTTPS only, never HTTP or private/loopback/IPv6-embedded private
        assert!(host_pattern_matches("*", "https://example.com/x"));
        assert!(host_pattern_matches("*", "https://8.8.8.8/x"));
        assert!(!host_pattern_matches("*", "http://example.com/x"));
        assert!(!host_pattern_matches("*", "https://127.0.0.1/"));
        assert!(!host_pattern_matches("*", "https://[::1]/"));
        assert!(!host_pattern_matches("*", "https://[::ffff:127.0.0.1]/"));
        assert!(!host_pattern_matches("*", "https://[::ffff:7f00:1]/"));
        assert!(!host_pattern_matches("*", "https://[64:ff9b::7f00:1]/"));
        assert!(!host_pattern_matches("*", "https://localhost./"));
        assert!(!host_pattern_matches("*", "ftp://example.com/"));

        // Exact private hosts require matching scheme, host, and port
        assert!(host_pattern_matches(
            "http://localhost:11434",
            "http://localhost:11434/api"
        ));
        assert!(host_pattern_matches(
            "http://localhost:11434",
            "http://localhost.:11434/api"
        ));
        assert!(!host_pattern_matches(
            "http://localhost:11434",
            "http://localhost:11435/api"
        ));
        assert!(!host_pattern_matches(
            "http://localhost:11434",
            "https://localhost:11434/api"
        ));
        assert!(!host_pattern_matches(
            "http://localhost:11434",
            "http://127.0.0.1:11434/api"
        ));
        assert!(host_pattern_matches(
            "http://127.0.0.1",
            "http://127.0.0.1:80/"
        ));
        assert!(!host_pattern_matches(
            "http://127.0.0.1",
            "http://127.0.0.1:8080/"
        ));

        // Userinfo and backslash spoofing rejected
        assert!(!host_pattern_matches(
            "example.org",
            "https://example.org@evil.org/"
        ));
        assert!(!host_pattern_matches(
            "example.org",
            "https://evil.org\\@example.org/"
        ));

        // WHATWG numeric IP canonicalization in exact rules
        assert_eq!(net_host_tier("http://0x7f.1:8080").unwrap(), RiskTier::High);
        assert_eq!(net_host_tier("2130706433").unwrap(), RiskTier::High);
        assert_eq!(net_host_tier("*.0.0.1").unwrap(), RiskTier::High);
        assert_eq!(net_host_tier("*").unwrap(), RiskTier::High);
        assert_eq!(net_host_tier("*.crossref.org").unwrap(), RiskTier::Medium);
        assert_eq!(
            net_host_tier("https://api.openalex.org").unwrap(),
            RiskTier::Medium
        );
        assert_eq!(
            permission_tier("net.hosts:*.crossref.org"),
            Some(RiskTier::Medium)
        );
        assert_eq!(permission_tier("net.hosts:*"), Some(RiskTier::High));

        // Coarse JSON check
        assert!(
            check_net_host_allowed(r#"["*.example.org"]"#, "https://sub.example.org/a").unwrap()
        );
        assert!(
            !check_net_host_allowed(r#"["*.example.org"]"#, "https://evil-example.org/a").unwrap()
        );
    }

    #[test]
    fn evaluate_permission_check_and_state() {
        let granted = vec![
            "library.read".to_string(),
            "net.hosts:https://api.example.org".to_string(),
            "not.a.real.capability".to_string(),
        ];
        assert!(evaluate_permission_check(&granted, "library.read"));
        assert!(!evaluate_permission_check(&granted, "library.write"));
        assert!(!evaluate_permission_check(
            &granted,
            "not.a.real.capability"
        ));
        assert!(evaluate_permission_check(&granted, "net.hosts"));
        assert!(evaluate_permission_check(
            &granted,
            "net.hosts:https://api.example.org"
        ));
        assert!(!evaluate_permission_check(
            &granted,
            "net.hosts:https://other.org"
        ));
    }

    #[test]
    fn install_upgrade_downgrade_reinstall_permission_diffing() {
        let v1 = PluginManifest {
            id: "demo@example.org".into(),
            name: "Demo".into(),
            version: "1.0.0".into(),
            permissions: Some(ManifestPermissions {
                capabilities: vec!["library.read".into()],
                net: Some(ManifestNetPermissions {
                    hosts: vec!["https://api.example.org".into()],
                }),
                shell: None,
            }),
            optional_permissions: Some(ManifestPermissions {
                capabilities: vec!["shell.reveal".into()],
                net: None,
                shell: None,
            }),
            permission_reasons: BTreeMap::from([
                ("library.read".into(), "Reads your library".into()),
                ("net.hosts".into(), "Fetches metadata".into()),
            ]),
        };

        // Fresh install
        let first = diff_install_permissions(None, &v1);
        assert_eq!(first.action, InstallAction::Install);
        assert_eq!(first.previous_version, None);
        assert!(first.needs_approval);
        assert_eq!(first.added_required_capabilities, vec!["library.read"]);
        assert_eq!(
            first.added_required_net_hosts,
            vec!["https://api.example.org"]
        );
        assert_eq!(first.added_optional_capabilities, vec!["shell.reveal"]);
        assert_eq!(first.groups.len(), 2);
        assert_eq!(first.groups[0].tier, RiskTier::Low);
        assert_eq!(first.groups[0].items.len(), 2);
        assert_eq!(first.groups[1].tier, RiskTier::Medium);
        assert_eq!(
            first.groups[1].items[0].id,
            "net.hosts:https://api.example.org"
        );
        assert_eq!(
            first.groups[1].items[0].reason.as_deref(),
            Some("Fetches metadata")
        );

        // Upgrade adding a high-risk cap + wildcard net host, dropping optional shell.reveal
        let v2 = PluginManifest {
            id: "demo@example.org".into(),
            name: "Demo".into(),
            version: "1.2.0".into(),
            permissions: Some(ManifestPermissions {
                capabilities: vec!["library.read".into(), "clipboard.read".into()],
                net: Some(ManifestNetPermissions {
                    hosts: vec!["https://api.example.org".into(), "*".into()],
                }),
                shell: None,
            }),
            optional_permissions: Some(ManifestPermissions {
                capabilities: vec!["library.write".into()],
                net: None,
                shell: None,
            }),
            permission_reasons: BTreeMap::from([
                ("clipboard.read".into(), "Reads DOIs from clipboard".into()),
                ("net.hosts".into(), "Fetches any publisher".into()),
            ]),
        };

        let upgrade = diff_install_permissions(Some(&v1), &v2);
        assert_eq!(upgrade.action, InstallAction::Upgrade);
        assert_eq!(upgrade.previous_version.as_deref(), Some("1.0.0"));
        assert!(upgrade.needs_approval);
        assert_eq!(upgrade.added_required_capabilities, vec!["clipboard.read"]);
        assert_eq!(upgrade.added_required_net_hosts, vec!["*"]);
        assert_eq!(upgrade.added_optional_capabilities, vec!["library.write"]);
        assert_eq!(upgrade.removed, vec!["shell.reveal"]);
        assert_eq!(upgrade.groups.len(), 2);
        assert_eq!(upgrade.groups[0].tier, RiskTier::Medium);
        assert_eq!(upgrade.groups[0].items[0].id, "library.write");
        assert!(upgrade.groups[0].items[0].optional);
        assert_eq!(upgrade.groups[1].tier, RiskTier::High);
        assert_eq!(
            upgrade.groups[1]
                .items
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["clipboard.read", "net.hosts:*"]
        );

        // Downgrade (v2 -> v1): no newly added required permissions
        let downgrade = diff_install_permissions(Some(&v2), &v1);
        assert_eq!(downgrade.action, InstallAction::Downgrade);
        assert!(!downgrade.needs_approval);
        assert_eq!(downgrade.added_optional_capabilities, vec!["shell.reveal"]);

        // Reinstall (v1 -> v1): nothing new
        let reinstall = diff_install_permissions(Some(&v1), &v1);
        assert_eq!(reinstall.action, InstallAction::Reinstall);
        assert!(!reinstall.needs_approval);
        assert!(reinstall.groups.is_empty());

        // Coarse JSON entry point round-trip
        let req = serde_json::json!({
            "prevManifest": v1,
            "nextManifest": v2,
        })
        .to_string();
        let diff_json = diff_plugin_permissions_json(&req).unwrap();
        let parsed: ApprovalDiff = serde_json::from_str(&diff_json).unwrap();
        assert_eq!(parsed, upgrade);
    }

    #[test]
    fn semver_compare_parity() {
        assert_eq!(semver_compare("1.2.0", "1.10.0"), Ordering::Less);
        assert_eq!(semver_compare("2.0.0", "2.0"), Ordering::Equal);
        assert_eq!(
            semver_compare("1.0.0-beta.2", "1.0.0-beta.10"),
            Ordering::Less
        );
        assert_eq!(semver_compare("1.0.0", "1.0.0-rc.1"), Ordering::Greater);
        assert_eq!(semver_compare("1.0.0+build5", "1.0.0"), Ordering::Equal);
    }

    #[test]
    fn dotless_and_intranet_suffix_hosts_are_private() {
        for h in [
            "intranet",
            "fileserver",
            "nas.lan",
            "x.home.arpa",
            "a.corp",
            "a.intranet",
            "a.localdomain",
        ] {
            assert!(is_private_host(h), "{h}");
        }
        for h in [
            "192.0.2.1",
            "198.51.100.7",
            "203.0.113.9",
            "100.64.0.1",
            "0.1.2.3",
        ] {
            assert!(is_private_host(h), "{h}");
        }
        assert!(!is_private_host("example.com"));
    }

    #[test]
    fn wildcards_over_public_suffixes_are_high_risk() {
        for e in ["*.com", "*.io", "*.co.uk", "*.ac.uk", "*.github.io"] {
            assert_eq!(net_host_tier(e).unwrap(), RiskTier::High, "{e}");
        }
        assert_eq!(net_host_tier("*.example.com").unwrap(), RiskTier::Medium);
        assert_eq!(
            net_host_tier("api.example.co.uk").unwrap(),
            RiskTier::Medium
        );
    }
}
