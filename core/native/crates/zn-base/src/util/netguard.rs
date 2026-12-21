//! SSRF / private-network guard and public-only HTTP redirect follower.
//!
//! Ported from `core/src/translate/netguard.ts`. Pure Rust and `wasm32-unknown-unknown` clean:
//! OS DNS and HTTP are abstracted behind [`NetResolver`] and [`crate::traits::HttpBackend`].

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::traits::{HttpBackend, HttpRequest, HttpResponse};

/// Classification of a blocked network request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetErrorCode {
    /// Destination is in a private/local range or disallowed scheme.
    Blocked,
    /// Hostname failed to resolve or returned no addresses.
    Dns,
}

/// Error returned when a destination is blocked by policy or fails DNS resolution.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct NetBlockedError {
    pub code: NetErrorCode,
    pub message: String,
}

impl NetBlockedError {
    pub fn blocked(message: impl Into<String>) -> Self {
        Self {
            code: NetErrorCode::Blocked,
            message: message.into(),
        }
    }

    pub fn dns(message: impl Into<String>) -> Self {
        Self {
            code: NetErrorCode::Dns,
            message: message.into(),
        }
    }
}

impl From<NetBlockedError> for CoreError {
    fn from(err: NetBlockedError) -> Self {
        let code = match err.code {
            NetErrorCode::Blocked => "blocked",
            NetErrorCode::Dns => "dns",
        };
        CoreError::http_code(403, code, err.message)
    }
}

// ------------------------------------------------------------------------------------------------ names and literals

/// Lowercase, no brackets, no trailing dots: the canonical form used for all comparisons.
pub fn normalize_host(host: &str) -> String {
    let trimmed = host
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .to_lowercase();
    let s = trimmed.strip_prefix('[').unwrap_or(&trimmed);
    let s = s.strip_suffix(']').unwrap_or(s);
    s.trim_end_matches('.').to_string()
}

/// Parses a strict dotted-decimal IPv4 literal (no leading zeros, octets `0..=255`).
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.split('.');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    let p3 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let parse_octet = |part: &str| -> Option<u8> {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        let val: u16 = part.parse().ok()?;
        u8::try_from(val).ok()
    };

    Some([
        parse_octet(p0)?,
        parse_octet(p1)?,
        parse_octet(p2)?,
        parse_octet(p3)?,
    ])
}

