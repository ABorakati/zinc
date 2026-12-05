//! HTTP client & cookie jar for `Effect::Http` (`core/src/fulltext/http.ts`).
//!
//! Portable over `zn_base::traits::{HttpBackend, FsBackend, Clock}` so it compiles and runs
//! identically on both native targets and `wasm32-unknown-unknown`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use zn_base::error::CoreError;
use crate::fulltext::host::{HttpReq, OpErr, OpErrKind};
use zn_base::traits::{Clock, FsBackend, HttpBackend, HttpRequest, HttpResponse};
use zn_base::util::netguard::ParsedUrl;

/// Response headers copied into `HttpOk.headers` (lower-case). `set-cookie` is deliberately absent.
pub const RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "content-disposition",
    "content-encoding",
    "location",
    "retry-after",
    "server",
    "cf-mitigated",
    "cf-ray",
    "akamai-grn",
    "refresh",
    "link",
    "x-ratelimit-remaining",
    "www-authenticate",
    "last-modified",
    "etag",
];

pub const DROPPED_REQUEST_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "cookie",
    "connection",
    "accept-encoding",
];

pub const HEADER_VALUE_MAX: usize = 512;
pub const INSPECT_TEXT_MAX: usize = 2 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 10;

const FIREFOX: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
pub const UA_PLAIN: &str = FIREFOX;
pub const UA_DEFAULT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0 zinc/0.1";

/// An error that maps onto `proto::OpErr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    pub kind: OpErrKind,
    pub message: String,
    pub status: Option<u16>,
    pub after_ms: Option<u64>,
}

impl OpError {
    pub fn new(kind: OpErrKind, message: impl Into<String>) -> Self {
        let msg = message.into();
        let final_msg = if msg.is_empty() {
            kind.as_str().to_owned()
        } else {
            msg
        };
        Self {
            kind,
            message: final_msg,
            status: None,
            after_ms: None,
        }
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub fn with_after_ms(mut self, after_ms: u64) -> Self {
        self.after_ms = Some(after_ms);
        self
    }

    pub fn to_op_err(&self) -> OpErr {
        OpErr {
            kind: self.kind,
            message: Some(self.message.clone()),
            after_ms: self.after_ms,
            status: self.status,
        }
    }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OpError {}

// ---------------------------------------------------------------- cookies

#[derive(Debug, Clone)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    expires_ms: Option<i64>,
    from_bridge: bool,
}

/// A cookie from the embedded browser (`browser-bridge.ts BridgeCookie`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    #[serde(default)]
    pub expires: Option<f64>,
}

