//! Proxied URL -> the publisher's own URL, as Zotero stores it (`core/src/connector/proxy.ts`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use zn_base::util::netguard::ParsedUrl;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyInfo {
    /// e.g. "%h.ezproxy.kcl.ac.uk/%p"
    pub scheme: String,
    pub hosts: Vec<String>,
}

/// The proxy JSON the extension sends, or `None` if it isn't one.
pub fn proxy_from(raw: Option<&Value>) -> Option<ProxyInfo> {
    let obj = raw?.as_object()?;
    let to_proper_scheme = obj
        .get("toProperScheme")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scheme = match to_proper_scheme {
        Some(s) => s,
        None => obj
            .get("scheme")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or(""),
    };
    if scheme.is_empty() || !has_scheme_param(scheme) {
        return None;
    }
    let hosts = obj
        .get("hosts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some(ProxyInfo {
        scheme: scheme.to_owned(),
        hosts,
    })
}

fn has_scheme_param(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 0..bytes.len().saturating_sub(1) {
        if bytes[i] == b'%' && matches!(bytes[i + 1], b'h' | b'p' | b'u') {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParamKind {
    P,
    H,
    U,
}

impl ParamKind {
    fn token(self) -> &'static str {
        match self {
            Self::P => "%p",
            Self::H => "%h",
            Self::U => "%u",
        }
    }
}

#[derive(Debug, Clone)]
enum Segment {
    Literal(String),
    HttpSchemePrefix, // matches "http://" or "https://"
    Param(ParamKind),
}

struct CompiledScheme {
    segments: Vec<Segment>,
    params: Vec<ParamKind>,
}

fn compile(scheme0: &str) -> CompiledScheme {
    let mut scheme = scheme0.to_owned();
    let mut found: Vec<(ParamKind, usize)> = Vec::new();
    for kind in [ParamKind::P, ParamKind::H, ParamKind::U] {
        let param = kind.token();
        let mut search_from = 0;
        while let Some(rel) = scheme[search_from..].find(param) {
            let index = search_from + rel;
            if index > 0 && scheme.as_bytes()[index - 1] == b'%' {
                // Escaped `%%p`: drop the extra `%` and continue after the literal `%p`.
                scheme.replace_range(index - 1..index, "");
                search_from = (index + 1).min(scheme.len());
            } else {
                found.push((kind, index));
                break;
            }
        }
    }
    found.sort_by_key(|&(_, idx)| idx);

    let mut segments = Vec::new();
    let mut pos = 0;
    if !scheme.contains("://") {
        segments.push(Segment::HttpSchemePrefix);
    }
    for (kind, idx) in &found {
        if *idx > pos {
            segments.push(Segment::Literal(scheme[pos..*idx].to_owned()));
        }
        segments.push(Segment::Param(*kind));
        pos = *idx + 2;
    }
    if pos < scheme.len() {
        segments.push(Segment::Literal(scheme[pos..].to_owned()));
    }

    let params = found.into_iter().map(|(k, _)| k).collect();
    CompiledScheme { segments, params }
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'-'
}

/// Returns end offsets in `s[start..]` matching `[a-zA-Z0-9]+[.-][a-zA-Z0-9.-]+`, longest first.
fn host_match_ends(s: &str, start: usize) -> Vec<usize> {
    let bytes = s.as_bytes();
    let mut max_end = start;
    while max_end < bytes.len() && is_host_char(bytes[max_end]) {
        max_end += 1;
    }
    let mut ends = Vec::new();
    // Need at least 1 alnum + 1 sep + 1 host_char => len >= 3
    for end in (start + 3..=max_end).rev() {
        let slice = &bytes[start..end];
        // Verify slice matches [a-zA-Z0-9]+[.-][a-zA-Z0-9.-]+
        let mut p = 0;
        while p < slice.len() && slice[p].is_ascii_alphanumeric() {
            p += 1;
        }
        if p > 0 && p + 1 < slice.len() && (slice[p] == b'.' || slice[p] == b'-') {
            ends.push(end);
        }
    }
    ends
}

fn match_segments(
    segments: &[Segment],
    seg_idx: usize,
    s: &str,
    pos: usize,
    captures: &mut Vec<String>,
) -> bool {
    if seg_idx == segments.len() {
        return pos == s.len();
    }
    match &segments[seg_idx] {
        Segment::HttpSchemePrefix => {
            for prefix in ["https://", "http://"] {
                if s[pos..].starts_with(prefix)
                    && match_segments(segments, seg_idx + 1, s, pos + prefix.len(), captures)
                {
                    return true;
                }
            }
            false
        }
        Segment::Literal(lit) => {
            if s[pos..].starts_with(lit.as_str()) {
                match_segments(segments, seg_idx + 1, s, pos + lit.len(), captures)
            } else {
                false
            }
        }
        Segment::Param(ParamKind::H) => {
            for end in host_match_ends(s, pos) {
                captures.push(s[pos..end].to_owned());
                if match_segments(segments, seg_idx + 1, s, end, captures) {
                    return true;
                }
                captures.pop();
            }
            false
        }
        Segment::Param(ParamKind::P | ParamKind::U) => {
            // Lazy `(.*?)` (does not cross `\n` / `\r`, matching JS `.`)
            let mut end = pos;
            loop {
                captures.push(s[pos..end].to_owned());
                if match_segments(segments, seg_idx + 1, s, end, captures) {
                    return true;
                }
                captures.pop();
                if end >= s.len() {
                    break;
                }
                let ch = s[end..].chars().next().unwrap();
                if ch == '\n' || ch == '\r' {
                    break;
                }
                end += ch.len_utf8();
            }
            false
        }
    }
}

/// `url` with the proxy taken off (unchanged when it isn't a URL of this proxy).
pub fn to_proper(proxy: Option<&ProxyInfo>, url: &str) -> String {
    let Some(proxy) = proxy else {
        return url.to_owned();
    };
    if url.is_empty() {
        return String::new();
    }
    let Ok(parsed) = ParsedUrl::parse(url) else {
        return url.to_owned();
    };
    let href = if parsed.scheme == "http" || parsed.scheme == "https" {
        parsed.href()
    } else {
        url.to_owned()
    };

    let compiled = compile(&proxy.scheme);
    let mut captures = Vec::new();
    if !match_segments(&compiled.segments, 0, &href, 0, &mut captures) {
        return url.to_owned();
    }

    let protocol = if href.starts_with("https") {
        "https://"
    } else {
        "http://"
    };
    let mut proper = if let Some(host_idx) = compiled.params.iter().position(|p| *p == ParamKind::H) {
        format!("{protocol}{}/", captures[host_idx])
    } else if let Some(first_host) = proxy.hosts.first().filter(|h| !h.is_empty()) {
        format!("{protocol}{first_host}/")
    } else {
        return url.to_owned();
    };

    // EZproxy "HttpsHyphens": on https the publisher's dots are written as dashes (www-nature-com.ezproxy...)
    if protocol == "https://" || !proper.contains('.') {
        proper = proper.replace('-', ".");
    }
    if let Some(path_idx) = compiled.params.iter().position(|p| *p == ParamKind::P) {
        proper.push_str(&captures[path_idx]);
    }
    proper
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proxied_url_to_proper_matches_ts_suite() {
        let ez_host = proxy_from(Some(&json!({
            "scheme": "%h.ezproxy.kcl.ac.uk/%p",
            "toProperScheme": "%h.ezproxy.kcl.ac.uk/%p",
            "hosts": ["www.nature.com"]
        })));
        let ez_prefix = proxy_from(Some(&json!({
            "scheme": "ezproxy.example.edu/login?url=%u",
            "hosts": []
        })));
        let path_only = proxy_from(Some(&json!({
            "toProperScheme": "proxy.example.org/www.jstor.org/%p",
            "hosts": ["www.jstor.org"]
        })));

        assert_eq!(
            to_proper(
                ez_host.as_ref(),
                "https://www-nature-com.ezproxy.kcl.ac.uk/articles/s41586-020-2012-7"
            ),
            "https://www.nature.com/articles/s41586-020-2012-7"
        );
        assert_eq!(
            to_proper(
                ez_host.as_ref(),
                "http://www.nature.com.ezproxy.kcl.ac.uk/articles/x?y=1"
            ),
            "http://www.nature.com/articles/x?y=1"
        );
        assert_eq!(
            to_proper(
                path_only.as_ref(),
                "https://proxy.example.org/www.jstor.org/stable/123"
            ),
            "https://www.jstor.org/stable/123"
        );
        assert_eq!(
            to_proper(ez_host.as_ref(), "https://www.nature.com/articles/x"),
            "https://www.nature.com/articles/x"
        );
        assert_eq!(
            to_proper(None, "https://www-nature-com.ezproxy.kcl.ac.uk/a"),
            "https://www-nature-com.ezproxy.kcl.ac.uk/a"
        );
        assert_eq!(to_proper(ez_host.as_ref(), "not a url"), "not a url");
        assert_eq!(to_proper(ez_host.as_ref(), ""), "");

        assert_eq!(
            ez_prefix.as_ref().map(|p| p.scheme.as_str()),
            Some("ezproxy.example.edu/login?url=%u")
        );
        assert!(proxy_from(Some(&json!(null))).is_none());
        assert!(proxy_from(Some(&json!({ "scheme": "no params here" }))).is_none());
        assert!(proxy_from(Some(&json!("x"))).is_none());
    }

    #[test]
    fn escaped_percent_and_utf8_safety() {
        let escaped = proxy_from(Some(&json!({
            "scheme": "proxy.org/%%p/%h/%p",
            "hosts": []
        })));
        assert_eq!(
            to_proper(escaped.as_ref(), "https://proxy.org/%p/www-acm-org/doi/10.1"),
            "https://www.acm.org/doi/10.1"
        );
        assert_eq!(
            to_proper(escaped.as_ref(), "https://proxy.org/%p/🦀/path"),
            "https://proxy.org/%p/🦀/path"
        );
    }
}
