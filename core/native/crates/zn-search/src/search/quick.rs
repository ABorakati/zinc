//! Toolbar quick-search SQL compilation (trigram FTS5, `<3`-char LIKE fallback,
//! `fields` / `everything` modes, and `rebuild_quick_index` wrapper).
//!
//! Mirrors `assertQuickMode` / `quickSearchClause` in `core/src/searches/compile.ts`
//! and the `titleCreatorYear` trigram/LIKE logic in `core/src/db.ts`.

use std::borrow::Cow;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::search::fold::fold_search_text;
use crate::search::query::fts5_escape_trigram;
use crate::searches::eval::{compile_condition_clause_with, like_esc};
use crate::searches::store::ensure_search_schema;
use crate::searches::types::{
    ConditionGroup, ConditionNode, Operator, QuickSearchMode, SearchCondition, DEFAULT_OPTIONS,
};
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{creator_name_match, search_terms};

const ESC: &str = "ESCAPE '\\'";
const MAX_QUICK_TERMS: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuickSearchClause {
    pub sql: String,
    pub params: Vec<SqlValue>,
}

pub fn assert_quick_mode(mode: &str) -> CoreResult<QuickSearchMode> {
    QuickSearchMode::parse(mode)
}

/// Checks whether this library database has the `quick_search` trigram virtual table (migration 3).
pub fn has_quick_index(db: &dyn SqlBackend) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_search'",
        &[],
    )?;
    Ok(!rows.is_empty())
}

/// Rebuilds the `quick_search` trigram index from `items` and `bbt_keys`.
pub fn rebuild_quick_index(db: &dyn SqlBackend) -> CoreResult<()> {
    zn_db::migrations::rebuild_quick_index(db)
}

#[inline]
fn split_js_ws(q: &str) -> impl Iterator<Item = &str> {
    q.split(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .filter(|s| !s.is_empty())
}

/// `WHERE` fragment (over items alias `i`) for the toolbar search box (`compile.ts::quickSearchClause`).
///
/// Every word must match. `fields`: any field, citation key or tag. `everything`: also child notes and extracted full text.
/// The index flags select the trigram candidate sets for metadata and tags, respectively.
pub fn quick_search_clause(
    q: &str,
    mode: QuickSearchMode,
    quick_all: bool,
    tag_trigram: bool,
) -> CoreResult<QuickSearchClause> {
    if mode != QuickSearchMode::TitleCreatorYear {
        let (sql, params, _) = zn_db::db::items::quick_search_extended(
            search_terms(q),
            mode == QuickSearchMode::Everything,
            quick_all,
            tag_trigram,
        );
        return Ok(QuickSearchClause { sql, params });
    }

    let mut params = Vec::new();
    let mut parts = Vec::new();

    for term in search_terms(q).take(MAX_QUICK_TERMS) {
        let like = SqlValue::Text(format!("%{}%", like_esc(term)));
        parts.push(format!(
            "(i.title LIKE ? {ESC} OR i.creators_summary LIKE ? {ESC} OR CAST(i.year AS TEXT) LIKE ? {ESC})"
        ));
        params.extend([like.clone(), like.clone(), like]);
    }

    Ok(QuickSearchClause {
        sql: if parts.is_empty() {
            "1".to_owned()
        } else {
            parts.join(" AND ")
        },
        params,
    })
}

/// Full `db.ts` quick-search filter: uses the `quick_search` trigram index for terms >= 3 chars
/// in `titleCreatorYear` mode (with LIKE + `bbt_keys` fallback for < 3 chars or pre-migration-3 DBs),
/// and ensures search schema + `quick_search_clause` for `fields` / `everything`.
///
/// Structured Zotero-11 quick-search queries (shorthands like `by:smith`, `tag:foo`, `after:2020`,
/// boolean ops `and`/`or`/`not`/`-`, parentheses, and natural-language clauses like
/// `creator is smith`) are parsed and compiled automatically while plain queries stay on the
/// fast trigram/LIKE path.
pub fn quick_search_sql(
    db: &dyn SqlBackend,
    q: &str,
    mode: QuickSearchMode,
) -> CoreResult<QuickSearchClause> {
    if may_have_structured_syntax(q) {
        let parsed = parse_structured_quick_query(q);
        if parsed.has_structured_syntax {
            #[cfg(not(target_arch = "wasm32"))]
            let now_ms = crate::searches::eval::system_now_ms();
            #[cfg(target_arch = "wasm32")]
            let now_ms = 0;
            return compile_structured_quick_query(db, &parsed, mode, now_ms);
        }
    }

    if mode != QuickSearchMode::TitleCreatorYear {
        ensure_search_schema(db)?;
        let quick_all = zn_db::migrations::has_quick_all(db)?;
        let tag_trigram = zn_db::migrations::has_tag_trigram(db)?;
        return quick_search_clause(q, mode, quick_all, tag_trigram);
    }

    let trigram = has_quick_index(db)?;
    let quick_all = zn_db::migrations::has_quick_all(db)?;
    let mut parts = Vec::new();
    let mut params = Vec::new();

    for term in search_terms(q).take(MAX_QUICK_TERMS) {
        parts.push(plain_term_title_creator_year_sql(term, trigram, quick_all, &mut params));
    }

    Ok(QuickSearchClause {
        sql: if parts.is_empty() {
            "1".to_owned()
        } else {
            parts.join(" AND ")
        },
        params,
    })
}

fn plain_term_title_creator_year_sql(
    term: &str,
    trigram: bool,
    quick_all: bool,
    params: &mut Vec<SqlValue>,
) -> String {
    let clean = strip_nul(term);
    if clean.is_empty() {
        return "1".to_owned();
    }
    let single = |t: &str, params: &mut Vec<SqlValue>| -> String {
        if trigram && t.chars().count() >= 3 {
            params.push(SqlValue::Text(fts5_escape_trigram(t)));
            let creators = creator_name_match(t, quick_all, params);
            return format!(
                "(i.rowid IN (SELECT rowid FROM quick_search WHERE quick_search MATCH ?) OR {creators})"
            );
        }
        let like = format!("%{}%", like_esc(t));
        for _ in 0..4 {
            params.push(SqlValue::Text(like.clone()));
        }
        let creators = creator_name_match(t, quick_all, params);
        format!(
            "(i.title LIKE ? {ESC} OR i.creators_summary LIKE ? {ESC} OR CAST(i.year AS TEXT) LIKE ? {ESC} OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {ESC}) OR {creators})"
        )
    };
    let folded = fold_search_text(clean.as_ref());
    if folded.as_ref() == clean.as_ref() || folded.as_ref().eq_ignore_ascii_case(clean.as_ref()) {
        single(clean.as_ref(), params)
    } else {
        let raw_sql = single(clean.as_ref(), params);
        let folded_sql = single(folded.as_ref(), params);
        format!("({raw_sql} OR {folded_sql})")
    }
}

#[inline]
fn strip_nul(term: &str) -> Cow<'_, str> {
    if term.contains('\0') {
        Cow::Owned(term.replace('\0', ""))
    } else {
        Cow::Borrowed(term)
    }
}

