use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::get_schema as get_api_schema;

use super::common::{normalize_date, strip_doi_prefix};
use super::csljson::{export_csl_json_items, to_csl_date_parts};
use super::csv::export_csv_items;

// ================================================================ Shared export types & helpers

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RdfAttachmentInput {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RdfCollectionInput {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub parent_key: Option<String>,
    #[serde(default)]
    pub item_keys: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportItemInput {
    pub data: Map<String, Value>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub notes: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub files: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub links: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub auto_tags: Vec<String>,
    #[serde(default)]
    pub note_html: Option<Vec<String>>,
    #[serde(default)]
    pub attachments: Option<Vec<RdfAttachmentInput>>,
}

fn de_null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let opt = Option::<Vec<T>>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptionsInput {
    #[serde(default)]
    pub collections: Option<Vec<RdfCollectionInput>>,
    #[serde(default)]
    pub include_notes: Option<bool>,
}

pub(crate) fn parse_export_items(items_json: &str) -> CoreResult<Vec<ExportItemInput>> {
    Ok(serde_json::from_str(items_json)?)
}

pub(crate) fn val_to_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| val_to_str(Some(x)))
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

fn is_truthy_str(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        _ => true,
    }
}

fn nullish_str<'a>(candidates: &[Option<&'a Value>]) -> String {
    for c in candidates {
        match c {
            Some(Value::Null) | None => continue,
            Some(v) => return val_to_str(Some(v)),
        }
    }
    String::new()
}

/// Exact port of `parseYear` in `core/src/db.ts` (`/(?<!\d)(\d{4})(?!\d)/`).
pub(crate) fn parse_year(date: Option<&Value>) -> Option<i64> {
    let s = date?.as_str()?;
    let b = s.as_bytes();
    let mut i = 0;
    while i + 4 <= b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 4 {
                if let Ok(y) = s[start..i].parse::<i64>() {
                    return Some(y);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Exact port of `getBase` in `core/src/io/common.ts`.
pub(crate) fn get_base_map(data: &Map<String, Value>, base: &str) -> String {
    if let Some(Value::String(s)) = data.get(base) {
        if !s.is_empty() {
            return s.clone();
        }
    }
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if let Some(t) = get_api_schema().item_types.iter().find(|x| x.item_type == item_type) {
        for f in &t.fields {
            if f.base_field.as_deref() == Some(base) {
                if let Some(Value::String(s)) = data.get(&f.field) {
                    if !s.is_empty() {
                        return s.clone();
                    }
                }
            }
        }
    }
    String::new()
}

pub(crate) fn is_single_field_creator(c: &Map<String, Value>) -> bool {
    let has_name = c.get("name").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let has_last = c
        .get("lastName")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_first = c
        .get("firstName")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    has_name && !has_last && !has_first
}

pub(crate) fn creator_last(c: &Map<String, Value>) -> String {
    c.get("lastName")
        .and_then(Value::as_str)
        .or_else(|| c.get("name").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_owned()
}

pub(crate) fn creator_family_given(c: &Map<String, Value>) -> String {
    if is_single_field_creator(c) {
        return c.get("name").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    }
    let l = c.get("lastName").and_then(Value::as_str).unwrap_or("").trim();
    let f = c.get("firstName").and_then(Value::as_str).unwrap_or("").trim();
    if f.is_empty() {
        l.to_owned()
    } else {
        format!("{l}, {f}")
    }
}

fn split_page_range(pages: &str) -> Option<(&str, &str)> {
    // /^\s*([^\s–—-]+)\s*[-–—]+\s*([^\s–—-]+)\s*$/
    let t = pages.trim();
    if t.is_empty() {
        return None;
    }
    let is_sep = |c: char| c == '-' || c == '\u{2013}' || c == '\u{2014}';
    let mut first_end = None;
    let mut sep_start = None;
    for (idx, ch) in t.char_indices() {
        if is_sep(ch) {
            sep_start = Some(idx);
            break;
        }
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            if first_end.is_none() {
                first_end = Some(idx);
            }
        } else if first_end.is_some() {
            return None;
        }
    }
    let sep_idx = sep_start?;
    let p1 = &t[..first_end.unwrap_or(sep_idx)];
    if p1.is_empty() {
        return None;
    }
    let mut rest = &t[sep_idx..];
    rest = rest.trim_start_matches(is_sep);
    rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if rest.is_empty() {
        return None;
    }
    for ch in rest.chars() {
        if is_sep(ch) || ch.is_whitespace() || ch == '\u{FEFF}' {
            return None;
        }
    }
    Some((p1, rest))
}

// ================================================================ LaTeX (latex.ts)

fn ascii_special(ch: char) -> Option<&'static str> {
    match ch {
        '\\' => Some("\\textbackslash{}"),
        '{' => Some("\\{"),
        '}' => Some("\\}"),
        '&' => Some("\\&"),
        '%' => Some("\\%"),
        '$' => Some("\\$"),
        '#' => Some("\\#"),
        '_' => Some("\\_"),
        '~' => Some("\\textasciitilde{}"),
        '^' => Some("\\textasciicircum{}"),
        _ => None,
    }
}

fn special_to_latex(ch: char) -> Option<&'static str> {
    match ch {
        '\u{00df}' => Some("{\\ss}"),
        '\u{00f8}' => Some("{\\o}"),
        '\u{00d8}' => Some("{\\O}"),
        '\u{00e6}' => Some("{\\ae}"),
        '\u{00c6}' => Some("{\\AE}"),
        '\u{0153}' => Some("{\\oe}"),
        '\u{0152}' => Some("{\\OE}"),
        '\u{0142}' => Some("{\\l}"),
        '\u{0141}' => Some("{\\L}"),
        '\u{0131}' => Some("{\\i}"),
        '\u{00f0}' => Some("{\\dh}"),
        '\u{00d0}' => Some("{\\DH}"),
        '\u{00fe}' => Some("{\\th}"),
        '\u{00de}' => Some("{\\TH}"),
        '\u{0111}' => Some("{\\dj}"),
        '\u{0110}' => Some("{\\DJ}"),
        '\u{014b}' => Some("{\\ng}"),
        '\u{014a}' => Some("{\\NG}"),
        _ => None,
    }
}

fn symbol_to_latex(ch: char) -> Option<&'static str> {
    match ch {
        '\u{2013}' => Some("--"),
        '\u{2014}' => Some("---"),
        '\u{2018}' => Some("`"),
        '\u{2019}' => Some("'"),
        '\u{201c}' => Some("``"),
        '\u{201d}' => Some("''"),
        '\u{00a0}' => Some("~"),
        '\u{2026}' => Some("\\ldots{}"),
        '\u{00a9}' => Some("\\copyright{}"),
        '\u{00ae}' => Some("\\textregistered{}"),
        '\u{00b1}' => Some("$\\pm$"),
        '\u{00d7}' => Some("$\\times$"),
        '\u{00b5}' => Some("$\\mu$"),
        '\u{00a3}' => Some("\\pounds{}"),
        '\u{00a7}' => Some("\\S{}"),
        '\u{00b0}' => Some("\\textdegree{}"),
        _ => None,
    }
}

fn combining_to_cmd(mark: char) -> Option<&'static str> {
    match mark {
        '\u{0300}' => Some("`"),
        '\u{0301}' => Some("'"),
        '\u{0302}' => Some("^"),
        '\u{0303}' => Some("~"),
        '\u{0304}' => Some("="),
        '\u{0306}' => Some("u"),
        '\u{0307}' => Some("."),
        '\u{0308}' => Some("\""),
        '\u{030a}' => Some("r"),
        '\u{030b}' => Some("H"),
        '\u{030c}' => Some("v"),
        '\u{0323}' => Some("d"),
        '\u{0327}' => Some("c"),
        '\u{0328}' => Some("k"),
        '\u{0331}' => Some("b"),
        _ => None,
    }
}

/// Unicode text -> LaTeX source for a BibTeX field. Exact port of `toLatex` in `core/src/io/latex.ts`.
pub fn to_latex(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.nfc() {
        if let Some(rep) = ascii_special(ch) {
            out.push_str(rep);
        } else if let Some(rep) = special_to_latex(ch) {
            out.push_str(rep);
        } else if let Some(rep) = symbol_to_latex(ch) {
            out.push_str(rep);
        } else if (ch as u32) < 0x80 {
            out.push(ch);
        } else {
            let mut d_chars = [char::default(); 4];
            let mut d_len = 0usize;
            for dc in ch.nfd() {
                if d_len < d_chars.len() {
                    d_chars[d_len] = dc;
                    d_len += 1;
                } else {
                    d_len += 1;
                    break;
                }
            }
            let cmd = if d_len == 2 && d_chars[0].is_ascii_alphabetic() {
                combining_to_cmd(d_chars[1])
            } else {
                None
            };
            match cmd {
                None => out.push(ch),
                Some("r") if d_chars[0] == 'a' || d_chars[0] == 'A' => {
                    out.push_str(if d_chars[0] == 'a' { "{\\aa}" } else { "{\\AA}" });
                }
                Some(c) => {
                    let mut buf = [0u8; 4];
                    let base_str = d_chars[0].encode_utf8(&mut buf);
                    let letter = if d_chars[0] == 'i' && c != "c" && c != "k" {
                        "\\i"
                    } else {
                        base_str
                    };
                    if c.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()) {
                        out.push_str("{\\");
                        out.push_str(c);
                        out.push('{');
                        out.push_str(letter);
                        out.push_str("}}");
                    } else if letter.len() > 1 {
                        out.push_str("{\\");
                        out.push_str(c);
                        out.push('{');
                        out.push_str(letter);
                        out.push_str("}}");
                    } else {
                        out.push_str("{\\");
                        out.push_str(c);
                        out.push_str(letter);
                        out.push('}');
                    }
                }
            }
        }
    }
    out
}

// ================================================================ BibTeX / BibLaTeX (bibtex.ts)

