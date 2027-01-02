//! Zotero Web API v3 client: shared pause/backoff gating, `Retry-After` on 429/503,
//! and credential-isolated `external()` requests.
//!
//! Ported from `core/src/websync/client.ts`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};

pub const DEFAULT_API: &str = "https://api.zotero.org";
pub const STORAGE_SETTINGS_URL: &str = "https://www.zotero.org/settings/storage";
pub const STORAGE_QUOTA_ERROR_CODE: &str = "storage_quota_exceeded";
/// Time for one attachment file to be sent or received: 30 minutes.
const FILE_TIMEOUT_MS: u64 = 1_800_000;
const MAX_ATTEMPTS: usize = 5;

/// Base URL: `ZN_ZOTERO_API` (on native targets), else `https://api.zotero.org`.
pub fn api_base() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    let env = std::env::var("ZN_ZOTERO_API").ok().filter(|s| !s.is_empty());
    #[cfg(target_arch = "wasm32")]
    let env: Option<String> = None;

    env.as_deref()
        .unwrap_or(DEFAULT_API)
        .trim_end_matches('/')
        .to_owned()
}

pub fn default_now_ms() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

pub fn default_sleep_ms(ms: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ms;
    }
}

pub fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub fn is_ok_status(status: u16) -> bool {
    (200..300).contains(&status)
}

pub fn is_precondition_failed(err: &CoreError) -> bool {
    matches!(err, CoreError::Http { status: 412, .. })
}

pub fn is_storage_quota_body(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let lower = String::from_utf8_lossy(body).to_ascii_lowercase();
    lower.contains("storage quota")
        || lower.contains("quota exceeded")
        || lower.contains("insufficient storage")
        || lower.contains("entity too large")
        || lower.contains("file storage quota")
        || lower.contains("maximum storage")
}

pub fn is_storage_quota_status_or_body(status: u16, body: &[u8]) -> bool {
    status == 413 || status == 507 || is_storage_quota_body(body)
}

pub fn is_storage_quota_error(err: &CoreError) -> bool {
    match err {
        CoreError::Http {
            status,
            code,
            message,
        } => {
            *status == 413
                || *status == 507
                || code.as_deref() == Some(STORAGE_QUOTA_ERROR_CODE)
                || is_storage_quota_body(message.as_bytes())
        }
        CoreError::Io(msg) => is_storage_quota_body(msg.as_bytes()),
        _ => false,
    }
}

pub fn format_storage_quota_message(detail: Option<&str>) -> String {
    let clean = detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>());
    match clean {
        Some(d) if d.contains(STORAGE_SETTINGS_URL) => d,
        Some(d) => format!("Zotero storage quota exceeded ({d}). Manage storage at {STORAGE_SETTINGS_URL}"),
        None => format!("Zotero storage quota exceeded. Manage storage at {STORAGE_SETTINGS_URL}"),
    }
}

pub fn library_version(res: &HttpResponse) -> Option<i64> {
    let raw = header_ci(&res.headers, "last-modified-version")?.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<i64>().ok()
}

/// Error for a failed response; never echoes request headers (the API key).
pub fn failure(res: &HttpResponse) -> CoreError {
    if res.status == 412 {
        return CoreError::http(412, "the library changed on zotero.org");
    }
    if is_storage_quota_status_or_body(res.status, &res.body) {
        let lossy = String::from_utf8_lossy(&res.body);
        let text = lossy.trim();
        let detail = (!text.is_empty()).then_some(text);
        return CoreError::http_code(
            res.status,
            STORAGE_QUOTA_ERROR_CODE,
            format_storage_quota_message(detail),
        );
    }
    if res.status == 401 {
        return CoreError::http(401, "the API key was rejected");
    }
    if res.status == 403 {
        return CoreError::http(403, "the API key does not allow this");
    }
    let lossy = String::from_utf8_lossy(&res.body);
    let text: String = lossy.chars().take(200).collect();
    if text.is_empty() {
        CoreError::http(res.status, format!("zotero.org answered {}", res.status))
    } else {
        CoreError::http(
            res.status,
            format!("zotero.org answered {}: {text}", res.status),
        )
    }
}

