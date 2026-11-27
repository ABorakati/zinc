use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use zn_base::error::CoreResult;
use zn_base::traits::SqlBackend;

/// ECMAScript `\s` whitespace predicate (`White_Space` + `\uFEFF`, excluding `\u0085`).
#[inline]
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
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
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// ECMAScript `\w` word-character predicate (`[A-Za-z0-9_]`).
#[inline]
pub(crate) fn is_js_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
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
pub fn normalize_doi(s: &str) -> Option<String> {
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
            let trimmed_len = doi.trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':')).len();
            doi.truncate(trimmed_len);
        } else {
            break;
        }
    }

    if doi.is_empty() {
        None
    } else {
        Some(doi)
    }
}

/// Normalize a DOI from an arbitrary JSON value (`None` if not a string).
pub fn normalize_doi_value(v: &Value) -> Option<String> {
    v.as_str().and_then(normalize_doi)
}

/// Strip `<[^>]*>` HTML-like tags and replace each with `" "`.
fn replace_angle_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('>') {
            out.push(' ');
            rest = &after_open[close + 1..];
        } else {
            out.push('<');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

/// Normalize a title for matching: NFD, strip combining marks (U+0300..=U+036F), lowercase,
/// strip `<...>` tags, collapse non-`[a-z0-9]` runs to single ASCII space, and trim.
pub fn normalize_title(s: &str) -> String {
    let stripped: String = s
        .nfd()
        .filter(|&c| !('\u{0300}'..='\u{036f}').contains(&c))
        .collect();
    let lower = stripped.to_lowercase();
    let no_tags = replace_angle_tags(&lower);

    let mut out = String::with_capacity(no_tags.len());
    let mut in_sep = true;
    for c in no_tags.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            in_sep = false;
        } else if !in_sep {
            out.push(' ');
            in_sep = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Normalize a title from an arbitrary JSON value (`""` if not a string).
pub fn normalize_title_value(v: &Value) -> String {
    v.as_str().map(normalize_title).unwrap_or_default()
}

/// Fraction of `a`'s space-separated words that also occur in `b`.
pub fn word_overlap(a: &str, b: &str) -> f64 {
    let wa: Vec<&str> = a.split(' ').filter(|w| !w.is_empty()).collect();
    if wa.is_empty() {
        return 0.0;
    }
    let wb: HashSet<&str> = b.split(' ').filter(|w| !w.is_empty()).collect();
    let hit = wa.iter().filter(|w| wb.contains(**w)).count();
    (hit as f64) / (wa.len() as f64)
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
pub fn item_doi(data: &Map<String, Value>) -> Option<String> {
    if let Some(direct) = data.get("DOI").and_then(normalize_doi_value) {
        return Some(direct);
    }
    if let Some(extra) = data.get("extra").and_then(Value::as_str) {
        if let Some(tok) = extract_doi_from_extra(extra) {
            if let Some(d) = normalize_doi(tok) {
                return Some(d);
            }
        }
    }
    if let Some(url) = data.get("url").and_then(Value::as_str) {
        if url.to_ascii_lowercase().contains("doi.org/") {
            return normalize_doi(url);
        }
    }
    None
}

/// DOI of a Zotero item from a `serde_json::Value` (`None` if not an object).
pub fn item_doi_value(data: &Value) -> Option<String> {
    data.as_object().and_then(item_doi)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleEntry {
    pub key: String,
    pub year: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefMatchQuery {
    #[serde(default)]
    pub doi: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryRow {
    pub key: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub doi: Option<String>,
    #[serde(default)]
    pub extra: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// In-memory DOI/title index over top-level, non-deleted items.
#[derive(Debug, Clone, Default)]
pub struct LibraryIndex {
    pub size: usize,
    pub by_doi: HashMap<String, String>,
    pub by_title: HashMap<String, Vec<TitleEntry>>,
}

impl LibraryIndex {
    pub fn from_rows(rows: &[LibraryRow], exclude_key: Option<&str>) -> Self {
        let mut by_doi = HashMap::new();
        let mut by_title: HashMap<String, Vec<TitleEntry>> = HashMap::new();

        for r in rows {
            if exclude_key == Some(r.key.as_str()) {
                continue;
            }
            let mut map = Map::new();
            if let Some(d) = &r.doi {
                map.insert("DOI".to_owned(), Value::String(d.clone()));
            }
            if let Some(e) = &r.extra {
                map.insert("extra".to_owned(), Value::String(e.clone()));
            }
            if let Some(u) = &r.url {
                map.insert("url".to_owned(), Value::String(u.clone()));
            }
            if let Some(doi) = item_doi(&map) {
                by_doi.entry(doi).or_insert_with(|| r.key.clone());
            }
            if let Some(title) = &r.title {
                let t = normalize_title(title);
                if t.len() >= 10 {
                    by_title
                        .entry(t)
                        .or_default()
                        .push(TitleEntry {
                            key: r.key.clone(),
                            year: r.year,
                        });
                }
            }
        }

        Self {
            size: rows.len(),
            by_doi,
            by_title,
        }
    }

    pub fn match_ref(&self, doi: Option<&str>, title: Option<&str>, year: Option<i64>) -> Option<&str> {
        if let Some(d) = doi.and_then(normalize_doi) {
            if let Some(k) = self.by_doi.get(&d) {
                return Some(k.as_str());
            }
        }
        let t = title.map(normalize_title).unwrap_or_default();
        if t.len() < 10 {
            return None;
        }
        let cands = self.by_title.get(&t)?;
        for c in cands {
            if let (Some(ry), Some(cy)) = (year, c.year) {
                if (ry - cy).abs() <= 1 {
                    return Some(c.key.as_str());
                }
            } else if t.len() >= 30 {
                return Some(c.key.as_str());
            }
        }
        None
    }

    pub fn match_query(&self, query: &RefMatchQuery) -> Option<&str> {
        self.match_ref(query.doi.as_deref(), query.title.as_deref(), query.year)
    }
}

const LIBRARY_INDEX_SQL: &str = "SELECT key, title, year,
   json_extract(data, '$.DOI') AS doi,
   json_extract(data, '$.extra') AS extra,
   json_extract(data, '$.url') AS url
 FROM items
 WHERE parent_key IS NULL AND deleted = 0 AND item_type NOT IN ('attachment','note','annotation')";

/// Build the DOI/title index over top-level, non-deleted items from `SqlBackend`.
pub fn build_library_index(db: &dyn SqlBackend, exclude_key: Option<&str>) -> CoreResult<LibraryIndex> {
    let sql_rows = db.query_rows(LIBRARY_INDEX_SQL, &[])?;
    let mut rows = Vec::with_capacity(sql_rows.len());
    for row in sql_rows {
        let Some(key) = row.get_str("key").map(str::to_owned) else {
            continue;
        };
        let year = row.get_i64("year").or_else(|| row.get_f64("year").map(|f| f as i64));
        rows.push(LibraryRow {
            key,
            title: row.get_str("title").map(str::to_owned),
            year,
            doi: row.get_str("doi").map(str::to_owned),
            extra: row.get_str("extra").map(str::to_owned),
            url: row.get_str("url").map(str::to_owned),
        });
    }
    Ok(LibraryIndex::from_rows(&rows, exclude_key))
}

/// JSON wrapper for `normalize_doi`: returns JSON string (`"10.1000/abc"`) or `"null"`.
pub fn normalize_doi_json(s: &str) -> String {
    serde_json::to_string(&normalize_doi(s)).unwrap_or_else(|_| "null".to_owned())
}

/// JSON wrapper for `item_doi`: accepts JSON object string, returns JSON string or `"null"`.
pub fn item_doi_json(data_json: &str) -> String {
    let val: Value = match serde_json::from_str(data_json) {
        Ok(v) => v,
        Err(_) => return "null".to_owned(),
    };
    serde_json::to_string(&item_doi_value(&val)).unwrap_or_else(|_| "null".to_owned())
}

/// JSON wrapper: build an index from `rows_json` and match `ref_json`, returning JSON string key or `"null"`.
pub fn match_library_rows_json(rows_json: &str, ref_json: &str, exclude_key: Option<&str>) -> String {
    let rows: Vec<LibraryRow> = match serde_json::from_str(rows_json) {
        Ok(r) => r,
        Err(_) => return "null".to_owned(),
    };
    let query: RefMatchQuery = match serde_json::from_str(ref_json) {
        Ok(q) => q,
        Err(_) => return "null".to_owned(),
    };
    let idx = LibraryIndex::from_rows(&rows, exclude_key);
    serde_json::to_string(&idx.match_query(&query)).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_doi_basic_and_compat() {
        assert_eq!(normalize_doi("https://doi.org/10.1000/ABC.").as_deref(), Some("10.1000/abc"));
        assert_eq!(
            normalize_doi("doi: 10.1016/S0140-6736(20)30183-5).").as_deref(),
            Some("10.1016/s0140-6736(20)30183-5")
        );
        assert_eq!(normalize_doi("nothing"), None);
        assert_eq!(
            normalize_doi("http://dx.doi.org/10.1088/1748-9326/11/4/048002").as_deref(),
            Some("10.1088/1748-9326/11/4/048002")
        );

        let doi = "10.1088/1748-9326/11/4/048002";
        assert_eq!(normalize_doi(doi).as_deref(), Some(doi));
        assert_eq!(normalize_doi(&format!("Foo bar {doi}. Foo bar")).as_deref(), Some(doi));
        assert_eq!(normalize_doi(&format!("Foo bar ({doi}) foo bar")).as_deref(), Some(doi));
        assert_eq!(normalize_doi(&format!("Foo bar [{doi}] foo bar")).as_deref(), Some(doi));

        let encoded = "10.1002/1096-9128(200005)12:6%3C375::AID-CPE480%3E3.0.CO;2-M";
        let expected = "10.1002/1096-9128(200005)12:6<375::aid-cpe480>3.0.co;2-m";
        assert_eq!(normalize_doi(&format!("Foo bar {encoded}. Foo bar")).as_deref(), Some(expected));

        let encoded_url = format!("https://doi.org/{encoded}");
        assert_eq!(normalize_doi(&format!("Foo bar {encoded_url}. Foo bar")).as_deref(), Some(expected));

        assert_eq!(normalize_doi("https://doi.org/10.101/%E0%A4%A"), None);
        assert_eq!(
            normalize_doi("https%3A%2F%2Fdoi.org%2F10.1000%2Fxyz").as_deref(),
            Some("10.1000/xyz")
        );
    }

    #[test]
    fn normalize_doi_invalid_escapes_and_utf8_fuzz() {
        // Invalid % escape with >=4 registrant digits keeps text as written
        assert_eq!(
            normalize_doi("https://doi.org/10.1010/%E0%A4%A").as_deref(),
            Some("10.1010/%e0%a4%a")
        );
        // Arbitrary multi-byte UTF-8 and NUL bytes never panic
        for s in [
            "",
            "\0\0\0",
            "10.1000/\0abc",
            "🦀10.1234/café☕",
            "10.1234/日本語(テスト))].;",
            "https%3A%2F%2Fdoi.org%2F%FF%FE",
        ] {
            let _ = normalize_doi(s);
        }
    }

    #[test]
    fn normalize_title_and_word_overlap() {
        assert_eq!(
            normalize_title("Machine Learning in Liver Transplantation: Outcomes!"),
            "machine learning in liver transplantation outcomes"
        );
        assert_eq!(
            normalize_title("A <i>new</i> study of naïve café"),
            "a new study of naive cafe"
        );
        assert_eq!(normalize_title("  ---  "), "");

        assert_eq!(word_overlap("", "a b"), 0.0);
        assert_eq!(word_overlap("a b", "b c"), 0.5);
        assert_eq!(word_overlap("a b", "a b c"), 1.0);
    }

    #[test]
    fn item_doi_sources() {
        let d1 = json!({ "DOI": "https://doi.org/10.1000/AAA", "extra": "DOI: 10.1000/BBB" });
        assert_eq!(item_doi_value(&d1).as_deref(), Some("10.1000/aaa"));

        let d2 = json!({ "extra": "PMID: 123\n  DOI: 10.1000/BBB\n" });
        assert_eq!(item_doi_value(&d2).as_deref(), Some("10.1000/bbb"));

        let d3 = json!({ "url": "https://doi.org/10.1000/CCC" });
        assert_eq!(item_doi_value(&d3).as_deref(), Some("10.1000/ccc"));

        let d4 = json!({ "url": "https://example.org/paper" });
        assert_eq!(item_doi_value(&d4), None);
    }

    #[test]
    fn library_index_matches_doi_and_title_year() {
        let rows = vec![
            LibraryRow {
                key: "PAPER001".into(),
                title: Some("The citing paper".into()),
                year: Some(2023),
                doi: Some("10.1234/Citing.1".into()),
                extra: None,
                url: None,
            },
            LibraryRow {
                key: "LIBDOI01".into(),
                title: Some("Different title entirely".into()),
                year: Some(2020),
                doi: Some("10.1000/aaa".into()),
                extra: None,
                url: None,
            },
            LibraryRow {
                key: "LIBTIT01".into(),
                title: Some("Machine Learning in Liver Transplantation: Outcomes!".into()),
                year: Some(2019),
                doi: None,
                extra: None,
                url: None,
            },
        ];
        let idx = LibraryIndex::from_rows(&rows, None);
        assert_eq!(idx.size, 3);
        assert_eq!(idx.match_ref(Some("https://doi.org/10.1000/AAA"), None, None), Some("LIBDOI01"));
        assert_eq!(
            idx.match_ref(None, Some("Machine learning in liver transplantation outcomes"), Some(2020)),
            Some("LIBTIT01")
        );
        assert_eq!(
            idx.match_ref(None, Some("Machine learning in liver transplantation outcomes"), Some(2015)),
            None
        );
        // Long title (>= 30 chars normalized) matches without year
        assert_eq!(
            idx.match_ref(None, Some("Machine learning in liver transplantation outcomes"), None),
            Some("LIBTIT01")
        );
        assert_eq!(idx.match_ref(None, Some("Unknown"), Some(2020)), None);

        // Exclude key still keeps size = rows.len()
        let idx_excl = LibraryIndex::from_rows(&rows, Some("LIBDOI01"));
        assert_eq!(idx_excl.size, 3);
        assert_eq!(idx_excl.match_ref(Some("10.1000/aaa"), None, None), None);
    }

    #[test]
    fn json_wrappers() {
        assert_eq!(normalize_doi_json("https://doi.org/10.1000/ABC."), "\"10.1000/abc\"");
        assert_eq!(normalize_doi_json("nope"), "null");
        assert_eq!(item_doi_json(r#"{"DOI":"10.1000/X"}"#), "\"10.1000/x\"");
        assert_eq!(item_doi_json("not json"), "null");
    }
}
