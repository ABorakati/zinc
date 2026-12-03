//! Zotero proxy templates and conversion between proxied and publisher URLs.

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
    let scheme = to_proper_scheme
        .or_else(|| {
            obj.get("scheme")
            .and_then(Value::as_str)
            .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            obj.get("toProxyScheme")
                .and_then(Value::as_str)
                .map(str::trim)
        })?;
    if compile(scheme).params.is_empty() {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParamKind {
    P,
    H,
    U,
    D,
    F,
}

impl ParamKind {
    fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            b'p' => Self::P,
            b'h' => Self::H,
            b'u' => Self::U,
            b'd' => Self::D,
            b'f' => Self::F,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
enum Segment {
    Literal(String),
    HttpSchemePrefix, // matches "http://" or "https://"
    Param(ParamKind),
}

/// A Zotero URL template. The same tokens drive matching and expansion.
pub struct ProxyScheme {
    segments: Vec<Segment>,
    params: Vec<ParamKind>,
}

fn compile(scheme: &str) -> ProxyScheme {
    let mut segments = Vec::new();
    let mut params = Vec::new();
    let has_protocol = scheme
        .split_once("://")
        .is_some_and(|(prefix, _)| !prefix.contains(['/', '?', '#']));
    if !has_protocol {
        segments.push(Segment::HttpSchemePrefix);
    }

    let bytes = scheme.as_bytes();
    let mut literal = String::new();
    let mut start = 0;
    let mut cursor = 0;
    while let Some(relative) = scheme[cursor..].find('%') {
        let index = cursor + relative;
        cursor = index + 1;
        if bytes.get(cursor) == Some(&b'%')
            && bytes.get(cursor + 1).copied().and_then(ParamKind::from_byte).is_some()
        {
            // In Zotero templates `%%p` is the literal `%p`.
            literal.push_str(&scheme[start..index]);
            start = cursor;
            cursor += 2;
            continue;
        }
        if let Some(kind) = bytes.get(cursor).copied().and_then(ParamKind::from_byte)
            && !params.contains(&kind)
        {
            literal.push_str(&scheme[start..index]);
            if !literal.is_empty() {
                segments.push(Segment::Literal(std::mem::take(&mut literal)));
            }
            params.push(kind);
            segments.push(Segment::Param(kind));
            cursor += 1;
            start = cursor;
            }
        }
    literal.push_str(&scheme[start..]);
    if !literal.is_empty() {
        segments.push(Segment::Literal(literal));
    }
    ProxyScheme { segments, params }
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'-'
}

/// Try the longest hostname first, without copying candidate substrings.
fn host_match_ends(s: &str, start: usize) -> impl Iterator<Item = usize> {
    let len = s.as_bytes()[start..]
        .iter()
        .take_while(|&&b| is_host_char(b))
        .count();
    (start + 1..=start + len).rev()
}

fn match_segments<'a>(
    segments: &[Segment],
    seg_idx: usize,
    s: &'a str,
    pos: usize,
    captures: &mut Vec<&'a str>,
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
                captures.push(&s[pos..end]);
                if match_segments(segments, seg_idx + 1, s, end, captures) {
                    return true;
                }
                captures.pop();
            }
            false
        }
        Segment::Param(_) => {
            let rest = &s[pos..];
            if rest.contains(['\n', '\r']) {
                return false;
            }
            if seg_idx + 1 == segments.len() {
                captures.push(rest);
                return true;
            }
            let ends = rest.char_indices().map(|(end, _)| end).chain([rest.len()]);
            for end in ends {
                captures.push(&rest[..end]);
                if match_segments(segments, seg_idx + 1, s, pos + end, captures) {
                    return true;
                }
                captures.pop();
            }
            false
        }
    }
}

impl ProxyScheme {
    /// Parse a template with a fixed HTTP(S) proxy server and a publisher URL or page token.
    pub fn parse(scheme: &str) -> Option<Self> {
        if scheme.chars().any(char::is_whitespace) {
            return None;
        }
        let compiled = compile(scheme);
        let params = &compiled.params;
        if !params.contains(&ParamKind::U)
            && !params.contains(&ParamKind::P)
            && !params.contains(&ParamKind::D)
        {
            return None;
        }
        compiled.proxy_host()?;
        Some(compiled)
    }

    fn expand(&self, protocol: &str, mut write: impl FnMut(ParamKind, &mut String)) -> String {
        let mut out = String::new();
        for segment in &self.segments {
            match segment {
                Segment::Literal(lit) => out.push_str(lit),
                Segment::HttpSchemePrefix => {
                    out.push_str(protocol);
                    out.push_str("://");
                }
                Segment::Param(kind) => write(*kind, &mut out),
            }
        }
        out
    }