/// Parses an IPv6 literal into 16 bytes. Accepts `::` compression, dotted IPv4 tails, and a `%zone` suffix (ignored).
pub fn parse_ipv6(input: &str) -> Option<[u8; 16]> {
    let s = input.split_once('%').map(|(a, _)| a).unwrap_or(input);
    if !s.contains(':') {
        return None;
    }

    let rewritten: String;
    let s = if s.contains('.') {
        let c = s.rfind(':')?;
        let v4 = parse_ipv4(&s[c + 1..])?;
        let hi = u16::from_be_bytes([v4[0], v4[1]]);
        let lo = u16::from_be_bytes([v4[2], v4[3]]);
        rewritten = format!("{}{hi:x}:{lo:x}", &s[..=c]);
        rewritten.as_str()
    } else {
        s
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

    let fill = 8isize - (head.len() as isize) - (tail.len() as isize);
    if halves.len() == 2 {
        if fill < 1 {
            return None;
        }
    } else if fill != 0 {
        return None;
    }

    let fill_count = if halves.len() == 2 {
        fill as usize
    } else {
        0
    };

    let mut out = [0u8; 16];
    let mut idx = 0usize;
    for g in head
        .into_iter()
        .chain(std::iter::repeat_n("0", fill_count))
        .chain(tail)
    {
        if g.is_empty() || g.len() > 4 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u16::from_str_radix(g, 16).ok()?;
        out[idx] = (n >> 8) as u8;
        out[idx + 1] = (n & 0xff) as u8;
        idx += 2;
    }

    Some(out)
}

/// Returns `true` when `host` is an IPv4 or IPv6 literal (after normalization).
pub fn is_ip_literal(host: &str) -> bool {
    let h = normalize_host(host);
    h.contains(':') || parse_ipv4(&h).is_some()
}

/// Returns `true` when the last label looks like a number (`0.0.1`, `0x7f`, `2130706433`).
pub fn is_numeric_like(host: &str) -> bool {
    let h = normalize_host(host);
    let last = h.rsplit('.').next().unwrap_or("");
    if last.is_empty() {
        return false;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = last.strip_prefix("0x") {
        return hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Returns `true` for local/internal special-use domain names.
pub fn is_private_name(host: &str) -> bool {
    let h = normalize_host(host);
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
}

// ------------------------------------------------------------------------------------------------ classification

fn private_v4(b: [u8; 4]) -> bool {
    let [a, c, d, _] = b;
    a == 0 // "this network", includes 0.0.0.0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&c)) // carrier-grade NAT
        || (a == 169 && c == 254)
        || (a == 172 && (16..=31).contains(&c))
        || (a == 192 && c == 168)
        || (a == 192 && c == 0 && d == 0) // IETF protocol assignments
        || (a == 198 && (c == 18 || c == 19)) // benchmarking
        || a >= 224 // multicast, reserved, broadcast
}

/// Extracts an embedded IPv4 address from IPv6 mapped (`::ffff:a.b.c.d`), compatible (`::a.b.c.d`),
/// SIIT (`::ffff:0:a.b.c.d`), NAT64 (`64:ff9b::/96`), or 6to4 (`2002::/16`) addresses.
pub fn embedded_v4(b: &[u8; 16]) -> Option<[u8; 4]> {
    let zero = |from: usize, to: usize| b[from..to].iter().all(|&x| x == 0);
    if zero(0, 10) && b[10] == 0xff && b[11] == 0xff {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    if zero(0, 12) {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    if zero(0, 8) && b[8] == 0xff && b[9] == 0xff && b[10] == 0 && b[11] == 0 {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    if b[0] == 0 && b[1] == 0x64 && b[2] == 0xff && b[3] == 0x9b && zero(4, 12) {
        return Some([b[12], b[13], b[14], b[15]]);
    }
    if b[0] == 0x20 && b[1] == 0x02 {
        return Some([b[2], b[3], b[4], b[5]]);
    }
    None
}

fn private_v6(b: &[u8; 16]) -> bool {
    if let Some(v4) = embedded_v4(b) {
        return private_v4(v4);
    }
    if (b[0] & 0xfe) == 0xfc {
        return true; // fc00::/7 unique local
    }
    if b[0] == 0xfe && (b[1] & 0x80) != 0 {
        return true; // fe80::/10 link-local and fec0::/10 site-local
    }
    if b[0] == 0xff {
        return true; // multicast
    }
    if b[0] == 0 && b[1] == 0x64 && b[2] == 0xff && b[3] == 0x9b && b[4] == 0 && b[5] == 1 {
        return true; // 64:ff9b:1::/48 local-use NAT64
    }
    if b[0] == 1 && b[1..8].iter().all(|&x| x == 0) {
        return true; // 100::/64 discard-only
    }
    false
}

/// Returns `true` if `address` is a non-global IP literal (or unparseable as an IP address).
pub fn is_private_address(address: &str) -> bool {
    let h = normalize_host(address);
    if let Some(v4) = parse_ipv4(&h) {
        return private_v4(v4);
    }
    match parse_ipv6(&h) {
        Some(v6) => private_v6(&v6),
        None => true,
    }
}

/// Returns `true` if a host string is a private name, private IP literal, or numeric-like host.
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
    is_numeric_like(&h)
}

/// Returns `true` for `127/8`, `0/8`, `::1`, or `::` in any spelling (direct or embedded IPv4-in-IPv6).
pub fn is_loopback_or_unspecified(address: &str) -> bool {
    let h = normalize_host(address);
    let b = parse_ipv4(&h).or_else(|| parse_ipv6(&h).and_then(|v6| embedded_v4(&v6)));
    matches!(b, Some(v4) if v4[0] == 127 || v4[0] == 0)
}

fn format_key(bytes: &[u8], is_v6: bool) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str(if is_v6 { "6:" } else { "4:" });
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Canonical hex keys (`4:<8hex>` / `6:<32hex>`) for matching interface addresses across v4-in-v6 spellings.
pub fn address_keys(address: &str) -> Vec<String> {
    let h = normalize_host(address);
    if let Some(v4) = parse_ipv4(&h) {
        return vec![format_key(&v4, false)];
    }
    let Some(v6) = parse_ipv6(&h) else {
        return Vec::new();
    };
    if let Some(inner) = embedded_v4(&v6) {
        vec![format_key(&v6, true), format_key(&inner, false)]
    } else {
        vec![format_key(&v6, true)]
    }
}

/// Returns `true` if `address` matches any of `own_interfaces` (in any v4-in-v6 spelling).
pub fn is_own_address<S: AsRef<str>>(address: &str, own_interfaces: &[S]) -> bool {
    let addr_keys = address_keys(address);
    if addr_keys.is_empty() {
        return false;
    }
    own_interfaces.iter().any(|iface| {
        let iface_keys = address_keys(iface.as_ref());
        addr_keys.iter().any(|k| iface_keys.contains(k))
    })
}

// ------------------------------------------------------------------------------------------------ DNS

/// Portable DNS resolver and local-interface provider.
pub trait NetResolver {
    /// Resolves `host` to a list of IP address strings, or returns an error message on DNS failure.
    fn resolve(&self, host: &str) -> Result<Vec<String>, String>;

    /// Returns this machine's own interface addresses (for [`is_own_address`] checks).
    fn own_addresses(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Native system DNS resolver backed by `std::net::ToSocketAddrs`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone)]
pub struct SystemResolver {
    pub own_addrs: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl NetResolver for SystemResolver {
    fn resolve(&self, host: &str) -> Result<Vec<String>, String> {
        use std::net::ToSocketAddrs;
        let addrs = (host, 0u16)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for sa in addrs {
            let ip = sa.ip().to_string();
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
        Ok(out)
    }

    fn own_addresses(&self) -> Vec<String> {
        self.own_addrs.clone()
    }
}

/// Returns the addresses to connect to for `host`: the literal itself, or what DNS answers.
pub fn resolve_addresses(
    host: &str,
    resolver: &dyn NetResolver,
) -> Result<Vec<String>, NetBlockedError> {
    let h = normalize_host(host);
    if is_ip_literal(&h) {
        return Ok(vec![h]);
    }
    let out = resolver.resolve(&h).map_err(NetBlockedError::dns)?;
    if out.is_empty() {
        return Err(NetBlockedError::dns(format!("{h} has no address")));
    }
    Ok(out)
}

/// Resolves `host` and verifies every returned address is public and not an own interface address.
pub fn resolve_public(
    host: &str,
    resolver: &dyn NetResolver,
) -> Result<Vec<String>, NetBlockedError> {
    let h = normalize_host(host);
    if is_private_name(&h) {
        return Err(NetBlockedError::blocked(format!("{h} is a local name")));
    }
    let addrs = resolve_addresses(&h, resolver)?;
    let own = resolver.own_addresses();
    for a in &addrs {
        if is_private_address(a) {
            return Err(NetBlockedError::blocked(format!(
                "{h} is, or resolves to, a private or local address"
            )));
        }
        if is_own_address(a, &own) {
            return Err(NetBlockedError::blocked(format!(
                "{h} resolves to an address of this machine"
            )));
        }
    }
    Ok(addrs)
}

/// Resolves a host the person named themselves in settings: local addresses are fine, an
/// address of this computer is not.
pub fn resolve_trusted(
    host: &str,
    resolver: &dyn NetResolver,
) -> Result<Vec<String>, NetBlockedError> {
    let h = normalize_host(host);
    let addrs = resolve_addresses(&h, resolver)?;
    let own = resolver.own_addresses();
    if h == "localhost"
        || h.ends_with(".localhost")
        || addrs
            .iter()
            .any(|a| is_loopback_or_unspecified(a) || is_own_address(a, &own))
    {
        return Err(NetBlockedError::blocked(format!(
            "{h} resolves to an address of this machine"
        )));
    }
    Ok(addrs)
}

// ------------------------------------------------------------------------------------------------ URL & pinning

/// Minimal WHATWG/RFC-3986 URL representation for HTTP(S) pinning and redirect resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub userinfo: Option<String>,
    pub hostname: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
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
        return u64::from_str_radix(&part[1..], 8).ok();
    }
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Canonicalizes WHATWG IPv4-number hostnames (e.g. `0x7f.1`, `2130706433`, `0177.0.0.1`) to `a.b.c.d`.
/// Returns `Ok(Some(ipv4))` if IPv4, `Ok(None)` if domain name, or `Err` if malformed numeric IPv4.
fn canonicalize_host_ipv4(host_lower: &str) -> Result<Option<String>, String> {
    let mut parts: Vec<&str> = host_lower.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let last = *parts.last().unwrap();
    if parse_whatwg_ipv4_number(last).is_none() {
        return Ok(None);
    }
    if parts.len() > 4 {
        return Err(format!("invalid IPv4 host: {host_lower}"));
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        let n = parse_whatwg_ipv4_number(p)
            .ok_or_else(|| format!("invalid IPv4 host: {host_lower}"))?;
        nums.push(n);
    }
    let n = nums.len();
    for &item in &nums[..n - 1] {
        if item > 255 {
            return Err(format!("invalid IPv4 host: {host_lower}"));
        }
    }
    let max_last: u64 = 1u64 << (8 * (5 - n));
    if nums[n - 1] >= max_last {
        return Err(format!("invalid IPv4 host: {host_lower}"));
    }
    let mut addr = nums[n - 1] as u32;
    for (i, &item) in nums[..n - 1].iter().enumerate() {
        addr += (item as u32) << (8 * (3 - i));
    }
    let octets = addr.to_be_bytes();
    Ok(Some(format!(
        "{}.{}.{}.{}",
        octets[0], octets[1], octets[2], octets[3]
    )))
}

fn parse_host_and_port(authority_host: &str, scheme: &str) -> Result<(String, Option<u16>), String> {
    if authority_host.is_empty() {
        return Err("empty host".to_string());
    }
    let (raw_host, raw_port) = if authority_host.starts_with('[') {
        let close = authority_host
            .find(']')
            .ok_or_else(|| "unclosed IPv6 host".to_string())?;
        let inner = &authority_host[1..close];
        if parse_ipv6(inner).is_none() {
            return Err(format!("invalid IPv6 host: {authority_host}"));
        }
        let rest = &authority_host[close + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(p) = rest.strip_prefix(':') {
            Some(p)
        } else {
            return Err(format!("invalid host/port: {authority_host}"));
        };
        (format!("[{}]", inner.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = authority_host.rsplit_once(':') {
        if h.contains(':') {
            return Err(format!("invalid host: {authority_host}"));
        }
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (authority_host.to_ascii_lowercase(), None)
    };

    if raw_host.is_empty() {
        return Err("empty hostname".to_string());
    }

    let hostname = if raw_host.starts_with('[') {
        raw_host
    } else if let Some(v4) = canonicalize_host_ipv4(&raw_host)? {
        v4
    } else {
        raw_host
    };

    let port = match raw_port {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid port: {p}"));
            }
            let parsed: u16 = p.parse().map_err(|_| format!("invalid port: {p}"))?;
            if default_port(scheme) == Some(parsed) {
                None
            } else {
                Some(parsed)
            }
        }
    };

    Ok((hostname, port))
}

/// Resolves `.` and `..` segments as WHATWG URL parsing does. Empty segments stay, so a path such as
/// `/works/https://doi.org/x` keeps its `//`.
fn remove_dot_segments(path: &str) -> String {
    let body = path.strip_prefix('/').unwrap_or(path);
    let segments: Vec<&str> = body.split('/').collect();
    let last = segments.len() - 1;
    let mut stack: Vec<&str> = Vec::with_capacity(segments.len());
    for (i, seg) in segments.into_iter().enumerate() {
        match seg {
            "." | ".." => {
                if seg == ".." {
                    stack.pop();
                }
                // A final `.` or `..` leaves the path ending in a slash.
                if i == last {
                    stack.push("");
                }
            }
            other => stack.push(other),
        }
    }
    format!("/{}", stack.join("/"))
}

fn split_scheme(input: &str) -> Option<(&str, &str)> {
    let colon = input.find(':')?;
    let scheme = &input[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme, &input[colon + 1..]))
}

impl ParsedUrl {
    /// Parses an absolute URL string.
    pub fn parse(input: &str) -> Result<Self, String> {
        let cleaned: String = input
            .trim_matches(|c: char| c <= ' ')
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();

        let (scheme_raw, after_colon) =
            split_scheme(&cleaned).ok_or_else(|| format!("missing scheme in URL: {input}"))?;
        let scheme = scheme_raw.to_ascii_lowercase();

        let (userinfo, hostname, port, tail) = if let Some(rest) = after_colon.strip_prefix("//") {
            let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..auth_end];
            let tail = &rest[auth_end..];

            let (userinfo, host_port) = match authority.rsplit_once('@') {
                Some((u, hp)) => (Some(u.to_string()), hp),
                None => (None, authority),
            };
            let (hostname, port) = if host_port.is_empty() && scheme != "http" && scheme != "https"
            {
                (String::new(), None)
            } else {
                parse_host_and_port(host_port, &scheme)?
            };
            (userinfo, hostname, port, tail)
        } else if scheme != "http" && scheme != "https" {
            (None, String::new(), None, after_colon)
        } else {
            return Err(format!("URL missing authority '//': {input}"));
        };

        let (path_and_query, fragment) = match tail.find('#') {
            Some(idx) => (&tail[..idx], Some(tail[idx + 1..].to_string())),
            None => (tail, None),
        };
        let (raw_path, query) = match path_and_query.find('?') {
            Some(idx) => (&path_and_query[..idx], Some(path_and_query[idx + 1..].to_string())),
            None => (path_and_query, None),
        };

        let path = if raw_path.is_empty() {
            "/".to_string()
        } else {
            remove_dot_segments(raw_path)
        };

        Ok(Self {
            scheme,
            userinfo,
            hostname,
            port,
            path,
            query,
            fragment,
        })
    }

    /// Resolves a redirect/reference URL relative to `self` (RFC 3986 / WHATWG `new URL(loc, base)`).
    pub fn resolve(&self, reference: &str) -> Result<Self, String> {
        let cleaned: String = reference
            .trim_matches(|c: char| c <= ' ')
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();

        if split_scheme(&cleaned).is_some() {
            return Self::parse(&cleaned);
        }
        if cleaned.starts_with("//") {
            return Self::parse(&format!("{}:{cleaned}", self.scheme));
        }
        if cleaned.is_empty() {
            let mut copy = self.clone();
            copy.fragment = None;
            return Ok(copy);
        }

        let mut next = self.clone();
        if let Some(frag) = cleaned.strip_prefix('#') {
            next.fragment = Some(frag.to_string());
            return Ok(next);
        }

        let (before_frag, frag) = match cleaned.find('#') {
            Some(idx) => (&cleaned[..idx], Some(cleaned[idx + 1..].to_string())),
            None => (cleaned.as_str(), None),
        };
        next.fragment = frag;

        if let Some(q) = before_frag.strip_prefix('?') {
            next.query = Some(q.to_string());
            return Ok(next);
        }

        let (rel_path, query) = match before_frag.find('?') {
            Some(idx) => (&before_frag[..idx], Some(before_frag[idx + 1..].to_string())),
            None => (before_frag, None),
        };
        next.query = query;

        if rel_path.starts_with('/') {
            next.path = remove_dot_segments(rel_path);
        } else if !rel_path.is_empty() {
            let base_dir = match self.path.rfind('/') {
                Some(idx) => &self.path[..=idx],
                None => "/",
            };
            next.path = remove_dot_segments(&format!("{base_dir}{rel_path}"));
        }

        Ok(next)
    }

    /// Returns `hostname` or `hostname:port` (matching `URL.host`).
    pub fn host(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.hostname),
            None => self.hostname.clone(),
        }
    }

    /// Returns `scheme://host` (matching `URL.origin` for `http`/`https`).
    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme, self.host())
    }

    /// Returns the serialized URL string (matching `URL.href`).
    pub fn href(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.scheme);
        out.push_str("://");
        if let Some(u) = &self.userinfo {
            out.push_str(u);
            out.push('@');
        }
        out.push_str(&self.host());
        out.push_str(&self.path);
        if let Some(q) = &self.query {
            out.push('?');
            out.push_str(q);
        }
        if let Some(f) = &self.fragment {
            out.push('#');
            out.push_str(f);
        }
        out
    }
}

impl fmt::Display for ParsedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.href())
    }
}

