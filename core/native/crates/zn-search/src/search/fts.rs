//! FTS5 search index over top-level items (metadata, child notes, extracted full text).
//!
//! Exact Rust port of `core/src/search.ts`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::search::fold::fold_search_text;
use crate::search::query::{
    MatchedIn, SNIPPET_SQL, Term, parse_query, sanitize_query, strip_html, term_to_fts,
};
use crate::search::quick::rebuild_quick_index;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::migrations::search_text::{CJK_BREAK, segment_cjk};

const NON_INDEXED: &str = "('attachment', 'note', 'annotation')";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    /// Top-level item key.
    pub key: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    /// FTS5 snippet with `<mark>…</mark>` around matches.
    pub snippet: String,
    pub matched_in: Vec<MatchedIn>,
    pub rank: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_attachment_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_page: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub total: i64,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOpts {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub library: Option<i64>,
}

/// Limits a search to some papers, and the text it finds to some of their files.
pub struct SearchWithin<'a> {
    /// Keys of the top-level items to search.
    pub keys: &'a [String],
    /// Whether the text of this attachment may be used.
    pub may_read: &'a dyn Fn(&str) -> bool,
    /// Search the papers in the Trash instead of the others.
    pub in_trash: bool,
}

pub(crate) fn with_tx<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    db.begin_transaction()?;
    match f() {
        Ok(val) => {
            db.commit()?;
            Ok(val)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

fn val_to_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn is_non_indexed(item_type: &str) -> bool {
    matches!(item_type, "attachment" | "note" | "annotation")
}

fn fold_for_fts(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        // FTS5 `unicode61` already handles ASCII case-folding; keep original case for snippets.
        Cow::Borrowed(s)
    } else {
        fold_search_text(s)
    }
}

/// A column of the `search` table: folded, then split into words the tokenizer can find.
fn for_index(s: &str) -> String {
    let folded = fold_for_fts(s);
    let segmented = match segment_cjk(&folded) {
        Cow::Owned(segmented) => Some(segmented),
        Cow::Borrowed(_) => None,
    };
    segmented.unwrap_or_else(|| folded.into_owned())
}

/// What the `search` table holds of one item: title, creators, abstract, publication, tags, notes
/// and full text.
pub(super) fn index_columns(
    db: &dyn SqlBackend,
    key: &str,
    title: Option<&str>,
    publication: Option<&str>,
    data_json: &str,
) -> CoreResult<[String; 7]> {
    let data: Value = serde_json::from_str(data_json)?;

    let creators = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_object)
                .filter_map(|c| {
                    let name = val_to_string(c.get("name"));
                    if !name.is_empty() {
                        return Some(name);
                    }
                    let first = val_to_string(c.get("firstName"));
                    let last = val_to_string(c.get("lastName"));
                    let joined = match (first.is_empty(), last.is_empty()) {
                        (true, true) => String::new(),
                        (false, true) => first,
                        (true, false) => last,
                        (false, false) => format!("{first} {last}"),
                    };
                    if joined.is_empty() {
                        None
                    } else {
                        Some(joined)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();

    let tags = db
        .query_rows(
            "SELECT tag FROM item_tags WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("tag").map(str::to_owned))
        .collect::<Vec<_>>()
        .join(" ");

    let note_rows = db.query_rows(
        "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let mut note_texts = Vec::with_capacity(note_rows.len());
    for nr in note_rows {
        let Some(ndata_str) = nr.get_str("data") else {
            continue;
        };
        let ndata: Value = serde_json::from_str(ndata_str)?;
        note_texts.push(strip_html(&val_to_string(ndata.get("note"))));
    }
    let annotation_rows = db.query_rows(
        "SELECT n.data FROM annotations n JOIN items a ON a.key = n.attachment_key
         WHERE (a.key = ?1 OR a.parent_key = ?1) AND a.deleted = 0",
        &[SqlValue::Text(key.to_owned())],
    )?;
    for row in annotation_rows {
        if let Some(raw) = row.get_str("data") {
            let data: Value = serde_json::from_str(raw)?;
            for field in ["text", "comment"] {
                note_texts.push(strip_html(&val_to_string(data.get(field))));
            }
        }
    }
    let notes = note_texts.join(" ");

    let fulltext = db
        .query_rows(
            "SELECT group_concat(f.content, ' ') AS t FROM items a JOIN fulltext f ON f.attachment_key = a.key WHERE (a.parent_key = ?1 OR a.key = ?1) AND (a.deleted = 0 OR a.key = ?1)",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .next()
        .and_then(|r| r.get_str("t").map(str::to_owned))
        .unwrap_or_default();

    let abstract_note = val_to_string(data.get("abstractNote"));

    Ok([
        for_index(title.unwrap_or("")),
        for_index(&creators),
        for_index(&abstract_note),
        for_index(publication.unwrap_or("")),
        for_index(&tags),
        for_index(&notes),
        for_index(&fulltext),
    ])
}

fn insert_row(
    db: &dyn SqlBackend,
    rowid: i64,
    key: &str,
    title: Option<&str>,
    publication: Option<&str>,
    data_json: &str,
) -> CoreResult<()> {
    let columns = index_columns(db, key, title, publication, data_json)?;
    let mut params = vec![SqlValue::Integer(rowid)];
    params.extend(columns.map(SqlValue::Text));
    db.execute(
        "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext) VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
        &params,
    )?;

    Ok(())
}

/// Rebuilds the entire FTS5 `search` index (and `quick_search` trigram index if present).
pub fn rebuild_search_index(db: &dyn SqlBackend) -> CoreResult<()> {
    with_tx(db, || {
        let has_quick = !db
            .query_rows(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_search'",
                &[],
            )?
            .is_empty();
        if has_quick {
            rebuild_quick_index(db)?;
        }
        if zn_db::migrations::has_quick_all(db)? {
            zn_db::migrations::rebuild_quick_all(db)?;
        }
        if zn_db::migrations::has_tag_trigram(db)? {
            zn_db::migrations::rebuild_tag_trigram(db)?;
        }
        db.execute("DELETE FROM search", &[])?;
        let sql = format!(
            "SELECT rowid, key, title, publication, data FROM items
             WHERE parent_key IS NULL AND (item_type NOT IN {NON_INDEXED}
                 OR (item_type = 'attachment' AND EXISTS (
                     SELECT 1 FROM fulltext f WHERE f.attachment_key = items.key)))"
        );
        let rows = db.query_rows(&sql, &[])?;
        for r in rows {
            let Some(rowid) = r.get_i64("rowid") else {
                continue;
            };
            let Some(key) = r.get_str("key") else {
                continue;
            };
            let title = r.get_str("title");
            let publication = r.get_str("publication");
            let data = r.get_str("data").unwrap_or("{}");
            insert_row(db, rowid, key, title, publication, data)?;
        }
        super::repair::mark_done(db)
    })
}

fn index_item_with_dedup(
    db: &dyn SqlBackend,
    key: &str,
    indexed_roots: Option<&mut HashSet<i64>>,
) -> CoreResult<()> {
    let mut rows = db.query_rows(
        "SELECT rowid, key, title, publication, data, parent_key, item_type FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(mut row) = rows.pop() else {
        return Ok(());
    };
    let mut ancestors = HashSet::new();
    while let Some(parent_key) = row.get_str("parent_key").filter(|key| !key.is_empty()).map(str::to_owned) {
        if !ancestors.insert(parent_key.clone()) {
            return Ok(());
        }
        if let Some(rowid) = row.get_i64("rowid") {
            db.execute("DELETE FROM search WHERE rowid = ?", &[SqlValue::Integer(rowid)])?;
        }
        let mut parent_rows = db.query_rows(
            "SELECT rowid, key, title, publication, data, parent_key, item_type FROM items WHERE key = ?",
            &[SqlValue::Text(parent_key)],
        )?;
        let Some(parent) = parent_rows.pop() else {
            return Ok(());
        };
        row = parent;
    }

    let Some(rowid) = row.get_i64("rowid") else {
        return Ok(());
    };
    if let Some(roots) = indexed_roots
        && !roots.insert(rowid)
    {
        return Ok(());
    }
    db.execute("DELETE FROM search WHERE rowid = ?", &[SqlValue::Integer(rowid)])?;

    let item_type = row.get_str("item_type").unwrap_or("");
    let resolved_key = row.get_str("key").unwrap_or("");
    if is_non_indexed(item_type)
        && (item_type != "attachment"
            || db.query_rows(
                "SELECT 1 FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(resolved_key.to_owned())],
            )?.is_empty())
    {
        return Ok(());
    }
    let title = row.get_str("title");
    let publication = row.get_str("publication");
    let data = row.get_str("data").unwrap_or("{}");
    insert_row(db, rowid, resolved_key, title, publication, data)
}

pub(crate) fn index_item_inner(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    index_item_with_dedup(db, key, None)
}

/// Refresh an item within a transaction already opened by the caller.
pub fn index_item_in_transaction(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    index_item_inner(db, key)
}

/// Re-index one item. A child (attachment / note) re-indexes its parent.
pub fn index_item(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    with_tx(db, || index_item_inner(db, key))
}

/// Re-index multiple items in a single transaction, deduplicating both repeated keys and
/// shared parent items so bulk child updates only rebuild each parent's FTS row once.
pub fn index_items(db: &dyn SqlBackend, keys: &[&str]) -> CoreResult<()> {
    if keys.is_empty() {
        return Ok(());
    }
    with_tx(db, || {
        let mut seen = HashSet::with_capacity(keys.len());
        let mut indexed_roots = HashSet::with_capacity(keys.len());
        for &key in keys {
            if seen.insert(key) {
                index_item_with_dedup(db, key, Some(&mut indexed_roots))?;
            }
        }
        Ok(())
    })
}

/// Remove an item from the FTS5 `search` index by key.
pub fn remove_item(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    db.execute(
        "DELETE FROM search WHERE rowid IN (SELECT rowid FROM items WHERE key = ?)",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

/// Convert raw user input into a safe FTS5 `MATCH` expression.
pub fn build_fts_query(q: &str) -> String {
    sanitize_query(q)
}

fn resolve_fulltext_attachment_and_page(
    attachments: &[(String, String)],
    terms: &[Term],
) -> Option<(String, Option<u32>)> {
    if attachments.is_empty() || terms.is_empty() {
        return None;
    }

    let folded_terms: Vec<Cow<'_, str>> = terms
        .iter()
        .map(|t| fold_search_text(&t.text))
        .filter(|t| !t.is_empty())
        .collect();
    if folded_terms.is_empty() {
        return None;
    }

    let mut best: Option<(&str, usize, usize, Option<u32>)> = None;

    for (att_key, content) in attachments {
        let folded = fold_search_text(content);
        let folded_bytes = folded.as_bytes();
        let mut score = 0usize;
        let mut earliest: Option<usize> = None;

        for term in &folded_terms {
            if let Some(pos) = memchr::memmem::find(folded_bytes, term.as_bytes()) {
                score += 1;
                earliest = Some(earliest.map_or(pos, |e| e.min(pos)));
            }
        }

        if score == 0 {
            for term in &folded_terms {
                if term.contains(' ') {
                    for word in term.split_whitespace() {
                        if let Some(pos) = memchr::memmem::find(folded_bytes, word.as_bytes()) {
                            score += 1;
                            earliest = Some(earliest.map_or(pos, |e| e.min(pos)));
                        }
                    }
                }
            }
        }

        if score == 0 {
            continue;
        }

        let first_pos = earliest.unwrap_or(0);
        let page = match best_page(&folded, &folded_terms) {
            Some(page) => Some(page),
            // Only single words of a phrase were found.
            None => {
                let count = memchr::memchr_iter(b'\x0c', &folded_bytes[..first_pos]).count();
                Some(u32::try_from(count).unwrap_or(u32::MAX - 1).saturating_add(1))
            }
        };

        let is_better = match best {
            None => true,
            Some((_, best_score, best_pos, _)) => {
                score > best_score || (score == best_score && first_pos < best_pos)
            }
        };
        if is_better {
            best = Some((att_key.as_str(), score, first_pos, page));
        }
    }

    best.map(|(key, _, _, page)| (key.to_owned(), page))
}

struct DetailRow {
    key: String,
    title: String,
    creators_summary: String,
    year: Option<i64>,
    snippet: String,
    matched_in: Vec<MatchedIn>,
}

/// The 1-based page that holds the most of `terms`, the first of several.
fn best_page(folded: &str, terms: &[Cow<'_, str>]) -> Option<u32> {
    let mut best = (0usize, None);
    for (page, text) in (1u32..).zip(folded.split('\x0c')) {
        let found = terms
            .iter()
            .filter(|t| memchr::memmem::find(text.as_bytes(), t.as_bytes()).is_some())
            .count();
        if found > best.0 {
            best = (found, Some(page));
        }
    }
    best.1
}

/// Full-text FTS5 search over top-level items (metadata, child notes, extracted full text).
pub fn search_items(db: &dyn SqlBackend, q: &str, opts: SearchOpts) -> CoreResult<SearchResult> {
    search(db, q, opts, None)
}

/// [`search_items`] in some papers only. Text of a file that may not be read is not returned, and a
/// paper that matches only in such a file is left out.
pub fn search_items_within(
    db: &dyn SqlBackend,
    q: &str,
    opts: SearchOpts,
    within: &SearchWithin<'_>,
) -> CoreResult<SearchResult> {
    search(db, q, opts, Some(within))
}

fn search(
    db: &dyn SqlBackend,
    q: &str,
    opts: SearchOpts,
    within: Option<&SearchWithin<'_>>,
) -> CoreResult<SearchResult> {
    let terms = parse_query(q);
    if terms.is_empty() {
        return Ok(SearchResult {
            total: 0,
            hits: Vec::new(),
        });
    }
    let match_expr = terms
        .iter()
        .map(term_to_fts)
        .collect::<Vec<_>>()
        .join(" ");
    let limit = opts.limit.unwrap_or(20).clamp(1, 200);
    let offset = opts.offset.unwrap_or(0).max(0);
    let library = opts.library.unwrap_or(1);

    // `CROSS JOIN` forces SQLite to drive from the FTS5 virtual table `s` and probe `items` by
    // INTEGER PRIMARY KEY; otherwise SQLite's covering index `items_by_library` can invert Q1
    // into an O(N) loop of FTS5 probes (60 ms -> 0.35 ms on 2k items).
    let keys = within
        .map(|w| serde_json::to_string(w.keys))
        .transpose()?
        .map_or(SqlValue::Null, SqlValue::Text);
    let in_keys = match within {
        Some(_) => "AND i.key IN (SELECT value FROM json_each(?3))",
        None => "AND ?3 IS NULL",
    };
    let deleted = i64::from(within.is_some_and(|w| w.in_trash));
    let total_rows = db.query_rows(
        &format!(
            "SELECT count(*) AS n FROM search s CROSS JOIN items i ON i.rowid = s.rowid \
             WHERE search MATCH ?1 AND i.deleted = {deleted} AND i.library_id = ?2 {in_keys}"
        ),
        &[
            SqlValue::Text(match_expr.clone()),
            SqlValue::Integer(library),
            keys.clone(),
        ],
    )?;
    let total = total_rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0);

    let ranked_rows = db.query_rows(
        &format!(
            "SELECT s.rowid AS rowid, bm25(search, 10.0, 5.0, 3.0, 2.0, 2.0, 1.0, 1.0) AS rank \
             FROM search s CROSS JOIN items i ON i.rowid = s.rowid \
             WHERE search MATCH ?1 AND i.deleted = {deleted} AND i.library_id = ?2 {in_keys} \
             ORDER BY rank, s.rowid LIMIT ?4 OFFSET ?5"
        ),
        &[
            SqlValue::Text(match_expr.clone()),
            SqlValue::Integer(library),
            keys,
            SqlValue::Integer(limit),
            SqlValue::Integer(offset),
        ],
    )?;

    let ranked: Vec<(i64, f64)> = ranked_rows
        .into_iter()
        .filter_map(|r| Some((r.get_i64("rowid")?, r.get_f64("rank")?)))
        .collect();

    if ranked.is_empty() {
        return Ok(SearchResult {
            total,
            hits: Vec::new(),
        });
    }

    let rowids: Vec<i64> = ranked.iter().map(|(id, _)| *id).collect();
    let rowids_json = serde_json::to_string(&rowids)?;

    let detail_sql = format!(
        "SELECT s.rowid AS rowid, i.key, i.title, i.creators_summary, i.year, {SNIPPET_SQL}, \
                highlight(search, 0, '\x01', '\x02') AS c0, \
                highlight(search, 1, '\x01', '\x02') AS c1, \
                highlight(search, 2, '\x01', '\x02') AS c2, \
                highlight(search, 3, '\x01', '\x02') AS c3, \
                highlight(search, 4, '\x01', '\x02') AS c4, \
                highlight(search, 5, '\x01', '\x02') AS c5, \
                highlight(search, 6, '\x01', '\x02') AS c6 \
         FROM json_each(?2) j \
         CROSS JOIN search s ON s.rowid = j.value \
         JOIN items i ON i.rowid = s.rowid \
         WHERE search MATCH ?1"
    );
    let detail_rows = db.query_rows(
        &detail_sql,
        &[
            SqlValue::Text(match_expr),
            SqlValue::Text(rowids_json),
        ],
    )?;

    let mut details: HashMap<i64, DetailRow> = HashMap::with_capacity(detail_rows.len());
    for r in detail_rows {
        let Some(rowid) = r.get_i64("rowid") else {
            continue;
        };
        let has = |idx: usize| -> bool {
            r.at(6 + idx)
                .and_then(SqlValue::as_str)
                .is_some_and(|s| s.contains('\x01'))
        };
        let mut matched_in = Vec::with_capacity(3);
        if (0..5).any(has) {
            matched_in.push(MatchedIn::Metadata);
        }
        if has(5) {
            matched_in.push(MatchedIn::Notes);
        }
        if has(6) {
            matched_in.push(MatchedIn::Fulltext);
        }
        let raw_snippet = r.get_str("snippet").unwrap_or("");
        let snippet = if raw_snippet.contains(['\x0c', CJK_BREAK]) {
            raw_snippet.replace('\x0c', " ").replace(CJK_BREAK, "")
        } else {
            raw_snippet.to_owned()
        };
        details.insert(
            rowid,
            DetailRow {
                key: r.get_str("key").unwrap_or("").to_owned(),
                title: r.get_str("title").unwrap_or("").to_owned(),
                creators_summary: r.get_str("creators_summary").unwrap_or("").to_owned(),
                year: r.get_i64("year"),
                snippet,
                matched_in,
            },
        );
    }

    let ft_keys: Vec<String> = details
        .values()
        .filter(|d| d.matched_in.contains(&MatchedIn::Fulltext) && !d.key.is_empty())
        .map(|d| d.key.clone())
        .collect();
    let mut ft_attachments_by_item: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // Papers with text that may not be read: their snippet may come from it.
    let mut partly_readable: HashSet<String> = HashSet::new();
    if !ft_keys.is_empty() {
        let ft_key_set: HashSet<&str> = ft_keys.iter().map(String::as_str).collect();
        let placeholders = (1..=ft_keys.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let ft_sql = format!(
            "SELECT a.key AS key, a.parent_key AS parent_key, f.content AS content \
             FROM items a JOIN fulltext f ON f.attachment_key = a.key \
             WHERE (a.parent_key IN ({placeholders}) OR a.key IN ({placeholders})) \
               AND a.deleted = 0 \
             ORDER BY a.date_added ASC, a.key ASC"
        );
        let ft_params: Vec<SqlValue> = ft_keys.iter().cloned().map(SqlValue::Text).collect();
        let ft_rows = db.query_rows(&ft_sql, &ft_params)?;
        for fr in ft_rows {
            let Some(att_key) = fr.get_str("key").filter(|k| !k.is_empty()) else {
                continue;
            };
            let content = fr.get_str("content").unwrap_or("");
            let owner = fr
                .get_str("parent_key")
                .filter(|pk| !pk.is_empty() && ft_key_set.contains(*pk))
                .or_else(|| ft_key_set.contains(att_key).then_some(att_key));
            if let Some(owner_key) = owner {
                if within.is_some_and(|w| !(w.may_read)(att_key)) {
                    partly_readable.insert(owner_key.to_owned());
                    continue;
                }
                ft_attachments_by_item
                    .entry(owner_key.to_owned())
                    .or_default()
                    .push((att_key.to_owned(), content.to_owned()));
            }
        }
    }

    let mut hits = Vec::with_capacity(details.len());
    for (rowid, rank) in ranked {
        let Some(mut d) = details.remove(&rowid) else {
            continue;
        };
        let (matched_attachment_key, matched_page) =
            if d.matched_in.contains(&MatchedIn::Fulltext) {
                ft_attachments_by_item
                    .get(&d.key)
                    .and_then(|atts| resolve_fulltext_attachment_and_page(atts, &terms))
                    .map_or((None, None), |(k, p)| (Some(k), p))
            } else {
                (None, None)
            };
        if partly_readable.contains(&d.key) {
            d.snippet.clear();
            if matched_attachment_key.is_none() {
                d.matched_in.retain(|m| *m != MatchedIn::Fulltext);
                if d.matched_in.is_empty() {
                    continue;
                }
            }
        }
        hits.push(SearchHit {
            key: d.key,
            title: d.title,
            creators_summary: d.creators_summary,
            year: d.year,
            snippet: d.snippet,
            matched_in: d.matched_in,
            rank,
            matched_attachment_key,
            matched_page,
        });
    }

    Ok(SearchResult { total, hits })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_base::util::venue::venue_of_value;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn creator_name(c: &Value) -> &str {
        for k in ["lastName", "name", "firstName"] {
            if let Some(s) = c.get(k).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    return t;
                }
            }
        }
        ""
    }

    fn creators_summary(data: &Value) -> String {
        let Some(arr) = data.get("creators").and_then(Value::as_array) else {
            return String::new();
        };
        if arr.is_empty() {
            return String::new();
        }
        let authors: Vec<&Value> = arr
            .iter()
            .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
            .collect();
        let list: Vec<&Value> = if authors.is_empty() {
            arr.iter().collect()
        } else {
            authors
        };
        let names: Vec<&str> = list
            .into_iter()
            .map(creator_name)
            .filter(|s| !s.is_empty())
            .collect();
        match names.len() {
            0 => String::new(),
            1 => names[0].to_owned(),
            2 => format!("{} and {}", names[0], names[1]),
            _ => format!("{} et al.", names[0]),
        }
    }

    fn parse_year(date: Option<&str>) -> Option<i64> {
        let s = date?;
        let bytes = s.as_bytes();
        for i in 0..bytes.len() {
            if i + 4 <= bytes.len() && bytes[i..i + 4].iter().all(u8::is_ascii_digit) {
                let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
                let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
                if prev_ok && next_ok {
                    return s[i..i + 4].parse().ok();
                }
            }
        }
        None
    }

    fn insert_item(db: &dyn SqlBackend, mut data: Value, parent: Option<&str>, deleted: i64) {
        let key = data["key"].as_str().unwrap().to_owned();
        let item_type = data["itemType"].as_str().unwrap().to_owned();
        let title = data.get("title").and_then(Value::as_str).unwrap_or("").to_owned();
        let cs = creators_summary(&data);
        let year = parse_year(data.get("date").and_then(Value::as_str));
        let publication = venue_of_value(&data, Some(&item_type));
        let now = data
            .get("dateAdded")
            .and_then(Value::as_str)
            .unwrap_or("2024-01-01T00:00:00Z")
            .to_owned();
        let dm = data
            .get("dateModified")
            .and_then(Value::as_str)
            .unwrap_or(&now)
            .to_owned();
        data.as_object_mut().unwrap().insert("dateAdded".to_owned(), json!(now));
        data.as_object_mut().unwrap().insert("dateModified".to_owned(), json!(dm));

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted) \
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type),
                parent.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(cs),
                year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(data.to_string()),
                SqlValue::Text(now),
                SqlValue::Text(dm),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();

        if let Some(tags) = data.get("tags").and_then(Value::as_array) {
            for t in tags {
                if let Some(tag) = t.get("tag").and_then(Value::as_str) {
                    db.execute(
                        "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                        &[SqlValue::Text(key.clone()), SqlValue::Text(tag.to_owned())],
                    )
                    .unwrap();
                }
            }
        }
    }

    fn insert_attachment(
        db: &dyn SqlBackend,
        key: &str,
        parent: &str,
        content_type: &str,
        path: Option<&str>,
        added: &str,
    ) {
        insert_item(
            db,
            json!({
                "key": key,
                "itemType": "attachment",
                "title": format!("att {key}"),
                "contentType": content_type,
                "linkMode": "imported_file",
                "parentItem": parent,
                "dateAdded": added,
            }),
            Some(parent),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(content_type.to_owned()),
                path.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
            ],
        )
        .unwrap();
    }

    fn build_fixture() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        insert_item(
            &db,
            json!({
                "key": "AAAAAAA1",
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" },
                ],
                "date": "2020-05-01",
                "abstractNote": "We study neural networks applied to chest imaging.",
                "publicationTitle": "Journal of Medical AI",
                "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
                "collections": ["COLLAAA1"],
                "dateAdded": "2024-03-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "NOTE0001",
                "itemType": "note",
                "note": "<p>Great <b>transformer</b> paper &amp; notes</p>",
                "parentItem": "AAAAAAA1",
            }),
            Some("AAAAAAA1"),
            0,
        );
        insert_attachment(&db, "ATT00001", "AAAAAAA1", "text/html", None, "2024-01-01T00:00:00Z");
        insert_attachment(
            &db,
            "ATT00002",
            "AAAAAAA1",
            "application/pdf",
            Some("/tmp/paper.pdf"),
            "2024-01-02T00:00:00Z",
        );
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', ?, 'zotero-cache', '2024-01-01T00:00:00Z')",
            &[SqlValue::Text("convolutional segmentation of pulmonary nodules in lung scans".to_owned())],
        )
        .unwrap();

        insert_item(
            &db,
            json!({
                "key": "BBBBBBB2",
                "itemType": "book",
                "title": "Surgical anatomy",
                "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
                "date": "2018",
                "tags": [{ "tag": "imaging" }],
                "dateAdded": "2024-02-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "CCCCCCC3",
                "itemType": "journalArticle",
                "title": "Trashed article about zebras",
                "dateAdded": "2024-01-15T00:00:00Z",
            }),
            None,
            1,
        );
        insert_item(
            &db,
            json!({
                "key": "DDDDDDD4",
                "itemType": "journalArticle",
                "title": "Zebra genetics",
                "creators": [
                    { "creatorType": "author", "lastName": "Lee" },
                    { "creatorType": "author", "lastName": "Kim" },
                    { "creatorType": "author", "lastName": "Park" },
                ],
                "date": "March 2022",
                "dateAdded": "2024-04-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_attachment(
            &db,
            "ATT00003",
            "DDDDDDD4",
            "application/epub+zip",
            Some("/tmp/missing.epub"),
            "2024-01-01T00:00:00Z",
        );

        db.execute("INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Radiology')", &[])
            .unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key) VALUES('COLLAAA2', 'Sub', 'COLLAAA1')",
            &[],
        )
        .unwrap();
        db.execute("INSERT INTO collection_items VALUES('COLLAAA1', 'AAAAAAA1')", &[])
            .unwrap();

        rebuild_search_index(&db).unwrap();
        db
    }

    #[test]
    fn fts_syntax_can_never_fail_and_empty_query() {
        let db = build_fixture();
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
            "a\0b",
        ];
        for q in nasty {
            search_items(&db, q, SearchOpts::default()).unwrap();
        }
        assert_eq!(search_items(&db, "AND", SearchOpts::default()).unwrap().total, 0);
        assert_eq!(search_items(&db, "*", SearchOpts::default()).unwrap().total, 0);
        let n = db
            .query_rows("SELECT count(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(n, 8);
        assert_eq!(
            search_items(&db, "   ", SearchOpts::default()).unwrap(),
            SearchResult {
                total: 0,
                hits: vec![]
            }
        );
    }

    #[test]
    fn title_stemming_fulltext_notes_groups_ranking_and_pagination() {
        let db = build_fixture();

        let r = search_items(&db, "radiology", SearchOpts::default()).unwrap();
        assert_eq!(r.total, 1);
        assert_eq!(r.hits[0].key, "AAAAAAA1");
        assert!(r.hits[0].snippet.contains("<mark>"));
        assert_eq!(r.hits[0].matched_in, vec![MatchedIn::Metadata]);
        assert_eq!(r.hits[0].creators_summary, "Smith and Jones");
        assert_eq!(r.hits[0].year, Some(2020));

        // stemming & prefix
        assert_eq!(
            search_items(&db, "networks", SearchOpts::default())
                .unwrap()
                .hits
                .iter()
                .map(|h| h.key.as_str())
                .collect::<Vec<_>>(),
            vec!["AAAAAAA1"]
        );
        assert_eq!(
            search_items(&db, "network", SearchOpts::default())
                .unwrap()
                .hits
                .iter()
                .map(|h| h.key.as_str())
                .collect::<Vec<_>>(),
            vec!["AAAAAAA1"]
        );
        assert_eq!(
            search_items(&db, "radi*", SearchOpts::default())
                .unwrap()
                .hits
                .iter()
                .map(|h| h.key.as_str())
                .collect::<Vec<_>>(),
            vec!["AAAAAAA1"]
        );
        assert_eq!(search_items(&db, "résumé", SearchOpts::default()).unwrap().total, 0);

        // fulltext only
        let r_ft = search_items(&db, "pulmonary nodules", SearchOpts::default()).unwrap();
        assert_eq!(r_ft.hits.len(), 1);
        assert_eq!(r_ft.hits[0].key, "AAAAAAA1");
        assert_eq!(r_ft.hits[0].matched_in, vec![MatchedIn::Fulltext]);
        assert!(r_ft.hits[0].snippet.contains("<mark>pulmonary</mark>"));

        // notes stripped of HTML
        let r_note = search_items(&db, "transformer", SearchOpts::default()).unwrap();
        assert_eq!(r_note.hits[0].matched_in, vec![MatchedIn::Notes]);
        assert_eq!(search_items(&db, "strong", SearchOpts::default()).unwrap().total, 0);

        // multiple groups & phrase
        let r_multi = search_items(&db, "radiology lung", SearchOpts::default()).unwrap();
        assert_eq!(
            r_multi.hits[0].matched_in,
            vec![MatchedIn::Metadata, MatchedIn::Fulltext]
        );
        assert_eq!(
            search_items(&db, "\"neural networks\"", SearchOpts::default())
                .unwrap()
                .total,
            1
        );
        assert_eq!(
            search_items(&db, "\"networks neural\"", SearchOpts::default())
                .unwrap()
                .total,
            0
        );

        // trashed item excluded, pagination
        assert_eq!(search_items(&db, "zebras", SearchOpts::default()).unwrap().total, 1);
        let all = search_items(
            &db,
            "imaging",
            SearchOpts {
                limit: Some(1),
                offset: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all.total, 2);
        assert_eq!(all.hits.len(), 1);
        let next = search_items(
            &db,
            "imaging",
            SearchOpts {
                limit: Some(1),
                offset: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_ne!(next.hits[0].key, all.hits[0].key);
    }

    #[test]
    fn index_item_child_reindexes_parent_remove_and_rebuild_idempotent() {
        let db = build_fixture();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00003', 'a long text about zebra zebra', 'x', 'y')",
            &[],
        )
        .unwrap();
        index_item(&db, "DDDDDDD4").unwrap();
        let r = search_items(&db, "zebra", SearchOpts::default()).unwrap();
        assert_eq!(
            r.hits.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(),
            vec!["DDDDDDD4"]
        );
        assert_eq!(
            r.hits[0].matched_in,
            vec![MatchedIn::Metadata, MatchedIn::Fulltext]
        );

        db.execute(
            "UPDATE items SET data = json_set(data, '$.note', '<p>quokka</p>') WHERE key = 'NOTE0001'",
            &[],
        )
        .unwrap();
        index_item(&db, "NOTE0001").unwrap();
        assert_eq!(
            search_items(&db, "quokka", SearchOpts::default())
                .unwrap()
                .hits
                .iter()
                .map(|h| h.key.as_str())
                .collect::<Vec<_>>(),
            vec!["AAAAAAA1"]
        );

        rebuild_search_index(&db).unwrap();
        rebuild_search_index(&db).unwrap();
        assert_eq!(search_items(&db, "quokka", SearchOpts::default()).unwrap().total, 1);
        let cnt = db
            .query_rows("SELECT count(*) AS n FROM search", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(cnt, 4);

        remove_item(&db, "AAAAAAA1").unwrap();
        assert_eq!(search_items(&db, "quokka", SearchOpts::default()).unwrap().total, 0);
        index_items(&db, &["AAAAAAA1", "AAAAAAA1"]).unwrap();
        assert_eq!(search_items(&db, "quokka", SearchOpts::default()).unwrap().total, 1);
    }

    #[test]
    fn trashed_attachment_fulltext_excluded_and_restored() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({ "key": "PARENT01", "itemType": "journalArticle", "title": "Unrelated title" }),
            None,
            0,
        );
        insert_attachment(&db, "ATT00001", "PARENT01", "application/pdf", None, "2024-01-01T00:00:00Z");
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00001', 'zebrafish regeneration', 'test', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        index_item(&db, "PARENT01").unwrap();

        let hits = |q: &str| -> Vec<String> {
            search_items(&db, q, SearchOpts::default())
                .unwrap()
                .hits
                .into_iter()
                .map(|h| h.key)
                .collect()
        };

        assert_eq!(hits("zebrafish"), vec!["PARENT01"]);
        db.execute("UPDATE items SET deleted = 1 WHERE key = 'ATT00001'", &[])
            .unwrap();
        index_item(&db, "ATT00001").unwrap();
        assert!(hits("zebrafish").is_empty());

        db.execute("UPDATE items SET deleted = 0 WHERE key = 'ATT00001'", &[])
            .unwrap();
        index_item(&db, "ATT00001").unwrap();
        assert_eq!(hits("zebrafish"), vec!["PARENT01"]);

        // rebuild agrees
        db.execute("UPDATE items SET deleted = 1 WHERE key = 'ATT00001'", &[])
            .unwrap();
        rebuild_search_index(&db).unwrap();
        assert!(hits("zebrafish").is_empty());
        db.execute("UPDATE items SET deleted = 0 WHERE key = 'ATT00001'", &[])
            .unwrap();
        rebuild_search_index(&db).unwrap();
        assert_eq!(hits("zebrafish"), vec!["PARENT01"]);

        // second live attachment stays searchable while first is trashed
        insert_attachment(&db, "ATT00002", "PARENT01", "application/pdf", None, "2024-01-01T00:00:00Z");
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', 'axolotl limb', 'test', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute("UPDATE items SET deleted = 1 WHERE key = 'ATT00001'", &[])
            .unwrap();
        index_item(&db, "ATT00001").unwrap();
        assert!(hits("zebrafish").is_empty());
        assert_eq!(hits("axolotl"), vec!["PARENT01"]);
    }

    #[test]
    fn rank_first_snippet_for_page_matches_single_query() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let words = [
            "pancreatic",
            "resection",
            "survival",
            "cohort",
            "Machine",
            "learning",
        ];
        for i in 0..120usize {
            let key = format!("SRCH{i:04}");
            let filler = "filler words ".repeat(i % 9);
            insert_item(
                &db,
                json!({
                    "key": key,
                    "itemType": "journalArticle",
                    "title": format!("{} {} paper {i}", words[i % 6], words[(i * 5) % 6]),
                    "abstractNote": format!("{} {filler} {}", words[(i * 3) % 6], words[(i * 11) % 6]),
                    "creators": [{ "creatorType": "author", "lastName": format!("Writer{}", i % 12) }],
                }),
                None,
                0,
            );
        }
        rebuild_search_index(&db).unwrap();

        for q in [
            "pancreatic",
            "survival cohort",
            "resection",
            "Writer3",
            "machine learning",
            "zzzz",
        ] {
            let fts_q = build_fts_query(q);
            for (limit, offset) in [(20, 0), (5, 10), (200, 0)] {
                let want_rows = db
                    .query_rows(
                        "SELECT i.key, bm25(search, 10.0, 5.0, 3.0, 2.0, 2.0, 1.0, 1.0) AS rank, \
                         snippet(search, -1, '<mark>', '</mark>', '…', 16) AS snippet \
                         FROM search s JOIN items i ON i.rowid = s.rowid \
                         WHERE search MATCH ? AND i.deleted = 0 ORDER BY rank LIMIT ? OFFSET ?",
                        &[
                            SqlValue::Text(fts_q.clone()),
                            SqlValue::Integer(limit),
                            SqlValue::Integer(offset),
                        ],
                    )
                    .unwrap();
                let mut want: Vec<String> = want_rows
                    .into_iter()
                    .map(|r| {
                        format!(
                            "{}|{}|{}",
                            r.get_f64("rank").unwrap(),
                            r.get_str("key").unwrap(),
                            r.get_str("snippet").unwrap()
                        )
                    })
                    .collect();
                want.sort();

                let got = search_items(
                    &db,
                    q,
                    SearchOpts {
                        limit: Some(limit),
                        offset: Some(offset),
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut got_norm: Vec<String> = got
                    .hits
                    .iter()
                    .map(|h| format!("{}|{}|{}", h.rank, h.key, h.snippet))
                    .collect();
                got_norm.sort();
                assert_eq!(got_norm, want, "q={q} limit={limit} offset={offset}");
                for k in 1..got.hits.len() {
                    assert!(got.hits[k].rank >= got.hits[k - 1].rank);
                }
            }
        }
    }

    #[test]
    fn fts5_query_plan_drives_from_fts_table() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.begin_transaction().unwrap();
        for i in 0..200 {
            let key = format!("IT{i:06}");
            db.execute(
                "INSERT INTO items(key, item_type, title, creators_summary, year, publication, data, date_added, date_modified, version, deleted, library_id) VALUES(?, 'journalArticle', ?, 'Author', 2024, 'J', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0, 0, 1)",
                &[
                    SqlValue::Text(key),
                    SqlValue::Text(format!("Quantum Computing Survey Paper {i}")),
                ],
            )
            .unwrap();
        }
        db.commit().unwrap();
        rebuild_search_index(&db).unwrap();

        let eqp = db
            .query_rows(
                "EXPLAIN QUERY PLAN SELECT count(*) AS n FROM search s CROSS JOIN items i ON i.rowid = s.rowid WHERE search MATCH ? AND i.deleted = 0 AND i.library_id = ?",
                &[SqlValue::Text("\"quantum\"".into()), SqlValue::Integer(1)],
            )
            .unwrap();
        let first = eqp.first().and_then(|r| r.get_str("detail")).unwrap_or("");
        assert!(
            first.contains("SCAN s VIRTUAL TABLE"),
            "expected FTS5 virtual table scan first, got: {first}"
        );
        let res = search_items(
            &db,
            "quantum",
            SearchOpts {
                limit: Some(50),
                offset: Some(0),
                library: Some(1),
            },
        )
        .unwrap();
        assert_eq!(res.total, 200);
        assert_eq!(res.hits.len(), 50);
    }

    #[test]
    fn fts_matches_accents_typographic_chars_ligatures_and_german_eszett() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "FOLD0001",
                "itemType": "journalArticle",
                "title": "Café ﬁancée in Berliner Straße: co–op can’t fail (x²)",
                "abstractNote": "Søren Łukasiewicz on œuvre and Æther",
            }),
            None,
            0,
        );
        rebuild_search_index(&db).unwrap();

        for q in [
            "cafe",
            "café",
            "fiancee",
            "fiancée",
            "strasse",
            "Straße",
            "co-op",
            "co–op",
            "can't",
            "can’t",
            "x2",
            "soren",
            "lukasiewicz",
            "oeuvre",
            "aether",
        ] {
            let res = search_items(&db, q, SearchOpts::default()).unwrap();
            assert_eq!(
                res.hits.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(),
                vec!["FOLD0001"],
                "FTS folded search failed for q={q:?}"
            );
        }
    }

    #[test]
    fn resolves_exact_matching_attachment_and_page_from_form_feed_boundaries() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "PARENT99",
                "itemType": "journalArticle",
                "title": "Unrelated parent paper",
            }),
            None,
            0,
        );
        insert_attachment(
            &db,
            "ATT1",
            "PARENT99",
            "application/pdf",
            Some("/tmp/att1.pdf"),
            "2024-01-01T00:00:00Z",
        );
        insert_attachment(
            &db,
            "ATT2",
            "PARENT99",
            "application/pdf",
            Some("/tmp/att2.pdf"),
            "2024-01-02T00:00:00Z",
        );
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT1', ?, 'document-worker', '2024-01-01T00:00:00Z')",
            &[SqlValue::Text("intro\x0cmethods\x0cclassical mechanics".to_owned())],
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT2', ?, 'document-worker', '2024-01-02T00:00:00Z')",
            &[SqlValue::Text("page1\x0cpage2\x0cquantum chromodynamics".to_owned())],
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();

        let res = search_items(&db, "quantum chromodynamics", SearchOpts::default()).unwrap();
        assert_eq!(res.total, 1);
        let hit = &res.hits[0];
        assert_eq!(hit.key, "PARENT99");
        assert!(hit.matched_in.contains(&MatchedIn::Fulltext));
        assert_eq!(hit.matched_attachment_key.as_deref(), Some("ATT2"));
        assert_eq!(hit.matched_page, Some(3));
        assert!(!hit.snippet.contains('\x0c'));
    }

    #[test]
    fn finds_chinese_and_japanese_words_inside_a_sentence() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        // The text sits in a child note, which only the `search` table can find for the parent.
        db.execute_batch(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified) VALUES
               ('CJK00001', 'journalArticle', NULL, 'Paper', '{\"title\":\"Paper\"}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z'),
               ('CJK00002', 'note', 'CJK00001', 'Note', '{\"note\":\"本研究では深層学習を用いた。使用BERT模型。\"}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z');",
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();

        for q in ["学習", "深層学習", "模型", "BERT模型", "bert"] {
            let res = search_items(&db, q, SearchOpts::default()).unwrap();
            assert_eq!(res.total, 1, "{q}");
            assert!(!res.hits[0].snippet.contains(CJK_BREAK), "{q}");
        }
        assert_eq!(search_items(&db, "習深", SearchOpts::default()).unwrap().total, 0);
        let (everything, params, _) =
            zn_db::db::items::quick_search_extended(["学習"], true, false, false);
        let sql = format!("SELECT key FROM items i WHERE i.parent_key IS NULL AND {everything}");
        assert_eq!(db.query_rows(&sql, &params).unwrap().len(), 1);
    }
}
