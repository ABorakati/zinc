//! Scholarly identifiers of a stored item, extracted exactly like `zn-connector`'s
//! `identifiers_of` (DOI, PMID, PMCID, ISBN-13, arXiv).
//!
//! `zn-db` cannot depend on `zn-connector`, but the `item_ident` side table must hold the values
//! the connector will look up. The functions below are verbatim ports of the connector's
//! `references::ids`, `additems::identifiers` and `additems::sources` helpers; a parity test in
//! `zn-connector` (`zn_db_identifier_extractor_matches_identifiers_of`) fails if the copies drift.

use serde_json::{Map, Value};

/// Identifiers found on one item (connector semantics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectorIdentifiers {
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub isbns: Vec<String>,
    pub arxiv: Option<String>,
}

/// ECMAScript `\s` whitespace predicate (`White_Space` + `\uFEFF`, excluding `\u0085`).
#[inline]
fn is_js_whitespace(c: char) -> bool {
    // `\u{0009}..=\u{000D}` is TAB, LF, VT, FF, CR.
    c == ' '
        || matches!(c, '\u{0009}'..='\u{000D}' | '\u{2000}'..='\u{200A}')
        || matches!(
            c,
            '\u{00A0}'
                | '\u{1680}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
}

/// ECMAScript `String.prototype.trim()`.
#[inline]
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// ECMAScript `decodeURIComponent` equivalent. Returns `Err(())` on invalid `%` escapes or invalid UTF-8.
fn decode_uri_component(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'%') {
        return Ok(s.to_owned());
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hi = hex_val(bytes[i + 1]).ok_or(())?;
            let lo = hex_val(bytes[i + 2]).ok_or(())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strip `^(https?:\/\/)?(dx\.)?doi\.org\/` (or require `https?://` when `require_scheme` is true).
fn strip_doi_org_prefix(s: &str, require_scheme: bool) -> &str {
    let mut rest = s;
    let had_scheme = if let Some(r) = rest.strip_prefix("https://") {
        rest = r;
        true
    } else if let Some(r) = rest.strip_prefix("http://") {
        rest = r;
        true
    } else {
        false
    };
    if require_scheme && !had_scheme {
        return s;
    }
    if let Some(r) = rest.strip_prefix("dx.") {
        rest = r;
    }
    if let Some(r) = rest.strip_prefix("doi.org/") {
        r
    } else {
        s
    }
}

/// Find the first match of `/10\.\d{4,9}(?:\/|%2f)[^\s"<>]+/` in `d`.
fn find_doi_candidate(d: &str) -> Option<&str> {
    let bytes = d.as_bytes();
    let mut i = 0;
    while i + 8 <= bytes.len() {
        if bytes[i] == b'1' && bytes[i + 1] == b'0' && bytes[i + 2] == b'.' {
            let mut j = i + 3;
            let mut digits = 0usize;
            while j < bytes.len() && digits < 9 && bytes[j].is_ascii_digit() {
                digits += 1;
                j += 1;
            }
            if digits >= 4 {
                let after_sep = if j < bytes.len() && bytes[j] == b'/' {
                    Some(j + 1)
                } else if j + 3 <= bytes.len() && &bytes[j..j + 3] == b"%2f" {
                    Some(j + 3)
                } else {
                    None
                };
                if let Some(body_start) = after_sep {
                    let tail = &d[body_start..];
                    let body_len = tail
                        .char_indices()
                        .find(|&(_, c)| is_js_whitespace(c) || matches!(c, '"' | '<' | '>'))
                        .map(|(idx, _)| idx)
                        .unwrap_or(tail.len());
                    if body_len > 0 {
                        return Some(&d[i..body_start + body_len]);
                    }
                }
            }
        }
        // Advance by one UTF-8 character.
        let ch_len = d[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    None
}

/// Normalize a DOI (or doi.org URL / `doi:` string) to lowercase canonical form, or `None`.
fn normalize_doi(s: &str) -> Option<String> {
    let trimmed = js_trim(s).to_lowercase();
    let d = strip_doi_org_prefix(&trimmed, false);
    let d = if let Some(after) = d.strip_prefix("doi:") {
        after.trim_start_matches(is_js_whitespace)
    } else {
        d
    };

    let decoded_url;
    let d = if d.starts_with("http%3a%2f%2f") || d.starts_with("https%3a%2f%2f") {
        if let Ok(dec) = decode_uri_component(d) {
            decoded_url = dec;
            strip_doi_org_prefix(&decoded_url, true)
        } else {
            d
        }
    } else {
        d
    };

    let matched = find_doi_candidate(d)?;
    let decoded = decode_uri_component(matched).unwrap_or_else(|_| matched.to_owned());

    let mut doi = decoded
        .trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':'))
        .to_owned();

    // Drop an unbalanced trailing bracket picked up from running text.
    while doi.ends_with(')') || doi.ends_with(']') {
        let open = doi.chars().filter(|&c| c == '(' || c == '[').count();
        let close = doi.chars().filter(|&c| c == ')' || c == ']').count();
        if close > open {
            doi.pop();
            let trimmed_len = doi
                .trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':'))
                .len();
            doi.truncate(trimmed_len);
        } else {
            break;
        }
    }

    if doi.is_empty() { None } else { Some(doi) }
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Match `/^\s*DOI:\s*(\S+)/im` in `extra`.
fn extract_doi_from_extra(extra: &str) -> Option<&str> {
    let mut candidates = vec![0usize];
    for (idx, c) in extra.char_indices() {
        if is_js_line_terminator(c) {
            candidates.push(idx + c.len_utf8());
        }
    }
    for start in candidates {
        let slice = extra[start..].trim_start_matches(is_js_whitespace);
        if slice.len() >= 4 && slice.as_bytes()[..4].eq_ignore_ascii_case(b"doi:") {
            let after_colon = slice[4..].trim_start_matches(is_js_whitespace);
            let tok_end = after_colon
                .char_indices()
                .find(|&(_, c)| is_js_whitespace(c))
                .map(|(idx, _)| idx)
                .unwrap_or(after_colon.len());
            if tok_end > 0 {
                return Some(&after_colon[..tok_end]);
            }
        }
    }
    None
}

/// DOI of a Zotero item: `data.DOI`, `"DOI: ..."` in `extra`, or a `doi.org/` URL.
fn item_doi(data: &Map<String, Value>) -> Option<String> {
    if let Some(direct) = data
        .get("DOI")
        .and_then(Value::as_str)
        .and_then(normalize_doi)
    {
        return Some(direct);
    }
    if let Some(extra) = data.get("extra").and_then(Value::as_str)
        && let Some(tok) = extract_doi_from_extra(extra)
        && let Some(d) = normalize_doi(tok)
    {
        return Some(d);
    }
    if let Some(url) = data.get("url").and_then(Value::as_str)
        && url.to_ascii_lowercase().contains("doi.org/")
    {
        return normalize_doi(url);
    }
    None
}

/// Validate a clean (unhyphenated) ISBN-10 or ISBN-13 string.
fn isbn_valid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 13 && b.iter().all(u8::is_ascii_digit) {
        let sum: u32 = b
            .iter()
            .enumerate()
            .map(|(i, &ch)| u32::from(ch - b'0') * if i % 2 == 1 { 3 } else { 1 })
            .sum();
        return sum % 10 == 0;
    }
    if b.len() == 10
        && b[..9].iter().all(u8::is_ascii_digit)
        && (b[9].is_ascii_digit() || matches!(b[9], b'X' | b'x'))
    {
        let sum: u32 = b
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                let val = if matches!(ch, b'X' | b'x') {
                    10
                } else {
                    u32::from(ch - b'0')
                };
                val * (10 - i as u32)
            })
            .sum();
        return sum % 11 == 0;
    }
    false
}