#[derive(Debug, Default, Clone)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
        }
    }

    /// Merge the embedded browser's cookies. Returns how many cookies were added or replaced.
    pub fn merge(&mut self, foreign: &[ForeignCookie], force: bool, now_ms: i64) -> usize {
        let mut n = 0usize;
        for f in foreign {
            if f.name.is_empty() {
                continue;
            }
            let host_only = !f.domain.starts_with('.');
            let domain = f.domain.trim_start_matches('.').to_ascii_lowercase();
            if domain.is_empty() {
                continue;
            }
            let expires_ms = match f.expires {
                Some(secs) if secs.is_finite() => Some((secs * 1000.0) as i64),
                _ => None,
            };
            if let Some(exp) = expires_ms
                && exp <= now_ms
            {
                continue;
            }
            let path = if f.path.starts_with('/') {
                f.path.clone()
            } else {
                "/".to_owned()
            };
            let c = Cookie {
                name: f.name.clone(),
                value: f.value.clone(),
                domain,
                host_only,
                path,
                secure: f.secure,
                expires_ms,
                from_bridge: true,
            };
            if let Some(idx) = self
                .cookies
                .iter()
                .position(|o| o.name == c.name && o.domain == c.domain && o.path == c.path)
            {
                if !force && !self.cookies[idx].from_bridge {
                    continue;
                }
                self.cookies[idx] = c;
            } else {
                self.cookies.push(c);
            }
            n += 1;
        }
        n
    }

    pub fn size(&self) -> usize {
        self.cookies.len()
    }

    pub fn store(&mut self, url: &str, set_cookies: &[String], now_ms: i64) {
        let Ok(u) = ParsedUrl::parse(url) else {
            return;
        };
        let url_host = u.hostname.to_ascii_lowercase();
        let def_path = default_path(&u.path);

        for raw_header in set_cookies {
            for raw in split_set_cookie_header(raw_header) {
                let mut parts = raw.split(';').map(str::trim);
            let Some(first) = parts.next() else {
                continue;
            };
            let Some(eq) = first.find('=') else {
                continue;
            };
            if eq < 1 {
                continue;
            }
            let mut c = Cookie {
                name: first[..eq].to_owned(),
                value: first[eq + 1..].to_owned(),
                domain: url_host.clone(),
                host_only: true,
                path: def_path.clone(),
                secure: false,
                expires_ms: None,
                from_bridge: false,
            };

            for attr in parts {
                let (k_raw, v) = match attr.find('=') {
                    Some(i) => (&attr[..i], attr[i + 1..].trim()),
                    None => (attr, ""),
                };
                let k = k_raw.trim().to_ascii_lowercase();
                if k == "domain" && !v.is_empty() {
                    let d = v.trim_start_matches('.').to_ascii_lowercase();
                    if url_host == d || url_host.ends_with(&format!(".{d}")) {
                        c.domain = d;
                        c.host_only = false;
                    }
                } else if k == "path" && v.starts_with('/') {
                    c.path = v.to_owned();
                } else if k == "secure" {
                    c.secure = true;
                } else if k == "max-age" {
                    if let Ok(secs) = v.parse::<f64>()
                        && secs.is_finite()
                    {
                        c.expires_ms = Some(now_ms.saturating_add((secs * 1000.0) as i64));
                    }
                } else if k == "expires" && c.expires_ms.is_none() {
                    if let Some(t) = parse_http_date_ms(v) {
                        c.expires_ms = Some(t);
                    }
                }
            }

            self.cookies
                .retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
            if c.expires_ms.is_none_or(|exp| exp > now_ms) {
                self.cookies.push(c);
            }
            }
        }
    }

    pub fn header(&mut self, url: &str, now_ms: i64) -> String {
        let Ok(u) = ParsedUrl::parse(url) else {
            return String::new();
        };
        let host = u.hostname.to_ascii_lowercase();
        let is_https = u.scheme == "https";
        self.cookies
            .retain(|c| c.expires_ms.is_none_or(|exp| exp > now_ms));

        let mut matching: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| {
                if c.host_only {
                    host == c.domain
                } else {
                    host == c.domain || host.ends_with(&format!(".{}", c.domain))
                }
            })
            .filter(|c| u.path.starts_with(&c.path))
            .filter(|c| !c.secure || is_https)
            .collect();

        matching.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
        matching
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }
}

fn default_path(p: &str) -> String {
    match p.rfind('/') {
        Some(i) if i > 0 => p[..i].to_owned(),
        _ => "/".to_owned(),
    }
}