fn is_stop_word(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "on"
            | "of"
            | "in"
            | "for"
            | "and"
            | "or"
            | "to"
            | "with"
            | "from"
            | "by"
            | "at"
            | "is"
            | "are"
            | "as"
            | "its"
            | "into"
            | "using"
            | "towards"
            | "toward"
            | "via"
            | "their"
            | "this"
            | "that"
            | "do"
            | "does"
            | "how"
            | "what"
            | "why"
    )
}

fn ascii_fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.nfd() {
        if ('\u{0300}'..='\u{036f}').contains(&ch) {
            continue;
        }
        match ch {
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'ß' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            _ => out.push(ch),
        }
    }
    out
}

fn citation_key_for(data: &Map<String, Value>) -> String {
    let creators: Vec<&Map<String, Value>> = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let chosen = creators
        .iter()
        .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .or_else(|| {
            creators
                .iter()
                .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("editor"))
        })
        .or_else(|| creators.first())
        .copied();
    let mut author = chosen.map(creator_last).unwrap_or_default();
    if let Some(c) = chosen {
        if is_single_field_creator(c) {
            if let Some(first_tok) = author.split_whitespace().next() {
                author = first_tok.to_owned();
            }
        }
    }
    let author_clean: String = ascii_fold(&author)
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();

    let year = parse_year(data.get("date")).map(|y| y.to_string()).unwrap_or_default();

    let title_ascii = ascii_fold(&val_to_str(data.get("title"))).to_ascii_lowercase();
    let mut words: Vec<&str> = Vec::new();
    let b = title_ascii.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_lowercase() || b[i].is_ascii_digit() {
            let s = i;
            while i < b.len() && (b[i].is_ascii_lowercase() || b[i].is_ascii_digit()) {
                i += 1;
            }
            words.push(&title_ascii[s..i]);
        } else {
            i += 1;
        }
    }
    let word = words
        .iter()
        .copied()
        .find(|w| w.len() > 2 && !is_stop_word(w))
        .or_else(|| words.first().copied())
        .unwrap_or("");

    let combined = format!("{author_clean}{year}{word}");
    if combined.is_empty() {
        val_to_str(data.get("key"))
    } else {
        combined
    }
}

fn sanitize_key(k: &str) -> String {
    ascii_fold(k)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-' | '+' | '/'))
        .collect()
}

fn suffix(n: usize) -> String {
    let mut s = String::new();
    let mut x = n as isize;
    loop {
        let ch = (b'a' + (x % 26) as u8) as char;
        s.insert(0, ch);
        x = (x / 26) - 1;
        if x < 0 {
            break;
        }
    }
    s
}

pub(crate) fn citation_keys(items: &[&Map<String, Value>]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for &d in items {
        let stored = d
            .get("citationKey")
            .and_then(Value::as_str)
            .map(sanitize_key)
            .unwrap_or_default();
        let base = if !stored.is_empty() {
            stored
        } else {
            let ck = sanitize_key(&citation_key_for(d));
            if !ck.is_empty() {
                ck
            } else {
                val_to_str(d.get("key"))
            }
        };
        let mut key = base.clone();
        let mut n = 0usize;
        while used.contains(&key.to_ascii_lowercase()) {
            key = format!("{base}{}", suffix(n));
            n += 1;
        }
        used.insert(key.to_ascii_lowercase());
        out.push(key);
    }
    out
}

const MONTH_ABBR: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn bib_entry_type(data: &Map<String, Value>, biblatex: bool) -> (&'static str, Option<&'static str>) {
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    match item_type {
        "journalArticle" | "magazineArticle" | "newspaperArticle" => ("article", None),
        "book" => ("book", None),
        "bookSection" => ("incollection", None),
        "conferencePaper" => ("inproceedings", None),
        "thesis" => {
            let t = nullish_str(&[data.get("thesisType"), data.get("type")]).to_ascii_lowercase();
            let master = t.contains("master") || t.contains("msc") || t.contains("mphil") || has_word(&t, "ma");
            if biblatex {
                ("thesis", Some(if master { "mathesis" } else { "phdthesis" }))
            } else {
                (if master { "mastersthesis" } else { "phdthesis" }, None)
            }
        }
        "report" => (if biblatex { "report" } else { "techreport" }, None),
        "webpage" | "blogPost" | "forumPost" | "preprint" => (if biblatex { "online" } else { "misc" }, None),
        "manuscript" => ("unpublished", None),
        "patent" => (if biblatex { "patent" } else { "misc" }, None),
        "computerProgram" => (if biblatex { "software" } else { "misc" }, None),
        "dataset" => (if biblatex { "dataset" } else { "misc" }, None),
        "standard" => (if biblatex { "standard" } else { "misc" }, None),
        _ => ("misc", None),
    }
}