// ---------------------------------------------------------------- structured quick-search syntax

/// Highlighting token category produced by [`tokenize_quick_query`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuickTokenKind {
    FieldKey,
    Operator,
    BooleanOp,
    Quote,
    Paren,
    Value,
    Plain,
}

/// Byte span and kind for inline syntax highlighting in the quick-search box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickTokenSpan {
    pub range: Range<usize>,
    pub kind: QuickTokenKind,
}

/// A parsed `field <op> value` clause inside a [`StructuredQuickQuery`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickFieldClause {
    pub field: String,
    pub operator: Operator,
    pub value: String,
}

/// Recursive boolean expression tree produced by [`parse_structured_quick_query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuickExpr {
    Term { text: String, exact: bool },
    Field(QuickFieldClause),
    Not(Box<QuickExpr>),
    And(Vec<QuickExpr>),
    Or(Vec<QuickExpr>),
}

/// Parsed representation of a quick-search bar query.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StructuredQuickQuery {
    pub expr: Option<QuickExpr>,
    /// `true` if the query used any structured field clause, boolean operator, negation, or parens.
    pub has_structured_syntax: bool,
}

/// Cheap pre-scan so purely plain queries skip allocating lexer/AST buffers.
#[inline]
fn may_have_structured_syntax(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut prev_ws = true;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b':' | b'(' | b')' | b'&' | b'|') {
            return true;
        }
        if b == b'-' && prev_ws && i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
            return true;
        }
        prev_ws = b.is_ascii_whitespace();
    }
    // Check for keyword boolean operators (`and`, `or`, `not`) or natural-language operators (`is`, `contains`, ...).
    let mut count = 0usize;
    for word in split_js_ws(input) {
        count += 1;
        let w = word.to_ascii_lowercase();
        if matches!(
            w.as_str(),
            "and"
                | "or"
                | "not"
                | "is"
                | "isnot"
                | "contains"
                | "doesnotcontain"
                | "beginswith"
                | "startswith"
                | "isbefore"
                | "isafter"
                | "isinthelast"
                | "isempty"
                | "isnotempty"
                | "isgreaterthan"
                | "islessthan"
        ) {
            return true;
        }
        if count > 64 {
            break;
        }
    }
    false
}

/// Maps shorthand prefixes (e.g. `by:`, `author:`, `after:`) to `(canonical_field, default_operator)`.
fn resolve_shorthand_prefix(prefix: &str) -> Option<(&'static str, Operator)> {
    match prefix.to_ascii_lowercase().as_str() {
        "by" | "author" | "creator" => Some(("creator", Operator::Contains)),
        "after" => Some(("date", Operator::IsAfter)),
        "before" => Some(("date", Operator::IsBefore)),
        "year" => Some(("year", Operator::Is)),
        "tag" => Some(("tag", Operator::Is)),
        "title" => Some(("title", Operator::Contains)),
        "type" | "itemtype" => Some(("itemType", Operator::Is)),
        "doi" => Some(("DOI", Operator::Contains)),
        "venue" | "journal" | "publication" | "publicationtitle" => {
            Some(("publicationTitle", Operator::Contains))
        }
        "collection" => Some(("collection", Operator::Is)),
        "note" => Some(("note", Operator::Contains)),
        "abstract" | "abstractnote" => Some(("abstractNote", Operator::Contains)),
        "publisher" => Some(("publisher", Operator::Contains)),
        "language" => Some(("language", Operator::Is)),
        "annotationtype" => Some(("annotationType", Operator::Is)),
        "annotationcolor" => Some(("annotationColor", Operator::Is)),
        "annotationauthor" => Some(("annotationAuthor", Operator::Contains)),
        "storagetype" | "attachmentstoragetype" => {
            Some(("attachmentStorageType", Operator::Is))
        }
        "filetype" | "attachmentfiletype" => Some(("attachmentFileType", Operator::Is)),
        _ => None,
    }
}

/// Maps recognized natural-language field names to canonical search engine field names.
fn resolve_nl_field(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "title" => Some("title"),
        "creator" | "author" | "by" => Some("creator"),
        "year" => Some("year"),
        "date" => Some("date"),
        "dateadded" => Some("dateAdded"),
        "datemodified" => Some("dateModified"),
        "publication" | "publicationtitle" | "venue" | "journal" => Some("publicationTitle"),
        "type" | "itemtype" => Some("itemType"),
        "tag" => Some("tag"),
        "collection" => Some("collection"),
        "note" => Some("note"),
        "doi" => Some("DOI"),
        "abstract" | "abstractnote" => Some("abstractNote"),
        "publisher" => Some("publisher"),
        "isbn" => Some("ISBN"),
        "issn" => Some("ISSN"),
        "url" => Some("url"),
        "volume" => Some("volume"),
        "issue" => Some("issue"),
        "pages" => Some("pages"),
        "language" => Some("language"),
        "attachmentfiletype" | "filetype" => Some("attachmentFileType"),
        "attachmentstoragetype" | "storagetype" => Some("attachmentStorageType"),
        "attachmentlastread" | "lastread" => Some("attachmentLastRead"),
        "fulltextcontent" | "fulltext" => Some("fulltextContent"),
        "annotationtype" => Some("annotationType"),
        "annotationcolor" => Some("annotationColor"),
        "annotationauthor" => Some("annotationAuthor"),
        "annotationcount" => Some("annotationCount"),
        "attachmentcount" => Some("attachmentCount"),
        "notecount" => Some("noteCount"),
        "tagcount" => Some("tagCount"),
        "anyfield" => Some("anyField"),
        _ => None,
    }
}

/// Maps natural-language operator words to engine [`Operator`] values.
fn resolve_nl_operator(word: &str) -> Option<Operator> {
    match word.to_ascii_lowercase().as_str() {
        "is" => Some(Operator::Is),
        "isnot" | "!=" => Some(Operator::IsNot),
        "contains" => Some(Operator::Contains),
        "doesnotcontain" => Some(Operator::DoesNotContain),
        "beginswith" | "startswith" => Some(Operator::BeginsWith),
        "isbefore" | "before" | "<" => Some(Operator::IsBefore),
        "isafter" | "after" | ">" => Some(Operator::IsAfter),
        "isinthelast" => Some(Operator::IsInTheLast),
        "isempty" => Some(Operator::IsEmpty),
        "isnotempty" => Some(Operator::IsNotEmpty),
        "isgreaterthan" => Some(Operator::IsGreaterThan),
        "islessthan" => Some(Operator::IsLessThan),
        _ => None,
    }
}

#[derive(Debug, Clone)]
enum LexTok<'a> {
    LParen(usize),
    RParen(usize),
    And(Range<usize>),
    Or(Range<usize>),
    Not(Range<usize>),
    Shorthand {
        key_range: Range<usize>,
        colon_range: Range<usize>,
        val_open_quote: Option<usize>,
        val_range: Range<usize>,
        val_close_quote: Option<usize>,
        field: &'static str,
        operator: Operator,
        value: String,
    },
    Quoted {
        open_quote: usize,
        content_range: Range<usize>,
        close_quote: Option<usize>,
        text: String,
    },
    Word {
        range: Range<usize>,
        raw: &'a str,
    },
}

