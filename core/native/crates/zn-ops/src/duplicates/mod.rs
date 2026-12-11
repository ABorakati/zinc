//! Duplicate detection & merging (exact parity with `core/src/duplicates/{detect,merge}.ts`).
//! Operates purely over `SqlBackend` + `zn_base::schema` + `zn_db::migrations::DUPLICATES_SCHEMA_SQL`,
//! compiling cleanly for both native and `wasm32-unknown-unknown`.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use zn_base::error::{CoreError, CoreResult};
use crate::maintenance::{
    USER_LIBRARY, assert_writable, change_related_in_tx, default_now_iso, derive_columns,
    index_item, items_relating_to, library_of_collection, library_of_item, library_uri_bases,
    relation_uris_from_map, resolve_stored_path, uri_key, with_tx,
};
use zn_db::migrations::DUPLICATES_SCHEMA_SQL;
use zn_base::schema::{convert_item_type, has_item_type};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

// -----------------------------------------------------------------------------
// Types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuplicateReason {
    Doi,
    Isbn,
    Title,
}

impl DuplicateReason {
    fn priority(self) -> u8 {
        match self {
            Self::Doi => 3,
            Self::Isbn => 2,
            Self::Title => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSet {
    pub keys: Vec<String>,
    pub reason: DuplicateReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creators_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateList {
    pub sets: Vec<DuplicateSet>,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DetectOptions {
    pub include_summary: bool,
    pub library: Option<i64>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemTagEntry {
    pub tag: String,
    #[serde(rename = "type")]
    pub tag_type: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedItemSummary {
    pub key: String,
    pub item_type: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDetail {
    pub data: Map<String, Value>,
    pub children: Vec<ChildSummary>,
    pub collections: Vec<String>,
    pub tags: Vec<ItemTagEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related: Option<Vec<RelatedItemSummary>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSetDetails {
    pub items: Vec<ItemDetail>,
    pub default_master_key: String,
    pub differing_fields: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeDuplicatesInput {
    pub master_key: Option<String>,
    pub other_keys: Vec<String>,
    #[serde(default)]
    pub field_choices: BTreeMap<String, String>,
}

// -----------------------------------------------------------------------------
// Schema & normalization (`core/src/duplicates/detect.ts`)
// -----------------------------------------------------------------------------

pub fn ensure_duplicates_schema(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute_batch(DUPLICATES_SCHEMA_SQL)
}

pub fn strip_diacritics(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfd() {
        if ('\u{0300}'..='\u{036f}').contains(&c) {
            continue;
        }
        match c {
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' => out.push('d'),
            'ð' => out.push('d'),
            'þ' => out.push_str("th"),
            _ => out.push(c),
        }
    }
    out
}

fn strip_script_and_style(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut pos = 0usize;
    while pos < s.len() {
        let rest_lower = &lower[pos..];
        let next_script = rest_lower.find("<script");
        let next_style = rest_lower.find("<style");
        let (rel, tag) = match (next_script, next_style) {
            (Some(a), Some(b)) => {
                if a <= b {
                    (a, "script")
                } else {
                    (b, "style")
                }
            }
            (Some(a), None) => (a, "script"),
            (None, Some(b)) => (b, "style"),
            (None, None) => {
                out.push_str(&s[pos..]);
                break;
            }
        };
        let open_start = pos + rel;
        out.push_str(&s[pos..open_start]);
        let close_pat = format!("</{tag}>");
        if let Some(close_rel) = lower[open_start..].find(&close_pat) {
            out.push(' ');
            pos = open_start + close_rel + close_pat.len();
        } else {
            // Unclosed tag: emit rest as-is (same as JS regex not matching without </tag>)
            out.push_str(&s[open_start..]);
            break;
        }
    }
    out
}

fn strip_angle_tags(s: &str) -> String {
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

fn decode_html_entities_detect(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let tail = &s[i..];
            if tail.len() >= 6 && tail[..6].eq_ignore_ascii_case("&nbsp;") {
                out.push(' ');
                i += 6;
                continue;
            }
            if tail.len() >= 5 && tail[..5].eq_ignore_ascii_case("&amp;") {
                out.push('&');
                i += 5;
                continue;
            }
            if tail.len() >= 4 && tail[..4].eq_ignore_ascii_case("&lt;") {
                out.push('<');
                i += 4;
                continue;
            }
            if tail.len() >= 4 && tail[..4].eq_ignore_ascii_case("&gt;") {
                out.push('>');
                i += 4;
                continue;
            }
            if tail.len() >= 6 && tail[..6].eq_ignore_ascii_case("&quot;") {
                out.push('"');
                i += 6;
                continue;
            }
            if tail.starts_with("&#") {
                let mut j = 2;
                while j < tail.len() && tail.as_bytes()[j].is_ascii_digit() {
                    j += 1;
                }
                if j > 2 && j < tail.len() && tail.as_bytes()[j] == b';' {
                    let ch = tail[2..j]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .unwrap_or('\u{FFFD}');
                    out.push(ch);
                    i += j + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn normalize_title(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let no_scripts = strip_script_and_style(raw);
    let no_tags = strip_angle_tags(&no_scripts);
    let decoded = decode_html_entities_detect(&no_tags);
    let lower = strip_diacritics(&decoded.to_lowercase());

    let mut out = String::with_capacity(lower.len());
    let mut in_sep = true;
    for c in lower.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}') {
            continue;
        }
        if c.is_alphabetic() || c.is_numeric() {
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

fn extract_doi_from_extra(extra: &str) -> Option<&str> {
    for line in extra.split('\n') {
        let trimmed = line.trim_start();
        if trimmed.len() >= 4 && trimmed.as_bytes()[..4].eq_ignore_ascii_case(b"doi:") {
            let after = trimmed[4..].trim_start();
            let tok = after.split_whitespace().next().unwrap_or("");
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    None
}

pub fn normalize_doi(raw: Option<&str>, extra: Option<&str>) -> Option<String> {
    let mut s = raw.map(str::trim).unwrap_or("");
    if s.is_empty()
        && let Some(ex) = extra
        && let Some(found) = extract_doi_from_extra(ex)
    {
        s = found.trim();
    }
    if s.is_empty() {
        return None;
    }
    let lower = s.to_lowercase();
    let mut rest = lower.as_str();
    if let Some(r) = rest
        .strip_prefix("https://")
        .or_else(|| rest.strip_prefix("http://"))
    {
        let r = r.strip_prefix("dx.").unwrap_or(r);
        if let Some(after_host) = r.strip_prefix("doi.org/") {
            rest = after_host;
        }
    } else if let Some(r) = rest.strip_prefix("urn:doi:") {
        rest = r;
    } else if let Some(r) = rest.strip_prefix("doi:") {
        rest = r.trim_start();
    }
    let clean = rest.trim().trim_end_matches(['.', ',', ';']);
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

fn isbn10_to_13(isbn10: &str) -> String {
    let core = format!("978{}", &isbn10[..9]);
    let mut sum = 0u32;
    for (i, b) in core.bytes().enumerate() {
        let digit = (b - b'0') as u32;
        sum += digit * if i % 2 == 0 { 1 } else { 3 };
    }
    let check = (10 - (sum % 10)) % 10;
    format!("{core}{check}")
}

pub fn normalize_isbns(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split([',', ';', '\n', '\r', '/']) {
        let p: String = part
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect::<String>()
            .to_uppercase();
        if p.is_empty() {
            continue;
        }
        let pb = p.as_bytes();
        let norm = if pb.len() == 10
            && pb[..9].iter().all(u8::is_ascii_digit)
            && (pb[9].is_ascii_digit() || pb[9] == b'X')
        {
            isbn10_to_13(&p)
        } else if p.chars().count() >= 10 {
            p
        } else {
            continue;
        };
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

pub fn extract_first_author_last_name(creators_json: Option<&str>) -> Option<String> {
    let raw_json = creators_json?;
    let parsed: Value = serde_json::from_str(raw_json).ok()?;
    let creators = parsed.as_array()?;
    if creators.is_empty() {
        return None;
    }
    let authors: Vec<&Value> = creators
        .iter()
        .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .collect();
    let list: Vec<&Value> = if authors.is_empty() {
        creators.iter().collect()
    } else {
        authors
    };
    for c in list {
        let Some(obj) = c.as_object() else {
            continue;
        };
        let raw = obj
            .get("lastName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                obj.get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                obj.get("firstName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        if let Some(r) = raw {
            let norm = normalize_title(r);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    None
}

pub fn can_match_by_doi(type_a: &str, type_b: &str) -> bool {
    if type_a == type_b {
        return true;
    }
    let cross = |t: &str| matches!(t, "journalArticle" | "preprint" | "conferencePaper");
    cross(type_a) && cross(type_b)
}

pub fn title_token_set(norm_title: &str) -> HashSet<String> {
    norm_title
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

pub fn titles_similar(
    norm_a: &str,
    norm_b: &str,
    tokens_a: &HashSet<String>,
    tokens_b: &HashSet<String>,
    strict: bool,
) -> bool {
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    if norm_a == norm_b {
        return true;
    }
    let shorter_len = norm_a.chars().count().min(norm_b.chars().count());
    let min_sub = if strict { 10 } else { 4 };
    if shorter_len >= min_sub && (norm_a.contains(norm_b) || norm_b.contains(norm_a)) {
        return true;
    }
    if tokens_a.is_empty() || tokens_b.is_empty() {
        return false;
    }
    let (small, large) = if tokens_a.len() <= tokens_b.len() {
        (tokens_a, tokens_b)
    } else {
        (tokens_b, tokens_a)
    };
    let intersection = small.iter().filter(|tok| large.contains(*tok)).count();
    let union = tokens_a.len() + tokens_b.len() - intersection;
    union > 0 && (intersection as f64) / (union as f64) >= 0.6
}

fn years_compatible(year_a: Option<i64>, year_b: Option<i64>) -> bool {
    match (year_a, year_b) {
        (Some(a), Some(b)) => (a - b).abs() <= 1,
        _ => true,
    }
}

pub fn pair_key(a: &str, b: &str) -> (String, String) {
    if a < b {
        (a.to_owned(), b.to_owned())
    } else {
        (b.to_owned(), a.to_owned())
    }
}

struct IndexedItem {
    key: String,
    item_type: String,
    title: String,
    creators_summary: String,
    norm_title: String,
    year: Option<i64>,
    date_added: String,
}

#[derive(Default)]
struct OrderedBuckets {
    index: HashMap<String, usize>,
    lists: Vec<Vec<usize>>,
}

impl OrderedBuckets {
    fn push(&mut self, key: String, item_idx: usize) {
        if let Some(&pos) = self.index.get(&key) {
            self.lists[pos].push(item_idx);
        } else {
            let pos = self.lists.len();
            self.index.insert(key, pos);
            self.lists.push(vec![item_idx]);
        }
    }
}

/// Detect duplicate groups in one library (`library: None` defaults to My Library = 1).
pub fn detect_duplicates(db: &dyn SqlBackend, opts: DetectOptions) -> CoreResult<DuplicateList> {
    ensure_duplicates_schema(db)?;

    let excl_rows = db.query_rows("SELECT key_a, key_b FROM duplicate_exclusions", &[])?;
    let mut excluded = HashSet::with_capacity(excl_rows.len());
    for r in excl_rows {
        if let (Some(a), Some(b)) = (r.get_str("key_a"), r.get_str("key_b")) {
            excluded.insert(pair_key(a, b));
        }
    }

    let lib = opts.library.unwrap_or(USER_LIBRARY);
    let rows = db.query_rows(
        "SELECT
            key,
            item_type,
            title,
            creators_summary,
            year,
            date_added,
            json_extract(data, '$.DOI') AS doi,
            json_extract(data, '$.ISBN') AS isbn,
            json_extract(data, '$.extra') AS extra,
            json_extract(data, '$.creators') AS creators_json
         FROM items
         WHERE parent_key IS NULL
           AND deleted = 0
           AND library_id = ?
           AND item_type NOT IN ('attachment', 'note', 'annotation')",
        &[SqlValue::Integer(lib)],
    )?;

    let n = rows.len();
    if n < 2 {
        return Ok(DuplicateList {
            sets: Vec::new(),
            total: 0,
        });
    }

    let mut items = Vec::with_capacity(n);
    let mut doi_buckets = OrderedBuckets::default();
    let mut isbn_buckets = OrderedBuckets::default();
    let mut title_buckets = OrderedBuckets::default();

    for (i, r) in rows.iter().enumerate() {
        let key = r.get_str("key").unwrap_or("").to_owned();
        let item_type = r.get_str("item_type").unwrap_or("").to_owned();
        let title = r.get_str("title").unwrap_or("").to_owned();
        let creators_summary = r.get_str("creators_summary").unwrap_or("").to_owned();
        let norm_title = normalize_title(&title);
        let first_author_last = if norm_title.is_empty() {
            None
        } else {
            extract_first_author_last_name(r.get_str("creators_json"))
        };
        let year = r.get_i64("year");
        let date_added = r.get_str("date_added").unwrap_or("").to_owned();

        if let Some(doi) = normalize_doi(r.get_str("doi"), r.get_str("extra")) {
            doi_buckets.push(doi, i);
        }
        if let Some(isbn_raw) = r.get_str("isbn") {
            for isbn in normalize_isbns(Some(isbn_raw)) {
                isbn_buckets.push(format!("{item_type}\0{isbn}"), i);
            }
        }
        if !norm_title.is_empty() {
            let author_key = first_author_last.as_deref().unwrap_or("\0NONE");
            title_buckets.push(format!("{item_type}\0{norm_title}\0{author_key}"), i);
        }

        items.push(IndexedItem {
            key,
            item_type,
            title,
            creators_summary,
            norm_title,
            year,
            date_added,
        });
    }

    let mut token_cache: HashMap<usize, HashSet<String>> = HashMap::new();
    let get_tokens = |cache: &mut HashMap<usize, HashSet<String>>, idx: usize| -> HashSet<String> {
        if let Some(s) = cache.get(&idx) {
            return s.clone();
        }
        let s = title_token_set(&items[idx].norm_title);
        cache.insert(idx, s.clone());
        s
    };

    let mut edges: Vec<(usize, usize, DuplicateReason)> = Vec::new();

    for bucket in &doi_buckets.lists {
        if bucket.len() < 2 {
            continue;
        }
        let is_supplement = bucket.len() > 5;
        for i in 0..bucket.len() {
            let u = bucket[i];
            for j in (i + 1)..bucket.len() {
                let v = bucket[j];
                if !can_match_by_doi(&items[u].item_type, &items[v].item_type) {
                    continue;
                }
                if excluded.contains(&pair_key(&items[u].key, &items[v].key)) {
                    continue;
                }
                let tu = get_tokens(&mut token_cache, u);
                let tv = get_tokens(&mut token_cache, v);
                if !titles_similar(
                    &items[u].norm_title,
                    &items[v].norm_title,
                    &tu,
                    &tv,
                    is_supplement,
                ) {
                    continue;
                }
                edges.push((u, v, DuplicateReason::Doi));
            }
        }
    }

    for bucket in &isbn_buckets.lists {
        if bucket.len() < 2 {
            continue;
        }
        let is_shared = bucket.len() > 5;
        for i in 0..bucket.len() {
            let u = bucket[i];
            for j in (i + 1)..bucket.len() {
                let v = bucket[j];
                if excluded.contains(&pair_key(&items[u].key, &items[v].key)) {
                    continue;
                }
                let tu = get_tokens(&mut token_cache, u);
                let tv = get_tokens(&mut token_cache, v);
                if !titles_similar(
                    &items[u].norm_title,
                    &items[v].norm_title,
                    &tu,
                    &tv,
                    is_shared,
                ) {
                    continue;
                }
                edges.push((u, v, DuplicateReason::Isbn));
            }
        }
    }

    for bucket in &title_buckets.lists {
        if bucket.len() < 2 {
            continue;
        }
        for i in 0..bucket.len() {
            let u = bucket[i];
            for j in (i + 1)..bucket.len() {
                let v = bucket[j];
                if !years_compatible(items[u].year, items[v].year) {
                    continue;
                }
                if excluded.contains(&pair_key(&items[u].key, &items[v].key)) {
                    continue;
                }
                edges.push((u, v, DuplicateReason::Title));
            }
        }
    }

    if edges.is_empty() {
        return Ok(DuplicateList {
            sets: Vec::new(),
            total: 0,
        });
    }

    let mut parent: Vec<usize> = (0..n).collect();
    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut comp_reason: HashMap<usize, DuplicateReason> = HashMap::new();

    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for (u, v, reason) in edges {
        let ru = find(&mut parent, u);
        let rv = find(&mut parent, v);
        if ru == rv {
            let entry = comp_reason.entry(ru).or_insert(reason);
            if reason.priority() > entry.priority() {
                *entry = reason;
            }
            continue;
        }
        let mu = members.get(&ru).cloned().unwrap_or_else(|| vec![ru]);
        let mv = members.get(&rv).cloned().unwrap_or_else(|| vec![rv]);
        let mut blocked = false;
        'outer: for &a in &mu {
            for &b in &mv {
                if !excluded.is_empty()
                    && excluded.contains(&pair_key(&items[a].key, &items[b].key))
                {
                    blocked = true;
                    break 'outer;
                }
                let ta = get_tokens(&mut token_cache, a);
                let tb = get_tokens(&mut token_cache, b);
                if !titles_similar(&items[a].norm_title, &items[b].norm_title, &ta, &tb, false) {
                    blocked = true;
                    break 'outer;
                }
            }
        }
        if blocked {
            continue;
        }
        parent[rv] = ru;
        let mut merged = mu;
        merged.extend(mv);
        members.insert(ru, merged);
        members.remove(&rv);
        let r1 = comp_reason.get(&ru).copied();
        let r2 = comp_reason.remove(&rv);
        let mut best = reason;
        if let Some(r) = r1
            && r.priority() > best.priority()
        {
            best = r;
        }
        if let Some(r) = r2
            && r.priority() > best.priority()
        {
            best = r;
        }
        comp_reason.insert(ru, best);
    }

    let mut sets = Vec::new();
    let mut key_to_title = HashMap::new();
    for (root, mut idxs) in members {
        if idxs.len() < 2 {
            continue;
        }
        idxs.sort_by(|&a, &b| {
            items[a]
                .date_added
                .cmp(&items[b].date_added)
                .then_with(|| items[a].key.cmp(&items[b].key))
        });
        let first = &items[idxs[0]];
        key_to_title.insert(first.key.clone(), first.norm_title.clone());
        let entry = DuplicateSet {
            keys: idxs.iter().map(|&i| items[i].key.clone()).collect(),
            reason: comp_reason.get(&root).copied().unwrap_or(DuplicateReason::Title),
            title: if opts.include_summary {
                Some(first.title.clone())
            } else {
                None
            },
            creators_summary: if opts.include_summary {
                Some(first.creators_summary.clone())
            } else {
                None
            },
            year: if opts.include_summary {
                Some(first.year)
            } else {
                None
            },
            item_type: if opts.include_summary {
                Some(first.item_type.clone())
            } else {
                None
            },
        };
        sets.push(entry);
    }

    sets.sort_by(|a, b| {
        let ta = key_to_title.get(&a.keys[0]).map(String::as_str).unwrap_or("");
        let tb = key_to_title.get(&b.keys[0]).map(String::as_str).unwrap_or("");
        ta.cmp(tb).then_with(|| a.keys[0].cmp(&b.keys[0]))
    });

    let total = sets.len();
    Ok(DuplicateList { sets, total })
}

// -----------------------------------------------------------------------------
// Item shape / detail / patch helpers (shared with `crate::changes`)
// -----------------------------------------------------------------------------

pub(crate) fn assert_item_shape(d: &Map<String, Value>) -> CoreResult<()> {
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
                        Value::Object(o) => {
                            o.get("tag").is_none_or(Value::is_string)
                                && o.get("type").is_none_or(Value::is_number)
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
                    if !obj.get("creatorType").is_some_and(Value::is_string)
                        || ["firstName", "lastName", "name"]
                            .iter()
                            .any(|f| obj.get(*f).is_some_and(|x| !x.is_string()))
                    {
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
                for val in obj.values() {
                    let ok = val.is_string()
                        || val
                            .as_array()
                            .is_some_and(|arr| arr.iter().all(Value::is_string));
                    if !ok {
                        return Err(CoreError::http(
                            400,
                            "relations must be an object of strings or string arrays",
                        ));
                    }
                }
            }
            "deleted" | "inPublications" => {
                if !v.is_number() && !v.is_boolean() {
                    return Err(CoreError::http(400, format!("{k} must be a number or boolean")));
                }
            }
            _ => {
                if !v.is_null() && !v.is_string() && !v.is_number() && !v.is_boolean() {
                    return Err(CoreError::http(400, format!("{k} must be a string")));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn get_item_detail_with_fs(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    key: &str,
    base_dir: Option<&str>,
) -> CoreResult<Option<ItemDetail>> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(data_str) = rows.first().and_then(|r| r.get_str("data")) else {
        return Ok(None);
    };
    let data: Map<String, Value> = serde_json::from_str(data_str)?;

    let kid_rows = db.query_rows(
        "SELECT i.key, i.item_type, i.title, a.content_type, a.link_mode, a.path,
            (SELECT count(*) FROM annotations an WHERE an.attachment_key = i.key) AS ann_count
         FROM items i LEFT JOIN attachments a ON a.item_key = i.key
         WHERE i.parent_key = ? AND i.item_type IN ('attachment', 'note') AND i.deleted = 0
         ORDER BY i.date_added, i.key",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let mut children = Vec::with_capacity(kid_rows.len());
    for k in kid_rows {
        let item_type = k.get_str("item_type").unwrap_or("").to_owned();
        let has_file = if item_type == "attachment" {
            if let (Some(fs), Some(resolved)) = (fs, resolve_stored_path(k.get_str("path"), base_dir)) {
                fs.exists(&resolved)
            } else {
                false
            }
        } else {
            false
        };
        children.push(ChildSummary {
            key: k.get_str("key").unwrap_or("").to_owned(),
            item_type,
            title: k.get_str("title").unwrap_or("").to_owned(),
            content_type: k.get_str("content_type").map(str::to_owned),
            link_mode: k.get_str("link_mode").map(str::to_owned),
            has_file,
            annotation_count: k.get_i64("ann_count").unwrap_or(0),
        });
    }

    let collections: Vec<String> = db
        .query_rows(
            "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();

    let tags: Vec<ItemTagEntry> = db
        .query_rows(
            "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag COLLATE NOCASE",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| {
            Some(ItemTagEntry {
                tag: r.get_str("tag")?.to_owned(),
                tag_type: r.get_i64("type").unwrap_or(0),
            })
        })
        .collect();

    // Resolve related items
    let rel_uris = relation_uris_from_map(&data, "dc:relation");
    let mut rel_keys = Vec::new();
    let mut rel_seen = HashSet::new();
    for u in &rel_uris {
        if let Some(rk) = uri_key(u)
            && rel_seen.insert(rk.to_owned())
        {
            rel_keys.push(rk.to_owned());
        }
    }
    let related = if rel_keys.is_empty() {
        None
    } else {
        let json_keys = serde_json::to_string(&rel_keys)?;
        let rel_rows = db.query_rows(
            "SELECT i.key, i.item_type, i.title, i.creators_summary, i.year
             FROM json_each(?) j CROSS JOIN items i ON i.key = j.value WHERE i.deleted = 0",
            &[SqlValue::Text(json_keys)],
        )?;
        let mut by_key: HashMap<String, RelatedItemSummary> = HashMap::new();
        for r in rel_rows {
            if let Some(rk) = r.get_str("key") {
                by_key.insert(
                    rk.to_owned(),
                    RelatedItemSummary {
                        key: rk.to_owned(),
                        item_type: r.get_str("item_type").unwrap_or("").to_owned(),
                        title: r.get_str("title").unwrap_or("").to_owned(),
                        creators_summary: r.get_str("creators_summary").unwrap_or("").to_owned(),
                        year: r.get_i64("year"),
                    },
                );
            }
        }
        let ordered: Vec<RelatedItemSummary> = rel_keys
            .into_iter()
            .filter_map(|k| by_key.remove(&k))
            .collect();
        if ordered.is_empty() { None } else { Some(ordered) }
    };

    Ok(Some(ItemDetail {
        data,
        children,
        collections,
        tags,
        related,
    }))
}

pub(crate) fn patch_item_in_tx(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Map<String, Value>,
    now_iso: &str,
) -> CoreResult<()> {
    let mut shape_check = patch.clone();
    let patch_type = shape_check.remove("itemType");
    assert_item_shape(&shape_check)?;
    if let Some(pt) = &patch_type
        && !pt.is_string()
    {
        return Err(CoreError::http(400, "itemType must be a string"));
    }

    let rows = db.query_rows(
        "SELECT data, library_id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let library_id = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
    assert_writable(db, library_id)?;

    let mut data: Map<String, Value> = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;

    if let Some(Value::String(new_type)) = patch_type.as_ref() {
        let cur_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
        if new_type != cur_type {
            if !has_item_type(new_type) {
                return Err(CoreError::http(400, format!("unknown item type: {new_type}")));
            }
            data = convert_item_type(&data, new_type)
                .map(|(d, _)| d)
                .map_err(|e| CoreError::http(400, e.to_string()))?;
        }
    }

    for (k, v) in patch {
        if matches!(
            k.as_str(),
            "key" | "itemType" | "dateAdded" | "parentItem" | "version"
        ) {
            continue;
        }
        data.insert(k.clone(), v.clone());
    }
    data.insert("dateModified".to_owned(), Value::String(now_iso.to_owned()));

    if let Some(tags_val) = patch.get("tags") {
        db.execute(
            "DELETE FROM item_tags WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let mut seen = HashSet::new();
        let mut norm = Vec::new();
        if let Some(arr) = tags_val.as_array() {
            for t in arr {
                let (raw_tag, tag_type) = match t {
                    Value::String(s) => (s.as_str(), 0i64),
                    Value::Object(o) => (
                        o.get("tag").and_then(Value::as_str).unwrap_or(""),
                        o.get("type").and_then(Value::as_i64).unwrap_or(0),
                    ),
                    _ => continue,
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
                        SqlValue::Integer(tag_type),
                    ],
                )?;
                let mut obj = Map::new();
                obj.insert("tag".to_owned(), Value::String(tag.to_owned()));
                if tag_type != 0 {
                    obj.insert("type".to_owned(), Value::Number(tag_type.into()));
                }
                norm.push(Value::Object(obj));
            }
        }
        data.insert("tags".to_owned(), Value::Array(norm));
    }

    if let Some(colls_val) = patch.get("collections") {
        db.execute(
            "DELETE FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let mut valid = Vec::new();
        if let Some(arr) = colls_val.as_array() {
            for c in arr {
                let Some(ck) = c.as_str() else {
                    continue;
                };
                let Some(clib) = library_of_collection(db, ck)? else {
                    continue;
                };
                if clib != library_id {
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
        data.insert("collections".to_owned(), Value::Array(valid));
    }

    if let Some(del_val) = patch.get("deleted") {
        let is_del = match del_val {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
            _ => false,
        };
        if is_del {
            data.insert("deleted".to_owned(), Value::Number(1.into()));
        } else {
            data.remove("deleted");
        }
    }

    if let Some(pub_val) = patch.get("inPublications") {
        let is_pub = match pub_val {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
            _ => false,
        };
        if is_pub {
            data.insert("inPublications".to_owned(), Value::Bool(true));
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
    let is_deleted = data.get("deleted").is_some_and(|v| {
        v.as_i64().unwrap_or(0) != 0 || v.as_bool().unwrap_or(false)
    });
    let json_data = serde_json::to_string(&Value::Object(data.clone()))?;

    db.execute(
        "UPDATE items SET data = ?, item_type = ?, title = ?, creators_summary = ?, year = ?, publication = ?, date_modified = ?, deleted = ? WHERE key = ?",
        &[
            SqlValue::Text(json_data),
            SqlValue::Text(item_type.clone()),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(now_iso.to_owned()),
            SqlValue::Integer(if is_deleted { 1 } else { 0 }),
            SqlValue::Text(key.to_owned()),
        ],
    )?;

    if item_type == "attachment" {
        let text_opt = |v: Option<&Value>| -> SqlValue {
            match v {
                Some(Value::String(s)) if !s.is_empty() => SqlValue::Text(s.clone()),
                _ => SqlValue::Null,
            }
        };
        if patch.contains_key("url") {
            db.execute(
                "UPDATE attachments SET url = ? WHERE item_key = ?",
                &[text_opt(patch.get("url")), SqlValue::Text(key.to_owned())],
            )?;
        }
        if patch.contains_key("contentType") {
            db.execute(
                "UPDATE attachments SET content_type = ? WHERE item_key = ?",
                &[
                    text_opt(patch.get("contentType")),
                    SqlValue::Text(key.to_owned()),
                ],
            )?;
        }
        if let Some(Value::String(lm)) = patch.get("linkMode")
            && !lm.is_empty()
        {
            db.execute(
                "UPDATE attachments SET link_mode = ? WHERE item_key = ?",
                &[SqlValue::Text(lm.clone()), SqlValue::Text(key.to_owned())],
            )?;
        }
    }

    Ok(())
}

// -----------------------------------------------------------------------------
// Merge & exclusions (`core/src/duplicates/merge.ts`)
// -----------------------------------------------------------------------------

fn is_internal_field(k: &str) -> bool {
    matches!(
        k,
        "key"
            | "version"
            | "dateAdded"
            | "dateModified"
            | "deleted"
            | "parentItem"
            | "tags"
            | "collections"
            | "relations"
    )
}

fn is_empty_value(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    }
}

fn stable_value_string(v: Option<&Value>) -> String {
    if is_empty_value(v) {
        return String::new();
    }
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => String::new(),
    }
}

fn validate_top_level_item(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    key: &str,
) -> CoreResult<ItemDetail> {
    let rows = db.query_rows(
        "SELECT parent_key, item_type, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, format!("item not found: {key}")));
    };
    if row.get_i64("deleted").unwrap_or(0) != 0 {
        return Err(CoreError::http(
            400,
            format!("cannot merge trashed item: {key}"),
        ));
    }
    let item_type = row.get_str("item_type").unwrap_or("");
    if row.get_str("parent_key").is_some()
        || matches!(item_type, "attachment" | "note" | "annotation")
    {
        return Err(CoreError::http(
            400,
            format!("item is not a top-level bibliographic item: {key}"),
        ));
    }
    get_item_detail_with_fs(db, fs, key, None)?
        .ok_or_else(|| CoreError::http(404, format!("item not found: {key}")))
}

pub fn compute_differing_fields(items: &[ItemDetail]) -> Vec<String> {
    if items.len() < 2 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut all_fields = Vec::new();
    for it in items {
        for k in it.data.keys() {
            if !is_internal_field(k) && seen.insert(k.clone()) {
                all_fields.push(k.clone());
            }
        }
    }
    let mut differing = Vec::new();
    for f in all_fields {
        let first = stable_value_string(items[0].data.get(&f));
        for it in items.iter().skip(1) {
            if stable_value_string(it.data.get(&f)) != first {
                differing.push(f);
                break;
            }
        }
    }
    differing
}

pub fn get_duplicate_set_details(
    db: &dyn SqlBackend,
    raw_keys: &[String],
) -> CoreResult<DuplicateSetDetails> {
    get_duplicate_set_details_with_fs(db, None, raw_keys)
}

pub fn get_duplicate_set_details_with_fs(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    raw_keys: &[String],
) -> CoreResult<DuplicateSetDetails> {
    let mut seen = HashSet::new();
    let keys: Vec<String> = raw_keys
        .iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty() && seen.insert(k.clone()))
        .collect();
    if keys.len() < 2 {
        return Err(CoreError::http(400, "at least two item keys are required"));
    }
    let mut items = Vec::with_capacity(keys.len());
    for k in &keys {
        let detail = get_item_detail_with_fs(db, fs, k, None)?
            .ok_or_else(|| CoreError::http(404, format!("item not found: {k}")))?;
        items.push(detail);
    }
    items.sort_by(|a, b| {
        let da = a.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
        let db_date = b.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
        let ka = a.data.get("key").and_then(Value::as_str).unwrap_or("");
        let kb = b.data.get("key").and_then(Value::as_str).unwrap_or("");
        da.cmp(db_date).then_with(|| ka.cmp(kb))
    });
    let default_master_key = items[0]
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let differing_fields = compute_differing_fields(&items);
    Ok(DuplicateSetDetails {
        items,
        default_master_key,
        differing_fields,
    })
}

pub fn merge_duplicate_items(
    db: &dyn SqlBackend,
    input: MergeDuplicatesInput,
) -> CoreResult<ItemDetail> {
    merge_duplicate_items_with_fs(db, None, input, &default_now_iso())
}

pub fn merge_duplicate_items_with_fs(
    db: &dyn SqlBackend,
    fs: Option<&dyn FsBackend>,
    input: MergeDuplicatesInput,
    now_iso: &str,
) -> CoreResult<ItemDetail> {
    if input.other_keys.iter().any(|k| k.trim().is_empty()) {
        return Err(CoreError::http(400, "otherKeys must be an array of item keys"));
    }

    let mut seen = HashSet::new();
    let mut other_keys: Vec<String> = input
        .other_keys
        .iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty() && seen.insert(k.clone()))
        .collect();

    let mut master_key = input
        .master_key
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    if master_key.is_empty() {
        if other_keys.len() < 2 {
            return Err(CoreError::http(
                400,
                "masterKey and at least one otherKey are required",
            ));
        }
        let mut details = Vec::with_capacity(other_keys.len());
        for k in &other_keys {
            details.push(validate_top_level_item(db, fs, k)?);
        }
        details.sort_by(|a, b| {
            let da = a.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
            let db_date = b.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
            let ka = a.data.get("key").and_then(Value::as_str).unwrap_or("");
            let kb = b.data.get("key").and_then(Value::as_str).unwrap_or("");
            da.cmp(db_date).then_with(|| ka.cmp(kb))
        });
        master_key = details[0]
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        other_keys = details
            .into_iter()
            .skip(1)
            .filter_map(|d| d.data.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
    } else {
        other_keys.retain(|k| k != &master_key);
        if other_keys.is_empty() {
            return Err(CoreError::http(
                400,
                "at least one otherKey different from masterKey is required",
            ));
        }
    }

    let master_detail = validate_top_level_item(db, fs, &master_key)?;
    let mut other_details = Vec::with_capacity(other_keys.len());
    for k in &other_keys {
        other_details.push(validate_top_level_item(db, fs, k)?);
    }

    let mut all_details = Vec::with_capacity(1 + other_details.len());
    all_details.push(master_detail.clone());
    all_details.extend(other_details.iter().cloned());

    let valid_key_set: HashSet<String> = all_details
        .iter()
        .filter_map(|d| d.data.get("key").and_then(Value::as_str).map(str::to_owned))
        .collect();

    let mut libs = HashSet::new();
    for k in &valid_key_set {
        libs.insert(library_of_item(db, k)?.unwrap_or(USER_LIBRARY));
    }
    if libs.len() != 1 {
        return Err(CoreError::http(
            400,
            "items of different libraries cannot be merged",
        ));
    }
    let lib = *libs.iter().next().unwrap();
    assert_writable(db, lib)?;

    for (field, src_key) in &input.field_choices {
        if !valid_key_set.contains(src_key) {
            return Err(CoreError::http(
                400,
                format!("invalid source key \"{src_key}\" for field \"{field}\""),
            ));
        }
    }

    let type_source_key = input
        .field_choices
        .get("itemType")
        .map(String::as_str)
        .unwrap_or(&master_key);
    let target_item_type = all_details
        .iter()
        .find(|d| d.data.get("key").and_then(Value::as_str) == Some(type_source_key))
        .and_then(|d| d.data.get("itemType").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();

    let mut converted_by_key: HashMap<String, Map<String, Value>> = HashMap::new();
    for d in &all_details {
        let k = d
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let cur_type = d.data.get("itemType").and_then(Value::as_str).unwrap_or("");
        if cur_type != target_item_type {
            let conv = match convert_item_type(&d.data, &target_item_type) {
                Ok((m, _)) => m,
                Err(_) => {
                    let mut m = d.data.clone();
                    m.insert("itemType".to_owned(), Value::String(target_item_type.clone()));
                    m
                }
            };
            converted_by_key.insert(k, conv);
        } else {
            converted_by_key.insert(k, d.data.clone());
        }
    }

    let master_converted = converted_by_key.get(&master_key).unwrap().clone();
    let mut other_sorted = other_details.clone();
    other_sorted.sort_by(|a, b| {
        let da = a.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
        let db_date = b.data.get("dateAdded").and_then(Value::as_str).unwrap_or("");
        da.cmp(db_date)
    });
    let other_converted_by_age: Vec<&Map<String, Value>> = other_sorted
        .iter()
        .filter_map(|d| {
            d.data
                .get("key")
                .and_then(Value::as_str)
                .and_then(|k| converted_by_key.get(k))
        })
        .collect();

    let mut field_seen = HashSet::new();
    let mut all_metadata_fields = Vec::new();
    for d in &all_details {
        if let Some(k) = d.data.get("key").and_then(Value::as_str)
            && let Some(data) = converted_by_key.get(k)
        {
            for fk in data.keys() {
                if !is_internal_field(fk) && fk != "itemType" && field_seen.insert(fk.clone()) {
                    all_metadata_fields.push(fk.clone());
                }
            }
        }
    }
    for fk in input.field_choices.keys() {
        if !is_internal_field(fk) && fk != "itemType" && field_seen.insert(fk.clone()) {
            all_metadata_fields.push(fk.clone());
        }
    }

    let mut patch = Map::new();
    patch.insert("itemType".to_owned(), Value::String(target_item_type));

    for field in &all_metadata_fields {
        if let Some(src_key) = input.field_choices.get(field) {
            let val = converted_by_key
                .get(src_key)
                .and_then(|m| m.get(field))
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            patch.insert(field.clone(), val);
        } else if let Some(mval) = master_converted.get(field)
            && !is_empty_value(Some(mval))
        {
            patch.insert(field.clone(), mval.clone());
        } else {
            for other_data in &other_converted_by_age {
                if let Some(oval) = other_data.get(field)
                    && !is_empty_value(Some(oval))
                {
                    patch.insert(field.clone(), oval.clone());
                    break;
                }
            }
        }
    }

    // Union tags (manual type=0 wins over automatic type!=0)
    let mut tag_order = Vec::new();
    let mut tag_map: HashMap<String, i64> = HashMap::new();
    for d in &all_details {
        for t in &d.tags {
            match tag_map.get_mut(&t.tag) {
                None => {
                    tag_order.push(t.tag.clone());
                    tag_map.insert(t.tag.clone(), t.tag_type);
                }
                Some(existing) => {
                    if t.tag_type == 0 && *existing != 0 {
                        *existing = 0;
                    }
                }
            }
        }
    }
    let merged_tags: Vec<Value> = tag_order
        .into_iter()
        .map(|tag| {
            let t = tag_map[&tag];
            let mut o = Map::new();
            o.insert("tag".to_owned(), Value::String(tag));
            if t != 0 {
                o.insert("type".to_owned(), Value::Number(t.into()));
            }
            Value::Object(o)
        })
        .collect();
    patch.insert("tags".to_owned(), Value::Array(merged_tags));

    // Union collections
    let mut coll_seen = HashSet::new();
    let mut merged_colls = Vec::new();
    for d in &all_details {
        for c in &d.collections {
            if coll_seen.insert(c.clone()) {
                merged_colls.push(Value::String(c.clone()));
            }
        }
    }
    patch.insert("collections".to_owned(), Value::Array(merged_colls));

    // Union relations (dc:relation & dc:replaces)
    let mut existing_relations = master_detail
        .data
        .get("relations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut rel_uris_seen = HashSet::new();
    let mut dc_relation_uris = Vec::new();
    let mut in_lib_related_seen = HashSet::new();
    let mut in_lib_related_keys = Vec::new();
    let mut rep_uris_seen = HashSet::new();
    let mut replaces_uris = Vec::new();

    for d in &all_details {
        for u in relation_uris_from_map(&d.data, "dc:relation") {
            if let Some(k) = uri_key(&u)
                && valid_key_set.contains(k)
            {
                continue;
            }
            if rel_uris_seen.insert(u.clone()) {
                dc_relation_uris.push(u.clone());
            }
            if let Some(k) = uri_key(&u)
                && in_lib_related_seen.insert(k.to_owned())
            {
                in_lib_related_keys.push(k.to_owned());
            }
        }
        for u in relation_uris_from_map(&d.data, "dc:replaces") {
            if uri_key(&u) == Some(master_key.as_str()) {
                continue;
            }
            if rep_uris_seen.insert(u.clone()) {
                replaces_uris.push(u);
            }
        }
    }

    with_tx(db, || {
        let bases = library_uri_bases(db, lib)?;
        for ok in &other_keys {
            for b in &bases {
                let u = format!("{b}/items/{ok}");
                if rep_uris_seen.insert(u.clone()) {
                    replaces_uris.push(u);
                }
            }
        }
        if !replaces_uris.is_empty() {
            let v = if replaces_uris.len() == 1 {
                Value::String(replaces_uris[0].clone())
            } else {
                Value::Array(replaces_uris.iter().cloned().map(Value::String).collect())
            };
            existing_relations.insert("dc:replaces".to_owned(), v);
        }
        if !dc_relation_uris.is_empty() {
            let v = if dc_relation_uris.len() == 1 {
                Value::String(dc_relation_uris[0].clone())
            } else {
                Value::Array(
                    dc_relation_uris
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                )
            };
            existing_relations.insert("dc:relation".to_owned(), v);
        } else {
            existing_relations.remove("dc:relation");
        }
        patch.insert("relations".to_owned(), Value::Object(existing_relations));

        // 1. Update master item
        patch_item_in_tx(db, &master_key, &patch, now_iso)?;

        // 2. Ensure bidirectional dc:relation for existing in-library related items
        let mut existing_related = Vec::new();
        for rk in &in_lib_related_keys {
            let rows = db.query_rows(
                "SELECT 1 FROM items WHERE key = ? AND deleted = 0",
                &[SqlValue::Text(rk.clone())],
            )?;
            if !rows.is_empty() {
                existing_related.push(rk.clone());
            }
        }
        if !existing_related.is_empty() {
            change_related_in_tx(db, &master_key, &existing_related, true, now_iso)?;
        }

        // 2b. Remove dangling "related" links to merged-away items
        for ok in &other_keys {
            for r in items_relating_to(db, ok)? {
                if r != master_key && valid_key_set.contains(&r) {
                    continue;
                }
                change_related_in_tx(db, &r, std::slice::from_ref(ok), false, now_iso)?;
            }
        }

        // 3. Move all non-deleted child notes and attachments of otherKeys under masterKey
        for ok in &other_keys {
            db.execute(
                "UPDATE items
                 SET parent_key = ?,
                     data = json_set(data, '$.parentItem', ?, '$.dateModified', ?),
                     date_modified = ?
                 WHERE parent_key = ?
                   AND deleted = 0
                   AND item_type IN ('attachment', 'note')",
                &[
                    SqlValue::Text(master_key.clone()),
                    SqlValue::Text(master_key.clone()),
                    SqlValue::Text(now_iso.to_owned()),
                    SqlValue::Text(now_iso.to_owned()),
                    SqlValue::Text(ok.clone()),
                ],
            )?;
        }

        // 4. Move other items to the trash
        let mut trash_patch = Map::new();
        trash_patch.insert("deleted".to_owned(), Value::Number(1.into()));
        for ok in &other_keys {
            patch_item_in_tx(db, ok, &trash_patch, now_iso)?;
        }

        Ok(())
    })?;

    index_item(db, &master_key)?;
    for ok in &other_keys {
        index_item(db, ok)?;
    }

    get_item_detail_with_fs(db, fs, &master_key, None)?
        .ok_or_else(|| CoreError::http(404, format!("item not found: {master_key}")))
}

pub fn mark_not_duplicates(db: &dyn SqlBackend, raw_keys: &[String]) -> CoreResult<()> {
    if raw_keys.iter().any(|k| k.trim().is_empty()) {
        return Err(CoreError::http(400, "keys must be an array of item keys"));
    }
    let mut seen = HashSet::new();
    let mut keys: Vec<String> = raw_keys
        .iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty() && seen.insert(k.clone()))
        .collect();
    keys.sort();
    if keys.len() < 2 {
        return Err(CoreError::http(
            400,
            "at least two distinct item keys are required",
        ));
    }

    ensure_duplicates_schema(db)?;
    with_tx(db, || {
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                db.execute(
                    "INSERT OR IGNORE INTO duplicate_exclusions(key_a, key_b) VALUES(?, ?)",
                    &[
                        SqlValue::Text(keys[i].clone()),
                        SqlValue::Text(keys[j].clone()),
                    ],
                )?;
            }
        }
        Ok(())
    })
}

// -----------------------------------------------------------------------------
// Tests (mirroring `core/test/duplicates/duplicates.test.ts`)
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;

    fn insert_item(db: &dyn SqlBackend, data: Value, parent: Option<&str>, deleted: i64) {
        let mut map = data.as_object().unwrap().clone();
        let key = map["key"].as_str().unwrap().to_owned();
        let item_type = map["itemType"].as_str().unwrap().to_owned();
        let added = map
            .get("dateAdded")
            .and_then(Value::as_str)
            .unwrap_or("2024-01-01T00:00:00Z")
            .to_owned();
        let modified = map
            .get("dateModified")
            .and_then(Value::as_str)
            .unwrap_or(&added)
            .to_owned();
        map.insert("dateAdded".to_owned(), Value::String(added.clone()));
        map.insert("dateModified".to_owned(), Value::String(modified.clone()));
        let cols = derive_columns(&map);
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type),
                parent.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(serde_json::to_string(&Value::Object(map.clone())).unwrap()),
                SqlValue::Text(added),
                SqlValue::Text(modified),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();
        if let Some(tags) = map.get("tags").and_then(Value::as_array) {
            for t in tags {
                let tag = t.get("tag").and_then(Value::as_str).unwrap();
                db.execute(
                    "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                    &[SqlValue::Text(key.clone()), SqlValue::Text(tag.to_owned())],
                )
                .unwrap();
            }
        }
    }

    fn insert_attachment(
        db: &dyn SqlBackend,
        key: &str,
        parent: &str,
        content_type: &str,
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
                "dateAdded": added
            }),
            Some(parent),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, NULL)",
            &[SqlValue::Text(key.to_owned()), SqlValue::Text(content_type.to_owned())],
        )
        .unwrap();
    }

    #[test]
    fn matches_doi_across_article_preprint_conference_but_not_book() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "ITEM0001",
                "itemType": "journalArticle",
                "title": "Highly accurate protein structure prediction with AlphaFold",
                "DOI": "10.1038/s41586-021-03819-2",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ITEM0002",
                "itemType": "preprint",
                "title": "Highly accurate protein structure prediction with AlphaFold: preprint",
                "DOI": "https://doi.org/10.1038/S41586-021-03819-2",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ITEM0003",
                "itemType": "conferencePaper",
                "title": "Highly Accurate Protein Structure Prediction with AlphaFold",
                "extra": "PMID: 12345\nDOI: doi:10.1038/s41586-021-03819-2",
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "BOOK0001",
                "itemType": "book",
                "title": "Highly accurate protein structure prediction with AlphaFold",
                "DOI": "10.1038/s41586-021-03819-2",
                "dateAdded": "2024-04-01T00:00:00Z"
            }),
            None,
            0,
        );

        let res = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(res.total, 1);
        assert_eq!(
            res.sets,
            vec![DuplicateSet {
                keys: vec!["ITEM0001".into(), "ITEM0002".into(), "ITEM0003".into()],
                reason: DuplicateReason::Doi,
                title: None,
                creators_summary: None,
                year: None,
                item_type: None,
            }]
        );
    }

    #[test]
    fn supplement_doi_shared_by_different_abstracts_produces_no_set() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let titles = [
            "Poor long-term outcome in liver transplant recipients with steatosis",
            "Temporal improvements in graft survival following pediatric transplantation",
            "TOAD: Transplant Outcomes in Anesthesia Database registry analysis",
            "Novel biomarkers of acute cellular rejection in renal allografts",
            "Machine perfusion reduces ischemic cholangiopathy in DCD livers",
            "Donor age and cold ischemia time interaction in kidney allocation",
            "Cytomegalovirus prophylaxis strategies in high-risk thoracic recipients",
        ];
        for (idx, title) in titles.iter().enumerate() {
            insert_item(
                &db,
                json!({
                    "key": format!("SUPP000{}", idx + 1),
                    "itemType": "journalArticle",
                    "title": title,
                    "DOI": "10.1097/01.tp.0000580472.17422.db",
                    "dateAdded": format!("2024-01-0{}T00:00:00Z", idx + 1)
                }),
                None,
                0,
            );
        }
        let res = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(res.total, 0);
        assert!(res.sets.is_empty());
    }

    #[test]
    fn matches_doi_subtitle_and_truncated_titles() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "SUBT0001",
                "itemType": "journalArticle",
                "title": "Normothermic machine perfusion in liver transplantation",
                "DOI": "10.1038/nature26123",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "SUBT0002",
                "itemType": "journalArticle",
                "title": "Normothermic Machine Perfusion in Liver Transplantation: A Randomized Trial!",
                "DOI": "10.1038/nature26123",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "TRUN0001",
                "itemType": "journalArticle",
                "title": "Poor long-term outcome in liver transplant recipients with severe macrovesicular steatosis",
                "DOI": "10.1111/ajt.99999",
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "TRUN0002",
                "itemType": "journalArticle",
                "title": "Poor long-term outcome in liver transplant recipie…",
                "DOI": "10.1111/ajt.99999",
                "dateAdded": "2024-04-01T00:00:00Z"
            }),
            None,
            0,
        );

        let res = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(res.total, 2);
        assert_eq!(res.sets[0].keys, vec!["SUBT0001", "SUBT0002"]);
        assert_eq!(res.sets[0].reason, DuplicateReason::Doi);
        assert_eq!(res.sets[1].keys, vec!["TRUN0001", "TRUN0002"]);
        assert_eq!(res.sets[1].reason, DuplicateReason::Doi);
    }

    #[test]
    fn matches_isbn10_and_isbn13_only_within_same_item_type() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "BOOKAAA1",
                "itemType": "book",
                "title": "Principles of Surgical Oncology",
                "ISBN": "0-306-40615-2",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "BOOKAAA2",
                "itemType": "book",
                "title": "Principles of Surgical Oncology: Second Edition",
                "ISBN": "978-0-306-40615-7",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "CHAPAAA1",
                "itemType": "bookSection",
                "title": "Principles of Surgical Oncology",
                "ISBN": "9780306406157",
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );

        let res = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(res.total, 1);
        assert_eq!(res.sets[0].keys, vec!["BOOKAAA1", "BOOKAAA2"]);
        assert_eq!(res.sets[0].reason, DuplicateReason::Isbn);
    }

    #[test]
    fn matches_normalized_title_variants_author_and_year() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "TITL0001",
                "itemType": "journalArticle",
                "title": "<i>Étude</i> sur l'apprentissage profond: une revue!",
                "creators": [
                    { "creatorType": "author", "firstName": "Jean", "lastName": "Dupont" },
                    { "creatorType": "author", "firstName": "Marie", "lastName": "Curie" }
                ],
                "date": "2021-12-15",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "TITL0002",
                "itemType": "journalArticle",
                "title": "Etude sur l’apprentissage profond — une revue",
                "creators": [{ "creatorType": "author", "firstName": "J.", "lastName": "Dupont" }],
                "date": "2022-01-05",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "TITL0003",
                "itemType": "journalArticle",
                "title": "ETUDE SUR L'APPRENTISSAGE PROFOND: UNE REVUE",
                "creators": [{ "creatorType": "author", "firstName": "Jean", "lastName": "Dupont" }],
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ANON0001",
                "itemType": "webpage",
                "title": "WHO Guidelines &amp; Recommendations",
                "date": "2020",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ANON0002",
                "itemType": "webpage",
                "title": "who guidelines recommendations",
                "date": "2020",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );

        let res = detect_duplicates(
            &db,
            DetectOptions {
                include_summary: true,
                library: None,
            },
        )
        .unwrap();
        assert_eq!(res.total, 2);
        assert_eq!(res.sets[0].keys, vec!["TITL0001", "TITL0002", "TITL0003"]);
        assert_eq!(res.sets[0].reason, DuplicateReason::Title);
        assert_eq!(res.sets[1].keys, vec!["ANON0001", "ANON0002"]);
        assert_eq!(res.sets[1].reason, DuplicateReason::Title);
    }

    #[test]
    fn excludes_mismatched_year_author_type_trashed_and_not_duplicates() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "BASE0001",
                "itemType": "journalArticle",
                "title": "Clinical Outcomes in Liver Transplantation",
                "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Smith" }],
                "date": "2020",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "DIFFYEAR",
                "itemType": "journalArticle",
                "title": "Clinical Outcomes in Liver Transplantation",
                "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Smith" }],
                "date": "2023",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "DIFFAUTH",
                "itemType": "journalArticle",
                "title": "Clinical Outcomes in Liver Transplantation",
                "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Jones" }],
                "date": "2020",
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "NOAUTHOR",
                "itemType": "journalArticle",
                "title": "Clinical Outcomes in Liver Transplantation",
                "date": "2020",
                "dateAdded": "2024-04-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "DIFFTYPE",
                "itemType": "preprint",
                "title": "Clinical Outcomes in Liver Transplantation",
                "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Smith" }],
                "date": "2020",
                "dateAdded": "2024-05-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "TRASHED1",
                "itemType": "journalArticle",
                "title": "Clinical Outcomes in Liver Transplantation",
                "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Smith" }],
                "date": "2020",
                "DOI": "10.1000/trashed",
                "dateAdded": "2024-06-01T00:00:00Z"
            }),
            None,
            1,
        );
        assert_eq!(detect_duplicates(&db, DetectOptions::default()).unwrap().total, 0);

        insert_item(
            &db,
            json!({
                "key": "EXCL0001",
                "itemType": "journalArticle",
                "title": "Duplicate Paper",
                "DOI": "10.1000/dup1",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "EXCL0002",
                "itemType": "journalArticle",
                "title": "Duplicate Paper",
                "DOI": "10.1000/dup1",
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        assert_eq!(detect_duplicates(&db, DetectOptions::default()).unwrap().total, 1);
        mark_not_duplicates(&db, &["EXCL0001".into(), "EXCL0002".into()]).unwrap();
        assert_eq!(detect_duplicates(&db, DetectOptions::default()).unwrap().total, 0);
        let after = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert!(after.sets.is_empty(), "the remembered pair is no longer grouped");
    }

    #[test]
    fn duplicate_set_details_and_merge_parity() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "NEWER001",
                "itemType": "journalArticle",
                "title": "Machine Learning in Surgery",
                "DOI": "10.1000/mlsurg",
                "abstractNote": "Full abstract here.",
                "dateAdded": "2024-05-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "OLDER001",
                "itemType": "journalArticle",
                "title": "Machine learning in surgery",
                "DOI": "10.1000/mlsurg",
                "volume": "12",
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );

        let details = get_duplicate_set_details(&db, &["NEWER001".into(), "OLDER001".into()]).unwrap();
        assert_eq!(details.default_master_key, "OLDER001");
        let detail_keys: Vec<&str> = details
            .items
            .iter()
            .map(|i| i.data["key"].as_str().unwrap())
            .collect();
        assert_eq!(detail_keys, vec!["OLDER001", "NEWER001"]);
        assert!(details.differing_fields.contains(&"title".to_owned()));
        assert!(details.differing_fields.contains(&"abstractNote".to_owned()));
        assert!(details.differing_fields.contains(&"volume".to_owned()));

        // Full merge test
        db.execute("INSERT INTO collections(key, name) VALUES('COLL0001', 'Surgery')", &[])
            .unwrap();
        db.execute("INSERT INTO collections(key, name) VALUES('COLL0002', 'AI')", &[])
            .unwrap();
        insert_item(
            &db,
            json!({
                "key": "RELITEM1",
                "itemType": "book",
                "title": "Related Book",
                "dateAdded": "2023-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "MAST0001",
                "itemType": "journalArticle",
                "title": "Short title",
                "creators": [{ "creatorType": "author", "firstName": "D.", "lastName": "Patel" }],
                "date": "2024",
                "DOI": "10.1000/merge-test",
                "volume": "10",
                "tags": [{ "tag": "surgery" }],
                "collections": ["COLL0001"],
                "dateAdded": "2024-01-01T00:00:00Z"
            }),
            None,
            0,
        );
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES('COLL0001', 'MAST0001')",
            &[],
        )
        .unwrap();
        insert_attachment(&db, "ATTM0001", "MAST0001", "application/pdf", "2024-01-02T00:00:00Z");

        insert_item(
            &db,
            json!({
                "key": "DUPL0002",
                "itemType": "journalArticle",
                "title": "Comprehensive Title for Machine Learning in Surgery",
                "creators": [{ "creatorType": "author", "firstName": "David", "lastName": "Patel" }],
                "date": "2024-03-15",
                "DOI": "10.1000/merge-test",
                "abstractNote": "Detailed abstract from second duplicate.",
                "pages": "100-112",
                "tags": [{ "tag": "ml" }, { "tag": "surgery" }],
                "collections": ["COLL0002"],
                "dateAdded": "2024-02-01T00:00:00Z"
            }),
            None,
            0,
        );
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES('COLL0002', 'DUPL0002')",
            &[],
        )
        .unwrap();
        insert_item(
            &db,
            json!({
                "key": "NOTEDUP2",
                "itemType": "note",
                "note": "<p>Important clinical note</p>",
                "parentItem": "DUPL0002"
            }),
            Some("DUPL0002"),
            0,
        );
        insert_attachment(&db, "ATTDUP02", "DUPL0002", "text/html", "2024-02-02T00:00:00Z");
        change_related_in_tx(&db, "DUPL0002", &["RELITEM1".into()], true, "2024-02-03T00:00:00Z")
            .unwrap();

        insert_item(
            &db,
            json!({
                "key": "DUPL0003",
                "itemType": "preprint",
                "title": "Preprint Title",
                "creators": [{ "creatorType": "author", "firstName": "David", "lastName": "Patel" }],
                "DOI": "10.1000/merge-test",
                "tags": [{ "tag": "preprint-tag" }],
                "dateAdded": "2024-03-01T00:00:00Z"
            }),
            None,
            0,
        );

        db.execute("DELETE FROM sync_outbox", &[]).unwrap();

        let mut field_choices = BTreeMap::new();
        field_choices.insert("title".into(), "DUPL0002".into());
        field_choices.insert("creators".into(), "DUPL0002".into());
        field_choices.insert("date".into(), "DUPL0002".into());

        let merged = merge_duplicate_items(
            &db,
            MergeDuplicatesInput {
                master_key: Some("MAST0001".into()),
                other_keys: vec!["DUPL0002".into(), "DUPL0003".into()],
                field_choices,
            },
        )
        .unwrap();

        assert_eq!(merged.data["key"], "MAST0001");
        assert_eq!(
            merged.data["title"],
            "Comprehensive Title for Machine Learning in Surgery"
        );
        assert_eq!(merged.data["date"], "2024-03-15");
        assert_eq!(merged.data["volume"], "10");
        assert_eq!(
            merged.data["abstractNote"],
            "Detailed abstract from second duplicate."
        );
        assert_eq!(merged.data["pages"], "100-112");

        let mut tag_names: Vec<&str> = merged.tags.iter().map(|t| t.tag.as_str()).collect();
        tag_names.sort();
        assert_eq!(tag_names, vec!["ml", "preprint-tag", "surgery"]);

        let mut colls = merged.collections.clone();
        colls.sort();
        assert_eq!(colls, vec!["COLL0001", "COLL0002"]);

        let rel_keys: Vec<&str> = merged
            .related
            .as_ref()
            .unwrap()
            .iter()
            .map(|r| r.key.as_str())
            .collect();
        assert_eq!(rel_keys, vec!["RELITEM1"]);

        let mut child_keys: Vec<&str> = merged.children.iter().map(|c| c.key.as_str()).collect();
        child_keys.sort();
        assert_eq!(child_keys, vec!["ATTDUP02", "ATTM0001", "NOTEDUP2"]);

        let moved_note = get_item_detail_with_fs(&db, None, "NOTEDUP2", None)
            .unwrap()
            .unwrap();
        assert_eq!(moved_note.data["parentItem"], "MAST0001");

        let replaces = merged.data["relations"]["dc:replaces"].as_array().unwrap();
        assert_eq!(replaces.len(), 2);

        let d2 = get_item_detail_with_fs(&db, None, "DUPL0002", None)
            .unwrap()
            .unwrap();
        let d3 = get_item_detail_with_fs(&db, None, "DUPL0003", None)
            .unwrap()
            .unwrap();
        assert_eq!(d2.data["deleted"], 1);
        assert_eq!(d3.data["deleted"], 1);

        let outbox = db
            .query_rows("SELECT type, key, op FROM sync_outbox", &[])
            .unwrap();
        let has = |t: &str, k: &str, o: &str| {
            outbox.iter().any(|r| {
                r.get_str("type") == Some(t)
                    && r.get_str("key") == Some(k)
                    && r.get_str("op") == Some(o)
            })
        };
        assert!(has("item", "MAST0001", "upsert"));
        assert!(has("item", "NOTEDUP2", "upsert"));
        assert!(has("item", "ATTDUP02", "upsert"));
        assert!(has("item", "DUPL0002", "trash"));
        assert!(has("item", "DUPL0003", "trash"));
        assert!(db.query_rows("SELECT * FROM sync_flags", &[]).unwrap().is_empty());

        // creators chosen from DUPL0002 replace the master's
        assert_eq!(
            merged.data["creators"],
            json!([{ "creatorType": "author", "firstName": "David", "lastName": "Patel" }])
        );
        // dc:replaces holds the merged items' library URIs: http://zotero.org/users/local/<8 chars>/items/<KEY>
        let uri_ok = |uri: &str, key: &str| -> bool {
            let Some(rest) = uri.strip_prefix("http://zotero.org/users/local/") else {
                return false;
            };
            let Some((user, tail)) = rest.split_once('/') else {
                return false;
            };
            user.len() == 8
                && user
                    .chars()
                    .all(|c| matches!(c, '2'..='9' | 'A'..='Z'))
                && tail == format!("items/{key}")
        };
        let uris: Vec<&str> = replaces.iter().filter_map(Value::as_str).collect();
        assert_eq!(uris.len(), 2);
        assert!(uris.iter().any(|u| uri_ok(u, "DUPL0002")), "{uris:?}");
        assert!(uris.iter().any(|u| uri_ok(u, "DUPL0003")), "{uris:?}");
        // the merged items are in the trash, so only the NEWER001/OLDER001 pair from the first
        // half of this test is still a duplicate set (the TS test runs both halves on fresh databases)
        let after = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(after.total, 1);
        assert_eq!(after.sets[0].keys, vec!["OLDER001", "NEWER001"]);
    }

    #[test]
    fn extra_doi_label_matches_in_any_letter_case() {
        let expected = Some("10.1234/abc".to_owned());
        for label in ["DOI:", "doi:", "Doi:", "dOi:"] {
            let extra = format!("PMID: 1\n{label} 10.1234/ABC");
            assert_eq!(normalize_doi(None, Some(&extra)), expected, "label {label}");
        }
        assert_eq!(normalize_doi(None, Some("note: no identifier")), None);
    }

    #[test]
    fn lowercase_extra_doi_label_detects_duplicate_of_uppercase_label() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, item_type, title, extra) in [
            (
                "LOWER001",
                "journalArticle",
                "Highly accurate protein structure prediction with AlphaFold",
                "doi:10.1234/abc",
            ),
            (
                "UPPER001",
                "preprint",
                "Highly accurate protein structure prediction with AlphaFold: preprint",
                "DOI: 10.1234/abc",
            ),
            (
                "MIXED001",
                "conferencePaper",
                "Highly Accurate Protein Structure Prediction with AlphaFold",
                "Doi: 10.1234/ABC",
            ),
        ] {
            insert_item(
                &db,
                json!({
                    "key": key,
                    "itemType": item_type,
                    "title": title,
                    "extra": extra,
                }),
                None,
                0,
            );
        }
        let res = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(res.total, 1);
        assert_eq!(res.sets[0].reason, DuplicateReason::Doi);
        assert_eq!(res.sets[0].keys.len(), 3);
    }

    include!("duplicates_parity_tests.rs");
}
