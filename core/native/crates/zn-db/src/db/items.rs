//! Item listing, grouping, index position, detail, CRUD, and relations (`core/src/db.ts`).

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db::attachments::{
    PrimaryAttachment, content_rank, insert_attachment_row, resolve_stored_path_with_base,
    update_attachment_fields,
};
use crate::db::attachments::{FILE_NAME_COLUMN, is_agent_file, row_file_name};
use crate::db::collections::collection_exists;
use crate::db::item_ident::{
    KIND_ARXIV, KIND_DOI, KIND_PMID, KIND_URL, candidate_item_keys, sync_item_ident,
};
use crate::db::keys::{derive_columns, generate_key, in_tx, is_valid_key, resolve_now_iso};
use crate::db::libraries::{
    USER_LIBRARY, assert_writable, item_uri, library_of_collection, library_of_item,
    library_uri_base,
};
use crate::migrations::search_text::segment_cjk;
use crate::migrations::{has_quick_all, has_tag_trigram};
use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::{canonical_field, convert_item_type, has_item_type};
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};

// ---------------------------------------------------------------- types

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemTag {
    pub tag: String,
    #[serde(rename = "type")]
    pub tag_type: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemSummary {
    pub key: String,
    pub item_type: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    pub publication: Option<String>,
    pub date_added: String,
    pub primary_attachment: Option<PrimaryAttachment>,
    pub attachment_count: i64,
    pub note_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creators: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<ItemTag>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemList {
    pub total: i64,
    pub items: Vec<ItemSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemGroup {
    pub value: Option<String>,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemGroups {
    pub groups: Vec<ItemGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildSummary {
    pub key: String,
    pub item_type: String,
    pub title: String,
    pub content_type: Option<String>,
    pub link_mode: Option<String>,
    pub has_file: bool,
    pub annotation_count: i64,
    /// Whether it is a file in which assistants keep their notes, by its file name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedItem {
    pub key: String,
    pub item_type: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemDetail {
    pub data: Map<String, Value>,
    pub children: Vec<ChildSummary>,
    pub collections: Vec<String>,
    pub tags: Vec<ItemTag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related: Option<Vec<RelatedItem>>,
}

#[derive(Debug, Clone)]
pub struct ExtraFilter {
    pub sql: String,
    pub params: Vec<SqlValue>,
    pub include_trash: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    pub library: Option<i64>,
    pub collection: Option<String>,
    pub tag: Option<String>,
    pub tags: Option<Vec<String>>,
    pub q: Option<String>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub then: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub unfiled: bool,
    pub publications: bool,
    pub trash: bool,
    pub fields: Vec<String>,
    pub include: Vec<String>,
    pub qmode: Option<String>,
    /// Optional compiled saved/advanced search predicate over alias `i`.
    pub extra_filter: Option<ExtraFilter>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateItemOptions {
    pub key: Option<String>,
    pub now_iso: Option<String>,
}

// ---------------------------------------------------------------- SQL constants & sort/group specs

const CREATOR_LAST: &str = "NULLIF(trim(json_extract(c.value, '$.lastName')), '')";
const CREATOR_NAME: &str = "NULLIF(trim(json_extract(c.value, '$.name')), '')";
const CREATOR_FIRST: &str = "NULLIF(trim(json_extract(c.value, '$.firstName')), '')";

fn first_author_sql() -> String {
    format!(
        "COALESCE(
            CASE WHEN json_extract(i.data, '$.creators[0].creatorType') = 'author'
                THEN COALESCE(NULLIF(trim(json_extract(i.data, '$.creators[0].lastName')), ''), NULLIF(trim(json_extract(i.data, '$.creators[0].name')), ''), NULLIF(trim(json_extract(i.data, '$.creators[0].firstName')), '')) END,
            (SELECT COALESCE({CREATOR_LAST}, {CREATOR_NAME}, {CREATOR_FIRST}) AS n FROM json_each(i.data, '$.creators') c WHERE json_extract(c.value, '$.creatorType') = 'author' AND n IS NOT NULL ORDER BY c.key LIMIT 1),
            (SELECT COALESCE({CREATOR_LAST}, {CREATOR_NAME}, {CREATOR_FIRST}) AS n FROM json_each(i.data, '$.creators') c WHERE n IS NOT NULL ORDER BY c.key LIMIT 1))"
    )
}

fn att_of(cond: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM items c JOIN attachments a ON a.item_key = c.key WHERE c.parent_key = i.key AND c.deleted = 0 AND {cond})
          OR EXISTS (SELECT 1 FROM attachments a WHERE a.item_key = i.key AND {cond}))"
    )
}

fn pdf_state_sql() -> String {
    format!(
        "CASE WHEN {} THEN 0 WHEN {} THEN 1 END",
        att_of("a.content_type = 'application/pdf'"),
        att_of("a.link_mode <> 'linked_url'")
    )
}

struct SortSpec {
    expr: String,
    nulls_last: bool,
}

fn resolve_sort(sort: &str) -> Option<SortSpec> {
    match sort {
        "title" => Some(SortSpec {
            expr: "i.title COLLATE NOCASE".into(),
            nulls_last: false,
        }),
        "creator" => Some(SortSpec {
            expr: "i.creators_summary COLLATE NOCASE".into(),
            nulls_last: false,
        }),
        "year" => Some(SortSpec {
            expr: "i.year".into(),
            nulls_last: false,
        }),
        "dateAdded" => Some(SortSpec {
            expr: "i.date_added".into(),
            nulls_last: false,
        }),
        "itemType" => Some(SortSpec {
            expr: "i.item_type COLLATE NOCASE".into(),
            nulls_last: false,
        }),
        "dateModified" => Some(SortSpec {
            expr: "i.date_modified".into(),
            nulls_last: false,
        }),
        // Groups by date are months: another order within them needs the month alone.
        "dateAddedMonth" => Some(SortSpec {
            expr: "substr(i.date_added, 1, 7)".into(),
            nulls_last: false,
        }),
        "dateModifiedMonth" => Some(SortSpec {
            expr: "substr(i.date_modified, 1, 7)".into(),
            nulls_last: false,
        }),
        "publication" => Some(SortSpec {
            expr: "i.publication COLLATE NOCASE".into(),
            nulls_last: true,
        }),
        "firstAuthor" => Some(SortSpec {
            expr: format!("{} COLLATE NOCASE", first_author_sql()),
            nulls_last: true,
        }),
        "hasPdf" => Some(SortSpec {
            expr: pdf_state_sql(),
            nulls_last: true,
        }),
        "noteCount" => Some(SortSpec {
            expr: "(SELECT count(*) FROM items c WHERE c.parent_key = i.key AND c.item_type = 'note' AND c.deleted = 0)".into(),
            nulls_last: false,
        }),
        "citationKey" => Some(SortSpec {
            expr: "COALESCE(NULLIF(json_extract(i.data, '$.citationKey'), ''), (SELECT k.key FROM bbt_keys k WHERE k.item_key = i.key)) COLLATE NOCASE".into(),
            nulls_last: false,
        }),
        "attachmentCount" => Some(SortSpec {
            expr: "(SELECT count(*) FROM items c WHERE c.parent_key = i.key AND c.item_type = 'attachment' AND c.deleted = 0)".into(),
            nulls_last: false,
        }),
        // `tag.` and the name of a tag in hexadecimal: the papers with this tag, or those without it, come first.
        _ if sort.starts_with("tag.") => {
            let name = sort.strip_prefix("tag.")?;
            let valid = !name.is_empty() && name.len().is_multiple_of(2) && name.bytes().all(|b| b.is_ascii_hexdigit());
            valid.then(|| SortSpec {
                expr: format!(
                    "EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag = CAST(x'{name}' AS TEXT))"
                ),
                nulls_last: false,
            })
        }
        _ => {
            let field = canonical_field(sort)?;
            let value = format!("NULLIF(json_extract(i.data, '$.{field}'), '')");
            // Volume 8 comes before volume 394.
            let expr = if matches!(field, "volume" | "issue" | "pages" | "number" | "edition" | "section") {
                format!("CASE WHEN {value} IS NOT NULL THEN printf('%012d%s', CAST({value} AS INTEGER), {value}) END")
            } else {
                value
            };
            Some(SortSpec { expr: format!("{expr} COLLATE NOCASE"), nulls_last: true })
        }
    }
}

fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn has_quick_index(db: &dyn SqlBackend) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_search'",
        &[],
    )?;
    Ok(!rows.is_empty())
}

fn has_index(db: &dyn SqlBackend, name: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?",
        &[SqlValue::Text(name.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

// ---------------------------------------------------------------- local quick-search helpers

fn validate_qmode(mode: &str) -> CoreResult<&str> {
    match mode {
        "titleCreatorYear" | "fields" | "everything" => Ok(mode),
        _ => Err(CoreError::http(400, format!("invalid qmode: {mode}"))),
    }
}

const LIKE_ESCAPE: &str = "ESCAPE '\\'";
const MAX_QUICK_TERMS: usize = 16;

const ANY_SKIP: &str = "('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')";

fn fulltext_prefix(term: &str) -> Option<String> {
    let term = segment_cjk(term);
    let mut words = term
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty());
    let mut phrase = format!("\"{}", words.next()?);
    for word in words {
        phrase.push(' ');
        phrase.push_str(word);
    }
    phrase.push_str("\"*");
    Some(phrase)
}

fn quick_json_match(alias: &str, like: &SqlValue, params: &mut Vec<SqlValue>) -> String {
    params.extend(std::iter::repeat_with(|| like.clone()).take(5));
    format!(
        "(EXISTS (SELECT 1 FROM json_each({alias}.data) j WHERE j.type = 'text' AND j.key NOT IN {ANY_SKIP} AND j.value LIKE ? {LIKE_ESCAPE})
          OR EXISTS (SELECT 1 FROM json_each({alias}.data, '$.creators') j
                     WHERE json_extract(j.value, '$.lastName') LIKE ? {LIKE_ESCAPE}
                        OR json_extract(j.value, '$.firstName') LIKE ? {LIKE_ESCAPE}
                        OR json_extract(j.value, '$.name') LIKE ? {LIKE_ESCAPE}
                        OR trim(COALESCE(json_extract(j.value, '$.firstName'), '') || ' ' || COALESCE(json_extract(j.value, '$.lastName'), '')) LIKE ? {LIKE_ESCAPE}))"
    )
}

/// The words of a search text. Words in quotation marks are one term; a mark that is not closed goes to the end.
pub fn search_terms(q: &str) -> impl Iterator<Item = &str> {
    let space = |c: char| c.is_whitespace() || c == '\u{FEFF}';
    let mut rest = q.trim_start_matches(space);
    std::iter::from_fn(move || {
        while !rest.is_empty() {
            let (term, after) = match rest.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                None => rest.split_at(rest.find(space).unwrap_or(rest.len())),
            };
            rest = after.trim_start_matches(space);
            let term = term.trim_matches(space);
            if !term.is_empty() {
                return Some(term);
            }
        }
        None
    })
}

/// The name of the creator in the row `j` of a `json_each`.
const SEARCHED_NAME: &str = "COALESCE(json_extract(j.value, '$.firstName'), '') || ' ' || COALESCE(json_extract(j.value, '$.lastName'), '') || ' ' || COALESCE(json_extract(j.value, '$.name'), '')";

/// Whether the stored text of all creators can rule an item out before their names are read one by one. Characters other
/// than letters can be written in several ways in JSON, and a part of these words is in the text of nearly every item.
fn creators_text_helps(term: &str) -> bool {
    term.bytes().all(|b| b.is_ascii_alphabetic())
        && !["creatortype", "firstname", "lastname", "author"].iter().any(|word| word.contains(&term.to_ascii_lowercase()))
}

/// Whether `term` is in the name of any creator of `i`; `i.creators_summary` names only the first ones. With `quick_all`
/// the names are read only for the items that contain the term somewhere.
pub fn creator_name_match(term: &str, quick_all: bool, params: &mut Vec<SqlValue>) -> String {
    let mut candidates = "";
    if quick_all && term.chars().nth(2).is_some() {
        candidates = "i.rowid IN (SELECT rowid FROM quick_all WHERE quick_all MATCH ?) AND ";
        params.push(SqlValue::Text(format!("\"{}\"", term.replace('"', "\"\""))));
    }
    let mut text_match = "";
    if creators_text_helps(term) {
        // A letter can be written as an escape, too: such a text cannot tell.
        text_match = r"(c.text LIKE ? OR instr(c.text, '\u') > 0) AND ";
        params.push(SqlValue::Text(format!("%{term}%")));
    }
    // LIKE ignores the case of ASCII letters only: look for "jan özel" as "Jan Özel" and "JAN ÖZEL", too.
    let mut spellings = vec![term.to_owned()];
    if !term.is_ascii() {
        let lower = term.to_lowercase();
        let mut capitalised = String::new();
        for c in lower.chars() {
            if capitalised.chars().next_back().is_none_or(|before| !before.is_alphanumeric()) {
                capitalised.extend(c.to_uppercase());
            } else {
                capitalised.push(c);
            }
        }
        for spelling in [term.to_uppercase(), capitalised, lower] {
            if !spellings.contains(&spelling) {
                spellings.push(spelling);
            }
        }
    }
    let likes = vec![format!("{SEARCHED_NAME} LIKE ? {LIKE_ESCAPE}"); spellings.len()].join(" OR ");
    params.extend(spellings.iter().map(|s| SqlValue::Text(format!("%{}%", like_escape(s)))));
    // The creators are cut out of the item first: reading a whole item, with its abstract, is what takes the time.
    // Without the LIMIT, SQLite cuts them out again for every use of `c.text`.
    format!(
        "({candidates}EXISTS (SELECT 1 FROM
             (SELECT json_extract(CASE WHEN json_valid(i.data) THEN i.data ELSE '{{}}' END, '$.creators') AS text LIMIT 1) c,
             json_each(c.text) j
          WHERE {text_match}({likes})))"
    )
}

/// Compile a `fields` or `everything` predicate for `terms` (see [`search_terms`]) over top-level items aliased `i`.
/// Returns the predicate, its bindings, and whether answering it never reads the item rows
/// (every term is served by `quick_all`, `bbt_keys`, `item_tags` and `search`).
///
/// Per term, the arms are ORed cheapest first and SQLite stops at the first true one for each
/// row; each `IN` set is built once. No arm can be NULL, so the term needs no `COALESCE`
/// (wrapping the OR in one makes SQLite rebuild the `IN` sets and was ten times slower).
pub fn quick_search_extended<'a>(
    terms: impl IntoIterator<Item = &'a str>,
    everything: bool,
    quick_all: bool,
    tag_trigram: bool,
) -> (String, Vec<SqlValue>, bool) {
    let mut params = Vec::new();
    let mut parts = Vec::new();
    for term in terms.into_iter().take(MAX_QUICK_TERMS) {
        // Strip NUL before quoting FTS5 phrases and use the same term for LIKE.
        let clean = if term.contains('\0') {
            std::borrow::Cow::Owned(term.replace('\0', ""))
        } else {
            std::borrow::Cow::Borrowed(term)
        };
        if clean.is_empty() {
            continue;
        }
        let long = clean.chars().nth(2).is_some();
        let phrase = (long && (quick_all || tag_trigram))
            .then(|| SqlValue::Text(format!("\"{}\"", clean.replace('"', "\"\""))));
        let like = SqlValue::Text(format!("%{}%", like_escape(&clean)));
        let mut arms: Vec<String> = Vec::with_capacity(4);
        if let Some(m) = everything.then(|| fulltext_prefix(&clean)).flatten() {
            params.push(SqlValue::Text(m));
            arms.push("i.rowid IN (SELECT rowid FROM search WHERE search MATCH ?)".to_owned());
        }
        if quick_all {
            // MATCH finds candidates (none for 1-2 characters: trigrams need three). LIKE on the
            // stored text rejects wider Unicode folding, and runs only for rows no earlier arm
            // accepted. If a stored NUL cuts that text short for LIKE, check the separate JSON values.
            let candidates = if long {
                params.push(phrase.clone().unwrap());
                "i.rowid IN (SELECT rowid FROM quick_all WHERE quick_all MATCH ?) AND "
            } else {
                ""
            };
            params.push(like.clone());
            let json = quick_json_match("i", &like, &mut params);
            arms.push(format!(
                "({candidates}COALESCE((SELECT CASE WHEN q.b LIKE ? {LIKE_ESCAPE} THEN 1
                                           WHEN instr(q.b, char(0)) > 0 THEN {json} ELSE 0 END
                              FROM quick_all q WHERE q.rowid = i.rowid), 0))"
            ));
        } else {
            arms.push(quick_json_match("i", &like, &mut params));
        }
        params.push(like.clone());
        arms.push(format!(
            "i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {LIKE_ESCAPE})"
        ));
        if tag_trigram && long {
            params.push(phrase.unwrap());
            params.push(like);
            arms.push(format!(
                "i.key IN (SELECT item_key FROM item_tags WHERE tag IN
                           (SELECT tag FROM tag_trigram WHERE tag_trigram MATCH ? AND tag LIKE ? {LIKE_ESCAPE}))"
            ));
        } else {
            params.push(like);
            arms.push(format!(
                "EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag LIKE ? {LIKE_ESCAPE})"
            ));
        }
        parts.push(format!("({})", arms.join(" OR ")));
    }
    if parts.is_empty() {
        ("1".to_owned(), params, false)
    } else {
        (parts.join(" AND "), params, quick_all)
    }
}

// ---------------------------------------------------------------- filter builder

struct FilterSql {
    where_sql: String,
    from: String,
    params: Vec<SqlValue>,
    can_use_sort_index: bool,
    unfiltered: bool,
    expensive: bool,
    has_quick_query: bool,
}

fn build_filter(db: &dyn SqlBackend, opts: &ListOptions) -> CoreResult<FilterSql> {
    let library = match opts.library {
        Some(l) => l,
        None => match opts.collection.as_deref() {
            Some(c) if !c.is_empty() => library_of_collection(db, c)?.unwrap_or(USER_LIBRARY),
            _ => USER_LIBRARY,
        },
    };
    if library < 1 {
        return Err(CoreError::http(400, "invalid library"));
    }

    let mut where_parts: Vec<String> = vec![
        if opts.trash {
            // Also an attachment or a note whose item is not in the Trash, as Empty Trash (`trashed_keys`).
            "NOT EXISTS (SELECT 1 FROM items p WHERE p.key = i.parent_key AND p.deleted = 1)".into()
        } else {
            "i.parent_key IS NULL".into()
        },
        "i.item_type <> 'annotation'".into(),
        format!("i.deleted = {}", if opts.trash { 1 } else { 0 }),
        format!("i.library_id = {library}"),
    ];
    let mut params: Vec<SqlValue> = Vec::new();
    let mut driver = String::new();
    let mut driver_params: Vec<SqlValue> = Vec::new();

    let mut effective_tags: Vec<&str> = Vec::new();
    if let Some(tag) = opts.tag.as_deref().filter(|s| !s.is_empty()) {
        effective_tags.push(tag);
    }
    if let Some(tags) = opts.tags.as_deref() {
        for t in tags {
            if !t.is_empty() && !effective_tags.contains(&t.as_str()) {
                effective_tags.push(t.as_str());
            }
        }
    }
    if effective_tags.len() == 1 {
        driver = "(SELECT item_key AS k FROM item_tags WHERE tag = ?)".into();
        driver_params.push(SqlValue::Text(effective_tags[0].to_owned()));
    } else if effective_tags.len() > 1 {
        let placeholders = vec!["?"; effective_tags.len()].join(", ");
        driver = format!(
            "(SELECT item_key AS k FROM item_tags WHERE tag IN ({placeholders}) GROUP BY item_key HAVING COUNT(DISTINCT tag) = ?)"
        );
        for t in &effective_tags {
            driver_params.push(SqlValue::Text((*t).to_owned()));
        }
        driver_params.push(SqlValue::Integer(effective_tags.len() as i64));
    }
    if let Some(coll) = opts.collection.as_deref().filter(|s| !s.is_empty()) {
        if driver.is_empty() {
            driver = "(SELECT item_key AS k FROM collection_items WHERE collection_key = ?)".into();
            driver_params.push(SqlValue::Text(coll.to_owned()));
        } else {
            where_parts.push(
                "EXISTS (SELECT 1 FROM collection_items ci WHERE ci.collection_key = ? AND ci.item_key = i.key)".into(),
            );
            params.push(SqlValue::Text(coll.to_owned()));
        }
    }
    if opts.unfiled {
        where_parts.push("NOT EXISTS (SELECT 1 FROM collection_items ci WHERE ci.item_key = i.key)".into());
    }
    if opts.publications {
        where_parts.push("i.item_type NOT IN ('note', 'attachment')".into());
        where_parts.push("json_extract(i.data, '$.inPublications') = 1".into());
    }
    if let Some(ref mode) = opts.qmode {
        validate_qmode(mode)?;
    }
    let include_trash = opts
        .extra_filter
        .as_ref()
        .is_some_and(|ef| ef.include_trash);
    if let Some(ref ef) = opts.extra_filter {
        if include_trash {
            where_parts[2] = "1".into();
        }
        where_parts.push(ef.sql.clone());
        params.extend(ef.params.clone());
    }
    let q_nonempty = opts.q.as_deref().filter(|s| !s.trim().is_empty());
    let extended_qmode = opts
        .qmode
        .as_deref()
        .is_some_and(|m| m != "titleCreatorYear");
    let mut indexed_quick = false;
    // The quick search tables have no attachments and notes, which the Trash also lists.
    let use_index = !opts.trash;
    if let Some(q) = q_nonempty {
        if extended_qmode {
            let everything = opts.qmode.as_deref() == Some("everything");
            let quick_all = use_index && has_quick_all(db)?;
            let (sql, qparams, all_indexed) =
                quick_search_extended(search_terms(q), everything, quick_all, has_tag_trigram(db)?);
            indexed_quick = all_indexed;
            if sql != "1" {
                where_parts.push(sql);
                params.extend(qparams);
            }
        } else {
            let trigram = use_index && has_quick_index(db)?;
            let quick_all = use_index && has_quick_all(db)?;
            // True while every term is a trigram lookup, which reads the item rows only of the papers with the term.
            indexed_quick = trigram && quick_all;
            // Cap terms so a pathological query cannot build an unbounded WHERE.
            for term in search_terms(q).take(16) {
                if trigram && term.chars().count() >= 3 {
                    params.push(SqlValue::Text(format!("\"{}\"", term.replace('"', "\"\""))));
                    let creators = creator_name_match(term, quick_all, &mut params);
                    where_parts.push(format!(
                        "(i.rowid IN (SELECT rowid FROM quick_search WHERE quick_search MATCH ?) OR {creators})"
                    ));
                    continue;
                }
                indexed_quick = false;
                let like = format!("%{}%", like_escape(term));
                for _ in 0..4 {
                    params.push(SqlValue::Text(like.clone()));
                }
                let creators = creator_name_match(term, quick_all, &mut params);
                where_parts.push(format!(
                    "(i.title LIKE ? ESCAPE '\\' OR i.creators_summary LIKE ? ESCAPE '\\' OR CAST(i.year AS TEXT) LIKE ? ESCAPE '\\' OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? ESCAPE '\\') OR {creators})"
                ));
            }
        }
    }

    let where_sql = where_parts.join(" AND ");
    let unfiltered =
        where_parts.len() == 4 && !opts.trash && driver.is_empty() && library == USER_LIBRARY;
    let has_driver = !driver.is_empty();
    let can_use_sort_index =
        !has_driver && library == USER_LIBRARY && !opts.trash && !include_trash;
    // The base conditions are exactly the WHERE of the partial index `items_top_added`, so
    // scanning it answers them without reading the item rows (their `data` column is large and
    // sits before `deleted` and `library_id`). Left to itself SQLite scans `items_by_library`
    // and reads every row. Do it only when nothing else in the filter needs the rows: then the
    // rows are read just for the matches, and a LIKE over row columns stays a sequential scan.
    let top_added = can_use_sort_index
        && opts.extra_filter.is_none()
        && !opts.publications
        && (q_nonempty.is_none() || indexed_quick)
        && has_index(db, "items_top_added")?;
    let from = if has_driver {
        format!("{driver} f CROSS JOIN items i ON i.key = f.k")
    } else if top_added {
        "items i INDEXED BY items_top_added".into()
    } else {
        "items i".into()
    };
    let expensive =
        opts.extra_filter.is_some() || (q_nonempty.is_some() && (extended_qmode || indexed_quick));
    let has_quick_query = q_nonempty.is_some();
    let mut all_params = driver_params;
    all_params.extend(params);

    Ok(FilterSql {
        where_sql,
        from,
        params: all_params,
        can_use_sort_index,
        unfiltered,
        expensive,
        has_quick_query,
    })
}

// ---------------------------------------------------------------- sorting & grouping

const MAX_SORT_LEVELS: usize = 4;

fn order_term(spec: &SortSpec, dir: &str) -> String {
    if spec.nulls_last {
        format!("({} IS NULL), {} {dir}", spec.expr, spec.expr)
    } else {
        format!("{} {dir}", spec.expr)
    }
}