    /// The proxy server's hostname, without the substituted publisher subdomain.
    pub fn proxy_host(&self) -> Option<String> {
        let expanded = self.expand("https", |kind, out| {
            out.push(if kind == ParamKind::H { '%' } else { '@' });
        });
        let (protocol, rest) = expanded.split_once("://")?;
        if !matches!(protocol, "http" | "https") {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty()
            || !authority
                .bytes()
                .all(|b| is_host_char(b) || matches!(b, b':' | b'%'))
        {
            return None;
        }
        let authority = if let Some((_, suffix)) = authority.split_once('%') {
            // EZproxy puts the publisher hostname before the proxy's own domain.
            suffix.strip_prefix('.')?
        } else {
            authority
        };
        let host = ParsedUrl::parse(&format!("https://{authority}/"))
            .ok()?
            .hostname;
        host.split('.')
            .all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
            .then_some(host)
    }

    fn host_is_in_authority(&self) -> bool {
        for segment in &self.segments {
            match segment {
                Segment::Literal(lit) => {
                    let rest = lit
                        .strip_prefix("http://")
                        .or_else(|| lit.strip_prefix("https://"))
                        .unwrap_or(lit);
                    if rest.contains(['/', '?', '#']) {
                        return false;
                    }
                }
                Segment::Param(ParamKind::H) => return true,
                _ => {}
            }
        }
        false
    }

    /// Apply a proxy template to a parsed publisher URL.
    pub fn to_proxy(
        &self,
        publisher: &ParsedUrl,
        original_url: &str,
        encode_url: impl Fn(&str) -> String,
    ) -> String {
        let path = publisher.path.strip_prefix('/').unwrap_or(&publisher.path);
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
        let hyphenate = publisher.scheme == "https" && self.host_is_in_authority();
        self.expand(&publisher.scheme, |kind, out| match kind {
            ParamKind::H if hyphenate => out.push_str(&publisher.hostname.replace('.', "-")),
            ParamKind::H => out.push_str(&publisher.hostname),
            ParamKind::D => out.push_str(dir),
            ParamKind::U => out.push_str(&encode_url(original_url.trim())),
            ParamKind::P | ParamKind::F => {
                out.push_str(if kind == ParamKind::P { path } else { file });
                if let Some(query) = &publisher.query {
                    out.push('?');
                    out.push_str(query);
                }
            }
        })
    }

    /// Remove a proxy template. Known hosts disambiguate real hyphens from encoded dots.
    pub fn from_proxy(&self, url: &str, hosts: &[String]) -> Option<String> {
        let parsed = ParsedUrl::parse(url).ok()?;
        if !matches!(parsed.scheme.as_str(), "http" | "https") || parsed.userinfo.is_some() {
            return None;
        }
        let mut captures = Vec::with_capacity(self.params.len());
        let normalized;
        if !match_segments(&self.segments, 0, url, 0, &mut captures) {
            normalized = parsed.href();
            if normalized == url
                || !match_segments(&self.segments, 0, &normalized, 0, &mut captures)
            {
                return None;
            }
        }
        let get = |kind| {
            self.params
                .iter()
                .position(|p| *p == kind)
                .map(|i| captures[i])
        };
        if let Some(full_url) = get(ParamKind::U) {
            return decode_url(full_url);
        }
        let host = match get(ParamKind::H) {
            Some(host) if !host.contains('.') && host.contains('-') => {
                let known = hosts.iter().find(|h| {
                    h.bytes()
                        .map(|b| {
                            if b == b'.' {
                                b'-'
                            } else {
                                b.to_ascii_lowercase()
                            }
                        })
                        .eq(host.bytes().map(|b| b.to_ascii_lowercase()))
                });
                known.map_or_else(|| host.replace('-', "."), |h| h.to_ascii_lowercase())
            }
            Some(host) => host.to_ascii_lowercase(),
            None => hosts.first()?.clone(),
        };
        let mut proper = format!("{}://{host}/", parsed.scheme);
        if let Some(path) = get(ParamKind::P) {
            proper.push_str(path);
        } else {
            if let Some(dir) = get(ParamKind::D).filter(|d| !d.is_empty()) {
                proper.push_str(dir.trim_start_matches('/'));
                proper.push('/');
            }
            proper.push_str(get(ParamKind::F).unwrap_or(""));
        }
        Some(proper)
    }
}

fn decode_url(input: &str) -> Option<String> {
    // EZproxy uses percent encoding, not form encoding: a literal '+' stays a '+'.
    let mut bytes = input.bytes();
    let mut output = Vec::with_capacity(input.len());
    while let Some(b) = bytes.next() {
        let decoded = if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            ((hi << 4) | lo) as u8
        } else {
            b
        };
        output.push(decoded);
    }
    let output = String::from_utf8(output).ok()?;
    let parsed = ParsedUrl::parse(&output).ok()?;
    (matches!(parsed.scheme.as_str(), "http" | "https") && parsed.userinfo.is_none())
        .then_some(output)
}

/// `url` with the proxy taken off (unchanged when it isn't a URL of this proxy).
pub fn to_proper(proxy: Option<&ProxyInfo>, url: &str) -> String {
    proxy
        .and_then(|proxy| compile(&proxy.scheme).from_proxy(url, &proxy.hosts))
        .unwrap_or_else(|| url.to_owned())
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