/// Percent-encode a query component (RFC 3986 unreserved characters left unencoded).
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

/// Encode `application/x-www-form-urlencoded` body matching `URLSearchParams.toString()`.
pub fn form_urlencode(pairs: &[(&str, &str)]) -> Vec<u8> {
    fn enc(s: &str, out: &mut String) {
        for &b in s.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                    out.push(b as char);
                }
                b' ' => out.push('+'),
                _ => {
                    out.push('%');
                    const HEX: &[u8; 16] = b"0123456789ABCDEF";
                    out.push(HEX[(b >> 4) as usize] as char);
                    out.push(HEX[(b & 0x0f) as usize] as char);
                }
            }
        }
    }
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        enc(k, &mut out);
        out.push('=');
        enc(v, &mut out);
    }
    out.into_bytes()
}

pub fn build_url(base: &str, path: &str, query: &BTreeMap<String, String>) -> String {
    let mut url = format!("{}{}", base.trim_end_matches('/'), path);
    if !query.is_empty() {
        let sep = if url.contains('?') { '&' } else { '?' };
        url.push(sep);
        for (i, (k, v)) in query.iter().enumerate() {
            if i > 0 {
                url.push('&');
            }
            url.push_str(&encode_uri_component(k));
            url.push('=');
            url.push_str(&encode_uri_component(v));
        }
    }
    url
}

/// Resolve a `Location` header against `base` (handling absolute URLs, scheme-relative, root-relative, and relative paths).
pub fn resolve_url(base: &str, location: &str) -> String {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return loc.to_owned();
    }
    if let Some((scheme, rest)) = base.split_once("://") {
        let origin_end = rest.find('/').map(|i| scheme.len() + 3 + i).unwrap_or(base.len());
        let origin = &base[..origin_end];
        if loc.starts_with("//") {
            return format!("{scheme}:{loc}");
        }
        if loc.starts_with('/') {
            return format!("{origin}{loc}");
        }
        let base_path = &base[origin_end..];
        let dir = match base_path.rfind('/') {
            Some(i) => &base_path[..=i],
            None => "/",
        };
        return format!("{origin}{dir}{loc}");
    }
    loc.to_owned()
}

/// Civil days from Unix epoch (Howard Hinnant's `days_from_civil`).
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Parse HTTP-date (`Sun, 06 Nov 1994 08:49:37 GMT`) or ISO-8601 into epoch milliseconds.
pub fn parse_http_or_iso_date_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Try IMF-fixdate: `Day, DD Mon YYYY HH:MM:SS GMT`
    if let Some((_, rest)) = s.split_once(',') {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() >= 4 {
            let day: u32 = parts[0].parse().ok()?;
            let mon = match parts[1].to_ascii_lowercase().as_str() {
                "jan" => 1,
                "feb" => 2,
                "mar" => 3,
                "apr" => 4,
                "may" => 5,
                "jun" => 6,
                "jul" => 7,
                "aug" => 8,
                "sep" => 9,
                "oct" => 10,
                "nov" => 11,
                "dec" => 12,
                _ => return None,
            };
            let year: i64 = parts[2].parse().ok()?;
            // HTTP-date years have four digits; the header is server-controlled, so an unbounded year
            // would overflow `days_from_civil`.
            if !(0..=9999).contains(&year) {
                return None;
            }
            let mut hms = parts[3].split(':');
            let hh: i64 = hms.next()?.parse().ok()?;
            let mm: i64 = hms.next()?.parse().ok()?;
            let ss: i64 = hms.next()?.parse().ok()?;
            if !(1..=12).contains(&mon) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
                return None;
            }
            let days = days_from_civil(year, mon, day);
            return Some((days * 86_400 + hh * 3600 + mm * 60 + ss) * 1000);
        }
    }
    parse_iso_ms(s)
}