fn parse_then(then: Option<&str>) -> CoreResult<Vec<String>> {
    let Some(then) = then.filter(|s| !s.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let parts: Vec<&str> = then
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() > MAX_SORT_LEVELS - 1 {
        return Err(CoreError::http(
            400,
            format!("too many sort levels (max {MAX_SORT_LEVELS})"),
        ));
    }
    let mut out = Vec::with_capacity(parts.len());
    for p in parts {
        let mut iter = p.split(':');
        let key = iter.next().unwrap_or("");
        let d = iter.next().unwrap_or("asc");
        if iter.next().is_some() {
            return Err(CoreError::http(400, format!("invalid then: {p}")));
        }
        let dir = d.to_ascii_lowercase();
        if dir != "asc" && dir != "desc" {
            return Err(CoreError::http(400, format!("invalid then: {p}")));
        }
        let Some(spec) = resolve_sort(key) else {
            return Err(CoreError::http(400, format!("invalid then sort: {key}")));
        };
        out.push(order_term(&spec, &dir));
    }
    Ok(out)
}

fn list_order(opts: &ListOptions) -> CoreResult<(String, Vec<String>)> {
    let sort_key = opts.sort.as_deref().unwrap_or("dateAdded");
    let Some(sort_spec) = resolve_sort(sort_key) else {
        return Err(CoreError::http(400, format!("invalid sort: {sort_key}")));
    };
    let extra_terms = parse_then(opts.then.as_deref())?;
    let dir_raw = opts.dir.as_deref().unwrap_or("desc");
    let dir = dir_raw.to_ascii_lowercase();
    if dir != "asc" && dir != "desc" {
        return Err(CoreError::http(400, format!("invalid dir: {dir_raw}")));
    }
    let mut terms = Vec::with_capacity(extra_terms.len() + 2);
    terms.push(order_term(&sort_spec, &dir));
    terms.extend(extra_terms.clone());
    terms.push(format!("i.key {dir}"));
    Ok((terms.join(", "), extra_terms))
}

struct GroupSpec {
    expr: String,
    nocase: bool,
    nulls_last: bool,
}

fn group_spec(by: &str) -> Option<GroupSpec> {
    match by {
        "year" => Some(GroupSpec {
            expr: "i.year".into(),
            nocase: false,
            nulls_last: false,
        }),
        "itemType" => Some(GroupSpec {
            expr: "i.item_type".into(),
            nocase: true,
            nulls_last: false,
        }),
        "publication" => Some(GroupSpec {
            expr: "i.publication".into(),
            nocase: true,
            nulls_last: true,
        }),
        "firstAuthor" => Some(GroupSpec {
            expr: first_author_sql(),
            nocase: true,
            nulls_last: true,
        }),
        "dateAdded" => Some(GroupSpec {
            expr: "substr(i.date_added, 1, 7)".into(),
            nocase: false,
            nulls_last: false,
        }),
        "dateModified" => Some(GroupSpec {
            expr: "substr(i.date_modified, 1, 7)".into(),
            nocase: false,
            nulls_last: false,
        }),
        "hasPdf" => Some(GroupSpec {
            expr: pdf_state_sql(),
            nocase: false,
            nulls_last: true,
        }),
        "language" => Some(GroupSpec {
            expr: "NULLIF(json_extract(i.data, '$.language'), '')".into(),
            nocase: true,
            nulls_last: true,
        }),
        "publisher" => Some(GroupSpec {
            expr: "NULLIF(json_extract(i.data, '$.publisher'), '')".into(),
            nocase: true,
            nulls_last: true,
        }),
        _ => None,
    }
}

pub fn list_item_groups(
    db: &dyn SqlBackend,
    by: &str,
    dir_in: Option<&str>,
    opts: &ListOptions,
) -> CoreResult<ItemGroups> {
    let Some(g) = group_spec(by) else {
        return Err(CoreError::http(400, format!("invalid by: {by}")));
    };
    let dir_raw = dir_in.unwrap_or("desc");
    let dir = dir_raw.to_ascii_lowercase();
    if dir != "asc" && dir != "desc" {
        return Err(CoreError::http(400, format!("invalid dir: {dir_raw}")));
    }
    let f = build_filter(db, opts)?;
    let key = if g.nocase { "gk COLLATE NOCASE" } else { "gk" };
    let nulls_clause = if g.nulls_last { "(gk IS NULL), " } else { "" };
    let sql = format!(
        "SELECT MIN(gk) AS v, count(*) AS n FROM (SELECT {} AS gk FROM {} WHERE {})
         GROUP BY {key} ORDER BY {nulls_clause}{key} {dir}",
        g.expr, f.from, f.where_sql
    );
    let rows = db.query_rows(&sql, &f.params)?;
    let groups = rows
        .into_iter()
        .map(|r| {
            let value = match r.get("v") {
                None | Some(SqlValue::Null) => None,
                Some(SqlValue::Text(s)) => Some(s.clone()),
                Some(SqlValue::Integer(n)) => Some(n.to_string()),
                Some(SqlValue::Real(x)) => Some(x.to_string()),
                Some(SqlValue::Blob(_)) => None,
            };
            ItemGroup {
                value,
                count: r.get_i64("n").unwrap_or(0),
            }
        })
        .collect();
    Ok(ItemGroups { groups })
}

/// 0-based position of `key` in the listing produced by `list_items` with the same options, or `-1`.
pub fn item_index(db: &dyn SqlBackend, key: &str, opts: &ListOptions) -> CoreResult<i64> {
    let (order_by, _) = list_order(opts)?;
    let f = build_filter(db, opts)?;
    let sql = format!(
        "SELECT n FROM (SELECT i.key AS k, row_number() OVER (ORDER BY {order_by}) - 1 AS n FROM {} WHERE {})
         WHERE k = ?",
        f.from, f.where_sql
    );
    let mut params = f.params;
    params.push(SqlValue::Text(key.to_owned()));
    let rows = db.query_rows(&sql, &params)?;
    Ok(rows.first().and_then(|r| r.get_i64("n")).unwrap_or(-1))
}

// ---------------------------------------------------------------- listing & formatting

pub fn format_creator_initials(
    first_name: Option<&str>,
    last_name: Option<&str>,
    name: Option<&str>,
) -> String {
    if let Some(n) = name.filter(|s| !s.is_empty()) {
        return n.trim().to_owned();
    }
    let last = last_name.unwrap_or("").trim();
    let initials: String = first_name
        .unwrap_or("")
        .split(|c: char| c.is_whitespace() || c == '-' || c == '.')
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.chars().next())
        .flat_map(|ch| ch.to_uppercase())
        .collect();
    match (last.is_empty(), initials.is_empty()) {
        (true, true) => String::new(),
        (false, true) => last.to_owned(),
        (true, false) => initials,
        (false, false) => format!("{last} {initials}"),
    }
}

fn parse_creators_json(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut names: Vec<String> = arr
        .into_iter()
        .map(|v| {
            format_creator_initials(
                v.get("firstName").and_then(Value::as_str),
                v.get("lastName").and_then(Value::as_str),
                v.get("name").and_then(Value::as_str),
            )
        })
        .filter(|s| !s.is_empty())
        .collect();
    // `collect` reuses the memory of the much larger JSON values.
    names.shrink_to_fit();
    names
}

fn sql_value_to_field_json(v: Option<&SqlValue>) -> Value {
    match v {
        None | Some(SqlValue::Null) | Some(SqlValue::Blob(_)) => Value::Null,
        Some(SqlValue::Text(s)) => {
            if s.is_empty() {
                Value::Null
            } else {
                Value::String(s.clone())
            }
        }
        Some(SqlValue::Integer(n)) => Value::String(n.to_string()),
        Some(SqlValue::Real(x)) => Value::String(x.to_string()),
    }
}

fn summarize(db: &dyn SqlBackend, rows: &[SqlRow]) -> CoreResult<Vec<ItemSummary>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<&str> = rows.iter().filter_map(|r| r.get_str("key")).collect();
    let keys_json = serde_json::to_string(&keys)?;
    let kid_rows = db.query_rows(
        "SELECT i.parent_key AS parent, i.key, i.item_type, a.link_mode, a.content_type, a.path
         FROM json_each(?) j CROSS JOIN items i ON i.parent_key = j.value
         LEFT JOIN attachments a ON a.item_key = i.key
         WHERE i.deleted = 0 AND i.item_type IN ('attachment', 'note')
         ORDER BY i.date_added, i.key",
        &[SqlValue::Text(keys_json)],
    )?;

    struct Kid<'a> {
        key: &'a str,
        item_type: &'a str,
        link_mode: Option<&'a str>,
        content_type: Option<&'a str>,
        path: Option<&'a str>,
    }
    let mut by_parent: HashMap<&str, Vec<Kid<'_>>> = HashMap::with_capacity(rows.len().min(kid_rows.len()));
    for kr in &kid_rows {
        let Some(parent) = kr.get_str("parent") else {
            continue;
        };
        let Some(k) = kr.get_str("key") else {
            continue;
        };
        let it = kr.get_str("item_type").unwrap_or("");
        let lm = kr.get_str("link_mode");
        let ct = kr.get_str("content_type");
        let path = kr.get_str("path");
        by_parent.entry(parent).or_default().push(Kid {
            key: k,
            item_type: it,
            link_mode: lm,
            content_type: ct,
            path,
        });
    }

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let key = r.get_str("key").unwrap_or("").to_owned();
        let kids = by_parent.get(key.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let mut attachment_count = 0i64;
        // Of two files of one type, one that has a path: the other was never downloaded.
        let mut best_rank = (99u8, false);
        let mut primary_key: Option<&str> = None;
        let mut primary_ct: Option<&str> = None;
        let mut primary_path: Option<&str> = None;
        for c in kids {
            if c.item_type == "attachment" {
                attachment_count += 1;
                if c.link_mode != Some("linked_url") {
                    let rank = (content_rank(c.content_type), c.path.is_none_or(str::is_empty));
                    if rank < best_rank {
                        best_rank = rank;
                        primary_key = Some(c.key);
                        primary_ct = c.content_type;
                        primary_path = c.path;
                    }
                }
            }
        }
        let primary_attachment = primary_key.map(|k| PrimaryAttachment {
            key: k.to_owned(),
            content_type: primary_ct.unwrap_or("").to_owned(),
            path: primary_path.filter(|s| !s.is_empty()).map(str::to_owned),
        });
        let note_count = kids.len() as i64 - attachment_count;
        out.push(ItemSummary {
            key,
            item_type: r.get_str("item_type").unwrap_or("").to_owned(),
            title: r.get_str("title").unwrap_or("").to_owned(),
            creators_summary: r.get_str("creators_summary").unwrap_or("").to_owned(),
            year: r.get_i64("year"),
            publication: r.get_str("publication").map(str::to_owned),
            date_added: r.get_str("date_added").unwrap_or("").to_owned(),
            primary_attachment,
            attachment_count,
            note_count,
            fields: None,
            creators: None,
            tags: None,
        });
    }
    Ok(out)
}

/// The most items that one request returns.
const MAX_PAGE: i64 = 1000;

fn attach_creators(db: &dyn SqlBackend, items: &mut [ItemSummary]) -> CoreResult<()> {
    if items.is_empty() {
        return Ok(());
    }
    let keys: Vec<&str> = items.iter().map(|it| it.key.as_str()).collect();
    let rows = db.query_rows(
        "SELECT i.key, json_extract(i.data, '$.creators') AS c FROM json_each(?) j CROSS JOIN items i ON i.key = j.value",
        &[SqlValue::Text(serde_json::to_string(&keys)?)],
    )?;
    let by_key: HashMap<&str, Option<&str>> = rows
        .iter()
        .filter_map(|r| Some((r.get_str("key")?, r.get_str("c"))))
        .collect();
    for it in items {
        let raw = by_key.get(it.key.as_str()).copied().flatten();
        it.creators = Some(parse_creators_json(raw));
    }
    Ok(())
}

fn attach_tags(db: &dyn SqlBackend, items: &mut [ItemSummary]) -> CoreResult<()> {
    if items.is_empty() {
        return Ok(());
    }
    let keys: Vec<&str> = items.iter().map(|it| it.key.as_str()).collect();
    let rows = db.query_rows(
        "SELECT t.item_key, t.tag, t.type FROM json_each(?) j JOIN item_tags t ON t.item_key = j.value ORDER BY t.tag COLLATE NOCASE",
        &[SqlValue::Text(serde_json::to_string(&keys)?)],
    )?;
    let mut by_key: HashMap<String, Vec<ItemTag>> = HashMap::new();
    for r in rows {
        let Some(ik) = r.get_str("item_key") else {
            continue;
        };
        let Some(tag) = r.get_str("tag") else {
            continue;
        };
        by_key.entry(ik.to_owned()).or_default().push(ItemTag {
            tag: tag.to_owned(),
            tag_type: r.get_i64("type").unwrap_or(0),
        });
    }
    for it in items {
        it.tags = Some(by_key.remove(&it.key).unwrap_or_default());
    }
    Ok(())
}

fn attach_fields(
    db: &dyn SqlBackend,
    items: &mut [ItemSummary],
    fields: &[&'static str],
    with_creators: bool,
) -> CoreResult<()> {
    if items.is_empty() {
        return Ok(());
    }
    let cols = fields
        .iter()
        .enumerate()
        .map(|(i, &f)| {
            if f == "citationKey" {
                format!(
                    "COALESCE(NULLIF(json_extract(i.data, '$.citationKey'), ''), (SELECT k.key FROM bbt_keys k WHERE k.item_key = i.key)) AS f{i}"
                )
            } else {
                format!("json_extract(i.data, '$.{f}') AS f{i}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let extra = if with_creators {
        ", json_extract(i.data, '$.creators') AS _creators"
    } else {
        ""
    };
    let keys: Vec<&str> = items.iter().map(|it| it.key.as_str()).collect();
    let sql = format!(
        "SELECT i.key, {cols}{extra} FROM json_each(?) j CROSS JOIN items i ON i.key = j.value"
    );
    let rows = db.query_rows(&sql, &[SqlValue::Text(serde_json::to_string(&keys)?)])?;
    let by_key: HashMap<&str, &SqlRow> = rows
        .iter()
        .filter_map(|r| Some((r.get_str("key")?, r)))
        .collect();
    for it in items {
        let r = by_key.get(it.key.as_str()).copied();
        let mut out = Map::with_capacity(fields.len());
        for (i, &f) in fields.iter().enumerate() {
            let alias = format!("f{i}");
            let v = r.and_then(|row| row.get(&alias));
            out.insert(f.to_owned(), sql_value_to_field_json(v));
        }
        it.fields = Some(out);
        if with_creators {
            let raw = r.and_then(|row| row.get_str("_creators"));
            it.creators = Some(parse_creators_json(raw));
        }
    }
    Ok(())
}

/// What [`summarize`] reads from the table of items.
const ROW_COLUMNS: &str = "i.key, i.item_type, i.title, i.creators_summary, i.year, i.publication, i.date_added";

/// The bare rows of the listing: `limit` of them (all when negative) from row `offset` on.
fn list_rows(
    db: &dyn SqlBackend,
    columns: &str,
    opts: &ListOptions,
    f: &FilterSql,
    limit: i64,
    offset: i64,
) -> CoreResult<Vec<SqlRow>> {
    let (order_by, extra_terms) = list_order(opts)?;
    let sort_key = opts.sort.as_deref().unwrap_or("dateAdded");
    let dir = opts.dir.as_deref().unwrap_or("desc").to_ascii_lowercase();

    let mut index_name: Option<&str> = None;
    if extra_terms.is_empty() {
        index_name = match sort_key {
            "title" => Some("items_top_title"),
            "creator" => Some("items_top_creator"),
            "year" => Some("items_top_year"),
            "dateAdded" => Some("items_top_added"),
            _ => None,
        };
    } else if sort_key == "year" && extra_terms.len() == 1 {
        let then_str = opts.then.as_deref().unwrap_or("").trim();
        let mut parts = then_str.split(':');
        let k = parts.next().unwrap_or("");
        let d = parts.next().unwrap_or("asc").to_ascii_lowercase();
        if k == "dateAdded" && d == dir {
            index_name = Some("items_top_year_added");
        }
    }

    // Use the sort index for the page. For other sorts, `f.from` already scans the added index.
    let mut ordered_from = None;
    if f.can_use_sort_index && (f.unfiltered || f.expensive) {
        if let Some(name) = index_name {
            if has_index(db, name)? {
                ordered_from = Some(format!("items i INDEXED BY {name}"));
            }
        }
    }
    let mut params = f.params.clone();
    params.push(SqlValue::Integer(limit));
    params.push(SqlValue::Integer(offset));
    let page = |src: &str| {
        let sql = format!(
            "SELECT {columns} FROM {src} WHERE {}
         ORDER BY {order_by} LIMIT ? OFFSET ?",
            f.where_sql
        );
        db.query_rows(&sql, &params)
    };
    let rows = match page(ordered_from.as_deref().unwrap_or(f.from.as_str())) {
        Ok(rows) => rows,
        // SQLite can reject a forced index with "no query solution". Retry with `f.from`.
        Err(_) if ordered_from.is_some() => page(f.from.as_str())?,
        Err(e) => return Err(e),
    };
    Ok(rows)
}

pub fn list_items(db: &dyn SqlBackend, opts: &ListOptions) -> CoreResult<ItemList> {
    let f = build_filter(db, opts)?;
    let limit = opts.limit.unwrap_or(50).clamp(1, MAX_PAGE);
    let offset = opts.offset.unwrap_or(0).max(0);
    let rows = list_rows(db, ROW_COLUMNS, opts, &f, limit, offset)?;

    // A short page proves the exact count unless the offset skipped to or past the end.
    let total = if (f.expensive || f.has_quick_query)
        && rows.len() < limit as usize
        && (offset == 0 || !rows.is_empty())
    {
        offset + rows.len() as i64
    } else {
        let sql = format!(
            "SELECT count(*) AS n FROM {} WHERE {}",
            f.from, f.where_sql
        );
        let rows = db.query_rows(&sql, &f.params)?;
        rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0)
    };

    let (field_names, inc) = parse_item_extras(opts)?;
    let items = items_from_rows(db, &rows, &field_names, &inc)?;
    Ok(ItemList { total, items })
}

fn parse_item_extras(opts: &ListOptions) -> CoreResult<(Vec<&'static str>, HashSet<&str>)> {
    let mut field_names: Vec<&'static str> = Vec::with_capacity(opts.fields.len());
    for raw_field in &opts.fields {
        let Some(c) = canonical_field(raw_field) else {
            return Err(CoreError::http(400, format!("invalid field: {raw_field}")));
        };
        field_names.push(c);
    }
    let mut inc = HashSet::with_capacity(opts.include.len());
    for x in &opts.include {
        if x != "creators" && x != "tags" {
            return Err(CoreError::http(400, format!("invalid include: {x}")));
        }
        inc.insert(x.as_str());
    }
    Ok((field_names, inc))
}

/// The items for `rows`, with the validated fields, creators and tags that `opts` asks for.
fn items_from_rows(
    db: &dyn SqlBackend,
    rows: &[SqlRow],
    field_names: &[&'static str],
    inc: &HashSet<&str>,
) -> CoreResult<Vec<ItemSummary>> {
    let mut items = summarize(db, rows)?;
    if !field_names.is_empty() {
        attach_fields(db, &mut items, field_names, inc.contains("creators"))?;
    } else if inc.contains("creators") {
        attach_creators(db, &mut items)?;
    }
    if inc.contains("tags") {
        attach_tags(db, &mut items)?;
    }
    Ok(items)
}

/// The keys of the whole listing in its order. With 12,000 items this takes a fraction of the time that
/// [`list_items_to_end`] needs, because nothing else about the items is read.
pub fn list_item_keys(db: &dyn SqlBackend, opts: &ListOptions) -> CoreResult<Vec<String>> {
    let f = build_filter(db, opts)?;
    let rows = list_rows(db, "i.key", opts, &f, -1, 0)?;
    Ok(rows.iter().filter_map(|row| row.get_str("key").map(str::to_owned)).collect())
}

/// The items with these keys as the listing shows them, in any order. Keys that do not exist are left out.
pub fn list_items_with_keys(db: &dyn SqlBackend, keys: &[&str], opts: &ListOptions) -> CoreResult<Vec<ItemSummary>> {
    let (field_names, inc) = parse_item_extras(opts)?;
    let mut items = Vec::with_capacity(keys.len());
    for keys in keys.chunks(MAX_PAGE as usize) {
        let sql = format!("SELECT {ROW_COLUMNS} FROM json_each(?) j CROSS JOIN items i ON i.key = j.value");
        let rows = db.query_rows(&sql, &[SqlValue::Text(serde_json::to_string(keys)?)])?;
        items.extend(items_from_rows(db, &rows, &field_names, &inc)?);
    }
    Ok(items)
}

/// Every item of the listing from `opts.offset` on, handed to `on_page` in pages of up to 1,000
/// with the total of the listing. Stops when `on_page` returns `false`.
///
/// Searches and sorts once. Paging through [`list_items`] does both again for every page, and
/// counts the matches each time. `on_page` is not called when there is no item from there on.
pub fn list_items_to_end(
    db: &dyn SqlBackend,
    opts: &ListOptions,
    mut on_page: impl FnMut(ItemList) -> bool,
) -> CoreResult<()> {
    let f = build_filter(db, opts)?;
    let (field_names, inc) = parse_item_extras(opts)?;
    let offset = opts.offset.unwrap_or(0).max(0);
    let rows = list_rows(db, ROW_COLUMNS, opts, &f, -1, offset)?;
    let total = offset + rows.len() as i64;
    for rows in rows.chunks(MAX_PAGE as usize) {
        let items = items_from_rows(db, rows, &field_names, &inc)?;
        if !on_page(ItemList { total, items }) {
            break;
        }
    }
    Ok(())
}

/// The most connections that [`list_items_to_end_together`] opens.
#[cfg(not(target_arch = "wasm32"))]
const MAX_READERS: usize = 4;

/// Like [`list_items_to_end`], for a library file: `open` gives more connections to it, and each
/// reads the details of pages on a thread of its own. `on_page` still gets the pages in order, on
/// the calling thread. `db` reads what another connection could not.
#[cfg(not(target_arch = "wasm32"))]
pub fn list_items_to_end_together<D: SqlBackend>(
    db: &dyn SqlBackend,
    opts: &ListOptions,
    open: &(dyn Fn() -> CoreResult<D> + Sync),
    mut on_page: impl FnMut(ItemList) -> bool,
) -> CoreResult<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let f = build_filter(db, opts)?;
    let (field_names, inc) = parse_item_extras(opts)?;
    let offset = opts.offset.unwrap_or(0).max(0);
    let rows = list_rows(db, ROW_COLUMNS, opts, &f, -1, offset)?;
    let total = offset + rows.len() as i64;
    let pages: Vec<&[SqlRow]> = rows.chunks(MAX_PAGE as usize).collect();
    let readers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_READERS)
        .min(pages.len());

    let next = AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        if readers > 1 {
            for _ in 0..readers {
                let (tx, next, pages, field_names, inc) =
                    (tx.clone(), &next, &pages, &field_names, &inc);
                scope.spawn(move || {
                    let Ok(db) = open() else { return };
                    while let Some(rows) = pages.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Ok(items) = items_from_rows(&db, rows, field_names, inc) else {
                            continue;
                        };
                        // The rows tell the pages apart: each page starts at another one.
                        if tx.send((rows.as_ptr() as usize, items)).is_err() {
                            return;
                        }
                    }
                });
            }
        }
        drop(tx);
        let mut early = HashMap::new();
        let read = pages.iter().try_for_each(|&rows| {
            let at = rows.as_ptr() as usize;
            let items = loop {
                if let Some(items) = early.remove(&at) {
                    break items;
                }
                match rx.recv() {
                    Ok((page, items)) => {
                        early.insert(page, items);
                    }
                    Err(_) => break items_from_rows(db, rows, &field_names, &inc).map_err(Some)?,
                }
            };
            if on_page(ItemList { total, items }) { Ok(()) } else { Err(None) }
        });
        // Nobody wants the pages that are left.
        next.store(pages.len(), Ordering::Relaxed);
        match read {
            Err(Some(err)) => Err(err),
            Ok(()) | Err(None) => Ok(()),
        }
    })
}

// ---------------------------------------------------------------- item detail & related

const RELATION: &str = "dc:relation";

fn relation_uris(data: &Map<String, Value>) -> Vec<String> {
    let Some(v) = data.get("relations").and_then(|r| r.get(RELATION)) else {
        return Vec::new();
    };
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Item key at the end of a Zotero item URI (`/items/<8 UPPERCASE ALNUM>`).
fn uri_key(uri: &str) -> Option<&str> {
    let idx = uri.rfind("/items/")?;
    let k = &uri[idx + "/items/".len()..];
    if k.len() == 8 && k.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9')) {
        Some(k)
    } else {
        None
    }
}

fn resolve_related(db: &dyn SqlBackend, data: &Map<String, Value>) -> CoreResult<Vec<RelatedItem>> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for u in relation_uris(data) {
        if let Some(k) = uri_key(&u) {
            if seen.insert(k.to_owned()) {
                keys.push(k.to_owned());
            }
        }
    }
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let rows = db.query_rows(
        "SELECT i.key, i.item_type, i.title, i.creators_summary, i.year
         FROM json_each(?) j CROSS JOIN items i ON i.key = j.value WHERE i.deleted = 0",
        &[SqlValue::Text(serde_json::to_string(&keys)?)],
    )?;
    let by_key: HashMap<&str, &SqlRow> = rows
        .iter()
        .filter_map(|r| Some((r.get_str("key")?, r)))
        .collect();
    let mut out = Vec::new();
    for k in keys {
        if let Some(r) = by_key.get(k.as_str()) {
            out.push(RelatedItem {
                key: k,
                item_type: r.get_str("item_type").unwrap_or("").to_owned(),
                title: r.get_str("title").unwrap_or("").to_owned(),
                creators_summary: r.get_str("creators_summary").unwrap_or("").to_owned(),
                year: r.get_i64("year"),
            });
        }
    }
    Ok(out)
}