/// ISBN-10 or ISBN-13 (hyphens / spaces allowed) -> ISBN-13 digits, or `None`.
fn normalize_isbn(s: &str) -> Option<String> {
    let d: String = s
        .chars()
        .filter(|&c| c != '-' && !is_js_whitespace(c))
        .collect();
    if !isbn_valid(&d) {
        return None;
    }
    if d.len() == 13 {
        return Some(d);
    }
    let mut core = String::with_capacity(13);
    core.push_str("978");
    core.push_str(&d[..9]);
    let sum: u32 = core
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(i, &ch)| u32::from(ch - b'0') * if i % 2 == 1 { 3 } else { 1 })
        .sum();
    let check = (10 - (sum % 10)) % 10;
    core.push(char::from(b'0' + check as u8));
    Some(core)
}

fn skip_ws_slice(s: &str) -> &str {
    s.trim_start_matches(is_js_whitespace)
}

/// Match `^(\d{4}\.\d{4,5})(?:v\d+)?` at start of `s`, returning the `\d{4}\.\d{4,5}` slice.
fn match_arxiv_new_core(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() < 9 {
        return None;
    }
    if !b[0..4].iter().all(u8::is_ascii_digit) || b[4] != b'.' {
        return None;
    }
    let mut d = 0usize;
    while d < 5 && 5 + d < b.len() && b[5 + d].is_ascii_digit() {
        d += 1;
    }
    if d < 4 {
        return None;
    }
    Some(&s[..5 + d])
}