/// Milliseconds for Zotero's `"YYYY-MM-DD HH:MM:SS"` (UTC) and ISO-8601 timestamps; `None` when unparseable.
pub(crate) fn parse_iso_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let b = s.as_bytes();
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let mon: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&mon) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, mon, day);
    if s.len() == 10 {
        return Some(days * 86_400 * 1000);
    }
    let sep = *b.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let rest = s.get(11..)?;
    if rest.len() < 5 {
        return None;
    }
    let hh: i64 = rest.get(0..2)?.parse().ok()?;
    if rest.as_bytes().get(2) != Some(&b':') {
        return None;
    }
    let mm: i64 = rest.get(3..5)?.parse().ok()?;
    let mut pos = 5;
    let mut ss: i64 = 0;
    if rest.as_bytes().get(pos) == Some(&b':') {
        ss = rest.get(pos + 1..pos + 3)?.parse().ok()?;
        pos += 3;
    }
    let mut ms_frac: i64 = 0;
    if rest.as_bytes().get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while pos < rest.len() && rest.as_bytes()[pos].is_ascii_digit() {
            pos += 1;
        }
        let digits = &rest[start..pos];
        if !digits.is_empty() {
            let mut padded = [b'0'; 3];
            for (i, &ch) in digits.as_bytes().iter().take(3).enumerate() {
                padded[i] = ch;
            }
            ms_frac = std::str::from_utf8(&padded).ok()?.parse::<i64>().ok()?;
        }
    }
    let tz = rest.get(pos..)?.trim();
    let offset_secs: i64 = if tz.is_empty() || tz.eq_ignore_ascii_case("z") {
        0
    } else if tz.starts_with('+') || tz.starts_with('-') {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let t = &tz[1..];
        let (oh, om) = if let Some((h, m)) = t.split_once(':') {
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        } else if t.len() == 4 {
            (t[0..2].parse::<i64>().ok()?, t[2..4].parse::<i64>().ok()?)
        } else if t.len() == 2 {
            (t.parse::<i64>().ok()?, 0)
        } else {
            return None;
        };
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let total_secs = days * 86_400 + hh * 3600 + mm * 60 + ss - offset_secs;
    Some(total_secs * 1000 + ms_frac)
}

fn retry_after_ms(res: &HttpResponse, now_ms: i64) -> i64 {
    if let Some(v) = header_ci(&res.headers, "retry-after") {
        let t = v.trim();
        if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(secs) = t.parse::<i64>() {
                return secs.saturating_mul(1000);
            }
        }
        if let Some(target_ms) = parse_http_or_iso_date_ms(t) {
            return (target_ms - now_ms).max(0);
        }
    }
    10_000
}

/// How long zotero.org asks for no further requests: `Backoff` on any answer, and `Retry-After` on
/// 429 and 503.
pub fn requested_wait_ms(res: &HttpResponse, now_ms: i64) -> Option<i64> {
    let backoff = header_ci(&res.headers, "backoff")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite())
        .map(|secs| (secs * 1000.0) as i64);
    let retry = matches!(res.status, 429 | 503).then(|| retry_after_ms(res, now_ms));
    backoff.max(retry).filter(|ms| *ms > 0)
}

#[derive(Clone, Default)]
pub struct RequestInitEx {
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    /// Use this key instead of the stored one (validating a key before saving).
    pub key: Option<String>,
    pub timeout_ms: Option<u64>,
}