fn has_word(haystack_lower: &str, word: &str) -> bool {
    let b = haystack_lower.as_bytes();
    let wb = word.as_bytes();
    let mut i = 0;
    while let Some(rel) = haystack_lower[i..].find(word) {
        let start = i + rel;
        let end = start + wb.len();
        let left_ok = start == 0 || !(b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_');
        let right_ok = end == b.len() || !(b[end].is_ascii_alphanumeric() || b[end] == b'_');
        if left_ok && right_ok {
            return true;
        }
        i = end;
    }
    false
}

fn bib_name_list<'a, I>(creators: I) -> String
where
    I: Iterator<Item = &'a Map<String, Value>>,
{
    creators
        .filter_map(|c| {
            let s = if is_single_field_creator(c) {
                let name = c.get("name").and_then(Value::as_str).unwrap_or("").trim();
                format!("{{{}}}", to_latex(name))
            } else {
                to_latex(&creator_family_given(c))
            };
            if s.is_empty() { None } else { Some(s) }
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

fn bib_pages(raw: &str) -> String {
    let step1 = raw.replace(['\u{2013}', '\u{2014}'], "--");
    let mut out = String::with_capacity(step1.len() + 4);
    let bytes = step1.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'-' {
                i += 1;
            }
            if i - start == 1 {
                out.push_str("--");
            } else {
                out.push_str(&step1[start..i]);
            }
        } else {
            let ch = step1[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn put_bib(fields: &mut Vec<(&'static str, String)>, name: &'static str, value: &str, raw: bool) {
    let v = value.trim();
    if !v.is_empty() {
        fields.push((name, if raw { v.to_owned() } else { to_latex(v) }));
    }
}

fn bib_entry(item: &ExportItemInput, key: &str, biblatex: bool) -> String {
    let d = &item.data;
    let mut fields: Vec<(&'static str, String)> = Vec::new();

    let (entry_type, thesis_type) = bib_entry_type(d, biblatex);
    let creators: Vec<&Map<String, Value>> = d
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();

    let has_author = creators
        .iter()
        .any(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"));
    let authors = bib_name_list(creators.iter().copied().filter(|c| {
        let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
        if has_author {
            ct == "author"
        } else {
            !matches!(
                ct,
                "editor" | "seriesEditor" | "translator" | "bookAuthor" | "reviewedAuthor"
            )
        }
    }));
    if !authors.is_empty() {
        fields.push(("author", authors));
    }

    let editors = bib_name_list(creators.iter().copied().filter(|c| {
        matches!(
            c.get("creatorType").and_then(Value::as_str),
            Some("editor" | "seriesEditor")
        )
    }));
    if !editors.is_empty() {
        fields.push(("editor", editors));
    }

    if biblatex {
        let tr = bib_name_list(
            creators
                .iter()
                .copied()
                .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("translator")),
        );
        if !tr.is_empty() {
            fields.push(("translator", tr));
        }
        let ba = bib_name_list(
            creators
                .iter()
                .copied()
                .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("bookAuthor")),
        );
        if !ba.is_empty() {
            fields.push(("bookauthor", ba));
        }
    }

    put_bib(&mut fields, "title", &val_to_str(d.get("title")), false);
    let container = get_base_map(d, "publicationTitle");
    if entry_type == "article" {
        put_bib(
            &mut fields,
            if biblatex { "journaltitle" } else { "journal" },
            &container,
            false,
        );
    } else if entry_type == "incollection" || entry_type == "inproceedings" {
        put_bib(&mut fields, "booktitle", &container, false);
    } else if !container.is_empty() {
        put_bib(
            &mut fields,
            if biblatex { "journaltitle" } else { "howpublished" },
            &container,
            false,
        );
    }

    if entry_type == "article" && biblatex {
        put_bib(&mut fields, "shortjournal", &get_base_map(d, "journalAbbreviation"), false);
    }
    if entry_type == "inproceedings" {
        put_bib(
            &mut fields,
            if biblatex { "eventtitle" } else { "organization" },
            &val_to_str(d.get("conferenceName")),
            false,
        );
    }
    let series_base = get_base_map(d, "series");
    let series = if !series_base.is_empty() {
        series_base
    } else {
        val_to_str(d.get("seriesTitle"))
    };
    put_bib(&mut fields, "series", &series, false);
    put_bib(&mut fields, "volume", &val_to_str(d.get("volume")), false);

    let number = if entry_type == "article" {
        val_to_str(d.get("issue"))
    } else {
        nullish_str(&[
            d.get("reportNumber"),
            d.get("patentNumber"),
            d.get("issue"),
            d.get("seriesNumber"),
            d.get("number"),
        ])
    };
    put_bib(&mut fields, "number", &number, false);
    put_bib(&mut fields, "pages", &bib_pages(&val_to_str(d.get("pages"))), false);

    let publisher = get_base_map(d, "publisher");
    let pub_field = if entry_type == "phdthesis" || entry_type == "mastersthesis" {
        "school"
    } else if (biblatex && (entry_type == "thesis" || entry_type == "report")) || entry_type == "techreport" {
        "institution"
    } else {
        "publisher"
    };
    put_bib(&mut fields, pub_field, &publisher, false);
    put_bib(
        &mut fields,
        if biblatex { "location" } else { "address" },
        &val_to_str(d.get("place")),
        false,
    );
    put_bib(&mut fields, "edition", &val_to_str(d.get("edition")), false);

    let date_raw = val_to_str(d.get("date"));
    let parts = if !date_raw.is_empty() {
        to_csl_date_parts(&date_raw)
    } else {
        None
    };
    if biblatex {
        let iso = parts
            .as_ref()
            .map(|ps| {
                ps.iter()
                    .enumerate()
                    .map(|(i, p)| if i == 0 { format!("{p:04}") } else { format!("{p:02}") })
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .unwrap_or_default();
        if !iso.is_empty() {
            fields.push(("date", iso));
        } else if is_truthy_str(d.get("date")) {
            put_bib(&mut fields, "date", &date_raw, false);
        }
    } else {
        let y = parts
            .as_ref()
            .and_then(|ps| ps.first().copied().map(i64::from))
            .or_else(|| parse_year(d.get("date")));
        if let Some(yr) = y {
            fields.push(("year", yr.to_string()));
        }
        if let Some(m) = parts.as_ref().and_then(|ps| ps.get(1).copied()) {
            if (1..=12).contains(&m) {
                fields.push(("month", MONTH_ABBR[(m - 1) as usize].to_owned()));
            }
        }
    }

    if biblatex {
        if let Some(tt) = thesis_type {
            put_bib(&mut fields, "type", tt, true);
        }
    } else if entry_type == "techreport" {
        put_bib(&mut fields, "type", &val_to_str(d.get("reportType")), false);
    }

    let doi_raw = val_to_str(d.get("DOI"));
    let doi = strip_doi_prefix(doi_raw.trim()).to_ascii_lowercase();
    if !doi.is_empty() {
        fields.push(("doi", if biblatex { doi } else { to_latex(&doi) }));
    }
    put_bib(&mut fields, "issn", &val_to_str(d.get("ISSN")), false);
    put_bib(&mut fields, "isbn", &val_to_str(d.get("ISBN")), false);
    put_bib(&mut fields, "url", &val_to_str(d.get("url")), true);
    if is_truthy_str(d.get("accessDate")) {
        let first10: String = val_to_str(d.get("accessDate")).chars().take(10).collect();
        put_bib(&mut fields, "urldate", &normalize_date(&first10), true);
    }
    put_bib(&mut fields, "abstract", &val_to_str(d.get("abstractNote")), false);
    put_bib(&mut fields, "language", &val_to_str(d.get("language")), false);
    put_bib(&mut fields, "shorttitle", &val_to_str(d.get("shortTitle")), false);

    if d.get("itemType").and_then(Value::as_str) == Some("preprint") && is_truthy_str(d.get("number")) {
        put_bib(&mut fields, "eprint", &val_to_str(d.get("number")), true);
        let pub_or_repo = nullish_str(&[d.get("publisher"), d.get("repository")]);
        let eprint_type = if pub_or_repo.to_ascii_lowercase().contains("arxiv") {
            "arXiv"
        } else {
            &pub_or_repo
        };
        put_bib(
            &mut fields,
            if biblatex { "eprinttype" } else { "archiveprefix" },
            eprint_type,
            true,
        );
    }
    if !item.tags.is_empty() {
        put_bib(&mut fields, "keywords", &item.tags.join(", "), false);
    }
    let extra_raw = val_to_str(d.get("extra"));
    if !extra_raw.is_empty() {
        let extra_lines: Vec<&str> = extra_raw
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .filter(|l| !l.trim().is_empty() && !is_citation_key_line(l))
            .collect();
        if !extra_lines.is_empty() {
            // one line each, so `Key: value` lines read back as such
            put_bib(&mut fields, "note", &extra_lines.join("\n"), false);
        }
    }
    if !item.notes.is_empty() {
        put_bib(&mut fields, "annote", &item.notes.join("\n\n"), false);
    }

    let body = fields
        .iter()
        .map(|(k, v)| {
            if *k == "month" && !biblatex {
                format!("  {k} = {v}")
            } else {
                format!("  {k} = {{{v}}}")
            }
        })
        .collect::<Vec<_>>()
        .join(",\n");

    format!("@{entry_type}{{{key},\n{body}\n}}")
}

fn is_citation_key_line(line: &str) -> bool {
    let t = line.trim_start();
    let b = t.as_bytes();
    if b.len() < 12 || !b[..12].eq_ignore_ascii_case(b"citation key") {
        return false;
    }
    let after = t[12..].trim_start();
    after.starts_with(':')
}

/// Coarse JSON-string API for `exportBibtex` in `core/src/io/bibtex.ts`.
pub fn export_bibtex(items_json: &str, flavor: &str) -> CoreResult<String> {
    let biblatex = match flavor {
        "bibtex" => false,
        "biblatex" => true,
        _ => {
            return Err(CoreError::InvalidInput(format!(
                "unknown bibtex flavor: {flavor} (expected bibtex or biblatex)"
            )));
        }
    };
    let items = parse_export_items(items_json)?;
    Ok(export_bibtex_items(&items, biblatex))
}

pub(crate) fn export_bibtex_items(items: &[ExportItemInput], biblatex: bool) -> String {
    if items.is_empty() {
        return String::new();
    }
    let refs: Vec<&Map<String, Value>> = items.iter().map(|i| &i.data).collect();
    let keys = citation_keys(&refs);
    let mut out = items
        .iter()
        .enumerate()
        .map(|(i, it)| bib_entry(it, &keys[i], biblatex))
        .collect::<Vec<_>>()
        .join("\n\n");
    out.push('\n');
    out
}

// ================================================================ RIS (ris.ts)

fn type_to_ty(item_type: &str) -> &'static str {
    match item_type {
        "journalArticle" => "JOUR",
        "book" => "BOOK",
        "bookSection" => "CHAP",
        "conferencePaper" => "CPAPER",
        "thesis" => "THES",
        "report" => "RPRT",
        "webpage" => "ELEC",
        "blogPost" => "BLOG",
        "magazineArticle" => "MGZN",
        "newspaperArticle" => "NEWS",
        "manuscript" => "UNPB",
        "patent" => "PAT",
        "computerProgram" => "COMP",
        "dataset" => "DATA",
        "encyclopediaArticle" => "ENCYC",
        "dictionaryEntry" => "DICT",
        "presentation" => "SLIDE",
        "map" => "MAP",
        "film" => "MPCT",
        "videoRecording" => "VIDEO",
        "audioRecording" => "SOUND",
        "artwork" => "ART",
        "email" => "ICOMM",
        "letter" => "PCOMM",
        "statute" => "STAT",
        "bill" => "BILL",
        "case" => "CASE",
        "hearing" => "HEAR",
        "preprint" => "PPRINT",
        "standard" => "STAND",
        _ => "GEN",
    }
}

fn one_line(s: &str) -> String {
    // s.replace(/\s*\r?\n\s*/g, " ").trim()
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' || (chars[i] == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n') {
            while !out.is_empty() && out.chars().last().is_some_and(|c| c.is_whitespace() || c == '\u{FEFF}') {
                out.pop();
            }
            out.push(' ');
            if chars[i] == '\r' {
                i += 2;
            } else {
                i += 1;
            }
            while i < chars.len() && (chars[i].is_whitespace() || chars[i] == '\u{FEFF}') {
                i += 1;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out.trim().to_owned()
}

fn ris_date_parse(s: &str) -> Option<(u32, Option<u32>, Option<u32>)> {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 4 && b[0..4].iter().all(|c| c.is_ascii_digit()) {
        let y: u32 = t[0..4].parse().ok()?;
        let mut p = 4;
        let mut m: Option<u32> = None;
        let mut d: Option<u32> = None;
        if p < b.len() && b[p] == b'/' {
            p += 1;
            let ms = p;
            while p < b.len() && b[p].is_ascii_digit() && p - ms < 2 {
                p += 1;
            }
            if p > ms {
                let mv: u32 = t[ms..p].parse().ok()?;
                if mv > 0 {
                    m = Some(mv);
                }
            }
            if p < b.len() && b[p] == b'/' {
                p += 1;
                let ds = p;
                while p < b.len() && b[p].is_ascii_digit() && p - ds < 2 {
                    p += 1;
                }
                if p > ds {
                    let dv: u32 = t[ds..p].parse().ok()?;
                    if dv > 0 {
                        d = Some(dv);
                    }
                }
            }
        }
        return Some((y, m, d));
    }
    let n = normalize_date(s);
    let nb = n.as_bytes();
    if nb.len() >= 4 && nb[0..4].iter().all(|c| c.is_ascii_digit()) {
        let y: u32 = n[0..4].parse().ok()?;
        let m = if nb.len() >= 7 && nb[4] == b'-' && nb[5..7].iter().all(|c| c.is_ascii_digit()) {
            n[5..7].parse().ok()
        } else {
            None
        };
        let d = if nb.len() >= 10 && nb[7] == b'-' && nb[8..10].iter().all(|c| c.is_ascii_digit()) {
            n[8..10].parse().ok()
        } else {
            None
        };
        return Some((y, m, d));
    }
    None
}

fn put_ris(lines: &mut Vec<String>, tag: &str, v: &str) {
    let s = one_line(v);
    if !s.is_empty() {
        lines.push(format!("{tag}  - {s}"));
    }
}

fn ris_record(item: &ExportItemInput) -> String {
    let d = &item.data;
    let item_type = d.get("itemType").and_then(Value::as_str).unwrap_or("");
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!("TY  - {}", type_to_ty(item_type)));
    put_ris(&mut lines, "TI", &val_to_str(d.get("title")));

    let creators: Vec<&Map<String, Value>> = d
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let has_author = creators
        .iter()
        .any(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"));
    for c in creators {
        let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
        let is_author = if has_author {
            ct == "author"
        } else {
            !matches!(
                ct,
                "editor" | "seriesEditor" | "translator" | "bookAuthor" | "reviewedAuthor"
            )
        };
        let tag = if is_author {
            Some("AU")
        } else {
            match ct {
                "editor" => Some("ED"),
                "seriesEditor" => Some("A3"),
                "translator" => Some("A4"),
                "bookAuthor" => Some("A1"),
                _ => None,
            }
        };
        if let Some(tg) = tag {
            let formatted = if is_single_field_creator(c) {
                format!("{},", val_to_str(c.get("name")))
            } else {
                creator_family_given(c)
            };
            put_ris(&mut lines, tg, &formatted);
        }
    }

    put_ris(&mut lines, "T2", &get_base_map(d, "publicationTitle"));
    if item_type == "journalArticle" {
        put_ris(&mut lines, "J2", &val_to_str(d.get("journalAbbreviation")));
    }
    let t3 = if is_truthy_str(d.get("seriesTitle")) {
        val_to_str(d.get("seriesTitle"))
    } else {
        get_base_map(d, "series")
    };
    put_ris(&mut lines, "T3", &t3);
    if item_type == "conferencePaper" {
        put_ris(&mut lines, "C3", &val_to_str(d.get("conferenceName")));
    }

    let date_raw = val_to_str(d.get("date"));
    let parts = if !date_raw.is_empty() {
        to_csl_date_parts(&date_raw)
    } else {
        None
    };
    let y = parts
        .as_ref()
        .and_then(|ps| ps.first().copied().map(i64::from))
        .or_else(|| parse_year(d.get("date")));
    if let Some(yr) = y {
        put_ris(&mut lines, "PY", &yr.to_string());
    }
    if let Some(ps) = &parts {
        if ps.len() > 1 {
            let da = ps
                .iter()
                .enumerate()
                .map(|(i, p)| if i == 0 { p.to_string() } else { format!("{p:02}") })
                .collect::<Vec<_>>()
                .join("/")
                + "/";
            put_ris(&mut lines, "DA", &da);
        }
    } else if y.is_none() && is_truthy_str(d.get("date")) {
        put_ris(&mut lines, "DA", &date_raw);
    }

    put_ris(&mut lines, "AB", &val_to_str(d.get("abstractNote")));
    put_ris(&mut lines, "VL", &val_to_str(d.get("volume")));
    put_ris(&mut lines, "IS", &val_to_str(d.get("issue")));

    let pages = val_to_str(d.get("pages"));
    if let Some((sp, ep)) = split_page_range(&pages) {
        put_ris(&mut lines, "SP", sp);
        put_ris(&mut lines, "EP", ep);
    } else {
        put_ris(&mut lines, "SP", &pages);
    }

    put_ris(&mut lines, "PB", &get_base_map(d, "publisher"));
    put_ris(&mut lines, "CY", &val_to_str(d.get("place")));
    put_ris(&mut lines, "LA", &val_to_str(d.get("language")));
    put_ris(&mut lines, "ET", &val_to_str(d.get("edition")));
    put_ris(&mut lines, "SN", &val_to_str(d.get("ISBN")));
    put_ris(&mut lines, "SN", &val_to_str(d.get("ISSN")));
    put_ris(&mut lines, "DO", &val_to_str(d.get("DOI")));
    put_ris(&mut lines, "UR", &val_to_str(d.get("url")));
    put_ris(&mut lines, "ST", &val_to_str(d.get("shortTitle")));
    put_ris(&mut lines, "CN", &val_to_str(d.get("callNumber")));
    put_ris(&mut lines, "DB", &val_to_str(d.get("libraryCatalog")));

    if is_truthy_str(d.get("accessDate")) {
        let first10: String = val_to_str(d.get("accessDate"))
            .chars()
            .take(10)
            .collect::<String>()
            .replace('-', "/");
        if let Some((ay, am, ad)) = ris_date_parse(&first10) {
            let ms = am.map(|m| format!("{m:02}")).unwrap_or_default();
            let ds = ad.map(|day| format!("{day:02}")).unwrap_or_default();
            put_ris(&mut lines, "Y2", &format!("{ay}/{ms}/{ds}/"));
        }
    }

    let m3 = nullish_str(&[
        d.get("thesisType"),
        d.get("reportType"),
        d.get("websiteType"),
        d.get("genre"),
        d.get("type"),
    ]);
    put_ris(&mut lines, "M3", &m3);
    let m1 = nullish_str(&[
        d.get("reportNumber"),
        d.get("patentNumber"),
        d.get("number"),
        d.get("seriesNumber"),
    ]);
    put_ris(&mut lines, "M1", &m1);
    let extra = val_to_str(d.get("extra")).replace("\r\n", "; ").replace('\n', "; ");
    put_ris(&mut lines, "M2", &extra);

    for t in &item.tags {
        put_ris(&mut lines, "KW", t);
    }
    for n in &item.notes {
        put_ris(&mut lines, "N1", n);
    }
    lines.push("ER  - ".to_owned());
    lines.join("\r\n")
}

/// Coarse JSON-string API for `exportRis` in `core/src/io/ris.ts`.
pub fn export_ris(items_json: &str) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    Ok(export_ris_items(&items))
}

pub(crate) fn export_ris_items(items: &[ExportItemInput]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = items.iter().map(ris_record).collect::<Vec<_>>().join("\r\n\r\n");
    out.push_str("\r\n");
    out
}

// ================================================================ MODS (mods.ts)

fn to_type_of_resource(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "still image",
        "audioRecording" => "sound recording",
        "computerProgram" | "webpage" | "blogPost" => "software, multimedia",
        "film" | "videoRecording" | "tvBroadcast" => "moving image",
        "map" => "cartographic",
        "podcast" | "radioBroadcast" => "sound recording-nonmusical",
        "presentation" => "mixed material",
        _ => "",
    }
}

fn to_marc_genre(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "art original",
        "audioRecording" => "sound",
        "bill" | "statute" => "legislation",
        "blogPost" | "forumPost" | "webpage" => "web site",
        "book" | "bookSection" => "book",
        "case" => "legal case and case notes",
        "conferencePaper" => "conference publication",
        "dictionaryEntry" => "dictionary",
        "email" | "instantMessage" | "letter" => "letter",
        "encyclopediaArticle" => "encyclopedia",
        "film" => "motion picture",
        "hearing" => "government publication",
        "interview" => "interview",
        "journalArticle" => "journal",
        "magazineArticle" => "periodical",
        "map" => "map",
        "newspaperArticle" => "newspaper",
        "patent" => "patent",
        "podcast" => "speech",
        "radioBroadcast" => "sound",
        "report" => "technical report",
        "thesis" => "thesis",
        "videoRecording" => "videorecording",
        _ => "",
    }
}

fn to_marc_relator(creator_type: &str) -> &'static str {
    match creator_type {
        "author" => "aut",
        "editor" => "edt",
        "contributor" => "ctb",
        "seriesEditor" => "pbd",
        "translator" => "trl",
        "composer" => "cmp",
        "wordsBy" => "lyr",
        "performer" => "prf",
        "recipient" => "rcp",
        _ => "ctb",
    }
}

fn is_partial_mods_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "blogPost"
            | "bookSection"
            | "conferencePaper"
            | "dictionaryEntry"
            | "encyclopediaArticle"
            | "forumPost"
            | "journalArticle"
            | "magazineArticle"
            | "newspaperArticle"
            | "webpage"
    )
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xml_attrs(attrs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for &(k, v) in attrs {
        if !v.is_empty() {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            out.push_str(&xml_escape(v));
            out.push('"');
        }
    }
    out
}

fn xml_tag(name: &str, value: &str, attrs: &[(&str, &str)]) -> String {
    let v = value.trim();
    if v.is_empty() {
        String::new()
    } else {
        format!("<{name}{}>{}</{name}>", xml_attrs(attrs), xml_escape(v))
    }
}

fn xml_wrap(name: &str, attrs: &[(&str, &str)], inner: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(inner.len() + 2);
    out.push(format!("<{name}{}>", xml_attrs(attrs)));
    for line in inner {
        if !line.is_empty() {
            out.push(format!("  {line}"));
        }
    }
    out.push(format!("</{name}>"));
    out
}

fn strip_mods_note_html(note: &str) -> String {
    // note.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim()
    let mut stripped = String::with_capacity(note.len());
    let mut i = 0;
    let bytes = note.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == b'>') {
                if rel > 0 {
                    stripped.push(' ');
                    i = i + 1 + rel + 1;
                    continue;
                }
            }
        }
        let ch = note[i..].chars().next().unwrap();
        stripped.push(ch);
        i += ch.len_utf8();
    }
    let mut out = String::with_capacity(stripped.len());
    let mut in_ws = false;
    for ch in stripped.trim().chars() {
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            if !out.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                out.push(' ');
                in_ws = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Coarse JSON-string API for `exportMods` in `core/src/io/mods.ts`.
pub fn export_mods(items_json: &str) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    Ok(export_mods_items(&items))
}

pub(crate) fn export_mods_items(items: &[ExportItemInput]) -> String {
    let mut out: Vec<String> = vec![
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>".to_owned(),
        "<modsCollection xmlns=\"http://www.loc.gov/mods/v3\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.loc.gov/mods/v3 http://www.loc.gov/standards/mods/v3/mods-3-2.xsd\">".to_owned(),
    ];

    for item in items {
        let d = &item.data;
        let item_type = d.get("itemType").and_then(Value::as_str).unwrap_or("");
        let partial = is_partial_mods_type(item_type);
        let mut body: Vec<String> = Vec::new();
        let mut host: Vec<String> = Vec::new();
        let mut series: Vec<String> = Vec::new();

        if is_truthy_str(d.get("title")) {
            body.extend(xml_wrap(
                "titleInfo",
                &[],
                vec![xml_tag("title", &val_to_str(d.get("title")), &[])],
            ));
        }
        if is_truthy_str(d.get("shortTitle")) {
            body.extend(xml_wrap(
                "titleInfo",
                &[("type", "abbreviated")],
                vec![xml_tag("title", &val_to_str(d.get("shortTitle")), &[])],
            ));
        }
        body.push(xml_tag("typeOfResource", to_type_of_resource(item_type), &[]));
        body.push(xml_tag("genre", item_type, &[("authority", "local")]));
        body.push(xml_tag("genre", to_marc_genre(item_type), &[("authority", "marcgt")]));
        body.push(xml_tag(
            "genre",
            &nullish_str(&[d.get("thesisType"), d.get("type")]),
            &[],
        ));

        if let Some(Value::Array(creators)) = d.get("creators") {
            for c_val in creators {
                let Some(c) = c_val.as_object() else {
                    continue;
                };
                let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
                let code = to_marc_relator(ct);
                let has_corp = is_truthy_str(c.get("name"));
                let family = if has_corp {
                    val_to_str(c.get("name"))
                } else {
                    val_to_str(c.get("lastName"))
                };
                let given = if has_corp {
                    String::new()
                } else {
                    val_to_str(c.get("firstName"))
                };
                let mut inner = vec![
                    xml_tag("namePart", &family, if has_corp { &[] } else { &[("type", "family")] }),
                    xml_tag("namePart", &given, &[("type", "given")]),
                ];
                inner.extend(xml_wrap(
                    "role",
                    &[],
                    vec![xml_tag(
                        "roleTerm",
                        code,
                        &[("type", "code"), ("authority", "marcrelator")],
                    )],
                ));
                let name_block = xml_wrap(
                    "name",
                    &[("type", if has_corp { "corporate" } else { "personal" })],
                    inner,
                );
                if ct == "editor" && partial {
                    host.extend(name_block);
                } else if ct == "seriesEditor" {
                    series.extend(name_block);
                } else {
                    body.extend(name_block);
                }
            }
        }

        body.push(xml_tag("accessCondition", &val_to_str(d.get("rights")), &[]));

        let mut part: Vec<String> = Vec::new();
        for (detail_type, val) in [
            ("volume", val_to_str(d.get("volume"))),
            ("issue", val_to_str(d.get("issue"))),
            ("section", val_to_str(d.get("section"))),
        ] {
            let v = val.trim();
            if !v.is_empty() {
                part.extend(xml_wrap(
                    "detail",
                    &[("type", detail_type)],
                    vec![xml_tag("number", v, &[])],
                ));
            }
        }
        let pages = val_to_str(d.get("pages")).trim().to_owned();
        if !pages.is_empty() {
            let inner = if let Some((s, e)) = split_page_range(&pages) {
                vec![xml_tag("start", s, &[]), xml_tag("end", e, &[])]
            } else {
                vec![xml_tag("list", &pages, &[])]
            };
            part.extend(xml_wrap("extent", &[("unit", "pages")], inner));
        }
        let part_block = if !part.is_empty() {
            xml_wrap("part", &[], part)
        } else {
            Vec::new()
        };

        let mut origin: Vec<String> = Vec::new();
        origin.push(xml_tag("edition", &val_to_str(d.get("edition")), &[]));
        let place = val_to_str(d.get("place")).trim().to_owned();
        if !place.is_empty() {
            origin.extend(xml_wrap(
                "place",
                &[],
                vec![xml_tag("placeTerm", &place, &[("type", "text")])],
            ));
        }
        origin.push(xml_tag("publisher", &get_base_map(d, "publisher"), &[]));
        let date_field = match item_type {
            "book" | "bookSection" => "copyrightDate",
            "journalArticle" | "magazineArticle" | "newspaperArticle" => "dateIssued",
            _ => "dateCreated",
        };
        origin.push(xml_tag(date_field, &val_to_str(d.get("date")), &[]));
        let issuance = if partial && matches!(item_type, "journalArticle" | "magazineArticle" | "newspaperArticle") {
            "continuing"
        } else {
            "monographic"
        };
        origin.push(xml_tag("issuance", issuance, &[]));
        let origin_block = xml_wrap("originInfo", &[], origin);

        if partial {
            host.extend(part_block);
            host.extend(origin_block);
        } else {
            body.extend(part_block);
            body.extend(origin_block);
        }

        if is_truthy_str(d.get("numPages")) {
            body.extend(xml_wrap(
                "physicalDescription",
                &[],
                vec![xml_tag("extent", &format!("{} p.", val_to_str(d.get("numPages"))), &[])],
            ));
        }
        let isbn = xml_tag("identifier", &val_to_str(d.get("ISBN")), &[("type", "isbn")]);
        let issn = xml_tag("identifier", &val_to_str(d.get("ISSN")), &[("type", "issn")]);
        if partial {
            host.push(isbn);
            host.push(issn);
        } else {
            body.push(isbn);
            body.push(issn);
        }
        body.push(xml_tag("identifier", &val_to_str(d.get("DOI")), &[("type", "doi")]));
        body.push(xml_tag("classification", &val_to_str(d.get("callNumber")), &[]));
        if is_truthy_str(d.get("url")) {
            let access: String = if is_truthy_str(d.get("accessDate")) {
                val_to_str(d.get("accessDate")).chars().take(10).collect()
            } else {
                String::new()
            };
            let url_tag = xml_tag(
                "url",
                &val_to_str(d.get("url")),
                &[("usage", "primary display"), ("dateLastAccessed", &access)],
            );
            body.extend(xml_wrap("location", &[], vec![url_tag]));
        }
        if is_truthy_str(d.get("archiveLocation")) {
            body.extend(xml_wrap(
                "location",
                &[],
                vec![xml_tag("physicalLocation", &val_to_str(d.get("archiveLocation")), &[])],
            ));
        }
        body.push(xml_tag("abstract", &val_to_str(d.get("abstractNote")), &[]));

        if is_truthy_str(d.get("series")) || is_truthy_str(d.get("seriesTitle")) || is_truthy_str(d.get("seriesText"))
        {
            series.extend(xml_wrap(
                "titleInfo",
                &[],
                vec![
                    xml_tag("title", &val_to_str(d.get("series")), &[]),
                    xml_tag("title", &val_to_str(d.get("seriesTitle")), &[]),
                    xml_tag("subTitle", &val_to_str(d.get("seriesText")), &[]),
                ],
            ));
        }
        if is_truthy_str(d.get("seriesNumber")) {
            let detail = xml_wrap(
                "detail",
                &[("type", "volume")],
                vec![xml_tag("number", &val_to_str(d.get("seriesNumber")), &[])],
            );
            series.extend(xml_wrap("part", &[], detail));
        }

        for note in &item.notes {
            body.push(xml_tag("note", &strip_mods_note_html(note), &[]));
        }
        for t in &item.tags {
            body.extend(xml_wrap("subject", &[], vec![xml_tag("topic", t, &[])]));
        }
        if is_truthy_str(d.get("language")) {
            body.extend(xml_wrap(
                "language",
                &[],
                vec![xml_tag(
                    "languageTerm",
                    &val_to_str(d.get("language")),
                    &[("type", "text")],
                )],
            ));
        }
        body.push(xml_tag("note", &val_to_str(d.get("extra")), &[]));
        if is_truthy_str(d.get("libraryCatalog")) {
            body.extend(xml_wrap(
                "recordInfo",
                &[],
                vec![xml_tag(
                    "recordContentSource",
                    &val_to_str(d.get("libraryCatalog")),
                    &[],
                )],
            ));
        }

        if matches!(item_type, "webpage" | "blogPost" | "forumPost") {
            let site = get_base_map(d, "publicationTitle");
            if !site.is_empty() {
                host.extend(xml_wrap("titleInfo", &[], vec![xml_tag("title", &site, &[])]));
            }
        } else if matches!(
            item_type,
            "journalArticle"
                | "magazineArticle"
                | "newspaperArticle"
                | "bookSection"
                | "conferencePaper"
                | "encyclopediaArticle"
                | "dictionaryEntry"
        ) {
            let container = get_base_map(d, "publicationTitle");
            if !container.is_empty() {
                host.extend(xml_wrap("titleInfo", &[], vec![xml_tag("title", &container, &[])]));
            }
            if is_truthy_str(d.get("journalAbbreviation")) {
                host.extend(xml_wrap(
                    "titleInfo",
                    &[("type", "abbreviated")],
                    vec![xml_tag("title", &val_to_str(d.get("journalAbbreviation")), &[])],
                ));
            }
        }

        out.push("  <mods>".to_owned());
        for line in body {
            if !line.is_empty() {
                out.push(format!("    {line}"));
            }
        }
        let host_lines: Vec<String> = host.into_iter().filter(|l| !l.is_empty()).collect();
        if !host_lines.is_empty() {
            out.push("    <relatedItem type=\"host\">".to_owned());
            for l in host_lines {
                out.push(format!("      {l}"));
            }
            out.push("    </relatedItem>".to_owned());
        }
        let series_lines: Vec<String> = series.into_iter().filter(|l| !l.is_empty()).collect();
        if !series_lines.is_empty() {
            out.push("    <relatedItem type=\"series\">".to_owned());
            for l in series_lines {
                out.push(format!("      {l}"));
            }
            out.push("    </relatedItem>".to_owned());
        }
        out.push("  </mods>".to_owned());
    }

    out.push("</modsCollection>".to_owned());
    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

// ================================================================ Zotero RDF (rdf.ts)

fn rdf_type(item_type: &str) -> &'static str {
    match item_type {
        "book" => "bib:Book",
        "bookSection" => "bib:BookSection",
        "journalArticle" | "magazineArticle" | "newspaperArticle" => "bib:Article",
        "thesis" => "bib:Thesis",
        "letter" | "email" | "instantMessage" => "bib:Letter",
        "manuscript" => "bib:Manuscript",
        "interview" => "bib:Interview",
        "film" => "bib:MotionPicture",
        "artwork" => "bib:Illustration",
        "map" => "bib:Image",
        "report" | "hearing" => "bib:Report",
        "bill" | "statute" => "bib:Legislation",
        "patent" => "bib:Patent",
        "audioRecording" | "podcast" | "radioBroadcast" | "tvBroadcast" | "videoRecording" => "bib:Recording",
        "presentation" => "bib:ConferenceProceedings",
        "computerProgram" | "dataset" => "bib:Data",
        "case" | "webpage" | "blogPost" | "forumPost" => "bib:Document",
        _ => "rdf:Description",
    }
}

fn rdf_container(item_type: &str) -> Option<(&'static str, &'static str)> {
    match item_type {
        "journalArticle" => Some(("bib:Journal", "publicationTitle")),
        "magazineArticle" => Some(("bib:Periodical", "publicationTitle")),
        "newspaperArticle" => Some(("bib:Newspaper", "publicationTitle")),
        "bookSection" => Some(("bib:Book", "bookTitle")),
        "encyclopediaArticle" => Some(("bib:Book", "encyclopediaTitle")),
        "dictionaryEntry" => Some(("bib:Book", "dictionaryTitle")),
        "conferencePaper" => Some(("bib:Journal", "proceedingsTitle")),
        "case" => Some(("bib:CourtReporter", "reporter")),
        "webpage" => Some(("z:Website", "websiteTitle")),
        "blogPost" => Some(("z:Blog", "blogTitle")),
        "forumPost" => Some(("z:Forum", "forumTitle")),
        _ => None,
    }
}

/// JS `encodeURI`: encodes everything except `[A-Za-z0-9;,/?:@&=+$\-_.!~*'()#]`.
fn encode_uri(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b';' | b','
                    | b'/'
                    | b'?'
                    | b':'
                    | b'@'
                    | b'&'
                    | b'='
                    | b'+'
                    | b'$'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'\''
                    | b'('
                    | b')'
                    | b'#'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

struct RdfContainer {
    uri: String,
    res_type: &'static str,
    title: String,
    alternative: String,
    volume: String,
    issue: String,
}

/// Coarse JSON-string API for `exportZoteroRdf` in `core/src/io/rdf.ts`.
pub fn export_zotero_rdf(items_json: &str, collections_json: Option<&str>) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    let collections: Vec<RdfCollectionInput> = match collections_json {
        Some(s) if !s.trim().is_empty() => serde_json::from_str(s)?,
        _ => Vec::new(),
    };
    Ok(export_zotero_rdf_items(&items, &collections))
}

pub(crate) fn export_zotero_rdf_items(
    items: &[ExportItemInput],
    collections: &[RdfCollectionInput],
) -> String {
    let mut lines: Vec<String> = vec![
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>".to_owned(),
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"".to_owned(),
        "         xmlns:bib=\"http://purl.org/net/biblio#\"".to_owned(),
        "         xmlns:bibo=\"http://purl.org/ontology/bibo/\"".to_owned(),
        "         xmlns:dc=\"http://purl.org/dc/elements/1.1/\"".to_owned(),
        "         xmlns:dcterms=\"http://purl.org/dc/terms/\"".to_owned(),
        "         xmlns:prism=\"http://prismstandard.org/namespaces/1.2/basic/\"".to_owned(),
        "         xmlns:foaf=\"http://xmlns.com/foaf/0.1/\"".to_owned(),
        "         xmlns:vcard=\"http://nwalsh.com/rdf/vCard#\"".to_owned(),
        "         xmlns:link=\"http://purl.org/rss/1.0/modules/link/\"".to_owned(),
        "         xmlns:z=\"http://www.zotero.org/namespaces/export#\">".to_owned(),
    ];

    let mut used: HashSet<String> = HashSet::new();
    let mut item_uris: Vec<String> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let isbn = val_to_str(item.data.get("ISBN")).trim().to_owned();
        let uri = if !isbn.is_empty() && used.insert(format!("urn:isbn:{isbn}")) {
            format!("urn:isbn:{}", encode_uri(&isbn))
        } else {
            let url = val_to_str(item.data.get("url")).trim().to_owned();
            let item_type = item.data.get("itemType").and_then(Value::as_str).unwrap_or("");
            if item_type != "attachment" && !url.is_empty() && used.insert(url.clone()) {
                url
            } else {
                format!("#item_{}", index + 1)
            }
        };
        item_uris.push(uri);
    }

    let item_index: HashMap<&str, usize> = item_uris
        .iter()
        .enumerate()
        .map(|(i, u)| (u.as_str(), i))
        .collect();
    let mut containers: Vec<RdfContainer> = Vec::new();
    let mut container_idx_by_uri: HashMap<String, usize> = HashMap::new();
    let mut container_count = 0usize;

    for (index, item) in items.iter().enumerate() {
        let d = &item.data;
        let item_type = d.get("itemType").and_then(Value::as_str).unwrap_or("");
        let uri = &item_uris[index];
        let rtype = rdf_type(item_type);
        let container_spec = rdf_container(item_type);
        let container_title = container_spec
            .map(|(_, f)| val_to_str(d.get(f)))
            .unwrap_or_default();
        let mut container_uri = String::new();
        if let Some((ctype, _)) = container_spec {
            if !container_title.is_empty() {
                let issn = val_to_str(d.get("ISSN")).trim().to_owned();
                let issn_uri = if !issn.is_empty() {
                    format!("urn:issn:{}", encode_uri(&issn))
                } else {
                    String::new()
                };
                let key = if !issn_uri.is_empty() && !container_idx_by_uri.contains_key(&issn_uri) {
                    issn_uri
                } else {
                    container_count += 1;
                    format!("#container_{container_count}")
                };
                container_uri = key.clone();
                let entry = RdfContainer {
                    uri: key.clone(),
                    res_type: ctype,
                    title: container_title.clone(),
                    alternative: val_to_str(d.get("journalAbbreviation")),
                    volume: val_to_str(d.get("volume")),
                    issue: val_to_str(d.get("issue")),
                };
                if let Some(&pos) = container_idx_by_uri.get(&key) {
                    containers[pos] = entry;
                } else {
                    container_idx_by_uri.insert(key, containers.len());
                    containers.push(entry);
                }
            }
        }

        lines.push(format!("  <{rtype} rdf:about=\"{}\">", xml_escape(uri)));
        lines.push(format!("    <z:itemType>{}</z:itemType>", xml_escape(item_type)));
        if !container_uri.is_empty() {
            lines.push(format!(
                "    <dcterms:isPartOf rdf:resource=\"{}\"/>",
                xml_escape(&container_uri)
            ));
        }

        let put_rdf = |lines: &mut Vec<String>, pred: &str, value: &str| {
            let v = value.trim();
            if !v.is_empty() {
                lines.push(format!("    <{pred}>{}</{pred}>", xml_escape(v)));
            }
        };

        put_rdf(&mut lines, "dc:title", &val_to_str(d.get("title")));
        put_rdf(&mut lines, "bibo:shortTitle", &val_to_str(d.get("shortTitle")));
        put_rdf(&mut lines, "dcterms:abstract", &val_to_str(d.get("abstractNote")));
        put_rdf(&mut lines, "dc:date", &val_to_str(d.get("date")));
        put_rdf(&mut lines, "dc:language", &val_to_str(d.get("language")));
        put_rdf(
            &mut lines,
            "dcterms:medium",
            &nullish_str(&[d.get("medium"), d.get("interviewMedium"), d.get("artworkMedium")]),
        );
        put_rdf(&mut lines, "so:programmingLanguage", &val_to_str(d.get("programmingLanguage")));
        put_rdf(&mut lines, "so:operatingSystem", &val_to_str(d.get("system")));
        put_rdf(&mut lines, "dc:rights", &val_to_str(d.get("rights")));
        put_rdf(&mut lines, "dc:coverage", &val_to_str(d.get("archiveLocation")));
        put_rdf(&mut lines, "dc:description", &val_to_str(d.get("extra")));
        if is_truthy_str(d.get("accessDate")) {
            put_rdf(&mut lines, "dcterms:dateSubmitted", &val_to_str(d.get("accessDate")));
        }
        put_rdf(&mut lines, "bib:pages", &val_to_str(d.get("pages")));
        put_rdf(&mut lines, "bibo:numPages", &val_to_str(d.get("numPages")));
        put_rdf(&mut lines, "bibo:numVolumes", &val_to_str(d.get("numberOfVolumes")));
        put_rdf(
            &mut lines,
            "prism:edition",
            &nullish_str(&[d.get("edition"), d.get("versionNumber")]),
        );
        if container_spec.is_some() && item_type == "conferencePaper" {
            put_rdf(&mut lines, "bib:conferenceName", &val_to_str(d.get("conferenceName")));
        }
        for key in [
            "thesisType",
            "reportType",
            "websiteType",
            "artworkMedium",
            "letterType",
            "manuscriptType",
            "mapType",
            "videoRecordingType",
            "audioRecordingType",
            "presentationType",
            "postType",
        ] {
            if is_truthy_str(d.get(key)) {
                lines.push(format!(
                    "    <dc:type>{}</dc:type>",
                    xml_escape(&val_to_str(d.get(key)))
                ));
            }
        }

        // creators in bib:* / z:* containers (insertion order preserved)
        if let Some(Value::Array(creators)) = d.get("creators") {
            let mut groups: Vec<(String, Vec<&Map<String, Value>>)> = Vec::new();
            for c_val in creators {
                let Some(c) = c_val.as_object() else {
                    continue;
                };
                let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
                let pred = if matches!(ct, "author" | "editor" | "contributor") {
                    format!("bib:{ct}s")
                } else {
                    format!("z:{ct}s")
                };
                if let Some((_, list)) = groups.iter_mut().find(|(p, _)| *p == pred) {
                    list.push(c);
                } else {
                    groups.push((pred, vec![c]));
                }
            }
            for (pred, list) in groups {
                lines.push(format!("    <{pred}><rdf:Seq>"));
                for c in list {
                    lines.push("      <rdf:li><foaf:Person>".to_owned());
                    let single = is_single_field_creator(c);
                    let family = if single {
                        val_to_str(c.get("name"))
                    } else {
                        val_to_str(c.get("lastName"))
                    };
                    let given = if single {
                        String::new()
                    } else {
                        val_to_str(c.get("firstName"))
                    };
                    lines.push(format!("        <foaf:surname>{}</foaf:surname>", xml_escape(&family)));
                    if !given.is_empty() {
                        lines.push(format!(
                            "        <foaf:givenName>{}</foaf:givenName>",
                            xml_escape(&given)
                        ));
                    }
                    lines.push("      </foaf:Person></rdf:li>".to_owned());
                }
                lines.push(format!("    </rdf:Seq></{pred}>"));
            }
        }

        // identifiers
        if is_truthy_str(d.get("DOI")) {
            lines.push(format!(
                "    <dc:identifier>{}</dc:identifier>",
                xml_escape(&format!("DOI {}", val_to_str(d.get("DOI"))))
            ));
        }
        if is_truthy_str(d.get("ISBN")) {
            lines.push(format!(
                "    <dc:identifier>{}</dc:identifier>",
                xml_escape(&format!("ISBN {}", val_to_str(d.get("ISBN"))))
            ));
        }
        if is_truthy_str(d.get("ISSN")) {
            lines.push(format!(
                "    <dc:identifier>{}</dc:identifier>",
                xml_escape(&format!("ISSN {}", val_to_str(d.get("ISSN"))))
            ));
        }
        if is_truthy_str(d.get("url")) {
            let u = val_to_str(d.get("url"));
            if uri != u.trim() {
                lines.push(format!(
                    "    <dc:identifier><dcterms:URI><rdf:value>{}</rdf:value></dcterms:URI></dc:identifier>",
                    xml_escape(&u)
                ));
            }
        }
        if is_truthy_str(d.get("callNumber")) {
            lines.push(format!(
                "    <dc:subject><dcterms:LCC><rdf:value>{}</rdf:value></dcterms:LCC></dc:subject>",
                xml_escape(&val_to_str(d.get("callNumber")))
            ));
        }
        if container_uri.is_empty() && container_spec.is_some() {
            put_rdf(&mut lines, "dc:source", &container_title);
        }

        // publisher as a foaf organization
        let publisher = get_base_map(d, "publisher");
        let place = val_to_str(d.get("place"));
        if !publisher.is_empty() || !place.is_empty() {
            lines.push("    <dc:publisher><foaf:Organization>".to_owned());
            lines.push("      <rdf:type rdf:resource=\"http://xmlns.com/foaf/0.1/Organization\"/>".to_owned());
            if !publisher.is_empty() {
                lines.push(format!("      <foaf:name>{}</foaf:name>", xml_escape(&publisher)));
            }
            if !place.is_empty() {
                lines.push(format!(
                    "      <vcard:adr><vcard:Address><vcard:locality>{}</vcard:locality></vcard:Address></vcard:adr>",
                    xml_escape(&place)
                ));
            }
            lines.push("    </foaf:Organization></dc:publisher>".to_owned());
        }

        // tags
        let auto: HashSet<&str> = item.auto_tags.iter().map(String::as_str).collect();
        for tag in &item.tags {
            if auto.contains(tag.as_str()) {
                lines.push(format!(
                    "    <dc:subject><z:AutomaticTag><rdf:value>{}</rdf:value></z:AutomaticTag></dc:subject>",
                    xml_escape(tag)
                ));
            } else {
                lines.push(format!("    <dc:subject>{}</dc:subject>", xml_escape(tag)));
            }
        }

        // notes
        let notes = item.note_html.as_deref().unwrap_or(&item.notes);
        for (n, note) in notes.iter().enumerate() {
            let id = format!("#item_{}_note{}", index + 1, n + 1);
            lines.push(format!("    <dcterms:isReferencedBy rdf:resource=\"{id}\"/>"));
            lines.push(format!("    <bib:Memo rdf:about=\"{id}\">"));
            lines.push(format!("      <rdf:value>{}</rdf:value>", xml_escape(note)));
            lines.push("    </bib:Memo>".to_owned());
        }

        // attachments
        if let Some(atts) = &item.attachments {
            for att in atts {
                if let Some(url) = &att.url {
                    if !url.is_empty() {
                        lines.push(format!("    <link:link rdf:resource=\"{}\"/>", xml_escape(url)));
                        continue;
                    }
                }
                let Some(path) = &att.path else {
                    continue;
                };
                if path.is_empty() {
                    continue;
                }
                lines.push("    <link:link><z:Attachment>".to_owned());
                lines.push(format!("      <z:path>{}</z:path>", xml_escape(path)));
                if let Some(title) = &att.title {
                    if !title.is_empty() {
                        lines.push(format!("      <dc:title>{}</dc:title>", xml_escape(title)));
                    }
                }
                if let Some(ct) = &att.content_type {
                    if !ct.is_empty() {
                        lines.push(format!("      <link:type>{}</link:type>", xml_escape(ct)));
                    }
                }
                lines.push("    </z:Attachment></link:link>".to_owned());
            }
        }

        // related items that are part of this export
        if let Some(rel_val) = d.get("relations").and_then(|r| r.get("dc:relation")) {
            let rels: Vec<&str> = match rel_val {
                Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
                Value::String(s) if !s.is_empty() => vec![s.as_str()],
                _ => Vec::new(),
            };
            for rel in rels {
                if let Some(&idx) = item_index.get(rel) {
                    lines.push(format!(
                        "    <dc:relation rdf:resource=\"{}\"/>",
                        xml_escape(&item_uris[idx])
                    ));
                }
            }
        }

        lines.push(format!("  </{rtype}>"));
    }

    for c in containers {
        lines.push(format!("  <{} rdf:about=\"{}\">", c.res_type, xml_escape(&c.uri)));
        if !c.title.is_empty() {
            lines.push(format!("    <dc:title>{}</dc:title>", xml_escape(&c.title)));
        }
        if !c.alternative.is_empty() {
            lines.push(format!(
                "    <dcterms:alternative>{}</dcterms:alternative>",
                xml_escape(&c.alternative)
            ));
        }
        if !c.volume.is_empty() {
            lines.push(format!("    <prism:volume>{}</prism:volume>", xml_escape(&c.volume)));
        }
        if !c.issue.is_empty() {
            lines.push(format!("    <prism:number>{}</prism:number>", xml_escape(&c.issue)));
        }
        lines.push(format!("  </{}>", c.res_type));
    }

    let index_of_key: HashMap<String, usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| it.data.get("key").and_then(Value::as_str).map(|k| (k.to_owned(), i)))
        .collect();
    for c in collections {
        let col_uri = format!("#collection_{}", c.key);
        lines.push(format!("  <z:Collection rdf:about=\"{col_uri}\">"));
        lines.push(format!("    <dc:title>{}</dc:title>", xml_escape(&c.name)));
        lines.push(format!("    <dc:identifier>{}</dc:identifier>", xml_escape(&c.key)));
        if let Some(pk) = &c.parent_key {
            if !pk.is_empty() {
                lines.push(format!(
                    "    <dcterms:isPartOf rdf:resource=\"#collection_{pk}\"/>"
                ));
            }
        }
        for child in collections {
            if child.parent_key.as_deref() == Some(c.key.as_str()) {
                lines.push(format!(
                    "    <dcterms:hasPart rdf:resource=\"#collection_{}\"/>",
                    child.key
                ));
            }
        }
        for key in &c.item_keys {
            if let Some(&idx) = index_of_key.get(key) {
                lines.push(format!(
                    "    <dcterms:hasPart rdf:resource=\"{}\"/>",
                    xml_escape(&item_uris[idx])
                ));
            }
        }
        lines.push("  </z:Collection>".to_owned());
    }

    lines.push("</rdf:RDF>".to_owned());
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

// ================================================================ Unified dispatcher (export.ts)

/// Zero-copy direct exporter over pre-built `ExportItemInput` structs (used by `NativeDb` to avoid JSON round-trips).
pub fn export_items_direct(format: &str, items: &[ExportItemInput], opts: &ExportOptionsInput) -> CoreResult<String> {
    match format {
        "bibtex" => Ok(export_bibtex_items(items, false)),
        "biblatex" => Ok(export_bibtex_items(items, true)),
        "ris" => Ok(export_ris_items(items)),
        "csljson" => Ok(export_csl_json_items(items)),
        "csv" => Ok(export_csv_items(items)),
        "mods" => Ok(export_mods_items(items)),
        "rdf" => {
            let empty = Vec::new();
            let cols = opts.collections.as_deref().unwrap_or(&empty);
            Ok(export_zotero_rdf_items(items, cols))
        }
        _ => Err(CoreError::InvalidInput(format!(
            "unknown format: {format} (use bibtex, biblatex, ris, csljson, csv, rdf or mods)"
        ))),
    }
}

/// Unified coarse JSON-string exporter dispatching `bibtex`, `biblatex`, `ris`, `csljson`, `csv`, `mods`, and `rdf`.
pub fn export_items_json(format: &str, items_json: &str, opts_json: Option<&str>) -> CoreResult<String> {
    let mut items = parse_export_items(items_json)?;
    let opts: ExportOptionsInput = match opts_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => serde_json::from_str(s)?,
        _ => ExportOptionsInput::default(),
    };
    if opts.include_notes == Some(false) {
        for it in &mut items {
            it.notes.clear();
            it.note_html = None;
        }
    }
    export_items_direct(format, &items, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_latex_matches_io_tests() {
        assert_eq!(
            to_latex("café naïve Čapek Łódź"),
            "caf{\\'e} na{\\\"{\\i}}ve {\\v{C}}apek {\\L}{\\'o}d{\\'z}"
        );
        assert_eq!(
            to_latex("R&D costs of 50% of drugs: Müller's ß_test #1 {braces}"),
            "R\\&D costs of 50\\% of drugs: M{\\\"u}ller's {\\ss}\\_test \\#1 \\{braces\\}"
        );
        assert_eq!(to_latex("Søren Kierkegård"), "S{\\o}ren Kierkeg{\\aa}rd");
    }

    #[test]
    fn bibtex_keys_deduplicated_and_biblatex_fields() {
        let items = serde_json::json!([
            {
                "data": {
                    "key": "K1",
                    "itemType": "journalArticle",
                    "title": "The Deep Learning Method",
                    "date": "2020",
                    "creators": [{"creatorType": "author", "firstName": "A", "lastName": "Smith"}]
                },
                "tags": [],
                "notes": []
            },
            {
                "data": {
                    "key": "K2",
                    "itemType": "journalArticle",
                    "title": "A deep dive",
                    "date": "2020",
                    "creators": [{"creatorType": "author", "firstName": "B", "lastName": "Smith"}]
                },
                "tags": [],
                "notes": []
            },
            {
                "data": {
                    "key": "K3",
                    "itemType": "journalArticle",
                    "title": "Deep sea",
                    "date": "2020",
                    "creators": [{"creatorType": "author", "firstName": "C", "lastName": "Smith"}]
                },
                "tags": [],
                "notes": []
            }
        ]);
        let bib = export_bibtex(&items.to_string(), "bibtex").unwrap();
        assert!(bib.contains("@article{smith2020deep,\n"));
        assert!(bib.contains("@article{smith2020deepa,\n"));
        assert!(bib.contains("@article{smith2020deepb,\n"));

        let webpage = serde_json::json!([{
            "data": {
                "key": "W1",
                "itemType": "webpage",
                "title": "NHS Blood and Transplant",
                "creators": [{"creatorType": "author", "name": "NHS Blood and Transplant"}],
                "websiteTitle": "NHSBT",
                "url": "https://www.nhsbt.nhs.uk/",
                "date": "2024-01-15",
                "accessDate": "2024-02-01"
            },
            "tags": [],
            "notes": []
        }]);
        let bl = export_bibtex(&webpage.to_string(), "biblatex").unwrap();
        assert!(bl.contains("@online{"));
        assert!(bl.contains("date = {2024-01-15}"));
        assert!(bl.contains("urldate = {2024-02-01}"));
        assert!(bl.contains("{NHS Blood and Transplant}"));
    }

    #[test]
    fn bibtex_thesis_and_pages_and_journaltitle() {
        let items = serde_json::json!([{
            "data": {
                "key": "T1",
                "itemType": "thesis",
                "title": "ML in allocation",
                "creators": [{"creatorType": "author", "firstName": "David", "lastName": "Patel"}],
                "thesisType": "PhD thesis",
                "university": "King's College London",
                "date": "2024-09"
            },
            "tags": [],
            "notes": []
        }, {
            "data": {
                "key": "J1",
                "itemType": "journalArticle",
                "title": "Lancet study",
                "publicationTitle": "The Lancet",
                "pages": "100\u{2013}110",
                "date": "2023-11-02"
            },
            "tags": [],
            "notes": []
        }]);
        let bt = export_bibtex(&items.to_string(), "bibtex").unwrap();
        assert!(bt.contains("@phdthesis{"));
        assert!(bt.contains("school = {King's College London}"));
        assert!(bt.contains("month = nov\n}"));
        assert!(bt.contains("pages = {100--110}"));

        let bl = export_bibtex(&items.to_string(), "biblatex").unwrap();
        assert!(bl.contains("journaltitle = {The Lancet}"));
        assert!(bl.contains("pages = {100--110}"));
    }

    #[test]
    fn ris_export_crlf_codes_and_notes() {
        let items = serde_json::json!([{
            "data": {
                "key": "J1",
                "itemType": "journalArticle",
                "title": "Outcomes after liver transplantation",
                "creators": [
                    {"creatorType": "author", "firstName": "Jane", "lastName": "Smith"},
                    {"creatorType": "author", "firstName": "José", "lastName": "Müller-García"}
                ],
                "publicationTitle": "The Lancet",
                "pages": "100\u{2013}110",
                "date": "2023-11-02"
            },
            "tags": ["liver", "transplant"],
            "notes": ["Child note text"]
        }]);
        let ris = export_items_json("ris", &items.to_string(), None).unwrap();
        assert!(ris.starts_with("TY  - JOUR\r\n"));
        assert!(ris.contains("AU  - Smith, Jane\r\n"));
        assert!(ris.contains("AU  - Müller-García, José\r\n"));
        assert!(ris.contains("T2  - The Lancet\r\n"));
        assert!(ris.contains("SP  - 100\r\nEP  - 110\r\n"));
        assert!(ris.contains("KW  - liver\r\n"));
        assert!(ris.contains("DA  - 2023/11/02/\r\n"));
        assert!(ris.contains("N1  - Child note text\r\n"));
        assert!(ris.trim_end().ends_with("ER  -"));

        let no_notes = export_items_json("ris", &items.to_string(), Some("{\"includeNotes\":false}")).unwrap();
        assert!(!no_notes.contains("N1  -"));
    }

    #[test]
    fn mods_export_leaves_out_empty_part_details_and_roundtrip_shape() {
        let items = serde_json::json!([{
            "data": {
                "key": "M1",
                "itemType": "journalArticle",
                "title": "The spleen",
                "creators": [
                    {"creatorType": "author", "firstName": "Ann", "lastName": "Lee"},
                    {"creatorType": "editor", "firstName": "Bo", "lastName": "Kim"}
                ],
                "publicationTitle": "Textbook of Surgery",
                "journalAbbreviation": "Textbook Surg",
                "volume": "4",
                "issue": "2",
                "pages": "45\u{2013}67",
                "date": "2020-05",
                "DOI": "10.5555/spleen.1",
                "ISSN": "1234-5678",
                "url": "https://example.org/spleen",
                "publisher": "Elsevier",
                "place": "London"
            },
            "tags": ["anatomy"],
            "notes": []
        }, {
            "data": {
                "key": "M2",
                "itemType": "book",
                "title": "No volume",
                "date": "2000"
            },
            "tags": [],
            "notes": []
        }]);
        let xml = export_mods(&items.to_string()).unwrap();
        assert!(xml.contains("<genre authority=\"local\">journalArticle</genre>"));
        assert!(xml.contains("<url usage=\"primary display\""));
        assert!(xml.contains("<copyrightDate>2000</copyrightDate>"));
        // Second item has no <part>, first item does
        let second_mods = xml.split("<mods>").nth(2).unwrap();
        assert!(!second_mods.contains("<detail"));
        assert!(!second_mods.contains("<part>"));
    }

    #[test]
    fn rdf_export_with_collections_and_notes() {
        let items = serde_json::json!([{
            "data": {
                "key": "ITEM1",
                "itemType": "journalArticle",
                "title": "Alpha study",
                "creators": [{"creatorType": "author", "firstName": "Jane", "lastName": "Smith"}],
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "volume": "383",
                "issue": "9",
                "pages": "100\u{2013}110",
                "date": "2023-11-02",
                "DOI": "10.1016/s0140-6736(23)00001-1",
                "ISSN": "0140-6736",
                "abstractNote": "An abstract"
            },
            "tags": ["transplant"],
            "notes": ["Child note"],
            "noteHtml": ["<p>Child note</p>"]
        }]);
        let cols = serde_json::json!([{
            "key": "COL1",
            "name": "Papers",
            "parentKey": null,
            "itemKeys": ["ITEM1"]
        }]);
        let rdf = export_zotero_rdf(&items.to_string(), Some(&cols.to_string())).unwrap();
        assert!(rdf.contains("<z:itemType>journalArticle</z:itemType>"));
        assert!(rdf.contains("<foaf:surname>Smith</foaf:surname>"));
        assert!(rdf.contains("<dc:identifier>DOI 10.1016/s0140-6736(23)00001-1</dc:identifier>"));
        assert!(rdf.contains("<z:Collection rdf:about=\"#collection_COL1\">"));
        assert!(rdf.contains("&lt;p&gt;Child note&lt;/p&gt;"));

        let via_dispatch = export_items_json(
            "rdf",
            &items.to_string(),
            Some(&serde_json::json!({"collections": cols}).to_string()),
        )
        .unwrap();
        assert_eq!(rdf, via_dispatch);
    }

    #[test]
    fn dispatcher_rejects_unknown_format() {
        let err = export_items_json("docx", "[]", None).unwrap_err();
        assert!(err.to_string().contains("unknown format: docx"));
    }

    #[test]
    fn round_trips_with_rust_importers() {
        let items = serde_json::json!([{
            "data": {
                "key": "RT1",
                "itemType": "journalArticle",
                "title": "Outcomes after liver transplantation: a cohort study",
                "creators": [
                    {"creatorType": "author", "firstName": "Jane", "lastName": "Smith"},
                    {"creatorType": "author", "firstName": "José", "lastName": "Müller-García"}
                ],
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "volume": "383",
                "issue": "9",
                "pages": "100\u{2013}110",
                "date": "2023-11-02",
                "DOI": "10.1016/s0140-6736(23)00001-1",
                "url": "https://example.org/a",
                "abstractNote": "We studied 100% of patients & found $5 effects.",
                "ISSN": "0140-6736",
                "language": "en"
            },
            "tags": ["transplant", "liver"],
            "notes": ["A note"]
        }]);
        let items_str = items.to_string();

        for fmt in ["bibtex", "biblatex", "ris", "csljson", "mods", "rdf"] {
            let exported = export_items_json(fmt, &items_str, None).unwrap();
            let parsed_str = match fmt {
                "bibtex" | "biblatex" => crate::bibtex::parse_bibtex_json(&exported),
                "ris" => crate::ris::parse_ris_json(&exported),
                "csljson" => crate::csljson::parse_csl_json(&exported),
                "mods" => crate::mods::parse_mods_json(&exported),
                "rdf" => crate::rdf::parse_zotero_rdf_json(&exported),
                _ => unreachable!(),
            };
            let parsed: Value = serde_json::from_str(&parsed_str).unwrap();
            assert_eq!(parsed["errors"], serde_json::json!([]), "errors for {fmt}");
            let p_items = parsed["items"].as_array().unwrap();
            assert_eq!(p_items.len(), 1, "count for {fmt}");
            let d = &p_items[0]["data"];
            assert_eq!(d["itemType"], "journalArticle", "itemType for {fmt}");
            assert_eq!(
                d["title"],
                "Outcomes after liver transplantation: a cohort study",
                "title for {fmt}"
            );
            assert_eq!(d["DOI"], "10.1016/s0140-6736(23)00001-1", "DOI for {fmt}");
        }
    }

    #[test]
    fn fuzz_utf8_and_malformed_inputs_no_panic() {
        let fuzz = "\u{1F600}\u{0000}Citation Key: 🦀\n<>\"'&\\{}~^%\r\n";
        let _ = to_latex(fuzz);
        let item = serde_json::json!([{
            "data": {
                "key": "FZ1",
                "itemType": "book",
                "title": fuzz,
                "date": "🦀2020-01-01",
                "accessDate": "🦀2020",
                "extra": fuzz,
                "pages": "1-2\u{1F600}",
                "creators": [{"creatorType": "author", "firstName": "🦀", "lastName": "Ü"}]
            },
            "tags": [fuzz],
            "notes": [fuzz]
        }])
        .to_string();
        for fmt in ["bibtex", "biblatex", "ris", "csljson", "csv", "mods", "rdf"] {
            let res = export_items_json(fmt, &item, None).unwrap();
            assert!(!res.is_empty());
        }
        assert!(crate::csljson::parse_csl_json(fuzz).contains("errors"));
    }
}