/// Splits a comma-joined `Set-Cookie` header without breaking on commas inside `Expires=Thu, 22 Oct ...`.
fn split_set_cookie_header(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b',' {
            // Check if the remainder begins with `<token>=` before any `;` or `,`
            let rest = raw[i + 1..].trim_start();
            let first_seg = rest.split([';', ',']).next().unwrap_or("");
            let is_new_cookie = first_seg.find('=').is_some_and(|eq| {
                eq > 0
                    && first_seg[..eq]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'))
            });
            if is_new_cookie {
                let piece = raw[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece);
                }
                start = i + 1;
            }
        }
        i += 1;
    }
    let tail = raw[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Pure-Rust HTTP-date parser (RFC 1123, RFC 850, ANSI C asctime, ISO-8601 fallback).
fn parse_http_date_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Strip leading weekday if present ("Wed, ..." or "Wednesday, ...")
    let rest = if let Some(comma) = s.find(',') {
        s[comma + 1..].trim()
    } else {
        s
    };
    // Tokenize by whitespace, '-', ':'
    let tokens: Vec<&str> = rest
        .split(|c: char| c.is_ascii_whitespace() || c == '-')
        .filter(|t| !t.is_empty())
        .collect();

    // Expect either:
    //   day month year HH:MM:SS [tz]   (RFC 1123 / 850)
    //   month day HH:MM:SS year        (asctime)
    let (day, month, year, time_str) = if tokens.len() >= 4 && tokens[0].bytes().all(|b| b.is_ascii_digit()) {
        let day: u32 = tokens[0].parse().ok()?;
        let month = parse_month(tokens[1])?;
        let mut year: i64 = tokens[2].parse().ok()?;
        if tokens[2].len() == 2 {
            year += if year >= 70 { 1900 } else { 2000 };
        }
        (day, month, year, tokens[3])
    } else if tokens.len() >= 4 {
        let month = parse_month(tokens[0])?;
        let day: u32 = tokens[1].parse().ok()?;
        let year: i64 = tokens[3].parse().ok()?;
        (day, month, year, tokens[2])
    } else {
        return None;
    };

    let mut tparts = time_str.split(':');
    let hour: i64 = tparts.next()?.parse().ok()?;
    let min: i64 = tparts.next()?.parse().ok()?;
    let sec: i64 = tparts.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }
    let days = days_from_civil(year, month, day as i64);
    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec;
    Some(secs * 1000)
}

fn parse_month(s: &str) -> Option<i64> {
    if s.len() < 3 {
        return None;
    }
    match s[..3].to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

/// Howard Hinnant's `days_from_civil` (inverse of `format_iso_utc`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------- client

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub final_url: String,
    pub headers: BTreeMap<String, String>,
    pub bytes: usize,
    pub ms: u64,
    pub body: Option<Vec<u8>>,
    pub path: Option<String>,
    pub error_body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink<'a> {
    Memory,
    File(&'a str),
}

pub struct RequestCtx<'a> {
    pub sink: Sink<'a>,
    pub cancelled: bool,
    pub cookie_source: Option<&'a dyn Fn(&str) -> Vec<ForeignCookie>>,
}

impl<'a> RequestCtx<'a> {
    pub fn memory() -> Self {
        Self {
            sink: Sink::Memory,
            cancelled: false,
            cookie_source: None,
        }
    }