pub struct ClientOptions {
    pub base: Arc<dyn Fn() -> String + Send + Sync>,
    pub get_key: Arc<dyn Fn() -> CoreResult<Option<String>> + Send + Sync>,
    pub concurrency: usize,
    pub sleep: Arc<dyn Fn(u64) + Send + Sync>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl ClientOptions {
    pub fn with_key_getter(get_key: Arc<dyn Fn() -> CoreResult<Option<String>> + Send + Sync>) -> Self {
        Self {
            base: Arc::new(api_base),
            get_key,
            concurrency: 4,
            sleep: Arc::new(default_sleep_ms),
            now: Arc::new(default_now_ms),
        }
    }
}

/// How far a sync is, for the person who waits for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStep {
    /// Copying the library before anything changes.
    BackingUp,
    /// Items and collections fetched from zotero.org. Nothing is in the library yet.
    ReceivingLibrary { done: usize, total: usize },
    /// Writing what was fetched to the library.
    SavingLibrary { total: usize },
    /// The fetched items and collections are in the library.
    LibrarySaved,
    UploadingFiles { done: usize, total: usize },
    /// Comparing the files that are here and on the server, and moving those that changed.
    CheckingFiles,
    DownloadingFiles { done: usize, total: usize },
}

pub type SyncObserver = Arc<dyn Fn(SyncStep) + Send + Sync>;

pub struct ZoteroWebClient {
    paused_until: Mutex<i64>,
    opts: ClientOptions,
    observer: Option<SyncObserver>,
}

impl ZoteroWebClient {
    pub fn new(opts: ClientOptions) -> Self {
        Self {
            paused_until: Mutex::new(0),
            opts,
            observer: None,
        }
    }

    /// Calls `observer` with every step of the syncs that use this client.
    pub fn set_observer(&mut self, observer: SyncObserver) {
        self.observer = Some(observer);
    }

    pub(crate) fn report(&self, step: SyncStep) {
        if let Some(observer) = &self.observer {
            observer(step);
        }
    }

    pub fn base(&self) -> String {
        (self.opts.base)().trim_end_matches('/').to_owned()
    }

    pub fn now_ms(&self) -> i64 {
        (self.opts.now)()
    }