/// Request headers that may follow a redirect to another origin.
const CROSS_ORIGIN_SAFE_HEADERS: &[&str] = &["accept", "accept-language", "user-agent"];
const MAX_PUBLIC_REDIRECTS: usize = 8;

/// Sends `request`, whose address came from a web page or a request, to public hosts only. Every
/// hop is checked before it is sent: `http`/`https` with no user name, not a local or private
/// name or address, and no HTTPS to HTTP redirect. Only plain headers follow a redirect to
/// another origin. The answer carries `x-zinc-final-url`.
///
/// `http` must not follow redirects itself, and should refuse to connect to private addresses:
/// the name checked here is looked up again when the connection is made.
pub fn send_public(
    request: HttpRequest,
    resolver: &dyn NetResolver,
    http: &dyn HttpBackend,
) -> Result<HttpResponse, CoreError> {
    send_public_trusting(request, resolver, http, &[])
}

/// [`send_public`] which also reaches the hosts in `trusted` when they are on the local
/// network: names the person typed into settings, as [`normalize_host`] writes them. Only
/// those exact names, checked at every hop, and never this computer.
pub fn send_public_trusting(
    mut request: HttpRequest,
    resolver: &dyn NetResolver,
    http: &dyn HttpBackend,
    trusted: &[String],
) -> Result<HttpResponse, CoreError> {
    let refused = |why: &str| CoreError::InvalidInput(why.to_owned());
    let mut url = ParsedUrl::parse(&request.url).map_err(|_| refused("Unsafe web address"))?;
    for _ in 0..=MAX_PUBLIC_REDIRECTS {
        if !matches!(url.scheme.as_str(), "https" | "http") || url.userinfo.is_some() {
            return Err(refused("Unsafe web address"));
        }
        if trusted.contains(&normalize_host(&url.hostname)) {
            resolve_trusted(&url.hostname, resolver)?;
        } else if is_private_host(&url.hostname) {
            return Err(refused("Unsafe web address"));
        } else {
            resolve_public(&url.hostname, resolver)?;
        }
        request.url = url.href();
        let mut response = http.send(request.clone())?;
        let location = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.clone());
        if matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = location
        {
            let next = url
                .resolve(&location)
                .map_err(|_| refused("Invalid redirect URL"))?;
            if url.scheme == "https" && next.scheme != "https" {
                return Err(refused("Refused HTTPS to HTTP redirect"));
            }
            if next.origin() != url.origin() {
                request.headers.retain(|name, _| {
                    CROSS_ORIGIN_SAFE_HEADERS
                        .iter()
                        .any(|safe| name.eq_ignore_ascii_case(safe))
                });
            }
            let becomes_get = response.status == 303
                || (matches!(response.status, 301 | 302)
                    && request.method.eq_ignore_ascii_case("POST"));
            if becomes_get && !request.method.eq_ignore_ascii_case("HEAD") {
                request.method = "GET".to_owned();
                request.body = None;
            }
            url = next;
            continue;
        }
        response
            .headers
            .insert("x-zinc-final-url".to_owned(), url.href());
        return Ok(response);
    }
    Err(CoreError::Io("Too many HTTP redirects".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};

    struct MockResolver {
        answers: HashMap<String, Result<Vec<String>, String>>,
        own: Vec<String>,
        lookups: RefCell<Vec<String>>,
    }

    impl MockResolver {
        fn new(answers: HashMap<String, Result<Vec<String>, String>>) -> Self {
            Self {
                answers,
                own: Vec::new(),
                lookups: RefCell::new(Vec::new()),
            }
        }
    }

    impl NetResolver for MockResolver {
        fn resolve(&self, host: &str) -> Result<Vec<String>, String> {
            self.lookups.borrow_mut().push(host.to_string());
            match self.answers.get(host) {
                Some(Ok(addrs)) => Ok(addrs.clone()),
                Some(Err(e)) => Err(e.clone()),
                None => Err(format!("ENOTFOUND {host}")),
            }
        }

        fn own_addresses(&self) -> Vec<String> {
            self.own.clone()
        }
    }

    struct FnResolver<F: Fn(&str) -> Result<Vec<String>, String>>(F);
    impl<F: Fn(&str) -> Result<Vec<String>, String>> NetResolver for FnResolver<F> {
        fn resolve(&self, host: &str) -> Result<Vec<String>, String> {
            (self.0)(host)
        }
    }

    #[test]
    fn classifier_private_and_public_addresses() {
        for a in [
            "127.0.0.1",
            "::1",
            "::",
            "::ffff:7f00:1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "fe80::1%eth0",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "192.0.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "64:ff9b:1::1",
            "100::1",
            "not an address",
        ] {
            assert!(is_private_address(a), "expected private for {a}");
        }
        for a in [
            "8.8.8.8",
            "2606:4700::1111",
            "::ffff:808:808",
            "64:ff9b::808:808",
            "100.63.255.255",
            "172.32.0.1",
            "192.0.2.1",
        ] {
            assert!(!is_private_address(a), "expected public for {a}");
        }
    }

    #[test]
    fn loopback_and_unspecified_all_spellings() {
        for a in [
            "127.0.0.1",
            "127.9.9.9",
            "0.0.0.0",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:7f00:1",
            "::ffff:0:7f00:1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
        ] {
            assert!(
                is_loopback_or_unspecified(a),
                "expected loopback/unspecified for {a}"
            );
        }
        for a in ["8.8.8.8", "10.0.0.1", "192.168.1.1", "fe80::1", "::ffff:808:808"] {
            assert!(
                !is_loopback_or_unspecified(a),
                "expected non-loopback for {a}"
            );
        }
    }

    #[test]
    fn own_address_v4_in_v6_spellings() {
        let mine = ["192.0.2.42", "2001:db8::1"];
        assert!(is_own_address("192.0.2.42", &mine));
        assert!(is_own_address("::ffff:192.0.2.42", &mine));
        assert!(is_own_address("::ffff:c000:22a", &mine));
        assert!(is_own_address("2001:0db8:0000:0000:0000:0000:0000:0001", &mine));
        assert!(!is_own_address("8.8.8.8", &mine));
    }

    #[test]
    fn parse_ipv4_and_ipv6_edge_cases() {
        assert_eq!(parse_ipv4("127.0.0.1"), Some([127, 0, 0, 1]));
        assert_eq!(parse_ipv4("0.0.0.0"), Some([0, 0, 0, 0]));
        assert_eq!(parse_ipv4("01.0.0.1"), None);
        assert_eq!(parse_ipv4("256.0.0.1"), None);
        assert_eq!(parse_ipv4("127.0.0.1."), None);
        assert_eq!(parse_ipv4(" 127.0.0.1"), None);

        assert_eq!(parse_ipv6("::1"), Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(parse_ipv6("::1%eth0"), Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(parse_ipv6("1::2::3"), None);
        assert_eq!(parse_ipv6("1:2:3:4:5:6:7:8:9"), None);
        assert_eq!(parse_ipv6("::ffff:127.0.0.1"), parse_ipv6("::ffff:7f00:1"));
    }

    #[test]
    fn numeric_like_and_private_host() {
        assert!(is_numeric_like("2130706433"));
        assert!(is_numeric_like("0x7f.1"));
        assert!(is_numeric_like("0x"));
        assert!(!is_numeric_like("example.com"));
        assert!(!is_numeric_like(""));

        assert!(is_private_host("localhost"));
        assert!(is_private_host("x.localhost."));
        assert!(is_private_host("nas.local"));
        assert!(is_private_host("db.internal"));
        assert!(is_private_host("0x7f.1"));
        assert!(is_private_host("2130706433"));
        assert!(is_private_host("[::1]"));
        assert!(!is_private_host("mixed.test"));
    }

    #[test]
    fn resolve_public_checks_every_address_and_own_addrs() {
        let mut answers = HashMap::new();
        answers.insert(
            "pub.test".to_string(),
            Ok(vec![
                "93.184.216.34".to_string(),
                "2606:2800:220:1:248:1893:25c8:1946".to_string(),
            ]),
        );
        answers.insert(
            "mixed.test".to_string(),
            Ok(vec!["93.184.216.34".to_string(), "127.0.0.1".to_string()]),
        );
        answers.insert(
            "mixed6.test".to_string(),
            Ok(vec!["93.184.216.34".to_string(), "::ffff:7f00:1".to_string()]),
        );
        answers.insert("private.test".to_string(), Ok(vec!["10.1.2.3".to_string()]));
        answers.insert("empty.test".to_string(), Ok(vec![]));
        answers.insert("own.test".to_string(), Ok(vec!["198.51.100.99".to_string()]));

        let mut resolver = MockResolver::new(answers);
        resolver.own = vec!["198.51.100.99".to_string()];

        assert_eq!(
            resolve_public("pub.test", &resolver).unwrap(),
            vec!["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"]
        );
        assert_eq!(
            resolve_public("PUB.test.", &resolver).unwrap(),
            vec!["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"]
        );

        for h in [
            "mixed.test",
            "mixed6.test",
            "private.test",
            "own.test",
            "localhost",
            "x.localhost",
            "nas.local",
            "db.internal",
            "127.0.0.1",
            "[::1]",
            "[::ffff:7f00:1]",
            "169.254.169.254",
        ] {
            let err = resolve_public(h, &resolver).unwrap_err();
            assert_eq!(err.code, NetErrorCode::Blocked, "for {h}");
        }

        assert_eq!(
            resolve_public("empty.test", &resolver).unwrap_err().code,
            NetErrorCode::Dns
        );
        assert_eq!(
            resolve_public("nx.test", &resolver).unwrap_err().code,
            NetErrorCode::Dns
        );
        assert_eq!(
            resolve_public("8.8.8.8", &resolver).unwrap(),
            vec!["8.8.8.8"]
        );
        assert!(!is_private_host("mixed.test"));
    }

    #[test]
    fn paths_keep_empty_segments_and_resolve_dots_like_whatwg() {
        let href = |s: &str| ParsedUrl::parse(s).unwrap().href();
        assert_eq!(
            href("https://api.openalex.org/works/https://doi.org/10.1234%2Fx"),
            "https://api.openalex.org/works/https://doi.org/10.1234%2Fx"
        );
        assert_eq!(href("https://a.test/x/./y/../z"), "https://a.test/x/z");
        assert_eq!(href("https://a.test/x/y/.."), "https://a.test/x/");
        assert_eq!(href("https://a.test/x/."), "https://a.test/x/");
        assert_eq!(href("https://a.test/../.."), "https://a.test/");
        assert_eq!(href("https://a.test"), "https://a.test/");
        assert_eq!(href("https://a.test/a/"), "https://a.test/a/");
    }

    #[test]
    fn send_public_refuses_private_targets_downgrades_and_cross_origin_credentials() {
        struct Redirects(RefCell<Vec<(String, bool)>>);
        impl HttpBackend for Redirects {
            fn send(&self, req: HttpRequest) -> Result<HttpResponse, CoreError> {
                self.0
                    .borrow_mut()
                    .push((req.url.clone(), req.headers.contains_key("x-api-key")));
                let location = match req.url.as_str() {
                    "https://api.example/article" => Some("https://files.example/article"),
                    "https://files.example/article" => Some("http://127.0.0.1/secret"),
                    "https://example.org/downgrade" => Some("http://example.org/plain"),
                    _ => None,
                };
                Ok(HttpResponse {
                    status: if location.is_some() { 302 } else { 200 },
                    headers: location
                        .map(|to| BTreeMap::from([("Location".to_owned(), to.to_owned())]))
                        .unwrap_or_default(),
                    body: Vec::new(),
                })
            }
        }
        let resolver = FnResolver(|_: &str| Ok(vec!["93.184.216.34".to_owned()]));
        let send = |url: &str, http: &Redirects| {
            let request = HttpRequest {
                method: "GET".to_owned(),
                url: url.to_owned(),
                headers: BTreeMap::from([("x-api-key".to_owned(), "secret".to_owned())]),
                body: None,
                timeout_ms: None,
            };
            send_public(request, &resolver, http)
        };

        let http = Redirects(RefCell::new(Vec::new()));
        assert!(send("http://127.0.0.1/", &http).is_err());
        assert!(send("http://192.168.0.1/admin", &http).is_err());
        assert!(send("file:///etc/passwd", &http).is_err());
        assert!(http.0.borrow().is_empty(), "nothing private was sent");
        assert!(send("https://example.org/downgrade", &http).is_err());
        assert!(send("https://api.example/article", &http).is_err());
        assert_eq!(
            http.0.borrow()[1..],
            [
                ("https://api.example/article".to_owned(), true),
                ("https://files.example/article".to_owned(), false),
            ]
        );

        let ok = send("https://public.example/page", &http).expect("public page");
        assert_eq!(ok.headers["x-zinc-final-url"], "https://public.example/page");
    }

    #[test]
    fn trusted_hosts_reach_the_local_network_at_every_hop_but_never_this_computer() {
        struct Redirects(RefCell<Vec<String>>);
        impl HttpBackend for Redirects {
            fn send(&self, req: HttpRequest) -> Result<HttpResponse, CoreError> {
                self.0.borrow_mut().push(req.url.clone());
                let location = match req.url.as_str() {
                    "http://proxy.lan/a" => Some("http://resolver.lan/b"),
                    "http://proxy.lan/out" => Some("http://other.lan/b"),
                    "http://proxy.lan/self" => Some("http://127.0.0.1/secret"),
                    _ => None,
                };
                Ok(HttpResponse {
                    status: if location.is_some() { 302 } else { 200 },
                    headers: location
                        .map(|to| BTreeMap::from([("Location".to_owned(), to.to_owned())]))
                        .unwrap_or_default(),
                    body: Vec::new(),
                })
            }
        }
        let resolver = FnResolver(|host: &str| {
            Ok(vec![if host == "loop.lan" { "127.0.0.1" } else { "192.168.1.20" }.to_owned()])
        });
        let trusted: Vec<String> = ["proxy.lan", "resolver.lan", "loop.lan", "127.0.0.1", "localhost"]
            .map(str::to_owned)
            .to_vec();
        let send = |url: &str, http: &Redirects| {
            let request = HttpRequest {
                method: "GET".to_owned(),
                url: url.to_owned(),
                headers: BTreeMap::new(),
                body: None,
                timeout_ms: None,
            };
            send_public_trusting(request, &resolver, http, &trusted)
        };
        let http = Redirects(RefCell::new(Vec::new()));
        assert!(send("http://proxy.lan/a", &http).is_ok());
        assert_eq!(*http.0.borrow(), ["http://proxy.lan/a", "http://resolver.lan/b"]);
        http.0.borrow_mut().clear();
        for url in [
            "http://other.lan/",
            "http://sub.proxy.lan/",
            "http://loop.lan/",
            "http://127.0.0.1/",
            "http://localhost/",
            "http://[::1]/",
        ] {
            assert!(send(url, &http).is_err(), "{url}");
        }
        assert!(http.0.borrow().is_empty(), "nothing refused was sent");
        assert!(send("http://proxy.lan/out", &http).is_err());
        assert!(send("http://proxy.lan/self", &http).is_err());
        assert_eq!(*http.0.borrow(), ["http://proxy.lan/out", "http://proxy.lan/self"]);
        assert!(send_public(
            HttpRequest {
                method: "GET".to_owned(),
                url: "http://proxy.lan/a".to_owned(),
                headers: BTreeMap::new(),
                body: None,
                timeout_ms: None,
            },
            &resolver,
            &http,
        )
        .is_err());
    }

    #[test]
    fn malformed_urls_and_unicode_never_panic() {
        for bad in [
            "",
            "://",
            "http://",
            "http://[::1",
            "http://example.com:99999/",
            "http://example.com:abc/",
            "http://a:b:c/",
            "http://[::ffff:127.0.0.1]/\u{0000}🦀",
            "not a url 🦀",
        ] {
            let _ = ParsedUrl::parse(bad);
            let _ = normalize_host(bad);
            let _ = parse_ipv4(bad);
            let _ = parse_ipv6(bad);
            let _ = is_private_address(bad);
            let _ = is_private_host(bad);
            let _ = is_loopback_or_unspecified(bad);
            let _ = is_numeric_like(bad);
        }
    }
}