    pub fn file(path: &'a str) -> Self {
        Self {
            sink: Sink::File(path),
            cancelled: false,
            cookie_source: None,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct HttpClient {
    pub jar: CookieJar,
}

impl HttpClient {
    pub fn new() -> Self {
        Self {
            jar: CookieJar::new(),
        }
    }

    pub fn request(
        &mut self,
        req: &HttpReq,
        ctx: RequestCtx<'_>,
        http: &dyn HttpBackend,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
    ) -> Result<RawResponse, OpError> {
        let lower_url = req.url.to_ascii_lowercase();
        if !lower_url.starts_with("http://") && !lower_url.starts_with("https://") {
            return Err(OpError::new(
                OpErrKind::Unsupported,
                "only http(s) URLs are supported",
            ));
        }
        if req.timeout_ms == 0 {
            return Err(OpError::new(
                OpErrKind::Internal,
                "timeout_ms must be positive",
            ));
        }
        if let Sink::File(path) = ctx.sink
            && path.is_empty()
        {
            return Err(OpError::new(
                OpErrKind::Internal,
                "file sink needs a path",
            ));
        }
        if ctx.cancelled {
            return Err(OpError::new(OpErrKind::Cancelled, "cancelled"));
        }

        let max = req.max_bytes;
        let t0 = clock.now_ms();

        let result = self.follow(req, &ctx, http, clock);
        let (res, final_url) = match result {
            Ok(v) => v,
            Err(e) => {
                if let Sink::File(path) = ctx.sink
                    && !path.is_empty()
                {
                    let _ = fs.remove_file(path);
                }
                return Err(e);
            }
        };

        let status = res.status;
        let headers = whitelist(&res.headers);
        let elapsed_ms = clock.now_ms().saturating_sub(t0).max(0) as u64;

        match ctx.sink {
            Sink::File(path) => {
                if (200..300).contains(&status) {
                    let len = res.body.len();
                    if max > 0 && len > max {
                        let _ = fs.remove_file(path);
                        return Err(OpError::new(
                            OpErrKind::TooLarge,
                            format!("response exceeded {max} bytes"),
                        ));
                    }
                    if let Some(parent) = parent_dir(path)
                        && !parent.is_empty()
                        && let Err(e) = fs.create_dir_all(parent)
                    {
                        return Err(OpError::new(OpErrKind::Io, e.to_string()));
                    }
                    if let Err(e) = fs.write_bytes(path, &res.body) {
                        let _ = fs.remove_file(path);
                        return Err(OpError::new(OpErrKind::Io, e.to_string()));
                    }
                    Ok(RawResponse {
                        status,
                        final_url,
                        headers,
                        bytes: len,
                        ms: elapsed_ms,
                        body: None,
                        path: Some(path.to_owned()),
                        error_body: None,
                    })
                } else {
                    let take = res.body.len().min(INSPECT_TEXT_MAX);
                    let error_body = res.body[..take].to_vec();
                    Ok(RawResponse {
                        status,
                        final_url,
                        headers,
                        bytes: error_body.len(),
                        ms: elapsed_ms,
                        body: None,
                        path: None,
                        error_body: Some(error_body),
                    })
                }
            }
            Sink::Memory => {
                if max > 0 {
                    if let Some(cl) = header_ci(&res.headers, "content-length")
                        && let Ok(n) = cl.trim().parse::<usize>()
                        && n > max
                    {
                        return Err(OpError::new(
                            OpErrKind::TooLarge,
                            format!("response exceeded {max} bytes"),
                        ));
                    }
                    if res.body.len() > max {
                        return Err(OpError::new(
                            OpErrKind::TooLarge,
                            format!("response exceeded {max} bytes"),
                        ));
                    }
                }
                let bytes = res.body.len();
                Ok(RawResponse {
                    status,
                    final_url,
                    headers,
                    bytes,
                    ms: elapsed_ms,
                    body: Some(res.body),
                    path: None,
                    error_body: None,
                })
            }
        }
    }

    fn follow(
        &mut self,
        req: &HttpReq,
        ctx: &RequestCtx<'_>,
        http: &dyn HttpBackend,
        clock: &dyn Clock,
    ) -> Result<(HttpResponse, String), OpError> {
        let mut url = req.url.clone();
        let mut method = req.method.to_ascii_uppercase();
        let mut body = req.body.as_ref().map(|s| s.as_bytes().to_vec());

        for hop in 0.. {
            let mut headers = BTreeMap::new();
            for (k, v) in &req.headers {
                let lk = k.to_ascii_lowercase();
                if DROPPED_REQUEST_HEADERS.contains(&lk.as_str()) || lk == "user-agent" {
                    continue;
                }
                headers.insert(k.clone(), v.clone());
            }
            headers.insert(
                "User-Agent".to_owned(),
                if req.ua == "plain" {
                    UA_PLAIN.to_owned()
                } else {
                    UA_DEFAULT.to_owned()
                },
            );
            if let Some(source) = ctx.cookie_source {
                let foreign = source(&url);
                self.jar.merge(&foreign, false, clock.now_ms());
            }
            let cookie_hdr = self.jar.header(&url, clock.now_ms());
            if !cookie_hdr.is_empty() {
                headers.insert("Cookie".to_owned(), cookie_hdr);
            }

            let out_body = if method == "GET" || method == "HEAD" {
                None
            } else {
                body.clone()
            };

            let res = http
                .send(HttpRequest {
                    method: method.clone(),
                    url: url.clone(),
                    headers,
                    body: out_body,
                    timeout_ms: Some(req.timeout_ms),
                })
                .map_err(|e| classify_core_error(&e))?;

            let set_cookies = extract_set_cookies(&res.headers);
            if !set_cookies.is_empty() {
                self.jar.store(&url, &set_cookies, clock.now_ms());
            }

            if (300..400).contains(&res.status)
                && let Some(loc) = header_ci(&res.headers, "location")
                && !loc.is_empty()
            {
                let next = resolve_url(loc, &url);
                let next_lower = next.to_ascii_lowercase();
                if req.follow_redirects
                    && (next_lower.starts_with("http://") || next_lower.starts_with("https://"))
                {
                    if hop >= MAX_REDIRECTS {
                        return Err(OpError::new(OpErrKind::Network, "too many redirects"));
                    }
                    if matches!(res.status, 301 | 302 | 303)
                        && method != "GET"
                        && method != "HEAD"
                    {
                        method = "GET".to_owned();
                        body = None;
                    }
                    url = next;
                    continue;
                }
                let mut redir_headers = BTreeMap::new();
                redir_headers.insert("location".to_owned(), next);
                return Ok((
                    HttpResponse {
                        status: res.status,
                        headers: redir_headers,
                        body: Vec::new(),
                    },
                    url,
                ));
            }

            return Ok((res, url));
        }

        unreachable!()
    }
}

fn parent_dir(path: &str) -> Option<&str> {
    path.rfind(['/', '\\']).map(|i| &path[..i])
}

fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Extract individual `Set-Cookie` values from a header map.
/// Supports newline-joined (`\n`) or comma-joined values without splitting `Expires=Wed, 21 Oct ...`.
pub fn extract_set_cookies(headers: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("set-cookie") || v.is_empty() {
            continue;
        }
        for line in v.split('\n') {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            out.extend(split_comma_set_cookies(line));
        }
    }
    out
}

fn split_comma_set_cookies(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b',' {
            // Check if the text after `,` looks like `<cookie-name>=` before any `;` or `,`
            // (and not inside `Expires=Wed, 21 ...`).
            let rest = &line[i + 1..];
            let trimmed_start = rest.len() - rest.trim_start().len();
            let after = &rest[trimmed_start..];
            if looks_like_cookie_start(after) {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg.to_owned());
                }
                start = i + 1 + trimmed_start;
                i = start;
                continue;
            }
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

fn looks_like_cookie_start(s: &str) -> bool {
    let mut has_name = false;
    for ch in s.chars() {
        if ch == '=' {
            return has_name;
        }
        if ch == ';' || ch == ',' || ch.is_ascii_whitespace() {
            return false;
        }
        if !ch.is_ascii_alphanumeric() && !matches!(ch, '!' | '#' | '$' | '%' | '&' | '\'' | '*' | '+' | '-' | '.' | '^' | '_' | '`' | '|' | '~') {
            return false;
        }
        has_name = true;
    }
    false
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_owned(),
        None => s.to_owned(),
    }
}

pub fn whitelist(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for &name in RESPONSE_HEADERS {
        if let Some(v) = header_ci(headers, name)
            && !v.is_empty()
        {
            out.insert(name.to_owned(), truncate_chars(v, HEADER_VALUE_MAX));
        }
    }
    out
}

pub fn resolve_url(loc: &str, base: &str) -> String {
    if let Ok(b) = ParsedUrl::parse(base)
        && let Ok(u) = b.resolve(loc)
    {
        return u.href();
    }
    loc.to_owned()
}

pub fn classify_core_error(err: &CoreError) -> OpError {
    let msg = err.to_string();
    classify_error_msg(&msg)
}

pub fn classify_error_msg(msg: &str) -> OpError {
    let trimmed = msg.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return OpError::new(OpErrKind::Timeout, "request timed out");
    }
    if lower.contains("cancelled") || lower.contains("canceled") || lower.contains("aborted") {
        return OpError::new(OpErrKind::Cancelled, trimmed);
    }
    if is_tls_error(trimmed) {
        return OpError::new(OpErrKind::Tls, trimmed);
    }
    if is_network_error(trimmed) {
        return OpError::new(OpErrKind::Network, trimmed);
    }
    OpError::new(OpErrKind::Internal, truncate_chars(trimmed, 300))
}