/// Portable `get_item_detail` accepting an optional base dir and `file_exists` predicate.
pub fn get_item_detail_with(
    db: &dyn SqlBackend,
    key: &str,
    base_dir: Option<&str>,
    file_exists_fn: &dyn Fn(&str) -> bool,
) -> CoreResult<Option<ItemDetail>> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("data")) else {
        return Ok(None);
    };
    let data: Map<String, Value> = serde_json::from_str(raw)?;

    let kid_rows = db.query_rows(
        &format!(
            "SELECT i.key, i.item_type, i.title, a.content_type, a.link_mode, a.path, {FILE_NAME_COLUMN},
                (SELECT count(*) FROM annotations an WHERE an.attachment_key = i.key) AS ann_count
             FROM items i LEFT JOIN attachments a ON a.item_key = i.key
             WHERE i.parent_key = ? AND i.item_type IN ('attachment', 'note') AND i.deleted = 0
             ORDER BY i.date_added, i.key"
        ),
        &[SqlValue::Text(key.to_owned())],
    )?;
    let children: Vec<ChildSummary> = kid_rows
        .into_iter()
        .map(|k| {
            let item_type = k.get_str("item_type").unwrap_or("").to_owned();
            let resolved = resolve_stored_path_with_base(k.get_str("path"), base_dir);
            let has_file = item_type == "attachment"
                && resolved.as_deref().is_some_and(file_exists_fn);
            let agent_file = is_agent_file(row_file_name(&k));
            ChildSummary {
                key: k.get_str("key").unwrap_or("").to_owned(),
                item_type,
                title: k.get_str("title").unwrap_or("").to_owned(),
                content_type: k.get_str("content_type").map(str::to_owned),
                link_mode: k.get_str("link_mode").map(str::to_owned),
                has_file,
                annotation_count: k.get_i64("ann_count").unwrap_or(0),
                agent_file,
            }
        })
        .collect();

    let coll_rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let collections: Vec<String> = coll_rows
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();

    let tag_rows = db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag COLLATE NOCASE",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let tags: Vec<ItemTag> = tag_rows
        .into_iter()
        .filter_map(|r| {
            Some(ItemTag {
                tag: r.get_str("tag")?.to_owned(),
                tag_type: r.get_i64("type").unwrap_or(0),
            })
        })
        .collect();

    let related = resolve_related(db, &data)?;
    Ok(Some(ItemDetail {
        data,
        children,
        collections,
        tags,
        related: if related.is_empty() {
            None
        } else {
            Some(related)
        },
    }))
}

pub fn get_item_detail_fs(
    db: &dyn SqlBackend,
    key: &str,
    base_dir: Option<&str>,
    fs: &dyn FsBackend,
) -> CoreResult<Option<ItemDetail>> {
    get_item_detail_with(db, key, base_dir, &|p| fs.exists(p))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn get_item_detail(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemDetail>> {
    use crate::db::attachments::file_exists;
    get_item_detail_with(db, key, None, &|p| file_exists(Some(p)))
}

#[cfg(target_arch = "wasm32")]
pub fn get_item_detail(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<ItemDetail>> {
    get_item_detail_with(db, key, None, &|_| false)
}

fn item_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

fn set_relations(db: &dyn SqlBackend, key: &str, uris: &[String], now: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("data")) else {
        return Err(CoreError::http(404, "item not found"));
    };
    let data: Map<String, Value> = serde_json::from_str(raw)?;
    write_relations(db, key, data, uris, now)
}

fn change_related_at(
    db: &dyn SqlBackend,
    key: &str,
    others: &[String],
    add: bool,
    now_iso: Option<&str>,
) -> CoreResult<ItemDetail> {
    if !item_exists(db, key)? {
        return Err(CoreError::http(404, "item not found"));
    }
    let lib = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;
    for k in others {
        if k == key {
            return Err(CoreError::http(400, "an item cannot be related to itself"));
        }
        if add && !item_exists(db, k)? {
            return Err(CoreError::http(404, format!("item not found: {k}")));
        }
        if add && library_of_item(db, k)? != Some(lib) {
            return Err(CoreError::http(400, format!("item {k} is in another library")));
        }
    }
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || {
        let apply = |from: &str, to: &str| -> CoreResult<()> {
            let rows = db.query_rows(
                "SELECT data FROM items WHERE key = ?",
                &[SqlValue::Text(from.to_owned())],
            )?;
            let Some(raw) = rows.first().and_then(|r| r.get_str("data")) else {
                return Ok(());
            };
            let data: Map<String, Value> = serde_json::from_str(raw)?;
            let uris = relation_uris(&data);
            let has = uris.iter().any(|u| uri_key(u) == Some(to));
            if add && !has {
                let mut next = uris;
                next.push(item_uri(db, lib, to)?);
                set_relations(db, from, &next, &now)?;
            } else if !add && has {
                let next: Vec<String> = uris
                    .into_iter()
                    .filter(|u| uri_key(u) != Some(to))
                    .collect();
                set_relations(db, from, &next, &now)?;
            }
            Ok(())
        };
        for k in others {
            apply(key, k)?;
            if library_of_item(db, k)? == Some(lib) {
                apply(k, key)?;
            }
        }
        Ok(())
    })?;
    get_item_detail(db, key)?.ok_or_else(|| CoreError::Sql("item missing after relation update".into()))
}

/// Keys of items of the same library whose `dc:relation` names `key`.
pub fn items_relating_to(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<String>> {
    let lib = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
    let rows = db.query_rows(
        "SELECT key, data FROM items WHERE library_id = ? AND key <> ? AND instr(data, ?) > 0",
        &[
            SqlValue::Integer(lib),
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(format!("/items/{key}")),
        ],
    )?;
    let mut out = Vec::new();
    for r in rows {
        let Some(k) = r.get_str("key") else {
            continue;
        };
        let Some(raw) = r.get_str("data") else {
            continue;
        };
        if let Ok(data) = serde_json::from_str::<Map<String, Value>>(raw) {
            if relation_uris(&data).iter().any(|u| uri_key(u) == Some(key)) {
                out.push(k.to_owned());
            }
        }
    }
    Ok(out)
}

pub fn add_related_at(
    db: &dyn SqlBackend,
    key: &str,
    others: &[String],
    now_iso: Option<&str>,
) -> CoreResult<ItemDetail> {
    change_related_at(db, key, others, true, now_iso)
}

pub fn add_related(db: &dyn SqlBackend, key: &str, others: &[String]) -> CoreResult<ItemDetail> {
    add_related_at(db, key, others, None)
}

pub fn remove_related_at(
    db: &dyn SqlBackend,
    key: &str,
    others: &[String],
    now_iso: Option<&str>,
) -> CoreResult<ItemDetail> {
    change_related_at(db, key, others, false, now_iso)
}

pub fn remove_related(db: &dyn SqlBackend, key: &str, others: &[String]) -> CoreResult<ItemDetail> {
    remove_related_at(db, key, others, None)
}

fn write_relations(
    db: &dyn SqlBackend,
    key: &str,
    mut data: Map<String, Value>,
    uris: &[String],
    now: &str,
) -> CoreResult<()> {
    let mut relations = data.get("relations").and_then(Value::as_object).cloned().unwrap_or_default();
    match uris {
        [] => {
            relations.remove(RELATION);
        }
        [single] => {
            relations.insert(RELATION.into(), Value::String(single.clone()));
        }
        many => {
            relations.insert(
                RELATION.into(),
                Value::Array(many.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    data.insert("relations".into(), Value::Object(relations));
    data.insert("dateModified".into(), Value::String(now.to_owned()));
    let encoded = serde_json::to_string(&data)?;
    db.execute(
        "UPDATE items SET data = ?, date_modified = ? WHERE key = ?",
        &[SqlValue::Text(encoded), SqlValue::Text(now.to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

fn load_item_rows(
    db: &dyn SqlBackend,
    keys: &[String],
    filter_relations: bool,
) -> CoreResult<HashMap<String, (i64, Option<String>)>> {
    // When unrelating, avoid transferring and parsing JSON for items without `dc:relation`.
    let sql = if filter_relations {
        "SELECT i.key, i.library_id, CASE WHEN instr(i.data, 'dc:relation') > 0 THEN i.data ELSE NULL END AS data
         FROM json_each(?) j CROSS JOIN items i ON i.key = j.value"
    } else {
        "SELECT i.key, i.library_id, i.data FROM json_each(?) j CROSS JOIN items i ON i.key = j.value"
    };
    let rows = db.query_rows(sql, &[SqlValue::Text(serde_json::to_string(keys)?)])?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let k = r.get_str("key")?.to_owned();
            let lib = r.get_i64("library_id").unwrap_or(USER_LIBRARY);
            Some((k, (lib, r.get_str("data").map(str::to_owned))))
        })
        .collect())
}

fn change_related_group_at(
    db: &dyn SqlBackend,
    keys: &[String],
    add: bool,
    now_iso: Option<&str>,
) -> CoreResult<Vec<(String, String)>> {
    let mut seen = HashSet::with_capacity(keys.len());
    let dedup: Vec<String> = keys
        .iter()
        .filter(|k| !k.is_empty() && seen.insert(k.as_str()))
        .cloned()
        .collect();
    if dedup.len() < 2 {
        return Ok(Vec::new());
    }
    let key_to_idx: HashMap<&str, usize> =
        dedup.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();

    in_tx(db, || {
        let rows = load_item_rows(db, &dedup, !add)?;
        let &(lib, _) = rows.get(&dedup[0]).ok_or_else(|| CoreError::http(404, "item not found"))?;
        assert_writable(db, lib)?;
        if add {
            for k in &dedup[1..] {
                let &(other_lib, _) =
                    rows.get(k).ok_or_else(|| CoreError::http(404, format!("item not found: {k}")))?;
                if other_lib != lib {
                    return Err(CoreError::http(400, format!("item {k} is in another library")));
                }
            }
        }
        let mut changed: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (i, key) in dedup.iter().enumerate() {
            let Some((row_lib, Some(raw))) = rows.get(key) else { continue };
            if !add && *row_lib != lib { continue; }
            let data: Map<String, Value> = serde_json::from_str(raw)?;
            let uris = relation_uris(&data);
            if add {
                let present: HashSet<&str> = uris.iter().filter_map(|u| uri_key(u)).collect();
                for (j, other) in dedup.iter().enumerate() {
                    if j != i && !present.contains(other.as_str()) {
                        changed.insert((i.min(j), i.max(j)));
                    }
                }
            } else {
                for uk in uris.iter().filter_map(|u| uri_key(u)).filter(|uk| *uk != key.as_str()) {
                    if let Some(&j) = key_to_idx.get(uk) {
                        changed.insert((i.min(j), i.max(j)));
                    }
                }
            }
        }
        let pairs: Vec<(String, String)> =
            changed.into_iter().map(|(i, j)| (dedup[i].clone(), dedup[j].clone())).collect();
        apply_related_pairs_in_tx(db, &pairs, add, now_iso)?;
        Ok(pairs)
    })
}

/// Symmetrically relate every pair in `keys` in one transaction; returns changed pairs.
pub fn relate_items(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<(String, String)>> {
    change_related_group_at(db, keys, true, None)
}

/// Symmetrically unrelate any linked pair in `keys` in one transaction; returns changed pairs.
pub fn unrelate_items(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<(String, String)>> {
    change_related_group_at(db, keys, false, None)
}

fn apply_related_pairs_in_tx(
    db: &dyn SqlBackend,
    pairs: &[(String, String)],
    add: bool,
    now_iso: Option<&str>,
) -> CoreResult<()> {
    if pairs.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let mut unique_keys = Vec::new();
    for (a, b) in pairs {
        if a == b {
            return Err(CoreError::http(400, "an item cannot be related to itself"));
        }
        if seen.insert(a.as_str()) { unique_keys.push(a.clone()); }
        if seen.insert(b.as_str()) { unique_keys.push(b.clone()); }
    }
    let rows = load_item_rows(db, &unique_keys, false)?;
    let mut checked_libs = HashSet::new();
    let mut pending: HashMap<&str, Vec<&str>> = HashMap::new();
    for (a, b) in pairs {
        let &(lib_a, _) = rows.get(a).ok_or_else(|| CoreError::http(404, "item not found"))?;
        if checked_libs.insert(lib_a) { assert_writable(db, lib_a)?; }
        let b_lib = rows.get(b).map(|(l, _)| *l);
        if add {
            let lib_b = b_lib.ok_or_else(|| CoreError::http(404, format!("item not found: {b}")))?;
            if lib_b != lib_a {
                return Err(CoreError::http(400, format!("item {b} is in another library")));
            }
        }
        pending.entry(a.as_str()).or_default().push(b.as_str());
        if b_lib == Some(lib_a) {
            pending.entry(b.as_str()).or_default().push(a.as_str());
        }
    }
    let now = resolve_now_iso(db, now_iso);
    let mut bases: HashMap<i64, String> = HashMap::new();
    for key in &unique_keys {
        let (Some(targets), Some((lib, Some(raw)))) = (pending.get(key.as_str()), rows.get(key)) else {
            continue;
        };
        let data: Map<String, Value> = serde_json::from_str(raw)?;
        let mut uris = relation_uris(&data);
        if add {
            if !bases.contains_key(lib) {
                bases.insert(*lib, library_uri_base(db, *lib)?);
            }
            let base = &bases[lib];
            let mut present: HashSet<String> = uris.iter().filter_map(|u| uri_key(u).map(str::to_owned)).collect();
            let mut changed = false;
            for &t in targets {
                if present.insert(t.to_owned()) {
                    uris.push(format!("{base}/items/{t}"));
                    changed = true;
                }
            }
            if changed { write_relations(db, key, data, &uris, &now)?; }
        } else {
            let remove_set: HashSet<&str> = targets.iter().copied().collect();
            let orig_len = uris.len();
            uris.retain(|u| !uri_key(u).is_some_and(|uk| remove_set.contains(uk)));
            if uris.len() != orig_len { write_relations(db, key, data, &uris, &now)?; }
        }
    }
    Ok(())
}

/// Apply symmetric relation updates for explicit `pairs` in one transaction.
pub fn apply_related_pairs(db: &dyn SqlBackend, pairs: &[(String, String)], add: bool) -> CoreResult<()> {
    if pairs.is_empty() { return Ok(()); }
    in_tx(db, || apply_related_pairs_in_tx(db, pairs, add, None))
}

// ---------------------------------------------------------------- create & patch item

/// Validate incoming client item JSON shape (`core/src/db.ts` `assertItemShape`).
pub fn assert_item_shape(d: &Map<String, Value>) -> CoreResult<()> {
    for (k, v) in d {
        match k.as_str() {
            "tags" => {
                let Some(arr) = v.as_array() else {
                    return Err(CoreError::http(
                        400,
                        "tags must be an array of strings or {tag, type} objects",
                    ));
                };
                for t in arr {
                    let ok = match t {
                        Value::String(_) => true,
                        Value::Object(obj) => {
                            let tag_ok = obj.get("tag").is_none_or(Value::is_string);
                            let type_ok = obj.get("type").is_none_or(Value::is_number);
                            tag_ok && type_ok
                        }
                        _ => false,
                    };
                    if !ok {
                        return Err(CoreError::http(
                            400,
                            "tags must be an array of strings or {tag, type} objects",
                        ));
                    }
                }
            }
            "collections" => {
                let Some(arr) = v.as_array() else {
                    return Err(CoreError::http(400, "collections must be an array of strings"));
                };
                if arr.iter().any(|c| !c.is_string()) {
                    return Err(CoreError::http(400, "collections must be an array of strings"));
                }
            }
            "creators" => {
                let Some(arr) = v.as_array() else {
                    return Err(CoreError::http(
                        400,
                        "creators must be an array of {creatorType, firstName, lastName} or {creatorType, name} objects",
                    ));
                };
                for c in arr {
                    let Some(obj) = c.as_object() else {
                        return Err(CoreError::http(
                            400,
                            "creators must be an array of {creatorType, firstName, lastName} or {creatorType, name} objects",
                        ));
                    };
                    let ct_ok = obj.get("creatorType").is_some_and(Value::is_string);
                    let parts_ok = ["firstName", "lastName", "name"]
                        .iter()
                        .all(|f| obj.get(*f).is_none_or(Value::is_string));
                    if !ct_ok || !parts_ok {
                        return Err(CoreError::http(
                            400,
                            "creators must be an array of {creatorType, firstName, lastName} or {creatorType, name} objects",
                        ));
                    }
                }
            }
            "relations" => {
                let Some(obj) = v.as_object() else {
                    return Err(CoreError::http(
                        400,
                        "relations must be an object of strings or string arrays",
                    ));
                };
                let ok = obj.values().all(|x| {
                    x.is_string() || x.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                });
                if !ok {
                    return Err(CoreError::http(
                        400,
                        "relations must be an object of strings or string arrays",
                    ));
                }
            }
            "deleted" | "inPublications" => {
                if !v.is_number() && !v.is_boolean() {
                    return Err(CoreError::http(400, format!("{k} must be a number or boolean")));
                }
            }
            _ => {
                if !(v.is_null() || v.is_string() || v.is_number() || v.is_boolean()) {
                    return Err(CoreError::http(400, format!("{k} must be a string")));
                }
            }
        }
    }
    Ok(())
}

fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

pub fn create_item(
    db: &dyn SqlBackend,
    input: &Map<String, Value>,
    library_id: Option<i64>,
    opts: CreateItemOptions,
) -> CoreResult<ItemDetail> {
    assert_item_shape(input)?;
    let item_type = input
        .get("itemType")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::http(400, "data.itemType is required"))?;
    if !has_item_type(item_type) {
        return Err(CoreError::http(400, format!("unknown itemType: {item_type}")));
    }

    let parent: Option<&str> = match input.get("parentItem") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => {
            let rows = db.query_rows(
                "SELECT parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(s.clone())],
            )?;
            let Some(p) = rows.first() else {
                return Err(CoreError::http(404, "parent item not found"));
            };
            if p.get_str("parent_key").is_some_and(|pk| !pk.is_empty()) {
                return Err(CoreError::http(400, "parent item must be a top-level item"));
            }
            if item_type != "note" && item_type != "attachment" {
                return Err(CoreError::http(
                    400,
                    "only notes and attachments can have a parent",
                ));
            }
            Some(s.as_str())
        }
        Some(_) => return Err(CoreError::http(400, "parentItem must be a string")),
    };

    let mut collections: Vec<String> = Vec::new();
    if parent.is_none() {
        if let Some(arr) = input.get("collections").and_then(Value::as_array) {
            let mut seen = HashSet::new();
            for v in arr {
                if let Some(c) = v.as_str() {
                    if seen.insert(c.to_owned()) {
                        collections.push(c.to_owned());
                    }
                }
            }
        }
    }
    for c in &collections {
        if !collection_exists(db, c)? {
            return Err(CoreError::http(404, format!("collection not found: {c}")));
        }
    }

    let lib = if let Some(p) = parent {
        library_of_item(db, p)?
            .ok_or_else(|| CoreError::http(404, "parent item not found"))?
    } else if let Some(l) = library_id {
        l
    } else if let Some(first_coll) = collections.first() {
        library_of_collection(db, first_coll)?
            .ok_or_else(|| CoreError::http(404, format!("collection not found: {first_coll}")))?
    } else {
        USER_LIBRARY
    };
    if parent.is_some() && library_id.is_some_and(|l| l != lib) {
        return Err(CoreError::http(400, "the parent item is in another library"));
    }
    for c in &collections {
        if library_of_collection(db, c)? != Some(lib) {
            return Err(CoreError::http(
                400,
                format!("collection {c} is in another library than the item"),
            ));
        }
    }
    assert_writable(db, lib)?;

    let mut tags: Vec<(String, i64)> = Vec::new();
    let mut seen_tags = HashSet::new();
    if let Some(arr) = input.get("tags").and_then(Value::as_array) {
        for t in arr {
            let (raw_tag, ty) = match t {
                Value::String(s) => (s.as_str(), 0i64),
                Value::Object(o) => (
                    o.get("tag").and_then(Value::as_str).unwrap_or(""),
                    o.get("type").and_then(Value::as_i64).unwrap_or(0),
                ),
                _ => ("", 0),
            };
            let tag = raw_tag.trim();
            if tag.is_empty() || !seen_tags.insert(tag.to_owned()) {
                continue;
            }
            tags.push((tag.to_owned(), ty));
        }
    }

    let mut key = if let Some(ref custom) = opts.key {
        if !is_valid_key(custom) {
            return Err(CoreError::http(400, "key must be 8 letters or digits"));
        }
        if item_exists(db, custom)? {
            return Err(CoreError::http(409, format!("item key already used: {custom}")));
        }
        custom.clone()
    } else {
        generate_key()
    };
    while opts.key.is_none() && item_exists(db, &key)? {
        key = generate_key();
    }

    let now = resolve_now_iso(db, opts.now_iso.as_deref());
    let mut data = Map::new();
    data.insert("key".into(), Value::String(key.clone()));
    for (k, v) in input {
        if matches!(
            k.as_str(),
            "key" | "dateAdded" | "dateModified" | "deleted" | "version" | "tags" | "collections" | "parentItem"
        ) {
            continue;
        }
        data.insert(k.clone(), v.clone());
    }
    data.insert("itemType".into(), Value::String(item_type.to_owned()));
    data.insert("dateAdded".into(), Value::String(now.clone()));
    data.insert("dateModified".into(), Value::String(now.clone()));
    if let Some(p) = parent {
        data.insert("parentItem".into(), Value::String(p.to_owned()));
    }
    let tags_json: Vec<Value> = tags
        .iter()
        .map(|(tag, ty)| {
            if *ty != 0 {
                json!({ "tag": tag, "type": ty })
            } else {
                json!({ "tag": tag })
            }
        })
        .collect();
    data.insert("tags".into(), Value::Array(tags_json));
    data.insert(
        "collections".into(),
        Value::Array(collections.iter().cloned().map(Value::String).collect()),
    );
    if !data.get("relations").is_some_and(Value::is_object) {
        data.insert("relations".into(), Value::Object(Map::new()));
    }
    if item_type == "attachment"
        && data
            .get("linkMode")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        data.insert("linkMode".into(), Value::String("linked_url".into()));
    }

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&data)?;

    in_tx(db, || {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type.to_owned()),
                parent
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication
                    .map(SqlValue::Text)
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now.clone()),
                SqlValue::Integer(lib),
            ],
        )?;
        for (tag, ty) in &tags {
            db.execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                &[
                    SqlValue::Text(key.clone()),
                    SqlValue::Text(tag.clone()),
                    SqlValue::Integer(*ty),
                ],
            )?;
        }
        for c in &collections {
            db.execute(
                "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(c.clone()), SqlValue::Text(key.clone())],
            )?;
        }
        if item_type == "attachment" {
            let link_mode = data
                .get("linkMode")
                .and_then(Value::as_str)
                .unwrap_or("linked_url");
            let ct = data.get("contentType").and_then(Value::as_str);
            let url = data.get("url").and_then(Value::as_str);
            insert_attachment_row(db, &key, link_mode, ct, None, url)?;
        }
        Ok(())
    })?;

    get_item_detail(db, &key)?.ok_or_else(|| CoreError::Sql("created item missing".into()))
}

pub fn create_item_value(
    db: &dyn SqlBackend,
    input: &Value,
    library_id: Option<i64>,
    opts: CreateItemOptions,
) -> CoreResult<ItemDetail> {
    let Some(obj) = input.as_object() else {
        return Err(CoreError::http(400, "data must be an object"));
    };
    create_item(db, obj, library_id, opts)
}