    pub fn paused_until(&self) -> i64 {
        *self.paused_until.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn concurrency(&self) -> usize {
        self.opts.concurrency.max(1)
    }

    fn pause(&self, ms: i64) {
        if ms <= 0 {
            return;
        }
        let target = self.now_ms().saturating_add(ms);
        let mut guard = self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
        if target > *guard {
            *guard = target;
        }
    }

    fn gate(&self) {
        loop {
            let until = self.paused_until();
            let now = self.now_ms();
            let wait = until - now;
            if wait <= 0 {
                return;
            }
            (self.opts.sleep)(wait as u64);
        }
    }

    fn note_external_wait(&self, res: &HttpResponse) {
        if matches!(res.status, 429 | 503) && header_ci(&res.headers, "retry-after").is_some() {
            let wait = retry_after_ms(res, self.now_ms());
            self.pause(wait);
        }
    }

    /// Outbound request to a non-API host (redirected file download / S3 upload). Never carries the API key.
    /// Files can be large, so it may take long.
    pub fn external(
        &self,
        http: &dyn HttpBackend,
        method: &str,
        url: &str,
        headers: BTreeMap<String, String>,
        body: Option<Vec<u8>>,
    ) -> CoreResult<HttpResponse> {
        let res = http.send(HttpRequest {
            method: method.to_owned(),
            url: url.to_owned(),
            headers,
            body,
            timeout_ms: Some(FILE_TIMEOUT_MS),
        })?;
        self.note_external_wait(&res);
        Ok(res)
    }

    /// Streams an outbound request body to a non-API host (e.g. Zotero Storage / S3 upload)
    /// without buffering the file in memory. Never carries the API key.
    pub fn external_stream(
        &self,
        http: &dyn HttpBackend,
        method: &str,
        url: &str,
        mut headers: BTreeMap<String, String>,
        body: &mut dyn std::io::Read,
        content_length: u64,
    ) -> CoreResult<HttpResponse> {
        headers.insert("Content-Length".to_owned(), content_length.to_string());
        let res = http.send_stream(
            HttpRequest {
                method: method.to_owned(),
                url: url.to_owned(),
                headers,
                body: None,
                timeout_ms: Some(FILE_TIMEOUT_MS),
            },
            body,
            content_length,
        )?;
        self.note_external_wait(&res);
        Ok(res)
    }

    /// Streams an outbound GET from a non-API host directly into `sink`. Never carries the API key.
    pub fn external_download(
        &self,
        http: &dyn HttpBackend,
        url: &str,
        headers: BTreeMap<String, String>,
        sink: &mut dyn std::io::Write,
    ) -> CoreResult<HttpResponse> {
        let res = http.receive_stream(
            HttpRequest {
                method: "GET".to_owned(),
                url: url.to_owned(),
                headers,
                body: None,
                timeout_ms: Some(FILE_TIMEOUT_MS),
            },
            sink,
        )?;
        self.note_external_wait(&res);
        Ok(res)
    }

    /// Reads several addresses at once, as many as `concurrency`, and returns the answers in order.
    pub fn get_all(
        &self,
        http: &dyn HttpBackend,
        path: &str,
        queries: Vec<BTreeMap<String, String>>,
    ) -> CoreResult<Vec<HttpResponse>> {
        let Some(key) = (self.opts.get_key)()?.filter(|s| !s.is_empty()) else {
            return Err(CoreError::http(401, "no zotero.org API key is set"));
        };
        let base = self.base();
        let mut out = Vec::with_capacity(queries.len());
        for group in queries.chunks(self.concurrency()) {
            self.gate();
            let reqs = group
                .iter()
                .map(|query| HttpRequest {
                    method: "GET".to_owned(),
                    url: build_url(&base, path, query),
                    headers: BTreeMap::from([
                        ("Zotero-API-Key".to_owned(), key.clone()),
                        ("Zotero-API-Version".to_owned(), "3".to_owned()),
                    ]),
                    body: None,
                    timeout_ms: None,
                })
                .collect();
            for (query, res) in group.iter().zip(http.send_all(reqs)) {
                let res = res?;
                if let Some(wait) = requested_wait_ms(&res, self.now_ms()) {
                    self.pause(wait);
                }
                // `request` waits as long as the server asked for, then tries again.
                out.push(if matches!(res.status, 429 | 503) {
                    let init = RequestInitEx {
                        query: query.clone(),
                        ..Default::default()
                    };
                    self.request(http, "GET", path, init)?
                } else {
                    res
                });
            }
        }
        Ok(out)
    }

    pub fn request(
        &self,
        http: &dyn HttpBackend,
        method: &str,
        path: &str,
        init: RequestInitEx,
    ) -> CoreResult<HttpResponse> {
        self.request_clear(http, method, path, init).map(|(res, _)| res)
    }

    /// Like [`Self::request`]. The flag is false when an earlier try may have been carried out all
    /// the same (503), so that a refusal of the last one does not say that nothing was changed.
    pub(crate) fn request_clear(
        &self,
        http: &dyn HttpBackend,
        method: &str,
        path: &str,
        init: RequestInitEx,
    ) -> CoreResult<(HttpResponse, bool)> {
        let key = match init.key {
            Some(k) => Some(k),
            None => (self.opts.get_key)()?,
        };
        let Some(key) = key.filter(|s| !s.is_empty()) else {
            return Err(CoreError::http(401, "no zotero.org API key is set"));
        };
        let url = build_url(&self.base(), path, &init.query);
        let mut headers = BTreeMap::new();
        headers.insert("Zotero-API-Key".to_owned(), key);
        headers.insert("Zotero-API-Version".to_owned(), "3".to_owned());
        for (k, v) in init.headers {
            headers.insert(k, v);
        }

        let mut clear = true;
        let mut last_res: Option<HttpResponse> = None;
        for _ in 0..MAX_ATTEMPTS {
            self.gate();
            let res = http.send(HttpRequest {
                method: method.to_owned(),
                url: url.clone(),
                headers: headers.clone(),
                body: init.body.clone(),
                timeout_ms: init.timeout_ms,
            })?;
            if let Some(wait) = requested_wait_ms(&res, self.now_ms()) {
                self.pause(wait);
            }
            if res.status != 429 && res.status != 503 {
                return Ok((res, clear));
            }
            clear &= res.status == 429;
            last_res = Some(res);
        }
        Ok((last_res.expect("MAX_ATTEMPTS >= 1"), clear))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[test]
    fn http_date_with_out_of_range_year_is_rejected_not_overflowed() {
        assert_eq!(parse_http_or_iso_date_ms("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777_000));
        for y in ["99999999999999999", "9223372036854775807", "10000", "-1"] {
            assert_eq!(parse_http_or_iso_date_ms(&format!("Sun, 06 Nov {y} 08:49:37 GMT")), None, "{y}");
        }
        assert!(parse_http_or_iso_date_ms("Fri, 31 Dec 9999 23:59:59 GMT").is_some());
    }

    struct MockHttp {
        handler: Box<dyn Fn(HttpRequest) -> HttpResponse + Send + Sync>,
    }

    impl HttpBackend for MockHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            Ok((self.handler)(req))
        }
    }

    #[test]
    fn requested_wait_is_the_longest_pause_the_server_asks_for() {
        let wait = |status: u16, headers: &[(&str, &str)]| {
            let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            requested_wait_ms(&HttpResponse { status, headers, body: Vec::new() }, 0)
        };
        assert_eq!(wait(200, &[]), None);
        assert_eq!(wait(200, &[("Backoff", "30")]), Some(30_000));
        assert_eq!(wait(200, &[("Backoff", "0.5")]), Some(500));
        for no_wait in ["0", "-5", "inf", "NaN", "soon"] {
            assert_eq!(wait(200, &[("Backoff", no_wait)]), None, "{no_wait}");
        }
        // Retry-After counts on 429 and 503 only, and 10 s is the wait without it.
        assert_eq!(wait(200, &[("Retry-After", "7")]), None);
        assert_eq!(wait(429, &[("Retry-After", "7")]), Some(7_000));
        assert_eq!(wait(503, &[]), Some(10_000));
        assert_eq!(wait(429, &[("Retry-After", "0")]), None);
        assert_eq!(wait(503, &[("Backoff", "30"), ("Retry-After", "7")]), Some(30_000));
        assert_eq!(wait(503, &[("Backoff", "3"), ("Retry-After", "7")]), Some(7_000));
    }

    #[test]
    fn backoff_and_retry_after_pause_and_retry() {
        let now = Arc::new(AtomicI64::new(1_800_000_000_000));
        let sleeps = Arc::new(Mutex::new(Vec::<u64>::new()));
        let now_c = Arc::clone(&now);
        let sleeps_c = Arc::clone(&sleeps);

        let client = ZoteroWebClient::new(ClientOptions {
            base: Arc::new(|| "http://127.0.0.1:9999".to_owned()),
            get_key: Arc::new(|| Ok(Some("secret-key".to_owned()))),
            concurrency: 4,
            now: Arc::new(move || now_c.load(Ordering::Relaxed)),
            sleep: Arc::new(move |ms| {
                sleeps_c.lock().unwrap().push(ms);
                now.fetch_add(ms as i64, Ordering::Relaxed);
            }),
        });

        let calls = Arc::new(AtomicI64::new(0));
        let calls_c = Arc::clone(&calls);
        let http = MockHttp {
            handler: Box::new(move |req| {
                assert_eq!(req.headers.get("Zotero-API-Key").map(String::as_str), Some("secret-key"));
                assert_eq!(req.headers.get("Zotero-API-Version").map(String::as_str), Some("3"));
                let n = calls_c.fetch_add(1, Ordering::Relaxed);
                let mut headers = BTreeMap::new();
                if n == 0 {
                    headers.insert("Retry-After".to_owned(), "7".to_owned());
                    return HttpResponse {
                        status: 429,
                        headers,
                        body: b"slow down".to_vec(),
                    };
                }
                headers.insert("Backoff".to_owned(), "3".to_owned());
                headers.insert("Last-Modified-Version".to_owned(), "12".to_owned());
                HttpResponse {
                    status: 200,
                    headers,
                    body: b"{}".to_vec(),
                }
            }),
        };

        let res = client
            .request(&http, "GET", "/users/42/items", RequestInitEx::default())
            .unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(library_version(&res), Some(12));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(*sleeps.lock().unwrap(), vec![7000]);
        assert!(client.paused_until() > client.now_ms());
    }

    #[test]
    fn failure_never_leaks_key_and_maps_status() {
        let r412 = HttpResponse {
            status: 412,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        assert!(is_precondition_failed(&failure(&r412)));

        let r401 = HttpResponse {
            status: 401,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        assert!(failure(&r401).to_string().contains("rejected"));

        let r403 = HttpResponse {
            status: 403,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        assert!(failure(&r403).to_string().contains("does not allow"));

        let r413 = HttpResponse {
            status: 413,
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        let err413 = failure(&r413);
        assert!(is_storage_quota_error(&err413));
        assert!(err413.to_string().contains(STORAGE_SETTINGS_URL));

        let r_quota_body = HttpResponse {
            status: 403,
            headers: BTreeMap::new(),
            body: b"File storage quota exceeded".to_vec(),
        };
        let err_quota = failure(&r_quota_body);
        assert!(is_storage_quota_error(&err_quota));
        assert!(err_quota.to_string().contains(STORAGE_SETTINGS_URL));
        assert!(err_quota.to_string().contains("File storage quota exceeded"));
    }

    #[test]
    fn external_never_carries_api_headers() {
        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("secret-key".to_owned()))
        })));
        let http = MockHttp {
            handler: Box::new(|req| {
                assert!(!req.headers.contains_key("Zotero-API-Key"));
                assert!(!req.headers.contains_key("Zotero-API-Version"));
                assert_eq!(req.timeout_ms, Some(1_800_000), "30 minutes for a large file");
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: b"bytes".to_vec(),
                }
            }),
        };
        let res = client
            .external(&http, "GET", "https://files.example/blob/1", BTreeMap::new(), None)
            .unwrap();
        assert_eq!(res.body, b"bytes");

        let mut cursor = std::io::Cursor::new(b"streamed");
        let stream_res = client
            .external_stream(
                &http,
                "POST",
                "https://files.example/upload/1",
                BTreeMap::new(),
                &mut cursor,
                8,
            )
            .unwrap();
        assert_eq!(stream_res.status, 200);

        let mut out = Vec::new();
        let dl_res = client
            .external_download(
                &http,
                "https://files.example/blob/1",
                BTreeMap::new(),
                &mut out,
            )
            .unwrap();
        assert_eq!(dl_res.status, 200);
        assert_eq!(out, b"bytes");
    }

    #[test]
    fn parse_dates_and_urls() {
        assert_eq!(parse_iso_ms("2026-06-01T10:00:00Z"), Some(1_780_308_000_000));
        assert_eq!(parse_iso_ms("2026-06-01 10:00:00"), Some(1_780_308_000_000));
        assert_eq!(
            resolve_url("https://api.zotero.org/users/42/items/K1/file", "/blob/K1"),
            "https://api.zotero.org/blob/K1"
        );
        assert_eq!(
            resolve_url("https://api.zotero.org/users/42/items/K1/file", "https://cdn.example/f"),
            "https://cdn.example/f"
        );
    }
}