fn is_tls_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    let has_word = |w: &str| {
        lower.match_indices(w).any(|(idx, _)| {
            let before = idx == 0 || !lower.as_bytes()[idx - 1].is_ascii_alphanumeric();
            let after_idx = idx + w.len();
            let after = after_idx == lower.len()
                || !lower.as_bytes()[after_idx].is_ascii_alphanumeric();
            before && after
        })
    };
    has_word("ssl")
        || has_word("tls")
        || lower.contains("certificate")
        || lower.contains("cert_")
        || lower.contains("unable_to_verify")
        || lower.contains("self signed")
        || lower.contains("self-signed")
        || lower.contains("err_tls")
}

fn is_network_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "fetch failed",
        "connectionrefused",
        "connection refused",
        "enotfound",
        "econn",
        "socket",
        "network",
        "unable to connect",
        "dns",
        "failedtoopen",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use zn_base::error::CoreResult;

    #[cfg(not(target_arch = "wasm32"))]
    mod parity;

    struct TestClock(i64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
        fn now_iso(&self) -> String {
            "2026-01-01T00:00:00Z".to_owned()
        }
    }

    #[derive(Default)]
    struct MemFs(RefCell<HashMap<String, Vec<u8>>>);
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.0
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io("missing".into()))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            Ok(self.0.borrow().get(path).map_or(0, |v| v.len() as u64))
        }
    }

    struct MockHttp<F>(F);
    impl<F: Fn(&HttpRequest) -> CoreResult<HttpResponse>> HttpBackend for MockHttp<F> {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            (self.0)(&req)
        }
    }

    fn base_req(url: &str) -> HttpReq {
        HttpReq {
            method: "get".into(),
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            ua: "default".into(),
            timeout_ms: 5000,
            follow_redirects: true,
            max_bytes: 1000,
        }
    }

    #[test]
    fn redirects_keep_cookies_and_cookie_jar_scopes_them() {
        let seen: std::rc::Rc<RefCell<Vec<(String, Option<String>)>>> =
            std::rc::Rc::new(RefCell::new(Vec::new()));
        let seen_clone = seen.clone();
        let http = MockHttp(move |req: &HttpRequest| {
            let cookie = req.headers.get("Cookie").cloned();
            seen_clone.borrow_mut().push((req.url.clone(), cookie));
            if req.url == "https://a.example.test/start" {
                let mut h = BTreeMap::new();
                h.insert("location".into(), "https://a.example.test/next".into());
                h.insert(
                    "set-cookie".into(),
                    "sid=abc; Path=/; Secure\nother=1; Path=/other".into(),
                );
                return Ok(HttpResponse {
                    status: 302,
                    headers: h,
                    body: Vec::new(),
                });
            }
            let mut h = BTreeMap::new();
            h.insert("content-type".into(), "text/plain".into());
            Ok(HttpResponse {
                status: 200,
                headers: h,
                body: b"ok".to_vec(),
            })
        });
        let fs = MemFs::default();
        let clock = TestClock(1_700_000_000_000);
        let mut client = HttpClient::new();

        let raw = client
            .request(
                &base_req("https://a.example.test/start"),
                RequestCtx::memory(),
                &http,
                &fs,
                &clock,
            )
            .unwrap();
        assert_eq!(raw.status, 200);
        assert_eq!(raw.final_url, "https://a.example.test/next");
        assert_eq!(seen.borrow()[1].1.as_deref(), Some("sid=abc"));

        let mut jar = CookieJar::new();
        jar.store(
            "https://x.example.test/a/b",
            &["k=v; Domain=example.test; Path=/a".into()],
            clock.now_ms(),
        );
        assert_eq!(jar.header("https://y.example.test/a/c", clock.now_ms()), "k=v");
        assert_eq!(jar.header("https://y.example.test/z", clock.now_ms()), "");
        assert_eq!(jar.header("https://other.test/a", clock.now_ms()), "");
    }

    #[test]
    fn cookie_jar_merge_respects_domain_path_secure_expiry_and_precedence() {
        let now = 1_700_000_000_000i64;
        let future_sec = (now / 1000 + 3600) as f64;
        let past_sec = (now / 1000 - 10) as f64;
        let mut jar = CookieJar::new();
        let added = jar.merge(
            &[
                ForeignCookie {
                    name: "dom".into(),
                    value: "1".into(),
                    domain: ".example.org".into(),
                    path: "/".into(),
                    secure: false,
                    expires: Some(future_sec),
                },
                ForeignCookie {
                    name: "host".into(),
                    value: "2".into(),
                    domain: "sub.example.org".into(),
                    path: "/app".into(),
                    secure: true,
                    expires: None,
                },
                ForeignCookie {
                    name: "dead".into(),
                    value: "3".into(),
                    domain: ".example.org".into(),
                    path: "/".into(),
                    secure: false,
                    expires: Some(past_sec),
                },
            ],
            false,
            now,
        );
        assert_eq!(added, 2);
        assert_eq!(jar.header("https://sub.example.org/app/page", now), "host=2; dom=1");
        assert_eq!(jar.header("http://sub.example.org/app/page", now), "dom=1");
        assert_eq!(jar.header("https://other.example.org/app/page", now), "dom=1");

        // Engine-set cookie wins over non-forced browser merge, unless forced
        let mut prec_jar = CookieJar::new();
        prec_jar.store("https://sub.example.org/", &["dom=engine".into()], now);
        prec_jar.merge(
            &[ForeignCookie {
                name: "dom".into(),
                value: "browser".into(),
                domain: "sub.example.org".into(),
                path: "/".into(),
                secure: false,
                expires: None,
            }],
            false,
            now,
        );
        assert_eq!(prec_jar.header("https://sub.example.org/", now), "dom=engine");
        prec_jar.merge(
            &[ForeignCookie {
                name: "dom".into(),
                value: "browser".into(),
                domain: "sub.example.org".into(),
                path: "/".into(),
                secure: false,
                expires: None,
            }],
            true,
            now,
        );
        assert_eq!(prec_jar.header("https://sub.example.org/", now), "dom=browser");
    }

    #[test]
    fn max_bytes_aborts_oversized_response() {
        let http = MockHttp(|_: &HttpRequest| {
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: vec![0u8; 5000],
            })
        });
        let fs = MemFs::default();
        let clock = TestClock(1_000);
        let mut client = HttpClient::new();
        let err = client
            .request(
                &base_req("https://a.example.test/x"),
                RequestCtx::memory(),
                &http,
                &fs,
                &clock,
            )
            .unwrap_err();
        assert_eq!(err.kind, OpErrKind::TooLarge);
    }

    #[test]
    fn expires_http_date_is_parsed_without_std_time() {
        let now = parse_http_date_ms("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        let mut jar = CookieJar::new();
        jar.store(
            "https://example.org/",
            &["a=1; Expires=Thu, 22 Oct 2015 07:28:00 GMT, b=2; Path=/".into()],
            now,
        );
        assert_eq!(jar.header("https://example.org/", now), "a=1; b=2");
    }
}