fn prepare_patch_item(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Map<String, Value>,
) -> CoreResult<(i64, Map<String, Value>)> {
    let mut patch_fields = Map::new();
    let patch_type = patch.get("itemType");
    for (k, v) in patch {
        if k != "itemType" {
            patch_fields.insert(k.clone(), v.clone());
        }
    }
    assert_item_shape(&patch_fields)?;
    if let Some(pt) = patch_type {
        if !pt.is_string() {
            return Err(CoreError::http(400, "itemType must be a string"));
        }
    }

    let rows = db.query_rows(
        "SELECT data, library_id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let lib = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;

    let raw_data = row.get_str("data").unwrap_or("{}");
    let mut data: Map<String, Value> = serde_json::from_str(raw_data)?;

    let current_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if let Some(Value::String(new_type)) = patch_type {
        if new_type != current_type {
            if !has_item_type(new_type) {
                return Err(CoreError::http(400, format!("unknown item type: {new_type}")));
            }
            let (converted, _) = convert_item_type(&data, new_type)
                .map_err(|e| CoreError::http(400, e.to_string()))?;
            data = converted;
        }
    }
    Ok((lib, data))
}

fn write_patched_item_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    lib: i64,
    mut data: Map<String, Value>,
    patch: &Map<String, Value>,
    now: &str,
) -> CoreResult<()> {
    for (k, v) in patch {
        if matches!(
            k.as_str(),
            "key" | "itemType" | "dateAdded" | "parentItem" | "version"
        ) {
            continue;
        }
        data.insert(k.clone(), v.clone());
    }
    data.insert("dateModified".into(), Value::String(now.to_owned()));

    if let Some(tags_val) = patch.get("tags") {
        db.execute(
            "DELETE FROM item_tags WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let mut seen = HashSet::new();
        let mut norm = Vec::new();
        if let Some(arr) = tags_val.as_array() {
            for t in arr {
                let (raw_tag, ty) = match t {
                    Value::String(s) => (s.as_str(), 0i64),
                    Value::Object(o) => (
                        o.get("tag").and_then(Value::as_str).unwrap_or(""),
                        o.get("type").and_then(Value::as_i64).unwrap_or(0),
                    ),
                    _ => ("", 0),
                };
                let tag = raw_tag.trim();
                if tag.is_empty() || !seen.insert(tag.to_owned()) {
                    continue;
                }
                db.execute(
                    "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                    &[
                        SqlValue::Text(key.to_owned()),
                        SqlValue::Text(tag.to_owned()),
                        SqlValue::Integer(ty),
                    ],
                )?;
                if ty != 0 {
                    norm.push(json!({ "tag": tag, "type": ty }));
                } else {
                    norm.push(json!({ "tag": tag }));
                }
            }
        }
        data.insert("tags".into(), Value::Array(norm));
    }

    if let Some(colls_val) = patch.get("collections") {
        db.execute(
            "DELETE FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let mut valid = Vec::new();
        if let Some(arr) = colls_val.as_array() {
            for v in arr {
                let Some(ck) = v.as_str() else {
                    continue;
                };
                if !collection_exists(db, ck)? {
                    continue;
                }
                if library_of_collection(db, ck)? != Some(lib) {
                    return Err(CoreError::http(
                        400,
                        format!("collection {ck} is in another library than the item"),
                    ));
                }
                db.execute(
                    "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                    &[SqlValue::Text(ck.to_owned()), SqlValue::Text(key.to_owned())],
                )?;
                valid.push(Value::String(ck.to_owned()));
            }
        }
        data.insert("collections".into(), Value::Array(valid));
    }

    if let Some(del_val) = patch.get("deleted") {
        if is_truthy(Some(del_val)) {
            data.insert("deleted".into(), Value::from(1));
        } else {
            data.remove("deleted");
        }
    }
    if let Some(pub_val) = patch.get("inPublications") {
        if is_truthy(Some(pub_val)) {
            data.insert("inPublications".into(), Value::Bool(true));
        } else {
            data.remove("inPublications");
        }
    }

    let cols = derive_columns(&data);
    let item_type = data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let deleted_flag = i64::from(is_truthy(data.get("deleted")));
    let data_json = serde_json::to_string(&data)?;

    db.execute(
        "UPDATE items SET data = ?, item_type = ?, title = ?, creators_summary = ?, year = ?, publication = ?, date_modified = ?, deleted = ? WHERE key = ?",
        &[
            SqlValue::Text(data_json),
            SqlValue::Text(item_type.clone()),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication
                .map(SqlValue::Text)
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(now.to_owned()),
            SqlValue::Integer(deleted_flag),
            SqlValue::Text(key.to_owned()),
        ],
    )?;

    if item_type == "attachment" {
        let opt_text = |k: &str| -> Option<Option<&str>> {
            patch.get(k).map(|v| v.as_str().filter(|s| !s.is_empty()))
        };
        let lm = patch
            .get("linkMode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        update_attachment_fields(db, key, lm, opt_text("contentType"), opt_text("url"))?;
    }
    Ok(())
}

/// Apply a patch to one item inside the caller's open transaction.
/// Validates the patch and library permissions without opening a nested transaction or reloading detail.
pub fn patch_item_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Map<String, Value>,
    now_iso: Option<&str>,
) -> CoreResult<()> {
    let (lib, data) = prepare_patch_item(db, key, patch)?;
    let now = resolve_now_iso(db, now_iso);
    write_patched_item_in_tx(db, key, lib, data, patch, &now)
}

pub fn patch_item_at(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Map<String, Value>,
    now_iso: Option<&str>,
) -> CoreResult<ItemDetail> {
    let (lib, data) = prepare_patch_item(db, key, patch)?;
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || write_patched_item_in_tx(db, key, lib, data, patch, &now))?;

    get_item_detail(db, key)?.ok_or_else(|| CoreError::Sql("patched item missing".into()))
}

pub fn patch_item(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Map<String, Value>,
) -> CoreResult<ItemDetail> {
    patch_item_at(db, key, patch, None)
}

pub fn patch_item_value(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Value,
) -> CoreResult<ItemDetail> {
    let Some(obj) = patch.as_object() else {
        return Err(CoreError::http(400, "data must be an object"));
    };
    patch_item(db, key, obj)
}

// ---------------------------------------------------------------- existing-item lookup

/// A child PDF attachment of a looked-up item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupPdfAttachment {
    pub key: String,
    pub title: String,
    pub content_type: String,
    pub has_file: bool,
}

/// A library item that matched a `GET /api/items/lookup` query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupExistingItem {
    pub key: String,
    pub title: String,
    pub item_type: String,
    pub collections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_attachment: Option<LookupPdfAttachment>,
}

/// Identifiers to search for. Checked in priority order: DOI, PMID, arXiv ID, URL.
#[derive(Debug, Clone, Default)]
pub struct LookupItemQuery<'a> {
    pub url: Option<&'a str>,
    pub doi: Option<&'a str>,
    pub pmid: Option<&'a str>,
    pub arxiv: Option<&'a str>,
    pub library_id: Option<i64>,
}

const DOI_PREFIXES: &[&str] = &[
    "https://doi.org/",
    "http://doi.org/",
    "https://dx.doi.org/",
    "http://dx.doi.org/",
    "doi.org/",
    "dx.doi.org/",
    "doi:",
];

const TRACKING_PARAMS: &[&str] = &[
    "fbclid",
    "gclid",
    "mc_cid",
    "mc_eid",
    "ref",
    "at_medium",
    "at_campaign",
];

fn strip_any_prefix<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p) {
            return rest;
        }
    }
    s
}

/// `%needle%` for `LIKE ? ESCAPE '\'`, escaping the LIKE wildcards in `needle`.
fn like_contains(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for c in needle.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn normalize_lookup_doi(raw: &str) -> Option<String> {
    let lower = raw.trim().to_lowercase();
    let mut s = lower.as_str();
    loop {
        let next = strip_any_prefix(s, DOI_PREFIXES).trim_start();
        if next.len() == s.len() {
            break;
        }
        s = next;
    }
    let s = s.trim();
    (s.starts_with("10.") && s.len() > 3).then(|| s.to_owned())
}

fn normalize_lookup_pmid(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let s = match lower.strip_prefix("pmid") {
        Some(rest) => rest.trim_start_matches([':', ' ', '\t']),
        None => lower.as_str(),
    }
    .trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = s.trim_start_matches('0');
    (!digits.is_empty()).then(|| digits.to_owned())
}

fn is_arxiv_id(s: &str) -> bool {
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if let Some((year_month, number)) = s.split_once('.')
        && year_month.len() == 4
        && digits(year_month)
        && (4..=5).contains(&number.len())
        && digits(number)
    {
        return true;
    }
    if let Some((category, number)) = s.rsplit_once('/') {
        return !category.is_empty()
            && number.len() == 7
            && digits(number)
            && category
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-' || b == b'.');
    }
    false
}

fn normalize_lookup_arxiv(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let s = strip_any_prefix(&lower, &["https://", "http://"]);
    let s = strip_any_prefix(s, &["www."]);
    let s = strip_any_prefix(
        s,
        &[
            "arxiv.org/abs/",
            "arxiv.org/pdf/",
            "arxiv:",
            "10.48550/arxiv.",
            "doi.org/10.48550/arxiv.",
            "doi:10.48550/arxiv.",
        ],
    );
    let s = s.trim_start();
    let end = s
        .find(|c: char| c.is_whitespace() || c == '?' || c == '#')
        .unwrap_or(s.len());
    let s = &s[..end];
    let s = s.strip_suffix(".pdf").unwrap_or(s);
    let s = match s.rfind('v') {
        Some(i) if i > 0 && s[i + 1..].bytes().all(|b| b.is_ascii_digit()) && i + 1 < s.len() => {
            &s[..i]
        }
        _ => s,
    };
    is_arxiv_id(s).then(|| s.to_owned())
}

/// Scheme-agnostic comparison key: lowercase host without `www.`, no fragment, no tracking
/// query parameters, sorted remaining parameters, no trailing slash.
pub(crate) fn normalize_lookup_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.split_once("://") {
        Some((scheme, rest)) if !scheme.contains(['/', '?', '#']) => {
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return None;
            }
            rest
        }
        _ => trimmed,
    };
    let without_fragment = without_scheme.split('#').next().unwrap_or("");
    let (location, query) = match without_fragment.split_once('?') {
        Some((l, q)) => (l, q),
        None => (without_fragment, ""),
    };
    let (authority, path) = match location.find('/') {
        Some(i) => (&location[..i], &location[i..]),
        None => (location, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
    let host = host.strip_suffix(":80").or_else(|| host.strip_suffix(":443")).unwrap_or(&host);
    let host = host.strip_prefix("www.").unwrap_or(host);
    let host_ok = host.chars().all(|c| {
        !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']')
    });
    if host.is_empty() || !host_ok {
        return None;
    }
    let path = path.trim_end_matches('/');
    let mut params: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let name = p.split('=').next().unwrap_or("").to_ascii_lowercase();
            !(name.starts_with("utm_") || TRACKING_PARAMS.contains(&name.as_str()))
        })
        .collect();
    params.sort_unstable();
    let mut out = format!("{host}{path}");
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    Some(out)
}

pub(crate) fn item_text<'a>(data: &'a Map<String, Value>, field: &str) -> &'a str {
    data.get(field).and_then(Value::as_str).unwrap_or("")
}

/// Values of `Label: value` lines in an item's Extra field (label matched case-insensitively).
fn extra_values<'a>(data: &'a Map<String, Value>, label: &str) -> Vec<&'a str> {
    item_text(data, "extra")
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let head = line.get(..label.len())?;
            if !head.eq_ignore_ascii_case(label) {
                return None;
            }
            Some(line[label.len()..].strip_prefix(':')?.trim())
        })
        .collect()
}

pub(crate) fn item_dois(data: &Map<String, Value>) -> Vec<String> {
    std::iter::once(item_text(data, "DOI"))
        .chain(extra_values(data, "DOI"))
        .filter_map(normalize_lookup_doi)
        .collect()
}

pub(crate) fn item_pmids(data: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = extra_values(data, "PMID")
        .into_iter()
        .filter_map(normalize_lookup_pmid)
        .collect();
    let url = item_text(data, "url").to_ascii_lowercase();
    for marker in ["pubmed.ncbi.nlm.nih.gov/", "ncbi.nlm.nih.gov/pubmed/"] {
        if let Some(i) = url.find(marker) {
            let digits: String = url[i + marker.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            out.extend(normalize_lookup_pmid(&digits));
        }
    }
    out
}

pub(crate) fn item_arxiv_ids(data: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = extra_values(data, "arXiv")
        .into_iter()
        .filter_map(normalize_lookup_arxiv)
        .collect();
    out.extend(normalize_lookup_arxiv(item_text(data, "archiveID")));
    let doi = item_text(data, "DOI");
    if doi.to_ascii_lowercase().contains("10.48550/arxiv.") {
        out.extend(normalize_lookup_arxiv(doi));
    }
    let url = item_text(data, "url").to_ascii_lowercase();
    for marker in ["arxiv.org/abs/", "arxiv.org/pdf/"] {
        if let Some(i) = url.find(marker) {
            out.extend(normalize_lookup_arxiv(&url[i..]));
        }
    }
    out
}

fn lookup_pdf_attachment(
    db: &dyn SqlBackend,
    parent_key: &str,
) -> CoreResult<Option<LookupPdfAttachment>> {
    let rows = db.query_rows(
        "SELECT i.key, i.title, a.content_type, a.path
         FROM items i LEFT JOIN attachments a ON a.item_key = i.key
         WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0
         ORDER BY i.date_added, i.key",
        &[SqlValue::Text(parent_key.to_owned())],
    )?;
    let mut best: Option<LookupPdfAttachment> = None;
    for r in rows {
        let content_type = r.get_str("content_type").unwrap_or("");
        let path = r.get_str("path");
        let title = r.get_str("title").unwrap_or("");
        let ends_pdf = |s: &str| s.trim().to_ascii_lowercase().ends_with(".pdf");
        let is_pdf = content_type.eq_ignore_ascii_case("application/pdf")
            || path.is_some_and(ends_pdf)
            || ends_pdf(title);
        if !is_pdf {
            continue;
        }
        let has_file = path.is_some_and(|p| !p.trim().is_empty());
        if best.as_ref().is_some_and(|b| b.has_file || !has_file) {
            continue;
        }
        best = Some(LookupPdfAttachment {
            key: r.get_str("key").unwrap_or("").to_owned(),
            title: title.to_owned(),
            content_type: if content_type.is_empty() {
                "application/pdf".to_owned()
            } else {
                content_type.to_owned()
            },
            has_file,
        });
    }
    Ok(best)
}

/// First row (rows arrive oldest first) whose `data` passes `is_match`, with its collections and
/// best PDF attachment.
fn first_lookup_match(
    db: &dyn SqlBackend,
    rows: Vec<SqlRow>,
    is_match: &dyn Fn(&Map<String, Value>) -> bool,
) -> CoreResult<Option<LookupExistingItem>> {
    for row in rows {
        let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Map<String, Value>>(raw) else {
            continue;
        };
        if !is_match(&data) {
            continue;
        }
        let collections = db
            .query_rows(
                "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
                &[SqlValue::Text(key.to_owned())],
            )?
            .into_iter()
            .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
            .collect();
        return Ok(Some(LookupExistingItem {
            key: key.to_owned(),
            title: row.get_str("title").unwrap_or("").to_owned(),
            item_type: row.get_str("item_type").unwrap_or("").to_owned(),
            collections,
            pdf_attachment: lookup_pdf_attachment(db, key)?,
        }));
    }
    Ok(None)
}

/// Scan fallback: top-level items whose JSON text contains any of the `LIKE` needles. Only used
/// when the `item_ident` index cannot be brought up to date (read-only database).
fn find_lookup_match(
    db: &dyn SqlBackend,
    library_id: i64,
    needles: &[String],
    is_match: &dyn Fn(&Map<String, Value>) -> bool,
) -> CoreResult<Option<LookupExistingItem>> {
    if needles.is_empty() {
        return Ok(None);
    }
    let likes = vec!["data LIKE ? ESCAPE '\\'"; needles.len()].join(" OR ");
    let sql = format!(
        "SELECT key, item_type, title, data FROM items
         WHERE deleted = 0 AND parent_key IS NULL AND library_id = ? AND ({likes})
         ORDER BY date_added, key"
    );
    let mut params = Vec::with_capacity(needles.len() + 1);
    params.push(SqlValue::Integer(library_id));
    params.extend(needles.iter().map(|n| SqlValue::Text(n.clone())));
    first_lookup_match(db, db.query_rows(&sql, &params)?, is_match)
}

/// Indexed lookup: top-level items carrying `(kind, value)` in `item_ident`, oldest first.
fn find_indexed_match(
    db: &dyn SqlBackend,
    library_id: i64,
    kind: &str,
    value: &str,
    is_match: &dyn Fn(&Map<String, Value>) -> bool,
) -> CoreResult<Option<LookupExistingItem>> {
    let rows = db.query_rows(
        "SELECT i.key AS key, i.item_type AS item_type, i.title AS title, i.data AS data
         FROM item_ident n JOIN items i ON i.key = n.item_key
         WHERE n.library_id = ? AND n.kind = ? AND n.value = ?
           AND i.library_id = ? AND i.parent_key IS NULL AND i.deleted = 0
         ORDER BY i.date_added, i.key",
        &[
            SqlValue::Integer(library_id),
            SqlValue::Text(kind.to_owned()),
            SqlValue::Text(value.to_owned()),
            SqlValue::Integer(library_id),
        ],
    )?;
    first_lookup_match(db, rows, is_match)
}

/// Find the library item (non-trashed, top-level) matching a DOI, PMID, arXiv ID, or URL, in that
/// priority order. The `item_ident` index narrows candidates by primary key; exact normalized
/// equality on the item's JSON decides in Rust.
pub fn lookup_existing_item(
    db: &dyn SqlBackend,
    query: &LookupItemQuery<'_>,
) -> CoreResult<Option<LookupExistingItem>> {
    let lib = query.library_id.unwrap_or(USER_LIBRARY);
    // A read-only or locked database cannot refresh a stale index: scan instead.
    let indexed = sync_item_ident(db).is_ok();
    let find = |kind: &str,
                value: &str,
                needles: &[String],
                is_match: &dyn Fn(&Map<String, Value>) -> bool| {
        if indexed {
            find_indexed_match(db, lib, kind, value, is_match)
        } else {
            find_lookup_match(db, lib, needles, is_match)
        }
    };

    if let Some(doi) = query.doi.and_then(normalize_lookup_doi)
        && let Some(found) = find(KIND_DOI, &doi, &[like_contains(&doi)], &|d| {
            item_dois(d).contains(&doi)
        })?
    {
        return Ok(Some(found));
    }

    if let Some(pmid) = query.pmid.and_then(normalize_lookup_pmid) {
        let needles = [
            like_contains(&format!("pmid: {pmid}")),
            like_contains(&format!("pmid:{pmid}")),
            like_contains(&format!("pubmed.ncbi.nlm.nih.gov/{pmid}")),
            like_contains(&format!("ncbi.nlm.nih.gov/pubmed/{pmid}")),
        ];
        if let Some(found) = find(KIND_PMID, &pmid, &needles, &|d| item_pmids(d).contains(&pmid))? {
            return Ok(Some(found));
        }
    }

    if let Some(arxiv) = query.arxiv.and_then(normalize_lookup_arxiv)
        && let Some(found) = find(KIND_ARXIV, &arxiv, &[like_contains(&arxiv)], &|d| {
            item_arxiv_ids(d).contains(&arxiv)
        })?
    {
        return Ok(Some(found));
    }

    if let Some(url) = query.url.and_then(normalize_lookup_url) {
        let location = url.split('?').next().unwrap_or(&url);
        if let Some(found) = find(KIND_URL, &url, &[like_contains(location)], &|d| {
            normalize_lookup_url(item_text(d, "url")).as_deref() == Some(url.as_str())
        })? {
            return Ok(Some(found));
        }
    }

    Ok(None)
}

/// Keys of non-trashed top-level items of `library_id` indexed under any `(kind, value)` pair
/// (`KIND_*` from [`crate::db::item_ident`], values already normalized by the caller), oldest
/// database row first. An empty `ids` returns no keys. The result is a candidate set: callers
/// confirm each hit with their own identifier comparison.
pub fn find_existing_by_identifiers(
    db: &dyn SqlBackend,
    library_id: i64,
    ids: &[(&str, &str)],
) -> CoreResult<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sync_item_ident(db)?;
    candidate_item_keys(db, library_id, ids)
}

/// Lightweight summary of one item whose `deleted` flag was updated by [`set_items_deleted`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedItemChange {
    pub key: String,
    pub item_type: String,
    pub parent_key: Option<String>,
    pub was_deleted: bool,
    pub collections: Vec<String>,
    pub had_tags: bool,
}