/// Match `^([a-z-]+(?:\.[A-Z]{2})?\/\d{7})(?:v\d+)?` (case-insensitive) at start of `s`,
/// returning `(core_slice, total_consumed_bytes)`.
fn match_arxiv_old_core(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'-') {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    if i + 3 <= b.len()
        && b[i] == b'.'
        && b[i + 1].is_ascii_alphabetic()
        && b[i + 2].is_ascii_alphabetic()
    {
        i += 3;
    }
    if i >= b.len() || b[i] != b'/' {
        return None;
    }
    i += 1;
    if i + 7 > b.len() || !b[i..i + 7].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let core_end = i + 7;
    let mut total_end = core_end;
    if total_end + 1 < b.len()
        && matches!(b[total_end], b'v' | b'V')
        && b[total_end + 1].is_ascii_digit()
    {
        total_end += 1;
        while total_end < b.len() && b[total_end].is_ascii_digit() {
            total_end += 1;
        }
    }
    Some((&s[..core_end], total_end))
}

/// Find a labelled (`arxiv:...` or `arxiv.org/abs|pdf/...`) new- or old-style arXiv ID.
fn find_arxiv_id(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();

    // 1. arxiv(?:\s*:\s*|\s+)(\d{4}\.\d{4,5})(?:v\d+)?
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("arxiv") {
        let idx = from + rel;
        let raw_after = &text[idx + 5..];
        let after = skip_ws_slice(raw_after);
        let num_part = if let Some(after_colon) = after.strip_prefix(':') {
            Some(skip_ws_slice(after_colon))
        } else if after.len() < raw_after.len() {
            Some(after)
        } else {
            None
        };
        if let Some(num_part) = num_part
            && let Some(core) = match_arxiv_new_core(num_part)
        {
            return Some(core.to_owned());
        }
        from = idx + 5;
    }

    // 2. arxiv\.org\/(?:abs|pdf)\/(\d{4}\.\d{4,5})(?:v\d+)?
    from = 0;
    while let Some(rel) = lower[from..].find("arxiv.org/") {
        let idx = from + rel;
        let rest_lower = &lower[idx + 10..];
        if rest_lower.starts_with("abs/") || rest_lower.starts_with("pdf/") {
            let num_part = &text[idx + 14..];
            if let Some(core) = match_arxiv_new_core(num_part) {
                return Some(core.to_owned());
            }
        }
        from = idx + 10;
    }

    // 3. (?:arxiv(?:\s*:\s*|\s+)|arxiv\.org\/(?:abs|pdf)\/)([a-z-]+(?:\.[A-Z]{2})?\/\d{7})(?:v\d+)?
    from = 0;
    while let Some(rel) = lower[from..].find("arxiv") {
        let idx = from + rel;
        let tail_lower = &lower[idx + 5..];
        let after_url =
            if tail_lower.starts_with(".org/abs/") || tail_lower.starts_with(".org/pdf/") {
                Some(&text[idx + 14..])
            } else {
                let raw_after = &text[idx + 5..];
                let after_ws = skip_ws_slice(raw_after);
                if let Some(after_colon) = after_ws.strip_prefix(':') {
                    Some(skip_ws_slice(after_colon))
                } else if after_ws.len() < raw_after.len() {
                    Some(after_ws)
                } else {
                    None
                }
            };
        if let Some(cand) = after_url
            && let Some((core, _)) = match_arxiv_old_core(cand)
        {
            return Some(core.to_owned());
        }
        from = idx + 5;
    }

    None
}