fn scan_quoted(input: &str, open_pos: usize) -> (Range<usize>, Option<usize>, String, usize) {
    let bytes = input.as_bytes();
    let content_start = open_pos + 1;
    let mut i = content_start;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'"' | b'\\') {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'"' {
            return (content_start..i, Some(i), out, i + 1);
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (content_start..bytes.len(), None, out, bytes.len())
}

fn is_bare_stop(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'"')
}

/// Single-pass zero-copy lexer producing structured tokens for both parsing and highlighting.
fn lex_quick_query<'a>(input: &'a str) -> Vec<LexTok<'a>> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let ch = input[pos..].chars().next().unwrap();
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            pos += ch.len_utf8();
            continue;
        }
        match ch {
            '(' => {
                tokens.push(LexTok::LParen(pos));
                pos += 1;
                continue;
            }
            ')' => {
                tokens.push(LexTok::RParen(pos));
                pos += 1;
                continue;
            }
            '"' => {
                let (content_range, close_quote, text, next) = scan_quoted(input, pos);
                tokens.push(LexTok::Quoted {
                    open_quote: pos,
                    content_range,
                    close_quote,
                    text,
                });
                pos = next;
                continue;
            }
            '-' if pos + 1 < bytes.len() => {
                let next_ch = input[pos + 1..].chars().next().unwrap();
                if !next_ch.is_whitespace() && next_ch != '\u{FEFF}' && next_ch != ')' {
                    tokens.push(LexTok::Not(pos..pos + 1));
                    pos += 1;
                    continue;
                }
            }
            _ => {}
        }

        // Read contiguous non-whitespace word (stopping before `(`, `)`, `"`).
        let start = pos;
        let mut end = pos;
        let mut first_colon: Option<usize> = None;
        while end < bytes.len() {
            let b = bytes[end];
            if b < 0x80 {
                if is_bare_stop(b) {
                    break;
                }
                if b == b':' && first_colon.is_none() {
                    first_colon = Some(end);
                }
                end += 1;
            } else {
                let c = input[end..].chars().next().unwrap();
                if c.is_whitespace() || c == '\u{FEFF}' {
                    break;
                }
                end += c.len_utf8();
            }
        }

        // Check shorthand `prefix:value` when there is NO whitespace after `:`.
        if let Some(colon) = first_colon {
            let prefix = &input[start..colon];
            if let Some((field, operator)) = resolve_shorthand_prefix(prefix) {
                let after_colon = colon + 1;
                if after_colon < bytes.len() && bytes[after_colon] == b'"' {
                    let (content_range, close_quote, value, next) =
                        scan_quoted(input, after_colon);
                    tokens.push(LexTok::Shorthand {
                        key_range: start..colon,
                        colon_range: colon..after_colon,
                        val_open_quote: Some(after_colon),
                        val_range: content_range,
                        val_close_quote: close_quote,
                        field,
                        operator,
                        value,
                    });
                    pos = next;
                    continue;
                }
                if after_colon < end {
                    let raw_val = &input[after_colon..end];
                    tokens.push(LexTok::Shorthand {
                        key_range: start..colon,
                        colon_range: colon..after_colon,
                        val_open_quote: None,
                        val_range: after_colon..end,
                        val_close_quote: None,
                        field,
                        operator,
                        value: raw_val.to_owned(),
                    });
                    pos = end;
                    continue;
                }
            }
        }

        let raw = &input[start..end];
        if raw.eq_ignore_ascii_case("and") || raw == "&&" {
            tokens.push(LexTok::And(start..end));
        } else if raw.eq_ignore_ascii_case("or") || raw == "||" {
            tokens.push(LexTok::Or(start..end));
        } else if raw.eq_ignore_ascii_case("not") {
            tokens.push(LexTok::Not(start..end));
        } else {
            tokens.push(LexTok::Word {
                range: start..end,
                raw,
            });
        }
        pos = end;
    }

    tokens
}

fn is_period_unit(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let base = lower.strip_suffix('s').unwrap_or(&lower);
    matches!(base, "day" | "week" | "month" | "year")
}

/// Tokenize a quick-search query into byte-range spans for inline UI syntax highlighting.
pub fn tokenize_quick_query(input: &str) -> Vec<QuickTokenSpan> {
    let toks = lex_quick_query(input);
    let mut spans = Vec::with_capacity(toks.len());
    let mut i = 0usize;

    while i < toks.len() {
        match &toks[i] {
            LexTok::LParen(p) | LexTok::RParen(p) => {
                spans.push(QuickTokenSpan {
                    range: *p..*p + 1,
                    kind: QuickTokenKind::Paren,
                });
                i += 1;
            }
            LexTok::And(r) | LexTok::Or(r) => {
                spans.push(QuickTokenSpan {
                    range: r.clone(),
                    kind: QuickTokenKind::BooleanOp,
                });
                i += 1;
            }
            LexTok::Not(range) => {
                spans.push(QuickTokenSpan {
                    range: range.clone(),
                    kind: QuickTokenKind::BooleanOp,
                });
                i += 1;
            }
            LexTok::Shorthand {
                key_range,
                colon_range,
                val_open_quote,
                val_range,
                val_close_quote,
                ..
            } => {
                spans.push(QuickTokenSpan {
                    range: key_range.clone(),
                    kind: QuickTokenKind::FieldKey,
                });
                spans.push(QuickTokenSpan {
                    range: colon_range.clone(),
                    kind: QuickTokenKind::Operator,
                });
                if let Some(oq) = val_open_quote {
                    spans.push(QuickTokenSpan {
                        range: *oq..*oq + 1,
                        kind: QuickTokenKind::Quote,
                    });
                }
                if !val_range.is_empty() {
                    spans.push(QuickTokenSpan {
                        range: val_range.clone(),
                        kind: QuickTokenKind::Value,
                    });
                }
                if let Some(cq) = val_close_quote {
                    spans.push(QuickTokenSpan {
                        range: *cq..*cq + 1,
                        kind: QuickTokenKind::Quote,
                    });
                }
                i += 1;
            }
            LexTok::Quoted {
                open_quote,
                content_range,
                close_quote,
                ..
            } => {
                spans.push(QuickTokenSpan {
                    range: *open_quote..*open_quote + 1,
                    kind: QuickTokenKind::Quote,
                });
                if !content_range.is_empty() {
                    spans.push(QuickTokenSpan {
                        range: content_range.clone(),
                        kind: QuickTokenKind::Plain,
                    });
                }
                if let Some(cq) = close_quote {
                    spans.push(QuickTokenSpan {
                        range: *cq..*cq + 1,
                        kind: QuickTokenKind::Quote,
                    });
                }
                i += 1;
            }
            LexTok::Word { range, raw } => {
                // Detect natural-language `<field> <op> [<value>]` pattern.
                if let Some(_field) = resolve_nl_field(raw)
                    && let Some(LexTok::Word {
                        range: op_range,
                        raw: op_raw,
                    }) = toks.get(i + 1)
                    && let Some(op) = resolve_nl_operator(op_raw)
                {
                    spans.push(QuickTokenSpan {
                        range: range.clone(),
                        kind: QuickTokenKind::FieldKey,
                    });
                    spans.push(QuickTokenSpan {
                        range: op_range.clone(),
                        kind: QuickTokenKind::Operator,
                    });
                    if op.is_valueless() {
                        i += 2;
                        continue;
                    }
                    match toks.get(i + 2) {
                        Some(LexTok::Quoted {
                            open_quote,
                            content_range,
                            close_quote,
                            ..
                        }) => {
                            spans.push(QuickTokenSpan {
                                range: *open_quote..*open_quote + 1,
                                kind: QuickTokenKind::Quote,
                            });
                            if !content_range.is_empty() {
                                spans.push(QuickTokenSpan {
                                    range: content_range.clone(),
                                    kind: QuickTokenKind::Value,
                                });
                            }
                            if let Some(cq) = close_quote {
                                spans.push(QuickTokenSpan {
                                    range: *cq..*cq + 1,
                                    kind: QuickTokenKind::Quote,
                                });
                            }
                            i += 3;
                            continue;
                        }
                        Some(LexTok::Word { range: vr, raw: vw }) => {
                            if op == Operator::IsInTheLast
                                && vw.bytes().all(|b| b.is_ascii_digit())
                                && let Some(LexTok::Word {
                                    range: ur,
                                    raw: uw,
                                }) = toks.get(i + 3)
                                && is_period_unit(uw)
                            {
                                spans.push(QuickTokenSpan {
                                    range: vr.start..ur.end,
                                    kind: QuickTokenKind::Value,
                                });
                                i += 4;
                                continue;
                            }
                            spans.push(QuickTokenSpan {
                                range: vr.clone(),
                                kind: QuickTokenKind::Value,
                            });
                            i += 3;
                            continue;
                        }
                        _ => {
                            i += 2;
                            continue;
                        }
                    }
                }
                spans.push(QuickTokenSpan {
                    range: range.clone(),
                    kind: QuickTokenKind::Plain,
                });
                i += 1;
            }
        }
    }

    spans
}

