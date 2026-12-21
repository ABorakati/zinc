//! FTS5 query tokenization, escaping, and highlight/snippet helpers.
//!
//! Port of the query, sanitisation, and highlight helpers in `core/src/search.ts`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::search::fold::fold_search_text;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::migrations::search_text::segment_cjk;

pub const MAX_QUERY_TERMS: usize = 32;
pub const SNIPPET_SQL: &str = "snippet(search, -1, '<mark>', '</mark>', '…', 16) AS snippet";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchedIn {
    Metadata,
    Notes,
    Fulltext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    /// Words separated by single spaces.
    pub text: String,
    pub prefix: bool,
}

#[inline]
fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Strip HTML markup and decode basic entities to normalized plain text.
pub fn strip_html(html: &str) -> String {
    zn_base::html::strip_html(html)
}

/// Split user input into safe FTS5 terms: bare words, `"quoted phrases"`, and a trailing `*` for prefix match.
///
/// Matches `parseQuery` in `core/src/search.ts` (`/"([^"]*)"|(\S+)/g`, split on `/[^\p{L}\p{N}]+/u`, max 32 terms).
pub fn parse_query(q: &str) -> Vec<Term> {
    let mut terms = Vec::new();
    let bytes = q.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() && terms.len() < MAX_QUERY_TERMS {
        let ch = q[pos..].chars().next().unwrap();
        if is_js_ws(ch) {
            pos += ch.len_utf8();
            continue;
        }

        let (raw, is_quoted) = if ch == '"' {
            let after_open = pos + 1;
            if let Some(rel_close) = q[after_open..].find('"') {
                let end_quote = after_open + rel_close;
                pos = end_quote + 1;
                (&q[after_open..end_quote], true)
            } else {
                // Unterminated quote: falls back to `(\S+)` alternation in JS regex.
                let mut end = pos + 1;
                while end < bytes.len() {
                    let c = q[end..].chars().next().unwrap();
                    if is_js_ws(c) {
                        break;
                    }
                    end += c.len_utf8();
                }
                let slice = &q[pos..end];
                pos = end;
                (slice, false)
            }
        } else {
            let mut end = pos + ch.len_utf8();
            while end < bytes.len() {
                let c = q[end..].chars().next().unwrap();
                if is_js_ws(c) {
                    break;
                }
                end += c.len_utf8();
            }
            let slice = &q[pos..end];
            pos = end;
            (slice, false)
        };

        let prefix = !is_quoted && raw.ends_with('*');
        let folded = fold_search_text(raw);
        let text = split_alnum_words(folded.as_ref());
        if text.is_empty() {
            continue;
        }
        terms.push(Term { text, prefix });
    }

    terms
}

fn split_alnum_words(raw: &str) -> String {
    let mut out = String::new();
    for word in raw.split(|c: char| !is_word_char(c)) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub fn term_to_fts(t: &Term) -> String {
    let text = segment_cjk(&t.text);
    if t.prefix {
        format!("\"{text}\"*")
    } else {
        format!("\"{text}\"")
    }
}

/// Convert raw user input into a safe FTS5 `MATCH` expression.
pub fn sanitize_query(q: &str) -> String {
    parse_query(q)
        .iter()
        .map(term_to_fts)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Escape a substring term for FTS5 trigram `MATCH` (`"..."` with doubled quotes).
pub fn fts5_escape_trigram(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// For a page of hits, find which column groups matched (`metadata`, `notes`, `fulltext`).
///
/// Cost depends only on the page size, not on how many documents match.
pub fn matched_in_all(
    db: &dyn SqlBackend,
    rowids: &[i64],
    match_expr: &str,
) -> CoreResult<HashMap<i64, Vec<MatchedIn>>> {
    let mut out: HashMap<i64, Vec<MatchedIn>> = rowids.iter().map(|&r| (r, Vec::new())).collect();
    if rowids.is_empty() {
        return Ok(out);
    }
    let hl_cols: Vec<String> = (0..7)
        .map(|col| format!("highlight(search, {col}, '\x01', '\x02') AS c{col}"))
        .collect();
    let sql = format!(
        "SELECT s.rowid AS rowid, {} FROM json_each(?2) j CROSS JOIN search s ON s.rowid = j.value WHERE search MATCH ?1",
        hl_cols.join(", ")
    );
    let rowids_json = serde_json::to_string(rowids)?;
    let rows = db.query_rows(
        &sql,
        &[
            SqlValue::Text(match_expr.to_owned()),
            SqlValue::Text(rowids_json),
        ],
    )?;
    for row in rows {
        let Some(rowid) = row.get_i64("rowid") else {
            continue;
        };
        let has = |idx: usize| -> bool {
            row.at(idx + 1)
                .and_then(SqlValue::as_str)
                .is_some_and(|s| s.contains('\x01'))
        };
        if let Some(list) = out.get_mut(&rowid) {
            if (0..5).any(has) {
                list.push(MatchedIn::Metadata);
            }
            if has(5) {
                list.push(MatchedIn::Notes);
            }
            if has(6) {
                list.push(MatchedIn::Fulltext);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_terms_and_supports_trailing_wildcard() {
        assert_eq!(sanitize_query("deep learn*"), "\"deep\" \"learn\"*");
        assert_eq!(sanitize_query("\"exact phrase\" other"), "\"exact phrase\" \"other\"");
        assert!(parse_query("").is_empty());
        assert!(parse_query("   \t\n\u{FEFF} ").is_empty());
    }

    #[test]
    fn handles_nasty_and_malformed_queries_without_panicking() {
        let nasty = [
            "\"",
            "(",
            ")",
            "AND",
            "OR",
            "NOT",
            "NEAR(",
            "title:",
            "a OR",
            "*",
            "-foo",
            "foo*bar",
            "^x",
            "'; DROP TABLE items;--",
            "{",
            "\\",
            "\"unterminated phrase",
            "title : foo",
            "é ü ñ",
            "a\0b\0c",
            "\"\"\"\"",
            "日本語* \"中文 測試\" café",
        ];
        for q in nasty {
            let _ = sanitize_query(q);
        }
        assert_eq!(sanitize_query("*"), "");
        assert_eq!(sanitize_query("\"unterminated phrase"), "\"unterminated\" \"phrase\"");
        assert_eq!(sanitize_query("foo*bar"), "\"foo bar\"");
        assert_eq!(sanitize_query("\"foo*\""), "\"foo\"");
    }

    #[test]
    fn caps_at_32_terms() {
        let many = (0..50).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        assert_eq!(parse_query(&many).len(), 32);
    }

    #[test]
    fn fts5_trigram_escape_doubles_quotes() {
        assert_eq!(fts5_escape_trigram("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn parse_query_folds_accents_typographics_and_ligatures() {
        assert_eq!(sanitize_query("café"), "\"cafe\"");
        assert_eq!(sanitize_query("Straße"), "\"strasse\"");
        assert_eq!(sanitize_query("ﬁancée"), "\"fiancee\"");
        assert_eq!(sanitize_query("can’t"), sanitize_query("can't"));
        assert_eq!(sanitize_query("co–op"), sanitize_query("co-op"));
        // Each CJK character is its own word (zero-width space between them); ば stays one character.
        assert_eq!(sanitize_query("ばね"), "\"ば\u{200b}ね\"");
        assert_ne!(sanitize_query("ばね"), sanitize_query("はね"));
    }
}