fn match_labelled_digits_line(text: &str, label: &str) -> Option<String> {
    for line in text.split(['\n', '\r']) {
        let trimmed = line.trim_start();
        if trimmed.len() >= label.len() && trimmed[..label.len()].eq_ignore_ascii_case(label) {
            let rest = trimmed[label.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

fn match_labelled_pmcid_line(text: &str) -> Option<String> {
    for line in text.split(['\n', '\r']) {
        let trimmed = line.trim_start();
        if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("pmcid:") {
            let rest = trimmed[6..].trim_start();
            if rest.len() >= 4 && rest[..3].eq_ignore_ascii_case("pmc") {
                let digits: String = rest[3..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if !digits.is_empty() {
                    return Some(format!("PMC{digits}"));
                }
            }
        }
    }
    None
}

fn find_pmid_in_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("pubmed.ncbi.nlm.nih.gov/")?;
    let start = idx + "pubmed.ncbi.nlm.nih.gov/".len();
    let digits: String = url[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

fn find_pmcid_in_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("pmc") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || url[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok {
            let digits: String = url[idx + 3..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                let end = idx + 3 + digits.len();
                let next_ok = end == url.len()
                    || url[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
                if next_ok {
                    return Some(format!("PMC{digits}"));
                }
            }
        }
        from = idx + 3;
    }
    None
}

/// Identifiers of one item exactly as `zn-connector`'s `identifiers_of` computes them.
pub fn connector_identifiers(data: &Map<String, Value>) -> ConnectorIdentifiers {
    let extra = data.get("extra").and_then(Value::as_str).unwrap_or("");
    let url = data.get("url").and_then(Value::as_str).unwrap_or("");
    let doi = item_doi(data);
    let pmid = match_labelled_digits_line(extra, "PMID:").or_else(|| find_pmid_in_url(url));
    let pmcid = match_labelled_pmcid_line(extra).or_else(|| find_pmcid_in_url(url));
    let isbns = data
        .get("ISBN")
        .and_then(Value::as_str)
        .map(|s| {
            s.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .filter_map(normalize_isbn)
                .collect()
        })
        .unwrap_or_default();
    let archive = data.get("archiveID").and_then(Value::as_str).unwrap_or("");
    let mut arxiv = find_arxiv_id(archive)
        .or_else(|| find_arxiv_id(extra))
        .or_else(|| find_arxiv_id(url));
    if arxiv.is_none()
        && let Some(d) = &doi
        && d.to_ascii_lowercase().starts_with("10.48550/arxiv.")
    {
        arxiv = Some(d["10.48550/arxiv.".len()..].to_owned());
    }
    ConnectorIdentifiers {
        doi,
        pmid,
        pmcid,
        isbns,
        arxiv,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn extracts_every_identifier_kind() {
        let data = obj(json!({
            "DOI": "https://doi.org/10.1000/ABC.Def).",
            "ISBN": "0-306-40615-2, 978-0-306-40615-7 bad",
            "url": "https://pubmed.ncbi.nlm.nih.gov/12345678/ https://arxiv.org/abs/2101.01234v2",
            "extra": "PMCID: pmc99\nPMID: 00042",
        }));
        let ids = connector_identifiers(&data);
        assert_eq!(ids.doi.as_deref(), Some("10.1000/abc.def"));
        assert_eq!(ids.pmid.as_deref(), Some("00042"));
        assert_eq!(ids.pmcid.as_deref(), Some("PMC99"));
        assert_eq!(ids.isbns, ["9780306406157", "9780306406157"]);
        assert_eq!(ids.arxiv.as_deref(), Some("2101.01234"));
    }

    #[test]
    fn arxiv_doi_is_the_last_resort_and_empty_items_have_no_identifiers() {
        let data = obj(json!({"DOI": "10.48550/arXiv.2312.00001"}));
        let ids = connector_identifiers(&data);
        assert_eq!(ids.doi.as_deref(), Some("10.48550/arxiv.2312.00001"));
        assert_eq!(ids.arxiv.as_deref(), Some("2312.00001"));
        assert_eq!(
            connector_identifiers(&obj(json!({"title": "x"}))),
            ConnectorIdentifiers::default()
        );
    }
}