struct Parser<'a> {
    toks: Vec<LexTok<'a>>,
    pos: usize,
    structured: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&LexTok<'a>> {
        self.toks.get(self.pos)
    }

    fn parse_or(&mut self) -> Option<QuickExpr> {
        let first = self.parse_and()?;
        let mut items = vec![first];
        while matches!(self.peek(), Some(LexTok::Or(_))) {
            self.structured = true;
            self.pos += 1;
            if let Some(rhs) = self.parse_and() {
                items.push(rhs);
            }
        }
        if items.len() == 1 {
            items.pop()
        } else {
            Some(QuickExpr::Or(items))
        }
    }

    fn parse_and(&mut self) -> Option<QuickExpr> {
        let first = self.parse_not()?;
        let mut items = vec![first];
        loop {
            match self.peek() {
                Some(LexTok::And(_)) => {
                    self.structured = true;
                    self.pos += 1;
                    if let Some(rhs) = self.parse_not() {
                        items.push(rhs);
                    }
                }
                None | Some(LexTok::Or(_)) | Some(LexTok::RParen(_)) => break,
                _ => {
                    if let Some(rhs) = self.parse_not() {
                        items.push(rhs);
                    } else {
                        break;
                    }
                }
            }
        }
        if items.len() == 1 {
            items.pop()
        } else {
            Some(QuickExpr::And(items))
        }
    }

    fn parse_not(&mut self) -> Option<QuickExpr> {
        if let Some(LexTok::Not(_)) = self.peek() {
            self.structured = true;
            self.pos += 1;
            return self.parse_not().map(|inner| QuickExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<QuickExpr> {
        loop {
            let tok = self.toks.get(self.pos)?.clone();
            match tok {
                LexTok::LParen(_) => {
                    self.structured = true;
                    self.pos += 1;
                    let inner = self.parse_or();
                    if matches!(self.peek(), Some(LexTok::RParen(_))) {
                        self.pos += 1;
                    }
                    if inner.is_some() {
                        return inner;
                    }
                    continue;
                }
                LexTok::RParen(_) => {
                    // Gracefully skip stray closing parenthesis.
                    self.pos += 1;
                    continue;
                }
                LexTok::And(_) | LexTok::Or(_) => {
                    // Gracefully skip stray binary operator.
                    self.structured = true;
                    self.pos += 1;
                    continue;
                }
                LexTok::Not(_) => {
                    return self.parse_not();
                }
                LexTok::Shorthand {
                    field,
                    operator,
                    value,
                    ..
                } => {
                    self.structured = true;
                    self.pos += 1;
                    if value.is_empty() && !operator.is_valueless() {
                        continue;
                    }
                    return Some(QuickExpr::Field(QuickFieldClause {
                        field: field.to_owned(),
                        operator,
                        value,
                    }));
                }
                LexTok::Quoted { text, .. } => {
                    self.pos += 1;
                    if text.is_empty() {
                        continue;
                    }
                    return Some(QuickExpr::Term { text, exact: true });
                }
                LexTok::Word { raw, .. } => {
                    if let Some(field) = resolve_nl_field(raw)
                        && let Some(LexTok::Word { raw: op_raw, .. }) = self.toks.get(self.pos + 1)
                        && let Some(op) = resolve_nl_operator(op_raw)
                    {
                        self.structured = true;
                        if op.is_valueless() {
                            self.pos += 2;
                            return Some(QuickExpr::Field(QuickFieldClause {
                                field: field.to_owned(),
                                operator: op,
                                value: String::new(),
                            }));
                        }
                        match self.toks.get(self.pos + 2).cloned() {
                            Some(LexTok::Quoted { text, .. }) => {
                                self.pos += 3;
                                return Some(QuickExpr::Field(QuickFieldClause {
                                    field: field.to_owned(),
                                    operator: op,
                                    value: text,
                                }));
                            }
                            Some(LexTok::Word { raw: vw, .. }) => {
                                if op == Operator::IsInTheLast
                                    && vw.bytes().all(|b| b.is_ascii_digit())
                                    && let Some(LexTok::Word { raw: uw, .. }) =
                                        self.toks.get(self.pos + 3)
                                    && is_period_unit(uw)
                                {
                                    let val = format!("{vw} {uw}");
                                    self.pos += 4;
                                    return Some(QuickExpr::Field(QuickFieldClause {
                                        field: field.to_owned(),
                                        operator: op,
                                        value: val,
                                    }));
                                }
                                let val = vw.to_owned();
                                self.pos += 3;
                                return Some(QuickExpr::Field(QuickFieldClause {
                                    field: field.to_owned(),
                                    operator: op,
                                    value: val,
                                }));
                            }
                            _ => {
                                // Dangling `<field> <op>` falls back to plain literal words.
                                self.pos += 1;
                                return Some(QuickExpr::Term {
                                    text: raw.to_owned(),
                                    exact: false,
                                });
                            }
                        }
                    }
                    self.pos += 1;
                    return Some(QuickExpr::Term {
                        text: raw.to_owned(),
                        exact: false,
                    });
                }
            }
        }
    }
}

/// Parse a quick-search string into a [`StructuredQuickQuery`] with graceful literal fallback
/// for DOIs (`10.1000/foo:bar`), URLs (`https://...`), timestamps (`12:30`), and titles with colons.
pub fn parse_structured_quick_query(input: &str) -> StructuredQuickQuery {
    let toks = lex_quick_query(input);
    if toks.is_empty() {
        return StructuredQuickQuery::default();
    }
    let mut parser = Parser {
        toks,
        pos: 0,
        structured: false,
    };
    let mut parts = Vec::new();
    while parser.pos < parser.toks.len() {
        if let Some(expr) = parser.parse_or() {
            parts.push(expr);
        } else {
            break;
        }
    }
    let expr = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(QuickExpr::And(parts)),
    };
    StructuredQuickQuery {
        expr,
        has_structured_syntax: parser.structured,
    }
}

fn negate_operator(op: Operator) -> Operator {
    match op {
        Operator::Is => Operator::IsNot,
        Operator::IsNot => Operator::Is,
        Operator::Contains => Operator::DoesNotContain,
        Operator::DoesNotContain => Operator::Contains,
        Operator::IsEmpty => Operator::IsNotEmpty,
        Operator::IsNotEmpty => Operator::IsEmpty,
        Operator::IsBefore => Operator::IsAfter,
        Operator::IsAfter => Operator::IsBefore,
        Operator::IsGreaterThan => Operator::IsLessThan,
        Operator::IsLessThan => Operator::IsGreaterThan,
        other => other,
    }
}

fn expr_to_condition_node(expr: QuickExpr, negated: bool) -> ConditionNode {
    match expr {
        QuickExpr::Term { text, .. } => ConditionNode::Leaf(SearchCondition {
            field: "anyField".to_owned(),
            operator: if negated {
                Operator::DoesNotContain
            } else {
                Operator::Contains
            },
            value: text,
        }),
        QuickExpr::Field(clause) => ConditionNode::Leaf(SearchCondition {
            field: clause.field,
            operator: if negated {
                negate_operator(clause.operator)
            } else {
                clause.operator
            },
            value: clause.value,
        }),
        QuickExpr::Not(inner) => expr_to_condition_node(*inner, !negated),
        QuickExpr::And(children) => {
            // De Morgan's law when negated: !(A && B) == (!A || !B).
            let nodes = children
                .into_iter()
                .map(|c| expr_to_condition_node(c, negated))
                .collect();
            ConditionNode::Group(ConditionGroup {
                match_all: !negated,
                children: nodes,
            })
        }
        QuickExpr::Or(children) => {
            // De Morgan's law when negated: !(A || B) == (!A && !B).
            let nodes = children
                .into_iter()
                .map(|c| expr_to_condition_node(c, negated))
                .collect();
            ConditionNode::Group(ConditionGroup {
                match_all: negated,
                children: nodes,
            })
        }
    }
}

/// Convert a quick-search string into an advanced-search [`ConditionGroup`] for C3 prefill.
pub fn quick_query_to_advanced_conditions(input: &str) -> Option<ConditionGroup> {
    let parsed = parse_structured_quick_query(input);
    let expr = parsed.expr?;
    match expr_to_condition_node(expr, false) {
        ConditionNode::Group(group) => Some(group),
        leaf @ ConditionNode::Leaf(_) => Some(ConditionGroup::all(vec![leaf])),
    }
}

/// Compile a parsed [`StructuredQuickQuery`] into a SQL predicate over items alias `i`.
pub fn compile_structured_quick_query(
    db: &dyn SqlBackend,
    query: &StructuredQuickQuery,
    mode: QuickSearchMode,
    now_ms: i64,
) -> CoreResult<QuickSearchClause> {
    let Some(expr) = &query.expr else {
        return Ok(QuickSearchClause {
            sql: "1".to_owned(),
            params: Vec::new(),
        });
    };
    if mode != QuickSearchMode::TitleCreatorYear {
        ensure_search_schema(db)?;
    }
    let trigram = has_quick_index(db)?;
    let quick_all = zn_db::migrations::has_quick_all(db).unwrap_or(false);
    let tag_trigram = zn_db::migrations::has_tag_trigram(db).unwrap_or(false);
    let has_zn_funcs = db.query_rows("SELECT zn_icontains('', '')", &[]).is_ok();

    let mut params = Vec::new();
    let sql = compile_quick_expr(
        db,
        expr,
        mode,
        trigram,
        quick_all,
        tag_trigram,
        has_zn_funcs,
        now_ms,
        &mut params,
    )?;
    Ok(QuickSearchClause { sql, params })
}

#[allow(clippy::too_many_arguments)]
fn compile_quick_expr(
    db: &dyn SqlBackend,
    expr: &QuickExpr,
    mode: QuickSearchMode,
    trigram: bool,
    quick_all: bool,
    tag_trigram: bool,
    has_zn_funcs: bool,
    now_ms: i64,
    params: &mut Vec<SqlValue>,
) -> CoreResult<String> {
    match expr {
        QuickExpr::Term { text, .. } => {
            if mode == QuickSearchMode::TitleCreatorYear {
                Ok(plain_term_title_creator_year_sql(text, trigram, quick_all, params))
            } else {
                let (mut sql, qparams, _) = zn_db::db::items::quick_search_extended(
                    [text.trim()],
                    mode == QuickSearchMode::Everything,
                    quick_all,
                    tag_trigram,
                );
                let folded = fold_search_text(text);
                if folded.as_ref() != text.as_str()
                    && !folded.as_ref().eq_ignore_ascii_case(text.as_str())
                {
                    let (fsql, fparams, _) = zn_db::db::items::quick_search_extended(
                        [folded.trim()],
                        mode == QuickSearchMode::Everything,
                        quick_all,
                        tag_trigram,
                    );
                    sql = format!("({sql} OR {fsql})");
                    params.extend(qparams);
                    params.extend(fparams);
                } else {
                    params.extend(qparams);
                }
                Ok(sql)
            }
        }
        QuickExpr::Field(clause) => {
            let cond = SearchCondition {
                field: clause.field.clone(),
                operator: clause.operator,
                value: clause.value.clone(),
            };
            let (sql, cparams) = compile_condition_clause_with(
                db,
                &cond,
                DEFAULT_OPTIONS,
                now_ms,
                quick_all,
                has_zn_funcs,
            )?;
            params.extend(cparams);
            Ok(sql)
        }
        QuickExpr::Not(inner) => {
            let inner_sql = compile_quick_expr(
                db,
                inner,
                mode,
                trigram,
                quick_all,
                tag_trigram,
                has_zn_funcs,
                now_ms,
                params,
            )?;
            Ok(format!("NOT COALESCE(({inner_sql}), 0)"))
        }
        QuickExpr::And(children) => {
            let mut parts = Vec::with_capacity(children.len());
            for child in children {
                parts.push(compile_quick_expr(
                    db,
                    child,
                    mode,
                    trigram,
                    quick_all,
                    tag_trigram,
                    has_zn_funcs,
                    now_ms,
                    params,
                )?);
            }
            if parts.is_empty() {
                Ok("1".to_owned())
            } else {
                Ok(format!("({})", parts.join(" AND ")))
            }
        }
        QuickExpr::Or(children) => {
            let mut parts = Vec::with_capacity(children.len());
            for child in children {
                parts.push(compile_quick_expr(
                    db,
                    child,
                    mode,
                    trigram,
                    quick_all,
                    tag_trigram,
                    has_zn_funcs,
                    now_ms,
                    params,
                )?);
            }
            if parts.is_empty() {
                Ok("0".to_owned())
            } else {
                Ok(format!("({})", parts.join(" OR ")))
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::search::fts::rebuild_search_index;
    use serde_json::{Value, json};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    const WORDS: &[&str] = &[
        "pancreatic",
        "resection",
        "survival",
        "cohort",
        "Machine",
        "learning",
        "KIDNEY",
        "50%_off",
        "say \"hi\"",
        "naïve",
        "École",
        "x1",
    ];

    fn seed_item(db: &dyn SqlBackend, key: &str, title: &str, year: i64, last_name: &str) {
        let cs = last_name.to_owned();
        let data = json!({
            "key": key,
            "itemType": "journalArticle",
            "title": title,
            "date": year.to_string(),
            "creators": [{ "creatorType": "author", "firstName": "A", "lastName": last_name }],
            "dateAdded": "2024-01-01T00:00:00Z",
            "dateModified": "2024-01-01T00:00:00Z",
        });
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified, deleted) \
             VALUES(?, 'journalArticle', NULL, ?, ?, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(cs),
                SqlValue::Integer(year),
                SqlValue::Text(data.to_string()),
            ],
        )
        .unwrap();
    }

    fn seed(db: &dyn SqlBackend, n: usize) {
        for i in 0..n {
            let key = format!("ITEM{i:04}");
            let title = format!("{} {} study {i}", WORDS[i % WORDS.len()], WORDS[(i * 7) % WORDS.len()]);
            let year = 1990 + (i % 35) as i64;
            let last_name = format!("Author{}", i % 40);
            seed_item(db, &key, &title, year, &last_name);
            if i % 3 == 0 {
                db.execute(
                    "INSERT INTO bbt_keys(item_key, key) VALUES(?, ?)",
                    &[
                        SqlValue::Text(key),
                        SqlValue::Text(format!("author{}{year}Key{i}", i % 40)),
                    ],
                )
                .unwrap();
            }
        }
    }

    fn via_like(db: &dyn SqlBackend, q: &str) -> Vec<String> {
        let terms: Vec<&str> = search_terms(q).collect();
        let mut wheres = Vec::new();
        let mut params = Vec::new();
        for t in &terms {
            wheres.push(
                "(i.title LIKE ? ESCAPE '\\' OR i.creators_summary LIKE ? ESCAPE '\\' OR CAST(i.year AS TEXT) LIKE ? ESCAPE '\\' OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? ESCAPE '\\'))",
            );
            let like = format!("%{}%", like_esc(t));
            for _ in 0..4 {
                params.push(SqlValue::Text(like.clone()));
            }
        }
        let sql = format!(
            "SELECT key FROM items i WHERE parent_key IS NULL AND item_type <> 'annotation' AND deleted = 0 AND {} ORDER BY key",
            wheres.join(" AND ")
        );
        db.query_rows(&sql, &params)
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    fn via_quick(db: &dyn SqlBackend, q: &str, mode: QuickSearchMode) -> Vec<String> {
        let clause = quick_search_sql(db, q, mode).unwrap();
        clause_keys(db, &clause)
    }

    fn clause_keys(db: &dyn SqlBackend, clause: &QuickSearchClause) -> Vec<String> {
        let sql = format!(
            "SELECT i.key FROM items i WHERE i.parent_key IS NULL AND i.item_type <> 'annotation' AND i.deleted = 0 AND i.library_id = 1 AND ({}) ORDER BY i.key",
            clause.sql
        );
        db.query_rows(&sql, &clause.params)
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    #[test]
    fn shorthands_and_quotes_find_every_author() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed_item(&db, "MANY0001", "Many hands", 2020, "Smith");
        seed_item(&db, "OTHER001", "Other hands", 2020, "Smith");
        let creators = [("Ann", "Smith"), ("Bob", "Jones"), ("Carl", "Miller")]
            .map(|(first, last)| serde_json::json!({ "creatorType": "author", "firstName": first, "lastName": last }));
        let data = serde_json::json!({ "title": "Many hands", "creators": creators }).to_string();
        db.execute("UPDATE items SET data = ? WHERE key = 'MANY0001'", &[SqlValue::Text(data)]).unwrap();
        let about = "UPDATE items SET data = json_set(data, '$.abstractNote', 'The Miller indices') WHERE key = 'OTHER001'";
        db.execute(about, &[]).unwrap();

        let find = |q: &str| via_quick(&db, q, QuickSearchMode::TitleCreatorYear);
        for q in ["miller", "miller after:2019", "\"carl miller\"", "\"carl miller\" after:2019", "miller or nothing"] {
            assert_eq!(find(q), ["MANY0001"], "{q}");
        }
        assert_eq!(find("hands -miller"), ["OTHER001"]);
        for mode in [QuickSearchMode::TitleCreatorYear, QuickSearchMode::Fields, QuickSearchMode::Everything] {
            assert!(via_quick(&db, "\"ann miller\" after:2019", mode).is_empty(), "not two authors: {mode:?}");
            assert_eq!(via_quick(&db, "\"carl miller\" after:2019", mode), ["MANY0001"], "{mode:?}");
        }
    }

    #[test]
    fn migration_3_created_index_and_triggers() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(has_quick_index(&db).unwrap());
        let triggers = db
            .query_rows(
                "SELECT count(*) AS n FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'quick_search_%'",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(triggers, 6);
    }

    #[test]
    fn trigram_matches_like_for_ascii_and_short_terms() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        let queries = [
            "pancre",
            "PANCRE",
            "resec",
            "sur",
            "cohort",
            "kidney",
            "Machine learning",
            "study 1",
            "Author1",
            "author17",
            "199",
            "1999",
            "key12",
            "50%",
            "%_o",
            "_off",
            "say \"h",
            "\"hi\"",
            "x1",
            "zzzz",
        ];
        for q in queries {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::TitleCreatorYear),
                via_like(&db, q),
                "q={q}"
            );
        }

        for q in ["x", "x1", "19", "ab", "au", "pancreatic x", "ca 19", "a c"] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::TitleCreatorYear),
                via_like(&db, q),
                "short q={q}"
            );
        }

        // non-ASCII
        assert!(!via_quick(&db, "naïve", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "École", QuickSearchMode::TitleCreatorYear),
            via_like(&db, "École")
        );
        assert!(
            via_quick(&db, "école", QuickSearchMode::TitleCreatorYear).len()
                >= via_like(&db, "école").len()
        );
    }

    #[test]
    fn triggers_keep_quick_index_current_and_rebuild_repairs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed_item(&db, "TRIG0001", "Initial heading", 2001, "Smith");
        assert_eq!(
            via_quick(&db, "initial", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("UPDATE items SET title = 'Retitled paper' WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "initial", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "retitled", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );

        db.execute("UPDATE items SET creators_summary = 'Nguyen et al.', data = replace(data, 'Smith', 'Nguyen') WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "nguyen", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        assert!(via_quick(&db, "smith", QuickSearchMode::TitleCreatorYear).is_empty());

        db.execute("UPDATE items SET year = 1987 WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "1987", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        assert!(via_quick(&db, "2001", QuickSearchMode::TitleCreatorYear).is_empty());

        // BBT keys
        db.execute("INSERT INTO bbt_keys(item_key, key) VALUES('TRIG0001', 'smith2020alpha')", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020alpha", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("UPDATE bbt_keys SET key = 'jones2021beta' WHERE item_key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "smith2020alpha", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "jones2021", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("DELETE FROM bbt_keys WHERE item_key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "jones2021", QuickSearchMode::TitleCreatorYear).is_empty());

        // Damaged trigram index repaired by rebuild_quick_index
        seed(&db, 60);
        db.execute("DELETE FROM quick_search", &[]).unwrap();
        assert!(via_quick(&db, "pancreatic", QuickSearchMode::TitleCreatorYear).is_empty());
        rebuild_quick_index(&db).unwrap();
        let got = via_quick(&db, "pancreatic", QuickSearchMode::TitleCreatorYear);
        assert!(!got.is_empty());
        assert_eq!(got, via_like(&db, "pancreatic"));
    }

    #[test]
    fn falls_back_to_like_when_quick_search_table_absent() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 80);
        for name in [
            "quick_search_items_ai",
            "quick_search_items_au",
            "quick_search_items_ad",
            "quick_search_bbt_ai",
            "quick_search_bbt_au",
            "quick_search_bbt_ad",
        ] {
            db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[]).unwrap();
        }
        for name in [
            "quick_all_items_ai",
            "quick_all_items_au",
            "quick_all_items_ad",
        ] {
            db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[]).unwrap();
        }
        db.execute("DROP TABLE quick_search", &[]).unwrap();
        db.execute("DROP TABLE quick_all", &[]).unwrap();
        assert!(!has_quick_index(&db).unwrap());
        assert!(!zn_db::migrations::has_quick_all(&db).unwrap());
        for mode in [
            QuickSearchMode::TitleCreatorYear,
            QuickSearchMode::Everything,
        ] {
            let got = via_quick(&db, "pancreatic", mode);
            assert!(!got.is_empty(), "mode={mode:?}");
            assert_eq!(got, via_like(&db, "pancreatic"), "mode={mode:?}");
        }
    }

    #[test]
    fn quick_all_matches_like_for_fields_and_everything() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        for q in [
            "pancre",
            "resec",
            "cohort",
            "kidney",
            "Machine learning",
            "study 1",
            "Author1",
            "author17",
            "199",
            "1999",
            "key12",
        ] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::Fields),
                via_like(&db, q),
                "fields q={q}"
            );
            let everything = via_quick(&db, q, QuickSearchMode::Everything);
            let like = via_like(&db, q);
            assert!(
                like.iter().all(|k| everything.contains(k)),
                "everything q={q}: {like:?} not subset of {everything:?}"
            );
        }
    }

    #[test]
    fn quick_all_preserves_like_when_an_earlier_value_contains_nul() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed_item(&db, "ITEM0001", "Initial heading", 2020, "Smith");
        db.execute(
            "UPDATE items SET data = ? WHERE key = 'ITEM0001'",
            &[SqlValue::Text(
                r#"{"title":"abc\u0000def","abstractNote":"latertext"}"#.into(),
            )],
        )
        .unwrap();
        for (q, expected) in [
            ("latertext", &["ITEM0001"][..]),
            ("abcdef", &[][..]),
            ("def", &[][..]),
        ] {
            let like = quick_search_clause(q, QuickSearchMode::Fields, false, false).unwrap();
            let indexed = via_quick(&db, q, QuickSearchMode::Fields);
            assert_eq!(indexed, clause_keys(&db, &like), "q={q}");
            assert_eq!(indexed.as_slice(), expected, "q={q}");
        }
    }

    #[test]
    fn citation_key_terms_still_match_in_fields_mode() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 30);
        db.execute(
            "INSERT INTO bbt_keys(item_key, key) VALUES('ITEM0001', 'smith2020alpha')",
            &[],
        )
        .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020", QuickSearchMode::Fields),
            via_like(&db, "smith2020")
        );
        assert!(via_quick(&db, "smith2020", QuickSearchMode::Fields)
            .iter()
            .any(|k| k == "ITEM0001"));

        db.execute("DELETE FROM bbt_keys WHERE item_key = 'ITEM0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020", QuickSearchMode::Fields),
            via_like(&db, "smith2020")
        );
        assert!(via_quick(&db, "smith2020", QuickSearchMode::Fields).is_empty());
    }

    #[test]
    fn short_terms_still_use_the_json_fallback() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        for q in ["x", "x1", "au"] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::Fields),
                via_like(&db, q),
                "q={q}"
            );
        }
    }

    #[test]
    fn nul_in_a_term_does_not_break_the_trigram_phrase() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        // A NUL would end the FTS5 string early ("unterminated string"); it never appears in indexed text.
        assert_eq!(
            via_quick(&db, "pancre\0", QuickSearchMode::Fields),
            via_quick(&db, "pancre", QuickSearchMode::Fields)
        );
        assert!(!via_quick(&db, "pancre\0", QuickSearchMode::Fields).is_empty());
    }

    #[test]
    fn fields_and_everything_modes_and_validation() {
        assert_eq!(assert_quick_mode("titleCreatorYear").unwrap(), QuickSearchMode::TitleCreatorYear);
        assert_eq!(assert_quick_mode("fields").unwrap(), QuickSearchMode::Fields);
        assert_eq!(assert_quick_mode("everything").unwrap(), QuickSearchMode::Everything);
        assert!(assert_quick_mode("bogus").is_err());

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let data = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning",
            "abstractNote": "chest imaging",
            "creators": [{ "creatorType": "author", "lastName": "Smith" }],
            "tags": [{ "tag": "ml" }],
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, deleted) \
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning', 'Smith', 2020, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[SqlValue::Text(data.to_string())],
        )
        .unwrap();
        db.execute("INSERT INTO item_tags(item_key, tag, type) VALUES('AAAAAAA1', 'ml', 0)", &[])
            .unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted) \
             VALUES('ATT00001', 'attachment', 'AAAAAAA1', 'att', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00001', 'pulmonary nodules', 'test', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();

        assert!(via_quick(&db, "ml", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(via_quick(&db, "ml", QuickSearchMode::Fields), vec!["AAAAAAA1"]);
        assert_eq!(
            via_quick(&db, "chest imaging", QuickSearchMode::Fields),
            vec!["AAAAAAA1"]
        );
        assert!(via_quick(&db, "pulmonary", QuickSearchMode::Fields).is_empty());
        assert_eq!(
            via_quick(&db, "pulmonary", QuickSearchMode::Everything),
            vec!["AAAAAAA1"]
        );
        assert_eq!(
            via_quick(&db, "pulmon smith", QuickSearchMode::Everything),
            vec!["AAAAAAA1"]
        );

        let empty = quick_search_clause("   ", QuickSearchMode::Fields, true, true).unwrap();
        assert_eq!(empty.sql, "1");
        assert!(empty.params.is_empty());
        let _: Value = serde_json::to_value(&empty).unwrap();
    }

    #[test]
    fn structured_quick_search_shorthands_boolean_parens_and_fallbacks() {
        // 1. Shorthand prefixes & quoted values
        let q = parse_structured_quick_query(
            r#"by:smith after:2020 before:2024 year:2023 tag:"to read" title:"deep learning" type:book doi:10.1000/xyz venue:nature collection:neuro"#,
        );
        assert!(q.has_structured_syntax);
        let group = quick_query_to_advanced_conditions(
            r#"by:smith after:2020 before:2024 year:2023 tag:"to read" title:"deep learning" type:book doi:10.1000/xyz venue:nature collection:neuro"#,
        )
        .unwrap();
        assert!(group.match_all);
        assert_eq!(group.children.len(), 10);

        // 2. Boolean precedence & parentheses
        let nested = parse_structured_quick_query("creator is smith and (tag is foo or bar)");
        assert!(nested.has_structured_syntax);
        assert_eq!(
            nested.expr,
            Some(QuickExpr::And(vec![
                QuickExpr::Field(QuickFieldClause {
                    field: "creator".to_owned(),
                    operator: Operator::Is,
                    value: "smith".to_owned(),
                }),
                QuickExpr::Or(vec![
                    QuickExpr::Field(QuickFieldClause {
                        field: "tag".to_owned(),
                        operator: Operator::Is,
                        value: "foo".to_owned(),
                    }),
                    QuickExpr::Term {
                        text: "bar".to_owned(),
                        exact: false,
                    },
                ]),
            ]))
        );

        // 3. Negation with `not` and `-`
        let neg1 = parse_structured_quick_query("not tag:draft");
        let neg2 = parse_structured_quick_query("-tag:draft");
        assert_eq!(neg1.expr, neg2.expr);
        assert!(neg1.has_structured_syntax);
        assert_eq!(
            quick_query_to_advanced_conditions("-tag:draft"),
            Some(ConditionGroup::all(vec![ConditionNode::Leaf(
                SearchCondition {
                    field: "tag".to_owned(),
                    operator: Operator::IsNot,
                    value: "draft".to_owned(),
                }
            )]))
        );

        // 4. Graceful literal fallback: DOIs, URLs, timestamps, unrecognized colons, Title: Subtitle
        for literal in [
            "10.1000/foo:bar",
            "https://example.com/a:b",
            "12:30",
            "Introduction: Methods",
            "Title: Subtitle",
            "plain query",
        ] {
            let parsed = parse_structured_quick_query(literal);
            assert!(
                !parsed.has_structured_syntax,
                "expected plain fallback for {literal:?}, got {parsed:?}"
            );
            assert!(parsed.expr.is_some());
        }

        // 5. Syntax highlighting token spans cover field keys, operators, quotes, parens, values
        let spans = tokenize_quick_query(r#"creator is smith and (tag:"to read" or -bar)"#);
        let kinds: Vec<QuickTokenKind> = spans.iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&QuickTokenKind::FieldKey));
        assert!(kinds.contains(&QuickTokenKind::Operator));
        assert!(kinds.contains(&QuickTokenKind::BooleanOp));
        assert!(kinds.contains(&QuickTokenKind::Paren));
        assert!(kinds.contains(&QuickTokenKind::Quote));
        assert!(kinds.contains(&QuickTokenKind::Value));
        for span in &spans {
            assert!(span.range.start <= span.range.end);
            assert!(span.range.end <= r#"creator is smith and (tag:"to read" or -bar)"#.len());
        }

        // 6. Malformed input never panics
        for nasty in ["(", ")", "((", "))", "and", "or", "not", "tag:", "\"unterminated"] {
            let _ = tokenize_quick_query(nasty);
            let _ = parse_structured_quick_query(nasty);
            let _ = quick_query_to_advanced_conditions(nasty);
        }

        // 7. End-to-end execution against SQLite
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let insert = |key: &str, title: &str, last_name: &str, year: i64, tags: &[&str]| {
            let tags_json: Vec<Value> = tags.iter().map(|t| json!({ "tag": t })).collect();
            let data = json!({
                "key": key,
                "itemType": "journalArticle",
                "title": title,
                "date": year.to_string(),
                "creators": [{ "creatorType": "author", "firstName": "A", "lastName": last_name }],
                "tags": tags_json,
                "dateAdded": "2024-01-01T00:00:00Z",
                "dateModified": "2024-01-01T00:00:00Z",
            });
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified, deleted) \
                 VALUES(?, 'journalArticle', NULL, ?, ?, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(title.to_owned()),
                    SqlValue::Text(last_name.to_owned()),
                    SqlValue::Integer(year),
                    SqlValue::Text(data.to_string()),
                ],
            )
            .unwrap();
            for t in tags {
                db.execute(
                    "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                    &[SqlValue::Text(key.to_owned()), SqlValue::Text((*t).to_owned())],
                )
                .unwrap();
            }
        };
        insert("QSITEM01", "Deep learning", "Smith", 2022, &["foo", "read"]);
        insert("QSITEM02", "Draft notes", "Smith", 2021, &["draft"]);
        insert("QSITEM03", "Older paper", "Jones", 2018, &["foo"]);

        assert_eq!(
            via_quick(&db, "by:smith after:2020 -tag:draft", QuickSearchMode::TitleCreatorYear),
            vec!["QSITEM01"]
        );
        assert_eq!(
            via_quick(&db, "creator is smith and (tag is foo or tag is draft)", QuickSearchMode::TitleCreatorYear),
            vec!["QSITEM01", "QSITEM02"]
        );
        assert_eq!(
            via_quick(&db, "year:2018", QuickSearchMode::TitleCreatorYear),
            vec!["QSITEM03"]
        );
        for query in [r#"by:"Jones, A""#, r#"creator beginswith "jones, a""#] {
            assert_eq!(via_quick(&db, query, QuickSearchMode::TitleCreatorYear), vec!["QSITEM03"], "{query}");
        }
        assert!(via_quick(&db, r#"by:"Jones, B""#, QuickSearchMode::TitleCreatorYear).is_empty());

        // Accent-insensitive folded query matches ASCII stored title
        assert_eq!(
            via_quick(&db, "déép", QuickSearchMode::TitleCreatorYear),
            vec!["QSITEM01"]
        );
    }
}
