use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::references::ids::{is_js_whitespace, is_js_word_char, js_trim, normalize_doi};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdKind {
    Doi,
    Pmid,
    Pmcid,
    Arxiv,
    Isbn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedId {
    pub kind: IdKind,
    /// Canonical form: lower-case DOI, digits for PMID, `"PMC123"`, `"2101.01234"` / `"hep-th/9901001"`, ISBN-13 digits.
    pub id: String,
    /// Token as the user typed it (for error messages).
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedIdentifiers {
    pub ids: Vec<ParsedId>,
    pub unknown: Vec<String>,
}

/// Validate a clean (unhyphenated) ISBN-10 or ISBN-13 string.
pub fn isbn_valid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 13 && b.iter().all(u8::is_ascii_digit) {
        let sum: u32 = b
            .iter()
            .enumerate()
            .map(|(i, &ch)| u32::from(ch - b'0') * if i % 2 == 1 { 3 } else { 1 })
            .sum();
        return sum % 10 == 0;
    }
    if b.len() == 10 && b[..9].iter().all(u8::is_ascii_digit) && (b[9].is_ascii_digit() || matches!(b[9], b'X' | b'x')) {
        let sum: u32 = b
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                let val = if matches!(ch, b'X' | b'x') { 10 } else { u32::from(ch - b'0') };
                val * (10 - i as u32)
            })
            .sum();
        return sum % 11 == 0;
    }
    false
}