/// Set or clear the `deleted` flag on `keys` in a single transaction, returning lightweight
/// metadata for each updated item so callers can patch UI state without reloading the library.
/// Missing or read-only-library keys are skipped.
pub fn set_items_deleted(
    db: &dyn SqlBackend,
    keys: &[String],
    deleted: bool,
) -> CoreResult<Vec<DeletedItemChange>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let now = resolve_now_iso(db, None);
    let deleted_flag = i64::from(deleted);
    let mut changes = Vec::with_capacity(keys.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(keys.len());
    let mut writable_libs: HashMap<i64, bool> = HashMap::new();

    in_tx(db, || {
        for key in keys {
            if !seen.insert(key.as_str()) {
                continue;
            }
            let rows = db.query_rows(
                "SELECT data, library_id, parent_key, item_type, deleted FROM items WHERE key = ?",
                &[SqlValue::Text(key.clone())],
            )?;
            let Some(row) = rows.first() else {
                continue;
            };
            let lib = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
            let is_writable = match writable_libs.get(&lib).copied() {
                Some(ok) => ok,
                None => {
                    let ok = assert_writable(db, lib).is_ok();
                    writable_libs.insert(lib, ok);
                    ok
                }
            };
            if !is_writable {
                continue;
            }

            let was_deleted = row.get_i64("deleted").unwrap_or(0) != 0;
            let parent_key = row
                .get_str("parent_key")
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let item_type = row.get_str("item_type").unwrap_or("").to_owned();
            let raw_data = row.get_str("data").unwrap_or("{}");
            let mut data: Map<String, Value> = serde_json::from_str(raw_data)?;
            if deleted {
                data.insert("deleted".into(), Value::from(1));
            } else {
                data.remove("deleted");
            }
            data.insert("dateModified".into(), Value::String(now.clone()));
            let data_json = serde_json::to_string(&data)?;

            db.execute(
                "UPDATE items SET data = ?, date_modified = ?, deleted = ? WHERE key = ?",
                &[
                    SqlValue::Text(data_json),
                    SqlValue::Text(now.clone()),
                    SqlValue::Integer(deleted_flag),
                    SqlValue::Text(key.clone()),
                ],
            )?;

            let collections = if parent_key.is_none() {
                db.query_rows(
                    "SELECT collection_key FROM collection_items WHERE item_key = ?",
                    &[SqlValue::Text(key.clone())],
                )?
                .into_iter()
                .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
                .collect()
            } else {
                Vec::new()
            };

            let had_tags = !db
                .query_rows(
                    "SELECT 1 FROM item_tags WHERE item_key = ? LIMIT 1",
                    &[SqlValue::Text(key.clone())],
                )?
                .is_empty();

            changes.push(DeletedItemChange {
                key: key.clone(),
                item_type,
                parent_key,
                was_deleted,
                collections,
                had_tags,
            });
        }
        Ok(())
    })?;

    Ok(changes)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::collections::{
        CreateCollectionOptions, add_items_to_collection, create_collection,
    };
    use crate::db::libraries::{GroupInfo, upsert_group_library};
    use crate::db::rusqlite_backend::RusqliteBackend;
    use crate::db::tags::{add_tags, list_tags, remove_tags};

    fn open_mem() -> RusqliteBackend {
        RusqliteBackend::open_library(":memory:").unwrap()
    }

    /// [`creator_name_match`] in its plain form, which reads every name of every item.
    fn plain_creator_name_match(term: &str, params: &mut Vec<SqlValue>) -> String {
        let mut spellings = Vec::new();
        creator_name_match(term, false, &mut spellings);
        spellings.drain(..usize::from(creators_text_helps(term)));
        let likes = vec![format!("{SEARCHED_NAME} LIKE ? {LIKE_ESCAPE}"); spellings.len()].join(" OR ");
        params.extend(spellings);
        format!("EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(i.data) THEN i.data ELSE '{{}}' END, '$.creators') j WHERE {likes})")
    }

    #[test]
    fn the_short_way_to_a_creator_finds_what_reading_every_name_finds() {
        let db = open_mem();
        let creators = [
            r#"[{"creatorType":"author","firstName":"Dorothea","lastName":"Lange"}]"#,
            r#"[{"creatorType":"editor","firstName":"Jan","lastName":"Özel"},{"creatorType":"author","name":"The World Bank"}]"#,
            // Written with escapes, as other programs do it: "José Theroux" and "Theo".
            r#"[{"creatorType":"author","firstName":"Jos\u00e9","lastName":"Theroux"}]"#,
            r#"[{"creatorType":"author","firstName":"\u0054heo","lastName":"O\"Neil\\Smith"}]"#,
            r#"[{"creatorType":"author","firstName":null,"lastName":"Firstman 3rd"},{"name":42}]"#,
            r#"[{"creatorType":"author","firstName":"Mary Ann","lastName":"100%_sure"}]"#,
            "[]",
            "null",
        ];
        for (at, creators) in creators.iter().enumerate() {
            let data = format!(r#"{{"itemType":"book","title":"The author","abstractNote":"the lange neil","creators":{creators}}}"#);
            insert_raw(&db, &format!("CREATOR{at}"), &data);
        }
        insert_raw(&db, "NOFIELD0", r#"{"itemType":"book","title":"the"}"#);
        insert_raw(&db, "BROKEN00", "the {");

        let terms = [
            "the", "THE", "th", "t", "theo", "lange", "LANG", "ange", "jan", "özel", "jan özel", "world", "josé", "jos",
            "neil", "o\"n", "l\\s", "author", "editor", "name", "first", "firstman", "creator", "null", "42", "3rd", "%", "_",
            "100%", "mary ann", "u00e9", "zzz", "é",
        ];
        // The items with the term in a creator's name, and those without.
        let found = |term: &str, plain: bool| {
            let mut params = Vec::new();
            let sql = if plain { plain_creator_name_match(term, &mut params) } else { creator_name_match(term, true, &mut params) };
            ["", "NOT "].map(|not| {
                let rows = db.query_rows(&format!("SELECT i.key AS key FROM items i WHERE {not}{sql} ORDER BY i.key"), &params);
                rows.unwrap().iter().map(|row| row.get_str("key").unwrap().to_owned()).collect::<Vec<_>>()
            })
        };
        for term in terms {
            assert_eq!(found(term, false), found(term, true), "{term}");
        }
        assert_eq!(found("the", false)[0], ["CREATOR0", "CREATOR1", "CREATOR2", "CREATOR3"]);
        assert_eq!(found("editor", false)[0], Vec::<String>::new());
        assert_eq!(found("editor", false)[1].len(), creators.len() + 2);
    }

    fn insert_raw(db: &dyn SqlBackend, key: &str, data: &str) {
        let sql = "INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES(?, 'book', 'x', ?, '', '')";
        db.execute(sql, &[SqlValue::Text(key.to_owned()), SqlValue::Text(data.to_owned())]).unwrap();
    }

    fn http_status<T>(res: CoreResult<T>) -> Option<u16> {
        match res {
            Err(CoreError::Http { status, .. }) => Some(status),
            _ => None,
        }
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn create_with_key(db: &dyn SqlBackend, v: Value, key: &str) -> ItemDetail {
        create_item(
            db,
            &obj(v),
            None,
            CreateItemOptions {
                key: Some(key.into()),
                now_iso: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_paper_says_which_of_its_files_are_agent_files() {
        let db = open_mem();
        create_with_key(&db, json!({"itemType": "journalArticle", "title": "A paper"}), "PAPERAA2");
        let file = |name: &str| json!({"itemType": "attachment", "title": "Notes", "filename": name, "parentItem": "PAPERAA2"});
        create_with_key(&db, file("AGENTS.md"), "FILEAAA2");
        create_with_key(&db, file("paper.pdf"), "FILEAAA3");
        create_with_key(&db, json!({"itemType": "note", "note": "AGENTS.md", "parentItem": "PAPERAA2"}), "NOTEAAA2");
        let mut children = get_item_detail(&db, "PAPERAA2").unwrap().unwrap().children;
        children.sort_by(|a, b| a.key.cmp(&b.key));
        let agent_files: Vec<_> = children.iter().map(|c| (c.key.as_str(), c.agent_file)).collect();
        assert_eq!(agent_files, [("FILEAAA2", true), ("FILEAAA3", false), ("NOTEAAA2", false)]);
    }

    /// The quick search tables have only whole items, so a search in the Trash must not use them.
    #[test]
    fn a_search_in_the_trash_finds_attachments_and_notes_of_items() {
        let db = open_mem();
        assert!(has_quick_index(&db).unwrap() && has_quick_all(&db).unwrap());
        create_with_key(&db, json!({"itemType": "journalArticle", "title": "An article"}), "ARTICLE1");
        create_with_key(&db, json!({"itemType": "attachment", "title": "Published version", "parentItem": "ARTICLE1"}), "ATTACHM1");
        create_with_key(&db, json!({"itemType": "journalArticle", "title": "Published elsewhere"}), "ARTICLE2");
        db.execute("UPDATE items SET deleted = 1 WHERE key IN ('ATTACHM1', 'ARTICLE2')", &[]).unwrap();
        let find = |q: &str, qmode: &str| {
            let opts = ListOptions {
                trash: true,
                q: Some(q.into()),
                qmode: Some(qmode.into()),
                ..Default::default()
            };
            let mut keys: Vec<String> = list_items(&db, &opts).unwrap().items.into_iter().map(|i| i.key).collect();
            keys.sort_unstable();
            keys
        };
        for qmode in ["titleCreatorYear", "fields", "everything"] {
            assert_eq!(find("Published", qmode), ["ARTICLE2", "ATTACHM1"], "{qmode}");
            assert_eq!(find("Published version", qmode), ["ATTACHM1"], "{qmode}");
            assert!(find("nothing like this", qmode).is_empty(), "{qmode}");
        }
    }

    fn build_fixture() -> RusqliteBackend {
        let db = open_mem();
        create_collection(&db, "Radiology", None, None, CreateCollectionOptions { key: Some("COLLAAA1".into()) }).unwrap();
        create_collection(&db, "Sub", Some("COLLAAA1"), None, CreateCollectionOptions { key: Some("COLLAAA2".into()) }).unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" }
                ],
                "date": "2020-05-01",
                "abstractNote": "We study neural networks applied to chest imaging.",
                "publicationTitle": "Journal of Medical AI",
                "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
                "collections": ["COLLAAA1"]
            })),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                now_iso: Some("2024-03-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_with_key(
            &db,
            json!({
                "itemType": "note",
                "note": "<p>Great <b>transformer</b> paper &amp; notes</p>",
                "parentItem": "AAAAAAA1"
            }),
            "NOTE0001",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "attachment",
                "title": "att ATT00001",
                "contentType": "text/html",
                "linkMode": "imported_file",
                "parentItem": "AAAAAAA1"
            }),
            "ATT00001",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "attachment",
                "title": "att ATT00002",
                "contentType": "application/pdf",
                "linkMode": "imported_file",
                "parentItem": "AAAAAAA1"
            }),
            "ATT00002",
        );

        create_item(
            &db,
            &obj(json!({
                "itemType": "book",
                "title": "Surgical anatomy",
                "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
                "date": "2018",
                "tags": [{ "tag": "imaging" }]
            })),
            None,
            CreateItemOptions {
                key: Some("BBBBBBB2".into()),
                now_iso: Some("2024-02-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Trashed article about zebras"
            })),
            None,
            CreateItemOptions {
                key: Some("CCCCCCC3".into()),
                now_iso: Some("2024-01-15T00:00:00Z".into()),
            },
        )
        .unwrap();
        patch_item(&db, "CCCCCCC3", &obj(json!({ "deleted": 1 }))).unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Zebra genetics",
                "creators": [
                    { "creatorType": "author", "lastName": "Lee" },
                    { "creatorType": "author", "lastName": "Kim" },
                    { "creatorType": "author", "lastName": "Park" }
                ],
                "date": "March 2022"
            })),
            None,
            CreateItemOptions {
                key: Some("DDDDDDD4".into()),
                now_iso: Some("2024-04-01T00:00:00Z".into()),
            },
        )
        .unwrap();
        create_with_key(
            &db,
            json!({
                "itemType": "attachment",
                "title": "att ATT00003",
                "contentType": "application/epub+zip",
                "linkMode": "imported_file",
                "parentItem": "DDDDDDD4"
            }),
            "ATT00003",
        );
        db
    }

    #[test]
    fn patch_string_tags_and_attachment_fields_mirror_db_data_safety() {
        let db = open_mem();
        let art = create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "T",
                "tags": [{ "tag": "x" }, { "tag": "y" }]
            })),
            None,
            Default::default(),
        )
        .unwrap();
        let key = art.data["key"].as_str().unwrap().to_owned();

        let out = patch_item(&db, &key, &obj(json!({ "tags": ["z", " w ", "z"] }))).unwrap();
        let db_tags: Vec<String> = db
            .query_rows(
                "SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag",
                &[SqlValue::Text(key.clone())],
            )
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("tag").unwrap().to_owned())
            .collect();
        assert_eq!(db_tags, vec!["w", "z"]);
        assert_eq!(out.data["tags"], json!([{ "tag": "z" }, { "tag": "w" }]));

        patch_item(
            &db,
            &key,
            &obj(json!({ "tags": [{ "tag": "a", "type": 1 }, { "tag": "b" }, "c"] })),
        )
        .unwrap();
        let typed_rows = db
            .query_rows(
                "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag",
                &[SqlValue::Text(key.clone())],
            )
            .unwrap();
        assert_eq!(typed_rows.len(), 3);
        assert_eq!(typed_rows[0].get_str("tag"), Some("a"));
        assert_eq!(typed_rows[0].get_i64("type"), Some(1));
        assert_eq!(typed_rows[1].get_str("tag"), Some("b"));
        assert_eq!(typed_rows[1].get_i64("type"), Some(0));

        patch_item(&db, &key, &obj(json!({ "tags": [] }))).unwrap();
        assert!(db
            .query_rows(
                "SELECT tag FROM item_tags WHERE item_key = ?",
                &[SqlValue::Text(key.clone())]
            )
            .unwrap()
            .is_empty());

        // Attachment field mirroring
        let att = create_item(
            &db,
            &obj(json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "title": "p.pdf",
                "contentType": "application/pdf"
            })),
            None,
            Default::default(),
        )
        .unwrap();
        let att_key = att.data["key"].as_str().unwrap().to_owned();
        db.execute(
            "UPDATE attachments SET path = '/some/where.pdf' WHERE item_key = ?",
            &[SqlValue::Text(att_key.clone())],
        )
        .unwrap();
        patch_item(
            &db,
            &att_key,
            &obj(json!({
                "url": "https://example.org/x",
                "contentType": "text/html",
                "linkMode": "imported_url"
            })),
        )
        .unwrap();
        let r = db
            .query_rows(
                "SELECT link_mode, content_type, url, path FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(att_key.clone())],
            )
            .unwrap();
        assert_eq!(r[0].get_str("link_mode"), Some("imported_url"));
        assert_eq!(r[0].get_str("content_type"), Some("text/html"));
        assert_eq!(r[0].get_str("url"), Some("https://example.org/x"));
        assert_eq!(r[0].get_str("path"), Some("/some/where.pdf"));

        patch_item(&db, &att_key, &obj(json!({ "url": "" }))).unwrap();
        let r2 = db
            .query_rows(
                "SELECT url FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(att_key)],
            )
            .unwrap();
        assert_eq!(r2[0].get_str("url"), None);
    }

    #[test]
    fn item_index_matches_list_items_across_sorts_and_filters() {
        let db = build_fixture();
        let queries: Vec<ListOptions> = vec![
            ListOptions::default(),
            ListOptions { sort: Some("title".into()), dir: Some("asc".into()), ..Default::default() },
            ListOptions { sort: Some("title".into()), dir: Some("desc".into()), ..Default::default() },
            ListOptions { sort: Some("creator".into()), dir: Some("asc".into()), then: Some("year:desc".into()), ..Default::default() },
            ListOptions { sort: Some("year".into()), dir: Some("desc".into()), ..Default::default() },
            ListOptions { sort: Some("dateAdded".into()), dir: Some("asc".into()), ..Default::default() },
            ListOptions { collection: Some("COLLAAA1".into()), ..Default::default() },
            ListOptions { q: Some("a".into()), ..Default::default() },
            ListOptions { unfiled: true, ..Default::default() },
            ListOptions { trash: true, ..Default::default() },
        ];
        for mut q in queries {
            q.limit = Some(1000);
            let list = list_items(&db, &q).unwrap();
            assert_eq!(list.items.len() as i64, list.total);
            for (idx, it) in list.items.iter().enumerate() {
                assert_eq!(item_index(&db, &it.key, &q).unwrap(), idx as i64);
            }
        }
        let outside_opts = ListOptions {
            collection: Some("COLLAAA1".into()),
            ..Default::default()
        };
        assert_eq!(item_index(&db, "BBBBBBB2", &outside_opts).unwrap(), -1);
        assert_eq!(item_index(&db, "ZZZZZZZZ", &ListOptions::default()).unwrap(), -1);
        assert_eq!(
            http_status(item_index(
                &db,
                "AAAAAAA1",
                &ListOptions { sort: Some("nope".into()), ..Default::default() }
            )),
            Some(400)
        );
    }

    #[test]
    fn publications_filter_and_patch() {
        let db = build_fixture();
        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Pub Beta",
                "creators": [{ "creatorType": "author", "lastName": "Zed" }],
                "date": "2020",
                "inPublications": true
            })),
            None,
            CreateItemOptions { key: Some("PPPPPPP1".into()), now_iso: Some("2024-06-01T00:00:00Z".into()) },
        ).unwrap();
        create_item(
            &db,
            &obj(json!({
                "itemType": "book",
                "title": "Pub Alpha",
                "creators": [{ "creatorType": "author", "lastName": "Abel" }],
                "date": "2018",
                "inPublications": true
            })),
            None,
            CreateItemOptions { key: Some("PPPPPPP2".into()), now_iso: Some("2024-06-02T00:00:00Z".into()) },
        ).unwrap();
        create_item(
            &db,
            &obj(json!({
                "itemType": "note",
                "note": "<p>standalone</p>",
                "inPublications": true
            })),
            None,
            CreateItemOptions { key: Some("PPPPPPP6".into()), now_iso: Some("2024-06-05T00:00:00Z".into()) },
        ).unwrap();

        let pubs = list_items(
            &db,
            &ListOptions {
                publications: true,
                sort: Some("title".into()),
                dir: Some("asc".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let pub_keys: Vec<&str> = pubs.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(pub_keys, vec!["PPPPPPP2", "PPPPPPP1"]);
        assert_eq!(pubs.total, 2);

        let grp = list_item_groups(
            &db,
            "year",
            Some("desc"),
            &ListOptions { publications: true, ..Default::default() },
        )
        .unwrap();
        assert_eq!(
            grp.groups,
            vec![
                ItemGroup { value: Some("2020".into()), count: 1 },
                ItemGroup { value: Some("2018".into()), count: 1 },
            ]
        );

        patch_item(&db, "BBBBBBB2", &obj(json!({ "inPublications": true }))).unwrap();
        assert!(list_items(&db, &ListOptions { publications: true, ..Default::default() })
            .unwrap()
            .items
            .iter()
            .any(|i| i.key == "BBBBBBB2"));
        patch_item(&db, "BBBBBBB2", &obj(json!({ "inPublications": false }))).unwrap();
        let detail = get_item_detail(&db, "BBBBBBB2").unwrap().unwrap();
        assert!(!detail.data.contains_key("inPublications"));
    }

    #[test]
    fn papers_with_a_tag_come_first_or_last() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let odd = "a:b,'c\"; ü";
        for (title, tags) in [("B", vec![odd]), ("D", vec![]), ("A", vec!["other"]), ("C", vec![odd, "other"])] {
            let tags: Vec<_> = tags.iter().map(|tag| json!({ "tag": tag })).collect();
            let data = json!({ "itemType": "book", "title": title, "tags": tags });
            create_item(&db, data.as_object().unwrap(), None, CreateItemOptions::default()).unwrap();
        }
        let sorted = |sort: &str, dir: &str, then: &str| {
            let (sort, dir, then) = (Some(sort.to_owned()), Some(dir.to_owned()), Some(then.to_owned()));
            let options = ListOptions { sort, dir, then, ..Default::default() };
            list_items(&db, &options).map(|found| found.items.into_iter().map(|item| item.title).collect::<String>())
        };
        let key = format!("tag.{}", odd.bytes().map(|byte| format!("{byte:02x}")).collect::<String>());
        assert_eq!(sorted(&key, "desc", "title:asc").unwrap(), "BCAD");
        assert_eq!(sorted(&key, "asc", "title:desc").unwrap(), "DACB");
        assert_eq!(sorted("itemType", "asc", &format!("{key}:desc,title:desc")).unwrap(), "CBDA");
        for wrong in ["tag.", "tag.6", "tag.zz", "tag.61' OR 1"] {
            assert!(sorted(wrong, "asc", "").is_err(), "{wrong}");
        }
    }

    #[test]
    fn numbers_in_fields_sort_as_numbers() {
        let db = build_fixture();
        let volumes = [Some("394"), Some("8"), None, Some("12B"), Some("12A")];
        for (at, volume) in volumes.into_iter().enumerate() {
            let data = json!({ "itemType": "journalArticle", "title": format!("v{at}"), "volume": volume.unwrap_or("") });
            create_item(&db, &obj(data), None, CreateItemOptions::default()).unwrap();
        }
        let sorted = |dir: &str| {
            let options =
                ListOptions { sort: Some("volume".into()), dir: Some(dir.into()), fields: vec!["volume".into()], ..Default::default() };
            let items = list_items(&db, &options).unwrap().items;
            let volume = |item: &ItemSummary| item.fields.as_ref()?["volume"].as_str().map(str::to_owned);
            items.iter().filter(|item| item.title.starts_with('v')).filter_map(volume).filter(|v| !v.is_empty()).collect::<Vec<_>>()
        };
        assert_eq!(sorted("asc"), ["8", "12A", "12B", "394"]);
        assert_eq!(sorted("desc"), ["394", "12B", "12A", "8"]);
    }

    #[test]
    fn groups_and_card_view_creators_tags_fields() {
        let db = build_fixture();
        let res = list_items(
            &db,
            &ListOptions {
                sort: Some("title".into()),
                dir: Some("asc".into()),
                include: vec!["creators".into(), "tags".into()],
                fields: vec!["DOI".into(), "date".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let a = res.items.iter().find(|i| i.key == "AAAAAAA1").unwrap();
        assert_eq!(a.creators.as_ref().unwrap(), &vec!["Smith A", "Jones B"]);
        assert_eq!(
            a.tags.as_ref().unwrap(),
            &vec![
                ItemTag { tag: "imaging".into(), tag_type: 0 },
                ItemTag { tag: "ml".into(), tag_type: 0 },
            ]
        );
        assert_eq!(a.fields.as_ref().unwrap()["date"], json!("2020-05-01"));
        assert_eq!(a.fields.as_ref().unwrap()["DOI"], Value::Null);

        assert_eq!(
            format_creator_initials(Some("Émile"), Some("Zola"), None),
            "Zola É"
        );
        assert_eq!(
            format_creator_initials(Some("Jean-Pierre"), Some("Sartre"), None),
            "Sartre JP"
        );
        assert_eq!(
            format_creator_initials(None, None, Some("  Acme Inc ")),
            "Acme Inc"
        );

        // Groups: firstAuthor, dateAdded, hasPdf
        let fa = list_item_groups(&db, "firstAuthor", Some("asc"), &ListOptions::default()).unwrap();
        assert_eq!(fa.groups.len(), 3);
        let hp = list_item_groups(&db, "hasPdf", Some("asc"), &ListOptions::default()).unwrap();
        assert_eq!(
            hp.groups,
            vec![
                ItemGroup { value: Some("0".into()), count: 1 },
                ItemGroup { value: Some("1".into()), count: 1 },
                ItemGroup { value: None, count: 1 },
            ]
        );
        assert_eq!(
            http_status(list_item_groups(&db, "creator", None, &ListOptions::default())),
            Some(400)
        );
    }

    #[test]
    fn group_library_isolation_readonly_and_related() {
        let db = open_mem();
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        create_item(&db, &obj(json!({ "itemType": "journalArticle", "title": "Mine", "tags": ["mine"] })), None, Default::default()).unwrap();
        let coll = create_collection(&db, "Shared", None, Some(g.id), Default::default()).unwrap();
        let theirs = create_item(
            &db,
            &obj(json!({ "itemType": "journalArticle", "title": "Theirs", "tags": ["theirs"], "collections": [coll.key] })),
            None,
            Default::default(),
        )
        .unwrap();
        let theirs_key = theirs.data["key"].as_str().unwrap().to_owned();
        let theirs2 = create_item(
            &db,
            &obj(json!({ "itemType": "book", "title": "Theirs 2" })),
            Some(g.id),
            Default::default(),
        )
        .unwrap();
        let theirs2_key = theirs2.data["key"].as_str().unwrap().to_owned();

        assert_eq!(list_items(&db, &ListOptions::default()).unwrap().total, 1);
        assert_eq!(
            list_items(&db, &ListOptions { library: Some(g.id), ..Default::default() })
                .unwrap()
                .total,
            2
        );
        assert_eq!(
            list_tags(&db, g.id).unwrap().into_iter().map(|t| t.tag).collect::<Vec<_>>(),
            vec!["theirs"]
        );

        // Two-way related items
        let det = add_related(&db, &theirs_key, std::slice::from_ref(&theirs2_key)).unwrap();
        assert_eq!(det.related.as_ref().unwrap().len(), 1);
        assert_eq!(det.related.as_ref().unwrap()[0].key, theirs2_key);
        assert_eq!(items_relating_to(&db, &theirs2_key).unwrap(), vec![theirs_key.clone()]);

        let det2 = remove_related(&db, &theirs_key, std::slice::from_ref(&theirs2_key)).unwrap();
        assert!(det2.related.is_none());
        assert!(items_relating_to(&db, &theirs2_key).unwrap().is_empty());

        // Read-only group rejects mutations
        upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .unwrap();
        assert_eq!(
            http_status(create_item(&db, &obj(json!({ "itemType": "journalArticle", "title": "x" })), Some(g.id), Default::default())),
            Some(403)
        );
        assert_eq!(
            http_status(patch_item(&db, &theirs_key, &obj(json!({ "title": "y" })))),
            Some(403)
        );
        assert_eq!(
            http_status(add_items_to_collection(&db, &coll.key, std::slice::from_ref(&theirs2_key))),
            Some(403)
        );
        assert_eq!(http_status(add_tags(&db, &theirs_key, &["x".into()])), Some(403));
        assert_eq!(http_status(remove_tags(&db, &theirs_key, &["x".into()])), Some(403));

        // Convert item type via patchItem
        let mine_item = create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Convert Me",
                "publicationTitle": "Nature",
                "creators": [{ "creatorType": "author", "lastName": "Ada" }]
            })),
            None,
            Default::default(),
        )
        .unwrap();
        let mk = mine_item.data["key"].as_str().unwrap().to_owned();
        let converted = patch_item(&db, &mk, &obj(json!({ "itemType": "book" }))).unwrap();
        assert_eq!(converted.data["itemType"], "book");
        assert_eq!(converted.data["title"], "Convert Me");
    }

    #[test]
    fn multi_level_sort_then_and_year_added_index() {
        let db = build_fixture();
        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Beta",
                "creators": [{ "creatorType": "author", "lastName": "Zed" }],
                "date": "2020",
                "publicationTitle": "alpha journal"
            })),
            None,
            CreateItemOptions { key: Some("EEEEEEE5".into()), now_iso: Some("2024-05-01T00:00:00Z".into()) },
        )
        .unwrap();
        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "alpha",
                "creators": [{ "creatorType": "author", "lastName": "Zed" }],
                "date": "2020",
                "publicationTitle": "Alpha Journal"
            })),
            None,
            CreateItemOptions { key: Some("FFFFFFF6".into()), now_iso: Some("2024-05-02T00:00:00Z".into()) },
        )
        .unwrap();

        let asc = list_items(
            &db,
            &ListOptions {
                sort: Some("creator".into()),
                dir: Some("asc".into()),
                then: Some("title".into()),
                limit: Some(1000),
                ..Default::default()
            },
        )
        .unwrap();
        let desc = list_items(
            &db,
            &ListOptions {
                sort: Some("creator".into()),
                dir: Some("asc".into()),
                then: Some("title:desc".into()),
                limit: Some(1000),
                ..Default::default()
            },
        )
        .unwrap();
        let pos = |l: &ItemList, k: &str| l.items.iter().position(|x| x.key == k).unwrap();
        assert!(pos(&asc, "FFFFFFF6") < pos(&asc, "EEEEEEE5"));
        assert!(pos(&desc, "EEEEEEE5") < pos(&desc, "FFFFFFF6"));

        // Max 3 extra levels (4 total)
        assert!(list_items(
            &db,
            &ListOptions {
                then: Some("title,year,creator".into()),
                ..Default::default()
            }
        )
        .is_ok());
        assert_eq!(
            http_status(list_items(
                &db,
                &ListOptions {
                    then: Some("title,year,creator,dateAdded".into()),
                    ..Default::default()
                }
            )),
            Some(400)
        );
        assert_eq!(
            http_status(list_items(
                &db,
                &ListOptions {
                    then: Some("title:sideways".into()),
                    ..Default::default()
                }
            )),
            Some(400)
        );

        // year + dateAdded same direction uses items_top_year_added
        let year_added = list_items(
            &db,
            &ListOptions {
                sort: Some("year".into()),
                dir: Some("desc".into()),
                then: Some("dateAdded:desc".into()),
                limit: Some(1000),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(year_added.total, 5);

        // Case-insensitive publication grouping merges "alpha journal" and "Alpha Journal"
        let pub_groups = list_item_groups(&db, "publication", Some("asc"), &ListOptions::default()).unwrap();
        let alpha_groups: Vec<&ItemGroup> = pub_groups
            .groups
            .iter()
            .filter(|g| {
                g.value
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case("alpha journal"))
            })
            .collect();
        assert_eq!(alpha_groups.len(), 1);
        assert_eq!(alpha_groups[0].count, 2);
        assert_eq!(pub_groups.groups.last().unwrap().value, None);
    }

    #[test]
    fn narrow_extended_search_reports_exact_total_even_past_end() {
        let db = build_fixture();
        let mut opts = ListOptions {
            q: Some("neural".into()),
            qmode: Some("everything".into()),
            ..Default::default()
        };
        let page = list_items(&db, &opts).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].key, "AAAAAAA1");

        opts.offset = Some(5);
        let page = list_items(&db, &opts).unwrap();
        assert_eq!(page.total, 1);
        assert!(page.items.is_empty());
    }

    #[test]
    fn extra_filter_includes_trash_in_page_and_total() {
        let db = build_fixture();
        let opts = ListOptions {
            sort: Some("title".into()),
            dir: Some("asc".into()),
            limit: Some(1),
            extra_filter: Some(ExtraFilter {
                sql: "i.title LIKE ?".into(),
                params: vec![SqlValue::Text("%zebra%".into())],
                include_trash: true,
            }),
            ..Default::default()
        };
        assert!(!build_filter(&db, &opts).unwrap().can_use_sort_index);
        let page = list_items(&db, &opts).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].key, "CCCCCCC3");
    }

    #[test]
    fn extra_filter_without_trash_uses_sort_index() {
        let db = build_fixture();
        let opts = ListOptions {
            sort: Some("dateAdded".into()),
            dir: Some("desc".into()),
            limit: Some(2),
            extra_filter: Some(ExtraFilter {
                sql: "i.title LIKE ?".into(),
                params: vec![SqlValue::Text("%a%".into())],
                include_trash: false,
            }),
            ..Default::default()
        };
        let f = build_filter(&db, &opts).unwrap();
        assert!(f.can_use_sort_index);
        // `f.from` stays unforced for count(*) so row-reading filters do not lose sequential scans.
        assert_eq!(f.from, "items i");

        let page = list_items(&db, &opts).unwrap();
        assert!(page.total >= page.items.len() as i64);
        assert_eq!(page.items.len(), 2);
        // Verify sort order (dateAdded desc, key desc) matches without temp-sort drift.
        assert!(page.items[0].date_added >= page.items[1].date_added);
    }

    #[test]
    fn indexed_fields_pages_and_totals_match_like_fallback() {
        let db = build_fixture();
        patch_item(
            &db,
            "AAAAAAA1",
            &obj(json!({ "abstractNote": "Chest imaging. Résumé Kelvin" })),
        )
        .unwrap();
        add_tags(&db, "AAAAAAA1", &["LiT\"_%".into()]).unwrap();
        add_tags(&db, "BBBBBBB2", &["ÉcoleTag".into()]).unwrap();
        db.execute(
            "INSERT INTO bbt_keys(item_key, key) VALUES('BBBBBBB2', 'Cite_42')",
            &[],
        )
        .unwrap();
        let group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        create_item(
            &db,
            &obj(json!({ "itemType": "book", "title": "Zebra lab" })),
            Some(group.id),
            CreateItemOptions {
                key: Some("GROUPAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let ordinary = [
            ("IMAG", &["AAAAAAA1", "BBBBBBB2"][..]),
            ("imaging ch", &["AAAAAAA1"][..]),
            ("lit\"\0_%", &["AAAAAAA1"][..]),
            ("CITE_4", &["BBBBBBB2"][..]),
            ("42", &["BBBBBBB2"][..]),
            // "March 2022" (DDDDDDD4's date) contains "ch" too.
            ("ch", &["AAAAAAA1", "DDDDDDD4"][..]),
            ("ÉcoleTag", &["BBBBBBB2"][..]),
            ("écoletag", &[][..]),
            ("Résumé", &["AAAAAAA1"][..]),
            ("RÉSUMÉ", &[][..]),
            ("kelvin", &[][..]),
            ("no-such-term", &[][..]),
            (" \t", &["AAAAAAA1", "BBBBBBB2", "DDDDDDD4"][..]),
        ];
        let scoped = [
            (
                "zeb",
                ListOptions {
                    trash: true,
                    ..Default::default()
                },
                &["CCCCCCC3"][..],
            ),
            (
                "zeb",
                ListOptions {
                    library: Some(group.id),
                    ..Default::default()
                },
                &["GROUPAA1"][..],
            ),
            (
                "imaging",
                ListOptions {
                    collection: Some("COLLAAA1".into()),
                    ..Default::default()
                },
                &["AAAAAAA1"][..],
            ),
            (
                "anatomy",
                ListOptions {
                    tag: Some("imaging".into()),
                    ..Default::default()
                },
                &["BBBBBBB2"][..],
            ),
            (
                "imaging",
                ListOptions {
                    extra_filter: Some(ExtraFilter {
                        sql: "i.key = ?".into(),
                        params: vec![SqlValue::Text("BBBBBBB2".into())],
                        include_trash: false,
                    }),
                    ..Default::default()
                },
                &["BBBBBBB2"][..],
            ),
        ];
        let check = || {
            for (q, scope, expected) in ordinary
                .iter()
                .map(|&(q, keys)| (q, ListOptions::default(), keys))
                .chain(scoped.iter().cloned())
            {
                let mut opts = ListOptions {
                    q: Some(q.into()),
                    qmode: Some("fields".into()),
                    sort: Some("title".into()),
                    dir: Some("asc".into()),
                    limit: Some(1),
                    ..scope
                };
                for offset in 0..=expected.len() {
                    opts.offset = Some(offset as i64);
                    let page = list_items(&db, &opts).unwrap();
                    assert_eq!(page.total, expected.len() as i64, "q={q:?}, opts={opts:?}");
                    let keys: Vec<&str> = page.items.iter().map(|item| item.key.as_str()).collect();
                    assert_eq!(
                        keys.as_slice(),
                        expected.get(offset..=offset).unwrap_or(&[]),
                        "q={q:?}, opts={opts:?}"
                    );
                }
            }
        };

        assert!(has_quick_all(&db).unwrap());
        assert!(has_tag_trigram(&db).unwrap());
        check();
        db.execute_batch(
            "DROP TRIGGER tag_trigram_item_tags_ai;
             DROP TRIGGER tag_trigram_item_tags_ad;
             DROP TRIGGER tag_trigram_item_tags_au;
             DROP TABLE tag_trigram;",
        )
        .unwrap();
        assert!(!has_tag_trigram(&db).unwrap());
        check();
        db.execute_batch(
            "DROP TRIGGER quick_all_items_ai;
             DROP TRIGGER quick_all_items_ad;
             DROP TRIGGER quick_all_items_au;
             DROP TABLE quick_all;",
        )
        .unwrap();
        assert!(!has_quick_all(&db).unwrap());
        check();
    }

    fn quick_keys(db: &dyn SqlBackend, q: &str, mode: &str) -> Vec<String> {
        let opts = ListOptions {
            q: Some(q.into()),
            qmode: Some(mode.into()),
            limit: Some(1000),
            ..Default::default()
        };
        let mut keys: Vec<String> = list_items(db, &opts)
            .unwrap()
            .items
            .into_iter()
            .map(|i| i.key)
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn quick_all_recheck_keeps_nul_and_unicode_folding_for_long_and_short_terms() {
        let db = build_fixture();
        // A NUL ends the text LIKE sees, so only the values before it match by LIKE on `b`;
        // the JSON fallback then checks each value on its own.
        create_with_key(&db, json!({ "itemType": "journalArticle", "title": "Nul item" }), "NULLAAA1");
        db.execute(
            "UPDATE items SET data = ? WHERE key = 'NULLAAA1'",
            &[SqlValue::Text(
                r#"{"itemType":"journalArticle","title":"abc\u0000def","abstractNote":"latertext"}"#.into(),
            )],
        )
        .unwrap();
        // U+017F (long s) and U+212A (Kelvin sign) fold to ASCII s and k in the trigram index,
        // but LIKE only folds ASCII case.
        create_with_key(&db, json!({ "itemType": "journalArticle", "title": "Fold item" }), "FOLDAAA2");
        db.execute(
            "UPDATE items SET data = ? WHERE key = 'FOLDAAA2'",
            &[SqlValue::Text(
                json!({ "itemType": "journalArticle", "title": "\u{17f}tudy of \u{212a}elvin" }).to_string(),
            )],
        )
        .unwrap();

        let expected: &[(&str, &[&str])] = &[
            ("latertext", &["NULLAAA1"]),
            ("la", &["NULLAAA1"]),
            ("abc", &["NULLAAA1"]),
            ("ab", &["NULLAAA1"]),
            ("abcdef", &[]),
            ("def", &[]),
            ("ef", &[]),
            ("\u{17f}tudy", &["FOLDAAA2"]),
            ("\u{17f}t", &["FOLDAAA2"]),
            ("\u{17f}", &["FOLDAAA2"]),
            ("\u{212a}elvin", &["FOLDAAA2"]),
            ("elvin", &["FOLDAAA2"]),
            ("kelvin", &[]),
            ("study", &[]),
        ];
        let battery = [
            "latertext", "la", "abc", "ab", "abcdef", "def", "ef", "\u{17f}tudy", "\u{17f}t", "\u{212a}elvin",
            "elvin", "\u{17f}", "kelvin", "study", "st", "kel", "nul item", "fold nul",
        ];
        let check = |db: &RusqliteBackend| -> Vec<(String, &'static str, Vec<String>)> {
            let mut out = Vec::new();
            for q in battery {
                for mode in ["fields", "everything"] {
                    out.push((q.to_owned(), mode, quick_keys(db, q, mode)));
                }
            }
            out
        };
        assert!(has_quick_all(&db).unwrap());
        let indexed = check(&db);
        for (q, want) in expected {
            for mode in ["fields", "everything"] {
                let keys = &indexed.iter().find(|r| r.0 == *q && r.1 == mode).unwrap().2;
                let hit: Vec<&str> = keys
                    .iter()
                    .map(String::as_str)
                    .filter(|k| matches!(*k, "NULLAAA1" | "FOLDAAA2"))
                    .collect();
                assert_eq!(hit.as_slice(), *want, "{mode} q={q:?}");
            }
        }
        db.execute_batch(
            "DROP TRIGGER quick_all_items_ai;
             DROP TRIGGER quick_all_items_ad;
             DROP TRIGGER quick_all_items_au;
             DROP TABLE quick_all;",
        )
        .unwrap();
        assert!(!has_quick_all(&db).unwrap());
        assert_eq!(check(&db), indexed, "quick_all and the JSON path must agree");
    }

    #[test]
    fn reading_to_the_end_goes_past_one_page_and_stops_when_told_to() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for n in 0..2001 {
            create_with_key(&db, json!({"itemType": "book", "title": "A book"}), &format!("B{n:07}"));
        }
        let sizes = |go_on: bool| {
            let mut sizes = Vec::new();
            list_items_to_end(&db, &ListOptions::default(), |page| {
                sizes.push(page.items.len());
                go_on
            })
            .unwrap();
            sizes
        };
        assert_eq!(sizes(true), [1000, 1000, 1]);
        assert_eq!(sizes(false), [1000]);
    }

    #[test]
    fn the_keys_and_the_items_with_them_make_up_the_listing() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for n in 0..1100 {
            let title = format!("Book {}", n * 7919 % 1100);
            create_with_key(&db, json!({"itemType": "book", "title": title, "publisher": format!("P{n}")}), &format!("B{n:07}"));
        }
        add_tags(&db, "B0000003", &["third".into()]).unwrap();
        db.execute("UPDATE items SET deleted = 1 WHERE key = 'B0000004'", &[]).unwrap();
        let opts = ListOptions {
            sort: Some("title".into()),
            fields: vec!["publisher".into()],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };
        let mut want = Vec::new();
        list_items_to_end(&db, &opts, |page| {
            want.extend(page.items);
            true
        })
        .unwrap();
        let keys = list_item_keys(&db, &opts).unwrap();
        assert_eq!(keys, want.iter().map(|item| item.key.clone()).collect::<Vec<_>>());
        let asked: Vec<&str> = keys.iter().map(String::as_str).chain(["GONE0001"]).collect();
        let mut got = list_items_with_keys(&db, &asked, &opts).unwrap();
        got.sort_by_key(|item| keys.iter().position(|key| *key == item.key));
        assert!(got == want);
    }

    #[test]
    fn readers_side_by_side_give_the_same_pages_in_order() {
        let dir = std::env::temp_dir().join(format!("zn-db-together-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&path).unwrap();
        db.execute_batch("PRAGMA synchronous = OFF").unwrap();
        for n in 0..2300 {
            let key = format!("B{n:07}");
            let title = format!("Book {}", n * 7919 % 2300);
            let publisher = format!("P{n}");
            create_with_key(
                &db,
                json!({"itemType": "book", "title": title, "publisher": publisher}),
                &key,
            );
            if n % 3 == 0 {
                add_tags(&db, &key, &["third".into()]).unwrap();
            }
        }
        let opts = ListOptions {
            sort: Some("title".into()),
            offset: Some(40),
            fields: vec!["publisher".into()],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };
        let mut want = Vec::new();
        list_items_to_end(&db, &opts, |page| {
            want.push((page.total, page.items));
            true
        })
        .unwrap();
        assert_eq!(want.len(), 3);

        let opened = std::sync::atomic::AtomicUsize::new(0);
        // All connections open, only one does, none does.
        for allowed in [usize::MAX, 1, 0] {
            opened.store(0, std::sync::atomic::Ordering::SeqCst);
            let open = || {
                if opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < allowed {
                    RusqliteBackend::open_readonly(&path)
                } else {
                    Err(CoreError::Sql("no more connections".into()))
                }
            };
            for stop_after in [usize::MAX, 2] {
                let mut got = Vec::new();
                list_items_to_end_together(&db, &opts, &open, |page| {
                    got.push((page.total, page.items));
                    got.len() < stop_after
                })
                .unwrap();
                assert!(got[..] == want[..want.len().min(stop_after)], "{allowed} {stop_after}");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_items_to_end_validates_fields_and_include_even_when_empty() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        let bad_field = list_items_to_end(
            &db,
            &ListOptions {
                fields: vec!["notARealField".into()],
                ..Default::default()
            },
            |_| panic!("on_page must not run when fields are invalid"),
        )
        .unwrap_err();
        assert!(matches!(bad_field, CoreError::Http { status: 400, .. }));
        assert!(bad_field.to_string().contains("invalid field"));

        let bad_include = list_items_to_end(
            &db,
            &ListOptions {
                include: vec!["notARealInclude".into()],
                ..Default::default()
            },
            |_| panic!("on_page must not run when include is invalid"),
        )
        .unwrap_err();
        assert!(matches!(bad_include, CoreError::Http { status: 400, .. }));
        assert!(bad_include.to_string().contains("invalid include"));
    }

    #[test]
    fn the_title_creator_year_search_finds_every_author() {
        let db = build_fixture();
        let names = [("Ann", "Smith"), ("Bob", "Jones"), ("Carl", "Miller"), ("Jan", "Özel"), ("Ece", "Özgür"), ("Xin", "Li"), ("Jean-Éric", "MÜLLER")];
        let creators: Vec<Value> = names
            .iter()
            .map(|(first, last)| json!({ "creatorType": "author", "firstName": first, "lastName": last }))
            .chain([json!({ "creatorType": "author", "name": "ATLAS Group" })])
            .collect();
        let paper = json!({ "itemType": "journalArticle", "title": "Many hands", "creators": creators });
        create_with_key(&db, paper, "MANY0001");
        let cited = json!({ "itemType": "journalArticle", "title": "Another", "abstractNote": "The Miller indices" });
        create_with_key(&db, cited, "CITED001");

        create_with_key(&db, json!({ "itemType": "book", "title": "Damaged" }), "DAMAGED1");
        db.execute("UPDATE items SET data = '{' WHERE key = 'DAMAGED1'", &[]).unwrap();

        let spelled = ["özel", "ÖZEL", "\"jan özel\"", "özgür", "jean-éric", "müller"];
        for q in ["miller", "li ann hands", "ds ann", "carl atlas", "ller"].into_iter().chain(spelled) {
            assert_eq!(quick_keys(&db, q, "titleCreatorYear"), ["MANY0001"], "{q}");
        }
        assert!(quick_keys(&db, "miller radiology", "titleCreatorYear").is_empty());

        // A library without the index of all fields: the search reads every paper.
        let miller = ListOptions { q: Some("miller".into()), qmode: Some("titleCreatorYear".into()), ..Default::default() };
        assert!(build_filter(&db, &miller).unwrap().expensive);
        db.execute_batch(
            "DROP TRIGGER quick_all_items_ai; DROP TRIGGER quick_all_items_ad; DROP TRIGGER quick_all_items_au;
             DROP TABLE quick_all;",
        )
        .unwrap();
        assert!(!build_filter(&db, &miller).unwrap().expensive);
        assert_eq!(quick_keys(&db, "miller", "titleCreatorYear"), ["MANY0001"]);

        db.execute("UPDATE items SET deleted = 1 WHERE key = 'MANY0001'", &[]).unwrap();
        let trash = ListOptions {
            q: Some("miller".into()),
            qmode: Some("titleCreatorYear".into()),
            trash: true,
            ..Default::default()
        };
        assert_eq!(list_items(&db, &trash).unwrap().total, 1, "in the Trash, without the index");
    }

    #[test]
    fn words_in_quotation_marks_stay_together() {
        let terms = |q: &'static str| search_terms(q).collect::<Vec<_>>();
        assert_eq!(terms("one  \"two three\" four\u{FEFF}five"), ["one", "two three", "four", "five"]);
        assert_eq!(terms("\"two three\"four 5\""), ["two three", "four", "5\""]);
        assert_eq!(terms("one \" two thr"), ["one", "two thr"], "not closed yet");
        assert!(terms(" \"\" \"  \" \"").is_empty());

        let db = build_fixture();
        let authors = [("JOHN0001", ["John Smith", "Ann Jones"]), ("OTHER001", ["John Oliver", "Jane Smith"])];
        for (key, names) in authors {
            let creators = names.map(|name| {
                let (first, last) = name.split_once(' ').unwrap();
                json!({ "creatorType": "author", "firstName": first, "lastName": last })
            });
            let paper = json!({ "itemType": "journalArticle", "title": "Cold atoms in light", "creators": creators });
            create_with_key(&db, paper, key);
        }
        for mode in ["titleCreatorYear", "fields", "everything"] {
            assert_eq!(quick_keys(&db, "john smith", mode), ["JOHN0001", "OTHER001"], "{mode}");
            for q in ["\"john smith\"", "\"john sm", "atoms \"john smith\" jones", "\"jones\" \"atoms in\""] {
                assert_eq!(quick_keys(&db, q, mode), ["JOHN0001"], "{mode} {q}");
            }
            assert!(quick_keys(&db, "\"atoms cold\"", mode).is_empty(), "{mode}");
        }
    }

    #[test]
    fn quick_search_pages_totals_and_positions_agree_across_modes_and_sorts() {
        let db = build_fixture();
        add_tags(&db, "BBBBBBB2", &["ImagingTag".into()]).unwrap();
        for mode in ["titleCreatorYear", "fields", "everything"] {
            for q in ["imag", "a", "sur anat", "zz"] {
                for sort in ["dateAdded", "title", "creator", "year", "publication"] {
                    for dir in ["asc", "desc"] {
                        let base = ListOptions {
                            q: Some(q.into()),
                            qmode: Some(mode.into()),
                            sort: Some(sort.into()),
                            dir: Some(dir.into()),
                            ..Default::default()
                        };
                        let all = list_items(&db, &ListOptions { limit: Some(1000), ..base.clone() }).unwrap();
                        let keys: Vec<&str> = all.items.iter().map(|i| i.key.as_str()).collect();
                        assert_eq!(all.total, keys.len() as i64, "{mode} {q:?} {sort} {dir}");
                        for (n, key) in keys.iter().enumerate() {
                            let one = list_items(
                                &db,
                                &ListOptions { limit: Some(1), offset: Some(n as i64), ..base.clone() },
                            )
                            .unwrap();
                            assert_eq!(one.total, all.total, "{mode} {q:?} {sort} {dir} @{n}");
                            assert_eq!(one.items[0].key, *key, "{mode} {q:?} {sort} {dir} @{n}");
                            assert_eq!(item_index(&db, key, &base).unwrap(), n as i64, "{mode} {q:?} {sort} {dir}");
                        }
                        for n in [0, 1, keys.len(), keys.len() + 3] {
                            let mut rest = Vec::new();
                            let from = ListOptions { offset: Some(n as i64), ..base.clone() };
                            list_items_to_end(&db, &from, |page| {
                                assert_eq!(page.total, all.total, "{mode} {q:?} {sort} {dir} from {n}");
                                rest.extend(page.items.into_iter().map(|i| i.key));
                                true
                            })
                            .unwrap();
                            assert_eq!(rest, keys[n.min(keys.len())..], "{mode} {q:?} {sort} {dir} from {n}");
                        }
                        let grouped: i64 = list_item_groups(&db, "itemType", None, &base)
                            .unwrap()
                            .groups
                            .iter()
                            .map(|g| g.count)
                            .sum();
                        assert_eq!(grouped, all.total, "{mode} {q:?} groups");
                    }
                }
            }
        }
    }

    fn lookup_item(db: &dyn SqlBackend, key: &str, v: Value) {
        create_with_key(db, v, key);
    }

    fn lookup_key(db: &dyn SqlBackend, query: &LookupItemQuery<'_>) -> Option<String> {
        lookup_existing_item(db, query).unwrap().map(|i| i.key)
    }

    #[test]
    fn lookup_normalizers_canonicalize_identifiers_and_urls() {
        for raw in [
            "10.1000/XYZ.1",
            " https://doi.org/10.1000/xyz.1 ",
            "http://dx.doi.org/10.1000/XYZ.1",
            "doi:10.1000/xyz.1",
            "DOI: 10.1000/xyz.1",
        ] {
            assert_eq!(normalize_lookup_doi(raw).as_deref(), Some("10.1000/xyz.1"), "{raw}");
        }
        assert_eq!(normalize_lookup_doi("not a doi"), None);
        assert_eq!(normalize_lookup_doi("10."), None);

        assert_eq!(normalize_lookup_pmid("PMID: 0123").as_deref(), Some("123"));
        assert_eq!(normalize_lookup_pmid("pmid:123").as_deref(), Some("123"));
        assert_eq!(normalize_lookup_pmid("12a"), None);
        assert_eq!(normalize_lookup_pmid("0"), None);

        for raw in [
            "2301.00001",
            "arXiv:2301.00001v3",
            "https://arxiv.org/abs/2301.00001v2",
            "http://www.arxiv.org/pdf/2301.00001v2.pdf",
            "10.48550/arXiv.2301.00001",
            "https://doi.org/10.48550/arXiv.2301.00001",
            "arXiv:2301.00001 [cs.CL]",
        ] {
            assert_eq!(normalize_lookup_arxiv(raw).as_deref(), Some("2301.00001"), "{raw}");
        }
        assert_eq!(
            normalize_lookup_arxiv("arXiv:hep-th/9901001v2").as_deref(),
            Some("hep-th/9901001")
        );
        assert_eq!(normalize_lookup_arxiv("arXiv:solv-int/9901001").as_deref(), Some("solv-int/9901001"));
        assert_eq!(normalize_lookup_arxiv("hello"), None);

        let canonical = Some("example.com/a/b?id=7".to_owned());
        for raw in [
            "https://example.com/a/b?id=7",
            "http://www.EXAMPLE.com/a/b/?id=7#section",
            "https://example.com/a/b?utm_source=x&id=7&fbclid=abc&gclid=1&mc_cid=2&mc_eid=3&ref=tw&at_medium=m&at_campaign=c",
            "example.com/a/b?id=7",
            "https://example.com:443/a/b?id=7",
        ] {
            assert_eq!(normalize_lookup_url(raw), canonical, "{raw}");
        }
        assert_eq!(normalize_lookup_url("https://example.com/"), Some("example.com".to_owned()));
        assert_eq!(
            normalize_lookup_url("https://example.com/a?b=2&a=1"),
            normalize_lookup_url("https://example.com/a?a=1&b=2")
        );
        assert_ne!(
            normalize_lookup_url("https://example.com/a?id=1"),
            normalize_lookup_url("https://example.com/a?id=2")
        );
        assert_eq!(normalize_lookup_url("ftp://example.com/a"), None);
        assert_eq!(normalize_lookup_url("javascript:alert(1)"), None);
    }

    #[test]
    fn lookup_matches_doi_from_field_and_extra_in_any_spelling() {
        let db = open_mem();
        lookup_item(
            &db,
            "DOIFIELD",
            json!({ "itemType": "journalArticle", "title": "By field", "DOI": "10.1000/Field.1" }),
        );
        lookup_item(
            &db,
            "DOIEXTRA",
            json!({ "itemType": "book", "title": "By extra", "extra": "Citation Key: x\nDOI: 10.1000/extra.2\nPMID: 5" }),
        );
        let q = |doi: &'static str| LookupItemQuery { doi: Some(doi), ..Default::default() };

        for doi in [
            "10.1000/field.1",
            "https://doi.org/10.1000/FIELD.1",
            "doi:10.1000/field.1",
        ] {
            assert_eq!(lookup_key(&db, &q(doi)).as_deref(), Some("DOIFIELD"), "{doi}");
        }
        assert_eq!(lookup_key(&db, &q("http://dx.doi.org/10.1000/extra.2")).as_deref(), Some("DOIEXTRA"));

        let hit = lookup_existing_item(&db, &q("10.1000/extra.2")).unwrap().unwrap();
        assert_eq!(hit.title, "By extra");
        assert_eq!(hit.item_type, "book");
        assert!(hit.collections.is_empty());
        assert_eq!(hit.pdf_attachment, None);

        assert_eq!(lookup_key(&db, &q("10.1000/field")), None);
        assert_eq!(lookup_key(&db, &q("10.1000/field.10")), None);
        assert_eq!(lookup_key(&db, &q("10.9999/nothing")), None);
        assert_eq!(lookup_key(&db, &LookupItemQuery::default()), None);
    }

    #[test]
    fn lookup_matches_pmid_from_extra_and_pubmed_url() {
        let db = open_mem();
        lookup_item(
            &db,
            "PMIDEXTR",
            json!({ "itemType": "journalArticle", "title": "Extra pmid", "extra": "PMID: 31452104" }),
        );
        lookup_item(
            &db,
            "PMIDURL1",
            json!({
                "itemType": "webpage",
                "title": "Pubmed page",
                "url": "https://pubmed.ncbi.nlm.nih.gov/99887766/"
            }),
        );
        let q = |pmid: &'static str| LookupItemQuery { pmid: Some(pmid), ..Default::default() };
        assert_eq!(lookup_key(&db, &q("31452104")).as_deref(), Some("PMIDEXTR"));
        assert_eq!(lookup_key(&db, &q("PMID: 31452104")).as_deref(), Some("PMIDEXTR"));
        assert_eq!(lookup_key(&db, &q("pmid:99887766")).as_deref(), Some("PMIDURL1"));
        // Digit substrings of a longer PMID must not match.
        assert_eq!(lookup_key(&db, &q("3145210")), None);
        assert_eq!(lookup_key(&db, &q("887766")), None);
    }

    #[test]
    fn lookup_matches_arxiv_from_extra_doi_and_url() {
        let db = open_mem();
        lookup_item(
            &db,
            "ARXEXTRA",
            json!({ "itemType": "preprint", "title": "Extra", "extra": "arXiv:2301.00001 [cs.CL]" }),
        );
        lookup_item(
            &db,
            "ARXDOI01",
            json!({ "itemType": "preprint", "title": "Doi", "DOI": "10.48550/arXiv.2302.00002" }),
        );
        lookup_item(
            &db,
            "ARXURL01",
            json!({ "itemType": "webpage", "title": "Url", "url": "https://arxiv.org/abs/2303.00003v2" }),
        );
        lookup_item(
            &db,
            "ARXOLD01",
            json!({ "itemType": "preprint", "title": "Old", "extra": "arXiv: hep-th/9901001" }),
        );
        let q = |arxiv: &'static str| LookupItemQuery { arxiv: Some(arxiv), ..Default::default() };
        assert_eq!(lookup_key(&db, &q("https://arxiv.org/pdf/2301.00001v4.pdf")).as_deref(), Some("ARXEXTRA"));
        assert_eq!(lookup_key(&db, &q("arxiv:2302.00002")).as_deref(), Some("ARXDOI01"));
        assert_eq!(lookup_key(&db, &q("2303.00003")).as_deref(), Some("ARXURL01"));
        assert_eq!(lookup_key(&db, &q("hep-th/9901001v1")).as_deref(), Some("ARXOLD01"));
        assert_eq!(lookup_key(&db, &q("2301.0000")), None);
        assert_eq!(lookup_key(&db, &q("2304.00004")), None);
    }

    #[test]
    fn lookup_matches_url_ignoring_scheme_host_case_tracking_and_fragment() {
        let db = open_mem();
        lookup_item(
            &db,
            "URLITEM1",
            json!({
                "itemType": "webpage",
                "title": "Article",
                "url": "http://www.Example.com/news/story/?utm_source=nl&id=42&fbclid=zzz#top"
            }),
        );
        let q = |url: &'static str| LookupItemQuery { url: Some(url), ..Default::default() };
        for url in [
            "https://example.com/news/story?id=42",
            "https://EXAMPLE.com/news/story/?id=42&utm_medium=email",
            "http://example.com/news/story?id=42#comments",
            "https://www.example.com/news/story?ref=home&id=42&gclid=1",
        ] {
            assert_eq!(lookup_key(&db, &q(url)).as_deref(), Some("URLITEM1"), "{url}");
        }
        for url in [
            "https://example.com/news/story",
            "https://example.com/news/story?id=43",
            "https://example.com/news",
            "https://example.org/news/story?id=42",
            "https://example.com/news/story/extra?id=42",
        ] {
            assert_eq!(lookup_key(&db, &q(url)), None, "{url}");
        }
    }

    #[test]
    fn lookup_priority_is_doi_then_pmid_then_arxiv_then_url() {
        let db = open_mem();
        lookup_item(
            &db,
            "BYURL001",
            json!({ "itemType": "webpage", "title": "u", "url": "https://example.com/p" }),
        );
        lookup_item(
            &db,
            "BYARXIV1",
            json!({ "itemType": "preprint", "title": "a", "extra": "arXiv:2301.00001" }),
        );
        lookup_item(
            &db,
            "BYPMID01",
            json!({ "itemType": "journalArticle", "title": "p", "extra": "PMID: 77" }),
        );
        lookup_item(
            &db,
            "BYDOI001",
            json!({ "itemType": "journalArticle", "title": "d", "DOI": "10.1/d" }),
        );
        let mut q = LookupItemQuery {
            url: Some("https://example.com/p"),
            arxiv: Some("2301.00001"),
            pmid: Some("77"),
            doi: Some("10.1/d"),
            library_id: None,
        };
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("BYDOI001"));
        q.doi = Some("10.1/none");
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("BYPMID01"));
        q.pmid = Some("78");
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("BYARXIV1"));
        q.arxiv = Some("2301.99999");
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("BYURL001"));
        q.url = Some("https://example.com/other");
        assert_eq!(lookup_key(&db, &q), None);
    }

    #[test]
    fn lookup_skips_trashed_children_and_other_libraries() {
        let db = open_mem();
        let group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 7,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        lookup_item(
            &db,
            "TRASHED1",
            json!({ "itemType": "journalArticle", "title": "Trashed", "DOI": "10.1/trashed" }),
        );
        patch_item(&db, "TRASHED1", &obj(json!({ "deleted": 1 }))).unwrap();
        lookup_item(
            &db,
            "PARENT01",
            json!({ "itemType": "journalArticle", "title": "Parent" }),
        );
        lookup_item(
            &db,
            "CHILDURL",
            json!({
                "itemType": "attachment",
                "title": "Snapshot",
                "linkMode": "linked_url",
                "url": "https://example.com/child",
                "extra": "DOI: 10.1/child",
                "parentItem": "PARENT01"
            }),
        );
        create_item(
            &db,
            &obj(json!({ "itemType": "journalArticle", "title": "Group copy", "DOI": "10.1/grp" })),
            Some(group.id),
            Default::default(),
        )
        .unwrap();

        let doi = |d: &'static str, library_id: Option<i64>| LookupItemQuery {
            doi: Some(d),
            library_id,
            ..Default::default()
        };
        assert_eq!(lookup_key(&db, &doi("10.1/trashed", None)), None);
        assert_eq!(lookup_key(&db, &doi("10.1/child", None)), None);
        assert_eq!(
            lookup_key(&db, &LookupItemQuery { url: Some("https://example.com/child"), ..Default::default() }),
            None
        );
        assert_eq!(lookup_key(&db, &doi("10.1/grp", None)), None);
        let in_group = lookup_existing_item(&db, &doi("10.1/grp", Some(group.id))).unwrap().unwrap();
        assert_eq!(in_group.title, "Group copy");
        assert_eq!(lookup_key(&db, &doi("10.1/grp", Some(USER_LIBRARY))), None);
    }

    #[test]
    fn lookup_reports_collections_and_best_pdf_attachment() {
        let db = open_mem();
        create_collection(&db, "A", None, None, CreateCollectionOptions { key: Some("COLLAAA1".into()) }).unwrap();
        create_collection(&db, "B", None, None, CreateCollectionOptions { key: Some("COLLBBB2".into()) }).unwrap();
        lookup_item(
            &db,
            "PAPER001",
            json!({
                "itemType": "journalArticle",
                "title": "Paper",
                "DOI": "10.5/paper",
                "collections": ["COLLBBB2", "COLLAAA1"]
            }),
        );
        let q = LookupItemQuery { doi: Some("10.5/paper"), ..Default::default() };

        // No children yet.
        let hit = lookup_existing_item(&db, &q).unwrap().unwrap();
        assert_eq!(hit.collections, vec!["COLLAAA1", "COLLBBB2"]);
        assert_eq!(hit.pdf_attachment, None);

        // Non-PDF children never count.
        lookup_item(
            &db,
            "HTMLATT1",
            json!({ "itemType": "attachment", "title": "Snapshot", "contentType": "text/html", "linkMode": "imported_file", "parentItem": "PAPER001" }),
        );
        assert_eq!(lookup_existing_item(&db, &q).unwrap().unwrap().pdf_attachment, None);

        // A PDF without a stored file is reported with has_file = false.
        lookup_item(
            &db,
            "PDFNOFIL",
            json!({ "itemType": "attachment", "title": "Link", "contentType": "application/pdf", "linkMode": "linked_url", "url": "https://x.org/a.pdf", "parentItem": "PAPER001" }),
        );
        let att = lookup_existing_item(&db, &q).unwrap().unwrap().pdf_attachment.unwrap();
        assert_eq!(att.key, "PDFNOFIL");
        assert!(!att.has_file);
        assert_eq!(att.content_type, "application/pdf");

        // A PDF with a stored path wins over an earlier file-less one.
        lookup_item(
            &db,
            "PDFFILE1",
            json!({ "itemType": "attachment", "title": "Full text", "contentType": "application/pdf", "linkMode": "imported_file", "parentItem": "PAPER001" }),
        );
        db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[SqlValue::Text("/data/storage/PDFFILE1/paper.pdf".into()), SqlValue::Text("PDFFILE1".into())],
        )
        .unwrap();
        let att = lookup_existing_item(&db, &q).unwrap().unwrap().pdf_attachment.unwrap();
        assert_eq!(att.key, "PDFFILE1");
        assert_eq!(att.title, "Full text");
        assert!(att.has_file);

        // A PDF recognised only by its title counts as a PDF, but a blank path is not a file,
        // so it never displaces the attachment that has one.
        lookup_item(
            &db,
            "PDFBYEXT",
            json!({ "itemType": "attachment", "title": "scan.PDF", "linkMode": "imported_file", "parentItem": "PAPER001" }),
        );
        db.execute(
            "UPDATE attachments SET path = ?, content_type = NULL WHERE item_key = ?",
            &[SqlValue::Text("   ".into()), SqlValue::Text("PDFBYEXT".into())],
        )
        .unwrap();
        let att = lookup_existing_item(&db, &q).unwrap().unwrap().pdf_attachment.unwrap();
        assert_eq!(att.key, "PDFFILE1");

        // A trashed PDF is ignored.
        patch_item(&db, "PDFFILE1", &obj(json!({ "deleted": 1 }))).unwrap();
        let att = lookup_existing_item(&db, &q).unwrap().unwrap().pdf_attachment.unwrap();
        assert_ne!(att.key, "PDFFILE1");
        assert!(!att.has_file);
    }

    #[test]
    fn lookup_treats_like_wildcards_in_the_query_literally() {
        let db = open_mem();
        lookup_item(
            &db,
            "WILD0001",
            json!({ "itemType": "journalArticle", "title": "Wild", "DOI": "10.1/a_b" }),
        );
        let q = |d: &'static str| LookupItemQuery { doi: Some(d), ..Default::default() };
        assert_eq!(lookup_key(&db, &q("10.1/a_b")).as_deref(), Some("WILD0001"));
        assert_eq!(lookup_key(&db, &q("10.1/axb")), None);
        assert_eq!(lookup_key(&db, &q("10.1/%")), None);
    }

    // ------------------------------------------------------------ item_ident index

    fn insert_raw_item(db: &dyn SqlBackend, key: &str, data: Value) {
        db.execute(
            "INSERT INTO items (key, item_type, title, data, library_id, date_added, date_modified)
             VALUES (?, 'book', ?, ?, 1, '2026-12-11T00:00:00Z', '2026-12-11T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(data.to_string()),
            ],
        )
        .unwrap();
    }

    fn ident_for(db: &dyn SqlBackend, key: &str) -> Vec<(String, String)> {
        db.query_rows(
            "SELECT kind, value FROM item_ident WHERE item_key = ? ORDER BY kind, value",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.get_str("kind").unwrap_or("").to_owned(),
                r.get_str("value").unwrap_or("").to_owned(),
            )
        })
        .collect()
    }

    fn pair(kind: &str, value: &str) -> (String, String) {
        (kind.to_owned(), value.to_owned())
    }

    fn meta_value(db: &dyn SqlBackend, name: &str) -> Option<String> {
        db.query_rows(
            "SELECT value FROM meta WHERE name = ?",
            &[SqlValue::Text(name.to_owned())],
        )
        .unwrap()
        .first()
        .and_then(|r| r.get_str("value"))
        .map(str::to_owned)
    }

    fn max_change_seq(db: &dyn SqlBackend) -> i64 {
        db.query_rows("SELECT coalesce(max(seq), 0) AS n FROM change_log", &[])
            .unwrap()
            .first()
            .and_then(|r| r.get_i64("n"))
            .unwrap_or(0)
    }

    fn add_sentinel(db: &dyn SqlBackend) {
        db.execute(
            "INSERT INTO item_ident(library_id, kind, value, item_key) VALUES (1, 'doi', '10.9/sentinel', 'SENTINEL')",
            &[],
        )
        .unwrap();
    }

    fn has_sentinel(db: &dyn SqlBackend) -> bool {
        !ident_for(db, "SENTINEL").is_empty()
    }

    fn ident_table_exists(db: &dyn SqlBackend) -> bool {
        !db.query_rows("SELECT 1 AS n FROM sqlite_master WHERE name = 'item_ident'", &[])
            .unwrap()
            .is_empty()
    }

    #[test]
    fn item_ident_backfills_every_identifier_kind_on_first_sync() {
        use crate::db::item_ident::{KIND_ISBN, KIND_PMCID};
        let db = open_mem();
        insert_raw_item(
            &db,
            "IDENT001",
            json!({
                "itemType": "book",
                "title": "All ids",
                "DOI": "https://doi.org/10.1000/ALL.1",
                "ISBN": "0-306-40615-2",
                "url": "https://pubmed.ncbi.nlm.nih.gov/4242/?utm_source=x",
                "extra": "PMCID: PMC777\nPMID: 4242\narXiv: 2301.00001v2"
            }),
        );
        // Trashed items and children are not indexed.
        insert_raw_item(&db, "TRASH001", json!({ "title": "t", "DOI": "10.1/trashed" }));
        db.execute("UPDATE items SET deleted = 1 WHERE key = 'TRASH001'", &[]).unwrap();
        insert_raw_item(&db, "CHILD001", json!({ "title": "c", "DOI": "10.1/child" }));
        db.execute("UPDATE items SET parent_key = 'IDENT001' WHERE key = 'CHILD001'", &[]).unwrap();
        assert!(!ident_table_exists(&db));

        sync_item_ident(&db).unwrap();

        assert_eq!(
            ident_for(&db, "IDENT001"),
            vec![
                pair(KIND_ARXIV, "2301.00001"),
                pair(KIND_DOI, "10.1000/all.1"),
                pair(KIND_ISBN, "9780306406157"),
                pair(KIND_PMCID, "PMC777"),
                pair(KIND_PMID, "4242"),
                pair(KIND_URL, "pubmed.ncbi.nlm.nih.gov/4242"),
            ]
        );
        assert!(ident_for(&db, "TRASH001").is_empty());
        assert!(ident_for(&db, "CHILD001").is_empty());
        assert_eq!(meta_value(&db, "item_ident_seq"), Some(max_change_seq(&db).to_string()));
        assert_eq!(meta_value(&db, "item_ident_fp").as_deref(), Some("2"));

        // An unchanged library returns without touching the table.
        add_sentinel(&db);
        sync_item_ident(&db).unwrap();
        assert!(has_sentinel(&db));
    }

    #[test]
    fn item_ident_catches_up_from_the_change_log_without_rebuilding() {
        let db = open_mem();
        lookup_item(
            &db,
            "ITEMAAAA",
            json!({ "itemType": "journalArticle", "title": "A", "DOI": "10.1/a" }),
        );
        sync_item_ident(&db).unwrap();
        assert_eq!(ident_for(&db, "ITEMAAAA"), vec![pair(KIND_DOI, "10.1/a")]);

        // A sentinel row that a full rebuild would delete proves the catch-ups below are partial.
        add_sentinel(&db);
        lookup_item(
            &db,
            "ITEMBBBB",
            json!({ "itemType": "journalArticle", "title": "B", "DOI": "10.1/b" }),
        );
        patch_item(&db, "ITEMAAAA", &obj(json!({ "DOI": "10.1/a2" }))).unwrap();
        sync_item_ident(&db).unwrap();
        assert_eq!(ident_for(&db, "ITEMAAAA"), vec![pair(KIND_DOI, "10.1/a2")]);
        assert_eq!(ident_for(&db, "ITEMBBBB"), vec![pair(KIND_DOI, "10.1/b")]);
        assert_eq!(meta_value(&db, "item_ident_seq"), Some(max_change_seq(&db).to_string()));

        patch_item(&db, "ITEMAAAA", &obj(json!({ "deleted": 1 }))).unwrap();
        sync_item_ident(&db).unwrap();
        assert!(ident_for(&db, "ITEMAAAA").is_empty());

        patch_item(&db, "ITEMAAAA", &obj(json!({ "deleted": 0 }))).unwrap();
        sync_item_ident(&db).unwrap();
        assert_eq!(ident_for(&db, "ITEMAAAA"), vec![pair(KIND_DOI, "10.1/a2")]);

        db.execute("DELETE FROM items WHERE key = 'ITEMAAAA'", &[]).unwrap();
        sync_item_ident(&db).unwrap();
        assert!(ident_for(&db, "ITEMAAAA").is_empty());
        assert_eq!(ident_for(&db, "ITEMBBBB"), vec![pair(KIND_DOI, "10.1/b")]);
        assert!(has_sentinel(&db));
    }

    #[test]
    fn item_ident_rebuilds_after_writes_that_bypass_or_outlive_the_change_log() {
        let db = open_mem();
        lookup_item(
            &db,
            "ITEMAAAA",
            json!({ "itemType": "journalArticle", "title": "A", "DOI": "10.1/a" }),
        );
        sync_item_ident(&db).unwrap();

        // A write the triggers did not log: only the item fingerprint notices it.
        add_sentinel(&db);
        db.execute("INSERT OR REPLACE INTO change_ctx(name, value) VALUES('nolog', '1')", &[]).unwrap();
        insert_raw_item(&db, "ITEMBBBB", json!({ "title": "B", "DOI": "10.1/b" }));
        db.execute("DELETE FROM change_ctx WHERE name = 'nolog'", &[]).unwrap();
        sync_item_ident(&db).unwrap();
        assert!(!has_sentinel(&db));
        assert_eq!(ident_for(&db, "ITEMBBBB"), vec![pair(KIND_DOI, "10.1/b")]);
        assert_eq!(lookup_key(&db, &LookupItemQuery { doi: Some("10.1/b"), ..Default::default() }).as_deref(), Some("ITEMBBBB"));

        // A fully pruned log leaves nothing to replay.
        add_sentinel(&db);
        lookup_item(
            &db,
            "ITEMCCCC",
            json!({ "itemType": "journalArticle", "title": "C", "DOI": "10.1/c" }),
        );
        db.execute("DELETE FROM change_log", &[]).unwrap();
        sync_item_ident(&db).unwrap();
        assert!(!has_sentinel(&db));
        assert_eq!(ident_for(&db, "ITEMCCCC"), vec![pair(KIND_DOI, "10.1/c")]);
        assert_eq!(meta_value(&db, "item_ident_seq").as_deref(), Some("0"));

        // New entries after a prune carry sequence numbers far above the stored one: the gap
        // is detected and the index is rebuilt instead of trusting a partial log.
        add_sentinel(&db);
        lookup_item(
            &db,
            "ITEMDDDD",
            json!({ "itemType": "journalArticle", "title": "D", "DOI": "10.1/d" }),
        );
        sync_item_ident(&db).unwrap();
        assert!(!has_sentinel(&db));
        assert_eq!(ident_for(&db, "ITEMDDDD"), vec![pair(KIND_DOI, "10.1/d")]);
        assert_eq!(meta_value(&db, "item_ident_seq"), Some(max_change_seq(&db).to_string()));
    }

    #[test]
    fn find_existing_by_identifiers_returns_live_candidates_of_one_library_oldest_first() {
        use crate::db::item_ident::{KIND_ISBN, KIND_PMCID};
        let db = open_mem();
        let group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 8,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        lookup_item(
            &db,
            "FIRST001",
            json!({ "itemType": "journalArticle", "title": "First", "DOI": "10.1/shared" }),
        );
        lookup_item(
            &db,
            "SECOND01",
            json!({ "itemType": "book", "title": "Second", "extra": "DOI: 10.1/shared\nPMID: 77" }),
        );
        lookup_item(
            &db,
            "THIRD001",
            json!({ "itemType": "journalArticle", "title": "Third", "DOI": "10.1/shared" }),
        );
        patch_item(&db, "THIRD001", &obj(json!({ "deleted": 1 }))).unwrap();
        create_item(
            &db,
            &obj(json!({ "itemType": "journalArticle", "title": "Group copy", "DOI": "10.1/shared" })),
            Some(group.id),
            Default::default(),
        )
        .unwrap();
        insert_raw_item(
            &db,
            "ISBNITEM",
            json!({ "title": "isbn", "ISBN": "9780306406157", "extra": "PMCID: PMC5" }),
        );

        let keys = |ids: &[(&str, &str)], library_id: i64| {
            find_existing_by_identifiers(&db, library_id, ids).unwrap()
        };
        assert_eq!(keys(&[(KIND_DOI, "10.1/shared")], USER_LIBRARY), vec!["FIRST001", "SECOND01"]);
        // Several identifiers reaching the same item report it once, in database order.
        assert_eq!(
            keys(&[(KIND_PMID, "77"), (KIND_DOI, "10.1/shared")], USER_LIBRARY),
            vec!["FIRST001", "SECOND01"]
        );
        assert_eq!(keys(&[(KIND_PMID, "77")], USER_LIBRARY), vec!["SECOND01"]);
        assert_eq!(keys(&[(KIND_ISBN, "9780306406157")], USER_LIBRARY), vec!["ISBNITEM"]);
        assert_eq!(keys(&[(KIND_PMCID, "PMC5")], USER_LIBRARY), vec!["ISBNITEM"]);
        assert_eq!(keys(&[(KIND_DOI, "10.1/shared")], group.id).len(), 1);
        assert!(keys(&[], USER_LIBRARY).is_empty());
        assert!(keys(&[(KIND_DOI, "10.9/none")], USER_LIBRARY).is_empty());
    }

    #[test]
    fn lookup_falls_back_to_the_scan_when_the_index_cannot_be_written() {
        let db = open_mem();
        lookup_item(
            &db,
            "RDONLY01",
            json!({ "itemType": "journalArticle", "title": "Read only", "DOI": "10.1/ro" }),
        );
        db.execute_batch("PRAGMA query_only = ON;").unwrap();
        let q = LookupItemQuery { doi: Some("10.1/ro"), ..Default::default() };
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("RDONLY01"));
        assert!(!ident_table_exists(&db));

        db.execute_batch("PRAGMA query_only = OFF;").unwrap();
        assert_eq!(lookup_key(&db, &q).as_deref(), Some("RDONLY01"));
        assert!(ident_table_exists(&db));
    }

    #[test]
    fn set_items_deleted_batches_updates_and_reports_metadata() {
        let db = build_fixture();
        let mut note_map = Map::new();
        note_map.insert("itemType".into(), json!("note"));
        note_map.insert("parentItem".into(), json!("AAAAAAA1"));
        note_map.insert("note".into(), json!("<p>child note</p>"));
        let child_note =
            create_item(&db, &note_map, None, CreateItemOptions::default()).unwrap();
        let child_key = child_note.data["key"].as_str().unwrap().to_owned();

        add_tags(&db, "BBBBBBB2", &["TagOne".into()]).unwrap();

        let changes = set_items_deleted(
            &db,
            &[
                child_key.clone(),
                "BBBBBBB2".to_owned(),
                "MISSING1".to_owned(),
                child_key.clone(),
            ],
            true,
        )
        .unwrap();
        assert_eq!(changes.len(), 2);

        let child_chg = changes.iter().find(|c| c.key == child_key).unwrap();
        assert_eq!(child_chg.item_type, "note");
        assert_eq!(child_chg.parent_key.as_deref(), Some("AAAAAAA1"));
        assert!(!child_chg.was_deleted);
        assert!(child_chg.collections.is_empty());
        assert!(!child_chg.had_tags);

        let top_chg = changes.iter().find(|c| c.key == "BBBBBBB2").unwrap();
        assert!(top_chg.parent_key.is_none());
        assert!(!top_chg.was_deleted);
        assert!(top_chg.had_tags);

        // Child note is marked deleted in DB and excluded from parent's children.
        let parent_det = get_item_detail(&db, "AAAAAAA1").unwrap().unwrap();
        assert!(!parent_det.children.iter().any(|c| c.key == child_key));
        let child_det = get_item_detail(&db, &child_key).unwrap().unwrap();
        assert_eq!(child_det.data.get("deleted"), Some(&Value::from(1)));

        // Restoring flips was_deleted = true and removes "deleted" from JSON.
        let restored = set_items_deleted(&db, &[child_key.clone()], false).unwrap();
        assert_eq!(restored.len(), 1);
        assert!(restored[0].was_deleted);
        let child_det = get_item_detail(&db, &child_key).unwrap().unwrap();
        assert!(child_det.data.get("deleted").is_none());
        let parent_det = get_item_detail(&db, "AAAAAAA1").unwrap().unwrap();
        assert!(parent_det.children.iter().any(|c| c.key == child_key));
    }

    #[test]
    fn summarize_excludes_linked_url_from_primary_attachment_but_keeps_html_snapshot() {
        let db = build_fixture();
        // Attach a linked_url (text/html, no file) to BBBBBBB2: should NOT become primary_attachment.
        let mut link = Map::new();
        link.insert("itemType".into(), json!("attachment"));
        link.insert("parentItem".into(), json!("BBBBBBB2"));
        link.insert("linkMode".into(), json!("linked_url"));
        link.insert("title".into(), json!("PubMed entry"));
        link.insert("contentType".into(), json!("text/html"));
        link.insert("url".into(), json!("https://pubmed.ncbi.nlm.nih.gov/12345/"));
        create_item(&db, &link, None, CreateItemOptions::default()).unwrap();

        let listed = list_items(&db, &ListOptions::default()).unwrap();
        let b = listed.items.iter().find(|i| i.key == "BBBBBBB2").unwrap();
        assert_eq!(b.attachment_count, 1);
        assert!(
            b.primary_attachment.is_none(),
            "linked_url text/html should not be selected as primary_attachment"
        );

        // Attach a real imported_url HTML snapshot to BBBBBBB2: SHOULD become primary_attachment.
        let mut snap = Map::new();
        snap.insert("itemType".into(), json!("attachment"));
        snap.insert("parentItem".into(), json!("BBBBBBB2"));
        snap.insert("linkMode".into(), json!("imported_url"));
        snap.insert("title".into(), json!("Snapshot"));
        snap.insert("contentType".into(), json!("text/html"));
        snap.insert("filename".into(), json!("index.html"));
        let created = create_item(&db, &snap, None, CreateItemOptions::default()).unwrap();
        let snap_key = created.data["key"].as_str().unwrap().to_owned();

        let listed = list_items(&db, &ListOptions::default()).unwrap();
        let b = listed.items.iter().find(|i| i.key == "BBBBBBB2").unwrap();
        assert_eq!(b.attachment_count, 2);
        let pa = b.primary_attachment.as_ref().expect("snapshot primary");
        assert_eq!(pa.key, snap_key);
        assert_eq!(pa.content_type, "text/html");
    }

    #[test]
    fn summarize_primary_attachment_path_equivalence_and_json_wire_invariance() {
        let db = open_mem();

        let add_parent = |key: &str, title: &str| {
            create_with_key(
                &db,
                json!({
                    "itemType": "journalArticle",
                    "title": title,
                    "date": "2024"
                }),
                key,
            );
        };
        let add_att = |parent: &str,
                       att_key: &str,
                       link_mode: &str,
                       ct: &str,
                       raw_path: Option<&str>| {
            create_with_key(
                &db,
                json!({
                    "itemType": "attachment",
                    "parentItem": parent,
                    "linkMode": link_mode,
                    "title": att_key,
                    "contentType": ct,
                    "url": "https://example.org/item"
                }),
                att_key,
            );
            let path_val = raw_path
                .map(|p| SqlValue::Text(p.to_owned()))
                .unwrap_or(SqlValue::Null);
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[path_val, SqlValue::Text(att_key.to_owned())],
            )
            .unwrap();
        };

        // 1. Primary application/pdf beats epub/html and carries exact host path in-process.
        add_parent("PARPDF22", "PDF Primary");
        add_att(
            "PARPDF22",
            "ATTHTM22",
            "imported_url",
            "text/html",
            Some("storage:snap.html"),
        );
        add_att(
            "PARPDF22",
            "ATTEPB22",
            "imported_file",
            "application/epub+zip",
            Some("storage:book.epub"),
        );
        add_att(
            "PARPDF22",
            "ATTPDF22",
            "linked_file",
            "application/pdf",
            Some("/host/secret/alpha.pdf"),
        );

        // 2. Primary application/epub+zip beats html and carries attachments:<rel> hint.
        add_parent("PAREPB33", "EPUB Primary");
        add_att(
            "PAREPB33",
            "ATTHTM33",
            "imported_url",
            "text/html",
            Some("storage:other.html"),
        );
        add_att(
            "PAREPB33",
            "ATTEPB33",
            "linked_file",
            "application/epub+zip",
            Some("attachments:books/beta.epub"),
        );

        // 3. Primary text/html selected even when a linked_url PDF is also present (linked_url excluded).
        add_parent("PARHTM44", "HTML Primary");
        add_att(
            "PARHTM44",
            "ATTLNK44",
            "linked_url",
            "application/pdf",
            Some("/excluded/linked_url.pdf"),
        );
        add_att(
            "PARHTM44",
            "ATTHTM44",
            "imported_url",
            "text/html",
            Some("storage:index.html"),
        );

        // 4. Only linked_url attachments -> primary_attachment must be None.
        add_parent("PARLNK55", "Linked URL Only");
        add_att(
            "PARLNK55",
            "ATTLNK55",
            "linked_url",
            "application/pdf",
            Some("/excluded/only_link.pdf"),
        );

        // 5. Empty string and NULL attachments.path both normalize to None in PrimaryAttachment.path.
        add_parent("PAREMP66", "Empty Path Primary");
        add_att("PAREMP66", "ATTEMP66", "imported_file", "application/pdf", Some(""));
        add_parent("PARNUL77", "Null Path Primary");
        add_att("PARNUL77", "ATTNUL77", "imported_file", "application/pdf", None);

        let listed = list_items(&db, &ListOptions::default()).unwrap();
        let expected: [(&str, Option<(&str, &str, Option<&str>)>); 6] = [
            (
                "PARPDF22",
                Some(("ATTPDF22", "application/pdf", Some("/host/secret/alpha.pdf"))),
            ),
            (
                "PAREPB33",
                Some((
                    "ATTEPB33",
                    "application/epub+zip",
                    Some("attachments:books/beta.epub"),
                )),
            ),
            (
                "PARHTM44",
                Some(("ATTHTM44", "text/html", Some("storage:index.html"))),
            ),
            ("PARLNK55", None),
            ("PAREMP66", Some(("ATTEMP66", "application/pdf", None))),
            ("PARNUL77", Some(("ATTNUL77", "application/pdf", None))),
        ];

        for (parent_key, exp) in expected {
            let summary = listed
                .items
                .iter()
                .find(|it| it.key == parent_key)
                .expect("missing summary for parent item");
            match exp {
                None => {
                    assert!(
                        summary.primary_attachment.is_none(),
                        "{parent_key} must not select linked_url as primary_attachment"
                    );
                }
                Some((exp_att_key, exp_ct, exp_path)) => {
                    let pa = summary
                        .primary_attachment
                        .as_ref()
                        .expect("expected primary_attachment");
                    assert_eq!(pa.key, exp_att_key);
                    assert_eq!(pa.content_type, exp_ct);
                    assert_eq!(pa.path.as_deref(), exp_path);

                    // Wire JSON must omit `path` completely and never leak host paths.
                    let wire_val = serde_json::to_value(summary).unwrap();
                    let pa_obj = wire_val
                        .get("primaryAttachment")
                        .and_then(Value::as_object)
                        .expect("primaryAttachment JSON object");
                    assert_eq!(
                        pa_obj.len(),
                        2,
                        "primaryAttachment must serialize only key and contentType"
                    );
                    assert_eq!(pa_obj.get("key").and_then(Value::as_str), Some(exp_att_key));
                    assert_eq!(
                        pa_obj.get("contentType").and_then(Value::as_str),
                        Some(exp_ct)
                    );
                    assert!(
                        pa_obj.get("path").is_none(),
                        "primaryAttachment JSON must omit path"
                    );

                    if let Some(raw_p) = exp_path {
                        let wire_str = serde_json::to_string(summary).unwrap();
                        assert!(
                            !wire_str.contains(raw_p),
                            "wire JSON must never leak raw attachment path {raw_p:?}"
                        );
                    }

                    // Deserializing wire JSON (even with an injected `path` key) keeps `path == None`.
                    let mut injected = wire_val.clone();
                    if let Some(obj) = injected
                        .get_mut("primaryAttachment")
                        .and_then(Value::as_object_mut)
                    {
                        obj.insert(
                            "path".into(),
                            Value::String("/injected/host/path.pdf".into()),
                        );
                    }
                    let roundtrip: ItemSummary = serde_json::from_value(injected).unwrap();
                    assert_eq!(
                        roundtrip
                            .primary_attachment
                            .as_ref()
                            .and_then(|p| p.path.as_deref()),
                        None
                    );
                }
            }
        }
    }

    #[test]
    fn multi_tag_and_filter_exact_total_and_pagination() {
        let db = open_mem();
        create_with_key(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Alpha Only A",
                "date": "2021",
                "tags": [{ "tag": "A" }]
            }),
            "TAGIT001",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Beta Only B",
                "date": "2022",
                "tags": [{ "tag": "B" }]
            }),
            "TAGIT002",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Gamma Both AB",
                "date": "2023",
                "tags": [{ "tag": "A" }, { "tag": "B" }]
            }),
            "TAGIT003",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Delta All ABC",
                "date": "2024",
                "tags": [{ "tag": "A" }, { "tag": "B" }, { "tag": "C" }]
            }),
            "TAGIT004",
        );
        create_with_key(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Epsilon Only C",
                "date": "2025",
                "tags": [{ "tag": "C" }]
            }),
            "TAGIT005",
        );

        // Multi-tag AND ("A" AND "B") with pagination: exact total = 2, sorted by title asc.
        let page1 = list_items(
            &db,
            &ListOptions {
                tags: Some(vec!["A".into(), "B".into()]),
                sort: Some("title".into()),
                dir: Some("asc".into()),
                limit: Some(1),
                offset: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(page1.total, 2);
        assert_eq!(page1.items.len(), 1);
        assert_eq!(page1.items[0].key, "TAGIT004");

        let page2 = list_items(
            &db,
            &ListOptions {
                tags: Some(vec!["A".into(), "B".into()]),
                sort: Some("title".into()),
                dir: Some("asc".into()),
                limit: Some(1),
                offset: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(page2.total, 2);
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].key, "TAGIT003");

        // Duplicate entries in `tags` are deduplicated so `["A", "A"]` behaves like single-tag `"A"`.
        let only_a = list_items(
            &db,
            &ListOptions {
                tags: Some(vec!["A".into(), "A".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(only_a.total, 3);

        // Three-tag AND narrows to the single item carrying A, B, and C.
        let all_three = list_items(
            &db,
            &ListOptions {
                tags: Some(vec!["A".into(), "B".into(), "C".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all_three.total, 1);
        assert_eq!(all_three.items[0].key, "TAGIT004");

        // Non-matching tag combination returns 0 items and total = 0.
        let none = list_items(
            &db,
            &ListOptions {
                tags: Some(vec!["A".into(), "MISSING".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(none.total, 0);
        assert!(none.items.is_empty());

        // Group counts respect multi-tag AND filtering.
        let grp = list_item_groups(
            &db,
            "year",
            Some("desc"),
            &ListOptions {
                tags: Some(vec!["A".into(), "B".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            grp.groups,
            vec![
                ItemGroup {
                    value: Some("2024".into()),
                    count: 1,
                },
                ItemGroup {
                    value: Some("2023".into()),
                    count: 1,
                },
            ]
        );
    }

    #[test]
    fn patch_item_in_tx_commits_and_rolls_back_atomically() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let make = |title: &str| {
            let mut m = Map::new();
            m.insert("itemType".into(), json!("journalArticle"));
            m.insert("title".into(), json!(title));
            create_item(&db, &m, Some(USER_LIBRARY), CreateItemOptions::default())
                .unwrap()
                .data["key"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let k1 = make("First");
        let k2 = make("Second");

        // Error on second patch inside one transaction rolls back the first item too.
        let mut ok_patch = Map::new();
        ok_patch.insert("title".into(), json!("Updated First"));
        let res = in_tx(&db, || {
            patch_item_in_tx(&db, &k1, &ok_patch, Some("2026-01-01T00:00:00Z"))?;
            patch_item_in_tx(&db, "MISSING1", &ok_patch, Some("2026-01-01T00:00:00Z"))?;
            Ok(())
        });
        assert!(res.is_err());
        assert_eq!(
            get_item_detail(&db, &k1).unwrap().unwrap().data["title"].as_str(),
            Some("First")
        );

        // Committing patches both items without nesting transactions.
        let mut p2 = Map::new();
        p2.insert("title".into(), json!("Updated Second"));
        in_tx(&db, || {
            patch_item_in_tx(&db, &k1, &ok_patch, Some("2026-01-01T00:00:00Z"))?;
            patch_item_in_tx(&db, &k2, &p2, Some("2026-01-01T00:00:00Z"))?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            get_item_detail(&db, &k1).unwrap().unwrap().data["title"].as_str(),
            Some("Updated First")
        );
        assert_eq!(
            get_item_detail(&db, &k2).unwrap().unwrap().data["title"].as_str(),
            Some("Updated Second")
        );
    }

    fn raw_item_json(db: &RusqliteBackend, key: &str) -> (String, String) {
        let rows = db
            .query_rows(
                "SELECT data, date_modified FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap();
        let r = &rows[0];
        (
            r.get_str("data").unwrap().to_owned(),
            r.get_str("date_modified").unwrap().to_owned(),
        )
    }

    fn make_item(db: &RusqliteBackend, key: &str, lib: i64, data: Value) {
        let raw = serde_json::to_string(&data).unwrap();
        db.execute(
            "INSERT INTO items (key, item_type, title, data, library_id, date_added, date_modified)
             VALUES (?, 'journalArticle', ?, ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(data["title"].as_str().unwrap_or("").to_owned()),
                SqlValue::Text(raw),
                SqlValue::Integer(lib),
            ],
        )
        .unwrap();
    }

    #[test]
    fn relate_and_unrelate_items_match_pairwise_json_and_preserve_outside_relations() {
        let fixed_ts = "2026-05-01T12:00:00Z";
        let setup = || -> (RusqliteBackend, Vec<String>, String) {
            let db = open_mem();
            // Fix library_key so both databases emit identical URIs.
            db.execute(
                "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', 'FIXEDKEY')",
                &[],
            )
            .unwrap();
            let base = "http://zotero.org/users/local/FIXEDKEY/items";
            let keys: Vec<String> = ["AAAA0001", "BBBB0002", "CCCC0003", "DDDD0004"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            let outside = "XXXX9999".to_owned();
            // A already links to outside + B (array). Keep an unrelated predicate dc:replaces.
            make_item(
                &db,
                &keys[0],
                USER_LIBRARY,
                json!({
                    "key": keys[0],
                    "itemType": "journalArticle",
                    "title": "A",
                    "relations": {
                        "dc:relation": [format!("{base}/{outside}"), format!("{base}/{}", keys[1])],
                        "dc:replaces": "http://example.org/legacy"
                    },
                    "dateModified": "2026-01-01T00:00:00Z"
                }),
            );
            // B links to A only (single string).
            make_item(
                &db,
                &keys[1],
                USER_LIBRARY,
                json!({
                    "key": keys[1],
                    "itemType": "journalArticle",
                    "title": "B",
                    "relations": { "dc:relation": format!("{base}/{}", keys[0]) },
                    "dateModified": "2026-01-01T00:00:00Z"
                }),
            );
            // C has empty relations.
            make_item(
                &db,
                &keys[2],
                USER_LIBRARY,
                json!({
                    "key": keys[2],
                    "itemType": "journalArticle",
                    "title": "C",
                    "relations": {},
                    "dateModified": "2026-01-01T00:00:00Z"
                }),
            );
            // D has one-way link to outside (single string).
            make_item(
                &db,
                &keys[3],
                USER_LIBRARY,
                json!({
                    "key": keys[3],
                    "itemType": "journalArticle",
                    "title": "D",
                    "relations": { "dc:relation": format!("{base}/{outside}") },
                    "dateModified": "2026-01-01T00:00:00Z"
                }),
            );
            make_item(
                &db,
                &outside,
                USER_LIBRARY,
                json!({
                    "key": outside,
                    "itemType": "journalArticle",
                    "title": "Outside",
                    "relations": { "dc:relation": [format!("{base}/{}", keys[0]), format!("{base}/{}", keys[3])] },
                    "dateModified": "2026-01-01T00:00:00Z"
                }),
            );
            (db, keys, outside)
        };

        let (db_old, keys, outside) = setup();
        let (db_new, _, _) = setup();

        // Old pairwise relate
        for i in 0..keys.len() - 1 {
            add_related_at(&db_old, &keys[i], &keys[i + 1..], Some(fixed_ts)).unwrap();
        }
        // New batch relate
        let changed = change_related_group_at(&db_new, &keys, true, Some(fixed_ts)).unwrap();
        // A<->B already existed in both directions, so it must NOT be reported as changed.
        assert!(!changed.contains(&(keys[0].clone(), keys[1].clone())));
        assert_eq!(changed.len(), 5);

        for k in keys.iter().chain(std::iter::once(&outside)) {
            assert_eq!(
                raw_item_json(&db_new, k),
                raw_item_json(&db_old, k),
                "stored JSON mismatch for {k} after relate"
            );
        }

        // Calling relate again changes nothing and does not touch dateModified.
        let later_ts = "2026-06-01T00:00:00Z";
        assert!(change_related_group_at(&db_new, &keys, true, Some(later_ts)).unwrap().is_empty());
        assert_eq!(raw_item_json(&db_new, &keys[0]).1, fixed_ts);

        // Old pairwise unrelate vs new batch unrelate
        let unrel_ts = "2026-07-01T00:00:00Z";
        for i in 0..keys.len() - 1 {
            remove_related_at(&db_old, &keys[i], &keys[i + 1..], Some(unrel_ts)).unwrap();
        }
        let removed = change_related_group_at(&db_new, &keys, false, Some(unrel_ts)).unwrap();
        assert_eq!(removed.len(), 6);
        for k in keys.iter().chain(std::iter::once(&outside)) {
            assert_eq!(
                raw_item_json(&db_new, k),
                raw_item_json(&db_old, k),
                "stored JSON mismatch for {k} after unrelate"
            );
        }
        // Single remaining link to outside must collapse back to a string, and dc:replaces kept.
        let a_data: Value = serde_json::from_str(&raw_item_json(&db_new, &keys[0]).0).unwrap();
        assert!(a_data["relations"]["dc:relation"].is_string());
        assert_eq!(a_data["relations"]["dc:replaces"], "http://example.org/legacy");
        assert!(raw_item_json(&db_new, &keys[2]).0.contains("\"relations\":{}"));

        // Unrelating again reports no changes and leaves dateModified alone.
        assert!(change_related_group_at(&db_new, &keys, false, Some("2026-08-01T00:00:00Z")).unwrap().is_empty());
        assert_eq!(raw_item_json(&db_new, &keys[0]).1, unrel_ts);
    }

    #[test]
    fn relate_completes_one_directional_link_without_touching_existing_side() {
        let db = open_mem();
        db.execute(
            "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', 'ONEWAY01')",
            &[],
        )
        .unwrap();
        let base = "http://zotero.org/users/local/ONEWAY01/items";
        let a = "ONEWAY0A".to_owned();
        let b = "ONEWAY0B".to_owned();
        make_item(
            &db,
            &a,
            USER_LIBRARY,
            json!({
                "key": a,
                "itemType": "journalArticle",
                "title": "A",
                "relations": { "dc:relation": format!("{base}/{b}") },
                "dateModified": "2026-01-01T00:00:00Z"
            }),
        );
        make_item(
            &db,
            &b,
            USER_LIBRARY,
            json!({
                "key": b,
                "itemType": "journalArticle",
                "title": "B",
                "relations": {},
                "dateModified": "2026-01-01T00:00:00Z"
            }),
        );

        let changed = change_related_group_at(&db, &[a.clone(), b.clone()], true, Some("2026-02-02T00:00:00Z")).unwrap();
        assert_eq!(changed, vec![(a.clone(), b.clone())]);
        assert_eq!(raw_item_json(&db, &a).1, "2026-01-01T00:00:00Z", "existing side must not be rewritten");
        assert_eq!(raw_item_json(&db, &b).1, "2026-02-02T00:00:00Z");
        let b_data: Value = serde_json::from_str(&raw_item_json(&db, &b).0).unwrap();
        assert_eq!(b_data["relations"]["dc:relation"], format!("{base}/{a}"));
    }

    #[test]
    fn relate_and_unrelate_validate_library_missing_readonly_and_rollback() {
        use crate::db::libraries::{GroupInfo, upsert_group_library};

        let db = open_mem();
        let u1 = "VALUSR01".to_owned();
        let u2 = "VALUSR02".to_owned();
        let g1 = "VALGRP01".to_owned();
        make_item(&db, &u1, USER_LIBRARY, json!({"key": u1, "itemType": "book", "title": "U1", "relations": {}}));
        make_item(&db, &u2, USER_LIBRARY, json!({"key": u2, "itemType": "book", "title": "U2", "relations": {}}));

        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 777,
                name: "RO Group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        let g2 = "VALGRP02".to_owned();
        make_item(&db, &g1, g.id, json!({"key": g1, "itemType": "book", "title": "G1", "relations": {}}));
        make_item(&db, &g2, g.id, json!({"key": g2, "itemType": "book", "title": "G2", "relations": {}}));

        let http_status = |e: CoreError| match e {
            CoreError::Http { status, .. } => status,
            other => panic!("expected Http error, got {other:?}"),
        };

        // Missing item fails without modifying u1.
        let err = relate_items(&db, &[u1.clone(), "NOPE0000".into()]).unwrap_err();
        assert_eq!(http_status(err), 404);
        assert_eq!(raw_item_json(&db, &u1).1, "2026-01-01T00:00:00Z");

        // Cross-library relate fails without modifying either item.
        let err = relate_items(&db, &[u1.clone(), g1.clone()]).unwrap_err();
        assert_eq!(http_status(err), 400);
        assert_eq!(raw_item_json(&db, &u1).1, "2026-01-01T00:00:00Z");

        // Read-only library rejects both relate and unrelate.
        assert_eq!(http_status(relate_items(&db, &[g1.clone(), g2.clone()]).unwrap_err()), 403);
        assert_eq!(http_status(unrelate_items(&db, &[g1.clone(), g2.clone()]).unwrap_err()), 403);

        // Mid-transaction failure rolls back the first item's update.
        db.execute(
            "CREATE TRIGGER fail_u2 BEFORE UPDATE ON items WHEN NEW.key = 'VALUSR02'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
            &[],
        )
        .unwrap();
        assert!(relate_items(&db, &[u1.clone(), u2.clone()]).is_err());
        assert_eq!(raw_item_json(&db, &u1).1, "2026-01-01T00:00:00Z", "u1 must roll back");
        assert!(raw_item_json(&db, &u1).0.contains("\"relations\":{}"));
        db.execute("DROP TRIGGER fail_u2", &[]).unwrap();

        // apply_related_pairs rolls back cleanly too.
        db.execute(
            "CREATE TRIGGER fail_u2 BEFORE UPDATE ON items WHEN NEW.key = 'VALUSR02'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
            &[],
        )
        .unwrap();
        assert!(apply_related_pairs(&db, &[(u1.clone(), u2.clone())], true).is_err());
        assert_eq!(raw_item_json(&db, &u1).1, "2026-01-01T00:00:00Z");
        db.execute("DROP TRIGGER fail_u2", &[]).unwrap();

        // apply_related_pairs add + remove works in one tx.
        apply_related_pairs(&db, &[(u1.clone(), u2.clone())], true).unwrap();
        assert_eq!(items_relating_to(&db, &u1).unwrap(), vec![u2.clone()]);
        apply_related_pairs(&db, &[(u1.clone(), u2.clone())], false).unwrap();
        assert!(items_relating_to(&db, &u1).unwrap().is_empty());
    }

    #[test]
    fn unrelate_large_selection_with_few_links() {
        let db = open_mem();
        let n = 12_000usize;
        let mut keys = Vec::with_capacity(n);
        in_tx(&db, || {
            for i in 0..n {
                let k = format!("LG{i:06}");
                let data = format!(r#"{{"key":"{k}","itemType":"book","title":"P{i}","relations":{{}}}}"#);
                db.execute(
                    "INSERT INTO items (key, item_type, title, data, library_id, date_added, date_modified)
                     VALUES (?, 'book', ?, ?, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    &[
                        SqlValue::Text(k.clone()),
                        SqlValue::Text(format!("P{i}")),
                        SqlValue::Text(data),
                    ],
                )?;
                keys.push(k);
            }
            Ok(())
        })
        .unwrap();

        for i in 0..5 {
            add_related(&db, &keys[i], std::slice::from_ref(&keys[i + 5000])).unwrap();
        }
        let changed = unrelate_items(&db, &keys).unwrap();
        assert_eq!(changed.len(), 5);
        for i in 0..5 {
            assert!(items_relating_to(&db, &keys[i]).unwrap().is_empty());
            assert_eq!(changed[i], (keys[i].clone(), keys[i + 5000].clone()));
        }
        // Unlinked item must never be rewritten.
        assert_eq!(raw_item_json(&db, &keys[100]).1, "2026-01-01T00:00:00Z");
    }
}