/// ISBN-10 or ISBN-13 (hyphens / spaces allowed) -> ISBN-13 digits, or `None`.
pub fn normalize_isbn(s: &str) -> Option<String> {
    let d: String = s.chars().filter(|&c| c != '-' && !is_js_whitespace(c)).collect();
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
    if i + 3 <= b.len() && b[i] == b'.' && b[i + 1].is_ascii_alphabetic() && b[i + 2].is_ascii_alphabetic() {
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
    if total_end + 1 < b.len() && matches!(b[total_end], b'v' | b'V') && b[total_end + 1].is_ascii_digit() {
        total_end += 1;
        while total_end < b.len() && b[total_end].is_ascii_digit() {
            total_end += 1;
        }
    }
    Some((&s[..core_end], total_end))
}

/// Find a labelled (`arxiv:...` or `arxiv.org/abs|pdf/...`) new- or old-style arXiv ID.
pub fn find_arxiv_id(text: &str) -> Option<String> {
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
        if let Some(num_part) = num_part {
            if let Some(core) = match_arxiv_new_core(num_part) {
                return Some(core.to_owned());
            }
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
        let after_url = if tail_lower.starts_with(".org/abs/") || tail_lower.starts_with(".org/pdf/") {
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
        if let Some(cand) = after_url {
            if let Some((core, _)) = match_arxiv_old_core(cand) {
                return Some(core.to_owned());
            }
        }
        from = idx + 5;
    }

    None
}

fn contains_doi_pattern(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = 0usize;
    while i + 8 <= b.len() {
        if b[i] == b'1' && b[i + 1] == b'0' && b[i + 2] == b'.' {
            let mut j = i + 3;
            let mut digits = 0usize;
            while j < b.len() && digits < 9 && b[j].is_ascii_digit() {
                digits += 1;
                j += 1;
            }
            if digits >= 4 && j < b.len() && b[j] == b'/' {
                return true;
            }
        }
        let ch_len = t[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    false
}

/// Match `/\b(PMC\d+)\b/i` and return upper-case `"PMC..."`.
fn find_pmcid(t: &str) -> Option<String> {
    let lower = t.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("pmc") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || t[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !is_js_word_char(c));
        if prev_ok {
            let digits_start = idx + 3;
            let mut digits_end = digits_start;
            let b = t.as_bytes();
            while digits_end < b.len() && b[digits_end].is_ascii_digit() {
                digits_end += 1;
            }
            if digits_end > digits_start {
                let next_ok = digits_end == b.len()
                    || t[digits_end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !is_js_word_char(c));
                if next_ok {
                    return Some(t[idx..digits_end].to_ascii_uppercase());
                }
            }
        }
        from = idx + 3;
    }
    None
}

/// Match `/^\d{4}\.\d{4,5}(v\d+)?$/` and return the `\d{4}\.\d{4,5}` slice.
fn match_bare_arxiv_new(t: &str) -> Option<&str> {
    let core = match_arxiv_new_core(t)?;
    let rest = &t[core.len()..];
    if rest.is_empty() {
        return Some(core);
    }
    let rb = rest.as_bytes();
    if rb.len() >= 2 && rb[0] == b'v' && rb[1..].iter().all(u8::is_ascii_digit) {
        Some(core)
    } else {
        None
    }
}

/// Match `/pubmed\.ncbi\.nlm\.nih\.gov\/(\d+)/i` or `/^(?:pmid|pubmed)\s*:?\s*(\d+)$/i`.
fn find_pmid(t: &str) -> Option<&str> {
    let lower = t.to_ascii_lowercase();
    if let Some(idx) = lower.find("pubmed.ncbi.nlm.nih.gov/") {
        let start = idx + "pubmed.ncbi.nlm.nih.gov/".len();
        let b = t.as_bytes();
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        if end > start {
            return Some(&t[start..end]);
        }
    }
    let rest = if lower.starts_with("pubmed") {
        Some(&t[6..])
    } else if lower.starts_with("pmid") {
        Some(&t[4..])
    } else {
        None
    };
    if let Some(r) = rest {
        let mut r = skip_ws_slice(r);
        if let Some(after_colon) = r.strip_prefix(':') {
            r = skip_ws_slice(after_colon);
        }
        if !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()) {
            return Some(r);
        }
    }
    None
}

/// Strip `^isbn(?:-1[03])?\s*:?\s*` (case-insensitive).
fn strip_isbn_prefix(t: &str) -> &str {
    let lower = t.to_ascii_lowercase();
    if !lower.starts_with("isbn") {
        return t;
    }
    let mut r = &t[4..];
    let rl = &lower[4..];
    if rl.starts_with("-10") || rl.starts_with("-13") {
        r = &r[3..];
    }
    r = skip_ws_slice(r);
    if let Some(after_colon) = r.strip_prefix(':') {
        r = skip_ws_slice(after_colon);
    }
    r
}

/// Match `/^[\d-]{10,17}[Xx]?$/`.
fn looks_like_isbn_token(s: &str) -> bool {
    let b = s.as_bytes();
    let core_len = if b.last().is_some_and(|&c| matches!(c, b'X' | b'x')) {
        b.len() - 1
    } else {
        b.len()
    };
    (10..=17).contains(&core_len) && b[..core_len].iter().all(|&c| c.is_ascii_digit() || c == b'-')
}

fn classify(tok: &str) -> Option<ParsedId> {
    let raw = js_trim(tok);
    let t = raw
        .trim_start_matches(|c| matches!(c, '<' | '"' | '\''))
        .trim_end_matches(|c| matches!(c, '>' | '"' | '\'' | ',' | ';' | '.'));
    if t.is_empty() {
        return None;
    }

    if contains_doi_pattern(t) {
        if let Some(doi) = normalize_doi(t) {
            return Some(ParsedId {
                kind: IdKind::Doi,
                id: doi,
                raw: raw.to_owned(),
            });
        }
    }

    if let Some(pmc) = find_pmcid(t) {
        return Some(ParsedId {
            kind: IdKind::Pmcid,
            id: pmc,
            raw: raw.to_owned(),
        });
    }

    if t.to_ascii_lowercase().contains("arxiv") {
        if let Some(a) = find_arxiv_id(t) {
            return Some(ParsedId {
                kind: IdKind::Arxiv,
                id: a,
                raw: raw.to_owned(),
            });
        }
    }

    if let Some((core, consumed)) = match_arxiv_old_core(t) {
        if consumed == t.len() {
            return Some(ParsedId {
                kind: IdKind::Arxiv,
                id: core.to_owned(),
                raw: raw.to_owned(),
            });
        }
    }

    if let Some(core) = match_bare_arxiv_new(t) {
        return Some(ParsedId {
            kind: IdKind::Arxiv,
            id: core.to_owned(),
            raw: raw.to_owned(),
        });
    }

    if let Some(pm) = find_pmid(t) {
        return Some(ParsedId {
            kind: IdKind::Pmid,
            id: pm.to_owned(),
            raw: raw.to_owned(),
        });
    }

    let isbn_tok = strip_isbn_prefix(t);
    if looks_like_isbn_token(isbn_tok) {
        if let Some(isbn) = normalize_isbn(isbn_tok) {
            return Some(ParsedId {
                kind: IdKind::Isbn,
                id: isbn,
                raw: raw.to_owned(),
            });
        }
    }

    if (1..=9).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = t.parse::<u64>() {
            return Some(ParsedId {
                kind: IdKind::Pmid,
                id: n.to_string(),
                raw: raw.to_owned(),
            });
        }
    }

    None
}

/// Glue `/\b(pmid|pubmed|isbn(?:-1[03])?|arxiv|doi|pmcid)\s*:?\s+(?=\S)/gi` into `label:`.
fn glue_labels(line: &str) -> String {
    const LABELS: &[&str] = &["isbn-10", "isbn-13", "pubmed", "pmcid", "arxiv", "pmid", "isbn", "doi"];
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < line.len() {
        let prev_ok = i == 0
            || line[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !is_js_word_char(c));
        let mut matched = None;
        if prev_ok {
            for &lbl in LABELS {
                if lower[i..].starts_with(lbl) {
                    let after_lbl = &line[i + lbl.len()..];
                    let after_ws1 = skip_ws_slice(after_lbl);
                    let (has_ws, after_ws2) = if let Some(after_colon) = after_ws1.strip_prefix(':') {
                        let a2 = skip_ws_slice(after_colon);
                        (a2.len() < after_colon.len(), a2)
                    } else {
                        (after_ws1.len() < after_lbl.len(), after_ws1)
                    };
                    if has_ws && !after_ws2.is_empty() {
                        let consumed = line.len() - i - after_ws2.len();
                        matched = Some((lbl, consumed));
                        break;
                    }
                }
            }
        }
        if let Some((lbl, consumed)) = matched {
            out.push_str(lbl);
            out.push(':');
            i += consumed;
        } else {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn strip_doi_or_pmcid_prefix(tok: &str) -> &str {
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("doi:") {
        &tok[4..]
    } else if lower.starts_with("pmcid:") {
        &tok[6..]
    } else {
        tok
    }
}

fn has_secondary_prefix(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("pmid") {
        r
    } else if let Some(r) = lower.strip_prefix("pubmed") {
        r
    } else if let Some(r) = lower.strip_prefix("isbn") {
        r
    } else if let Some(r) = lower.strip_prefix("arxiv") {
        r
    } else {
        return false;
    };
    let after_dash_digits = rest.trim_start_matches(|c: char| c == '-' || c.is_ascii_digit());
    after_dash_digits.starts_with(':')
}

/// Split text into typed identifiers. Tokens are separated by newlines, commas, semicolons and whitespace
/// (`"PMID: 123"` and `"ISBN 978-..."` with a space after the label are rejoined).
pub fn parse_identifiers(text: &str) -> ParsedIdentifiers {
    let mut ids = Vec::new();
    let mut unknown = Vec::new();
    let mut seen: HashSet<(IdKind, String)> = HashSet::new();

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let glued = glue_labels(line);
        for tok in glued.split(|c: char| is_js_whitespace(c) || c == ',' || c == ';') {
            if tok.is_empty() {
                continue;
            }
            let mut p = classify(strip_doi_or_pmcid_prefix(tok));
            if p.is_none() && has_secondary_prefix(tok) {
                p = classify(tok);
            }
            let Some(parsed) = p else {
                if tok.bytes().any(|b| b.is_ascii_digit()) || tok.encode_utf16().count() > 3 {
                    unknown.push(tok.to_owned());
                }
                continue;
            };
            let key = (parsed.kind, parsed.id.clone());
            if seen.insert(key) {
                ids.push(parsed);
            }
        }
    }

    ParsedIdentifiers { ids, unknown }
}

/// JSON wrapper for `parse_identifiers`.
pub fn parse_identifiers_json(text: &str) -> String {
    serde_json::to_string(&parse_identifiers(text)).unwrap_or_else(|_| r#"{"ids":[],"unknown":[]}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds_ids(text: &str) -> Vec<(IdKind, String)> {
        parse_identifiers(text)
            .ids
            .into_iter()
            .map(|p| (p.kind, p.id))
            .collect()
    }

    #[test]
    fn mixed_input() {
        let res = parse_identifiers(
            "10.1136/BMJ-2023-078378, PMID: 31452104\nPMC1234567; arXiv:1706.03762v5\nISBN 978-0-13-468599-1 https://doi.org/10.1000/xyz\nblargh",
        );
        let got: Vec<String> = res
            .ids
            .iter()
            .map(|i| {
                let k = match i.kind {
                    IdKind::Doi => "doi",
                    IdKind::Pmid => "pmid",
                    IdKind::Pmcid => "pmcid",
                    IdKind::Arxiv => "arxiv",
                    IdKind::Isbn => "isbn",
                };
                format!("{k}:{}", i.id)
            })
            .collect();
        assert_eq!(
            got,
            vec![
                "doi:10.1136/bmj-2023-078378",
                "pmid:31452104",
                "pmcid:PMC1234567",
                "arxiv:1706.03762",
                "isbn:9780134685991",
                "doi:10.1000/xyz",
            ]
        );
        assert_eq!(res.unknown, vec!["blargh"]);
    }

    #[test]
    fn bare_numbers_urls_and_isbn10() {
        assert_eq!(
            kinds_ids(
                "31452104\nhttps://pubmed.ncbi.nlm.nih.gov/123456/\nhttps://arxiv.org/abs/2101.01234v2\n0306406152\nhep-th/9901001"
            ),
            vec![
                (IdKind::Pmid, "31452104".into()),
                (IdKind::Pmid, "123456".into()),
                (IdKind::Arxiv, "2101.01234".into()),
                (IdKind::Isbn, "9780306406157".into()),
                (IdKind::Arxiv, "hep-th/9901001".into()),
            ]
        );
        assert_eq!(normalize_isbn("0-306-40615-2").as_deref(), Some("9780306406157"));
        assert_eq!(normalize_isbn("0-306-40615-3"), None);
        assert_eq!(find_arxiv_id("see arXiv:1706.03762v7 [cs.CL]").as_deref(), Some("1706.03762"));
    }

    #[test]
    fn zotero_compat_identifier_cases() {
        assert_eq!(kinds_ids("0838985890"), vec![(IdKind::Isbn, "9780838985892".into())]);
        assert_eq!(kinds_ids("978-0838985892"), vec![(IdKind::Isbn, "9780838985892".into())]);
        assert_eq!(
            kinds_ids("978-0838985892 9781479347711 "),
            vec![
                (IdKind::Isbn, "9780838985892".into()),
                (IdKind::Isbn, "9781479347711".into()),
            ]
        );
        assert_eq!(
            kinds_ids("10.4103/0976-500X.85940"),
            vec![(IdKind::Doi, "10.4103/0976-500x.85940".into())]
        );
        assert_eq!(
            kinds_ids("1 PMID:24297125,222 3-4 1234567890, 123456789"),
            vec![
                (IdKind::Pmid, "1".into()),
                (IdKind::Pmid, "24297125".into()),
                (IdKind::Pmid, "222".into()),
                (IdKind::Pmid, "123456789".into()),
            ]
        );
        assert_eq!(
            kinds_ids("0706.0044 arXiv:0706.00441v1,hep-ex/9809001v1, math.GT/0309135."),
            vec![
                (IdKind::Arxiv, "0706.0044".into()),
                (IdKind::Arxiv, "0706.00441".into()),
                (IdKind::Arxiv, "hep-ex/9809001".into()),
                (IdKind::Arxiv, "math.GT/0309135".into()),
            ]
        );
    }

    #[test]
    fn isbn_valid_and_normalize_compat() {
        for s in ["", "Random String 123", "1234X67890", "987123456789X", "random string", "1234567890123"] {
            assert_eq!(normalize_isbn(s), None);
        }
        assert!(!isbn_valid("1234567890"));
        assert!(!isbn_valid("9871234567890"));
        assert!(isbn_valid("123456789X"));
        assert!(isbn_valid("123456789x"));
        assert!(isbn_valid("9781234567897"));
        assert!(isbn_valid("9791843123391"));

        assert_eq!(normalize_isbn("978-1 234-567897").as_deref(), Some("9781234567897"));
        assert_eq!(normalize_isbn("9781 234567897").as_deref(), Some("9781234567897"));
        assert_eq!(normalize_isbn("123456789X").as_deref(), Some("9781234567897"));
        assert_eq!(normalize_isbn("9781234567897").as_deref(), Some("9781234567897"));
        assert_eq!(normalize_isbn("9791843123391").as_deref(), Some("9791843123391"));
        assert_eq!(normalize_isbn("978-1234567897").as_deref(), Some("9781234567897"));
        assert_eq!(normalize_isbn("0134685997").as_deref(), Some("9780134685991"));
        assert_eq!(normalize_isbn("0-596-52068-9").as_deref(), Some("9780596520687"));
    }

    #[test]
    fn deduplication_and_fuzz_utf8_safety() {
        let res = parse_identifiers("10.1000/ABC https://doi.org/10.1000/abc doi: 10.1000/abc");
        assert_eq!(res.ids.len(), 1);
        assert_eq!(res.ids[0].id, "10.1000/abc");

        for s in ["", "\0\r\n", "🦀 café 日本語", "PMID: \0 123", "ISBN-13: 978-0-13-468599-1"] {
            let _ = parse_identifiers(s);
            let _ = normalize_isbn(s);
            let _ = find_arxiv_id(s);
        }

        let json = parse_identifiers_json("PMID: 42");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["ids"][0]["kind"], "pmid");
        assert_eq!(v["ids"][0]["id"], "42");
    }

    include!("identifiers_parity_tests.rs");
}
