use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::export_latex::{TexOptions, encode_chars, text_to_latex, verbatim};
use crate::formula::{
    compile, date_parts, format_postfix, formula_config_from_settings, generate, pinned_key_of,
    valid_postfix, MARK,
};
use crate::text::{ExtraFields, TexFlavor, TexMode, is_js_ws, is_ll, parse_extra, strip_citation_key_line};
use crate::types::{BbtExportFormat, BbtSettings, DoiAndUrl};
use zn_io::common::{iso_date, normalize_date};
use zn_base::schema::{get_schema, item_type_schemas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BbtExportItem {
    pub data: Value,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note_html: Option<Vec<String>>,
    #[serde(default)]
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BibOptions {
    pub ascii: Option<bool>,
    pub include_notes: Option<bool>,
}

const FIELD_ORDER_RAW: &[&str] = &[
    "type",
    "entrysubtype",
    "ids",
    "title",
    "shorttitle",
    "booktitle",
    "author",
    "authortype",
    "editor",
    "editortype",
    "editora",
    "editoratype",
    "editorb",
    "editorbtype",
    "editorc",
    "editorctype",
    "translator",
    "translatortype",
    "holder",
    "holdertype",
    "with",
    "namea",
    "nameatype",
    "nameb",
    "namebtype",
    "namec",
    "nameatype",
    "options",
    "date",
    "origdate",
    "year",
    "month",
    "journal",
    "journaltitle",
    "shortjournal",
    "series",
    "edition",
    "volume",
    "number",
    "eprint",
    "eprinttype",
    "eprintclass",
    "primaryclass",
    "pages",
    "publisher",
    "address",
    "institution",
    "location",
    "issn",
    "doi",
    "url",
    "urldate",
    "-keywords",
    "-annotation",
    "-note",
    "-groups",
    "-timestamp",
    "-files",
    "-file",
];

fn field_order_rank(name: &str) -> Option<isize> {
    let mut rank: Option<isize> = None;
    for (i, &f) in FIELD_ORDER_RAW.iter().enumerate() {
        let (neg, key) = if let Some(rest) = f.strip_prefix('-') {
            (true, rest)
        } else {
            (false, f)
        };
        if key == name {
            let v = (i as isize) + 1;
            rank = Some(if neg { -v } else { v });
        }
    }
    rank
}

fn field_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let fa = field_order_rank(a);
    let fb = field_order_rank(b);
    match (fa, fb) {
        (Some(va), Some(vb)) => va.abs().cmp(&vb.abs()),
        (Some(va), None) => (-va).cmp(&0),
        (None, Some(vb)) => vb.cmp(&0),
        (None, None) => a.cmp(b),
    }
}

fn type_bibtex(item_type: &str) -> &'static str {
    match item_type {
        "book" => "book",
        "bookSection" => "incollection",
        "conferencePaper" => "inproceedings",
        "encyclopediaArticle" | "journalArticle" | "magazineArticle" | "newspaperArticle" => "article",
        "manuscript" => "unpublished",
        "patent" => "patent",
        "report" => "techreport",
        "standard" => "standard",
        "thesis" => "phdthesis",
        _ => "misc",
    }
}

fn type_biblatex(item_type: &str) -> (&'static str, &'static str) {
    match item_type {
        "artwork" => ("artwork", ""),
        "audioRecording" => ("audio", ""),
        "bill" => ("legislation", ""),
        "blogPost" => ("online", ""),
        "book" => ("book", ""),
        "bookSection" => ("incollection", ""),
        "case" => ("jurisdiction", ""),
        "computerProgram" => ("software", ""),
        "conferencePaper" => ("inproceedings", ""),
        "dictionaryEntry" => ("inreference", ""),
        "dataset" => ("dataset", ""),
        "document" => ("misc", ""),
        "email" => ("letter", ""),
        "encyclopediaArticle" => ("inreference", ""),
        "film" => ("video", ""),
        "forumPost" => ("online", ""),
        "hearing" => ("jurisdiction", ""),
        "instantMessage" => ("misc", ""),
        "interview" => ("misc", ""),
        "journalArticle" => ("article", ""),
        "letter" => ("letter", ""),
        "magazineArticle" => ("article", "magazine"),
        "manuscript" => ("unpublished", ""),
        "map" => ("misc", ""),
        "newspaperArticle" => ("article", "newspaper"),
        "patent" => ("patent", ""),
        "podcast" => ("audio", ""),
        "preprint" => ("online", ""),
        "presentation" => ("unpublished", ""),
        "radioBroadcast" => ("audio", ""),
        "report" => ("report", ""),
        "standard" => ("standard", ""),
        "statute" => ("legislation", ""),
        "thesis" => ("thesis", ""),
        "tvBroadcast" => ("video", ""),
        "videoRecording" => ("video", ""),
        "webpage" => ("online", ""),
        _ => ("misc", ""),
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn thesis_type(t: &str, phd: &'static str, masters: &'static str, bachelors: Option<&'static str>, cand: Option<&'static str>) -> Option<&'static str> {
    let mut k: String = t
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect();
    if let Some(stripped) = k.strip_suffix("thesis") {
        k = stripped.to_owned();
    }
    match k.as_str() {
        "phd" | "dissertation" | "phddissertation" | "doctoraldissertation" | "phddiss" | "doctoral" | "doctorate" => Some(phd),
        "ma" | "master" | "masters" | "mphil" | "msc" => Some(masters),
        "ba" | "bachelor" | "bachelors" | "undergrad" | "undergraduate" => bachelors,
        "cand" | "candidate" | "candidates" => cand,
        _ => None,
    }
}

fn normalize_dashes(ranges: &str) -> String {
    let mut s = String::with_capacity(ranges.len());
    for ch in ranges.trim_matches(is_js_ws).chars() {
        match ch {
            '⁓' => s.push('~'),
            '—' | '―' => s.push_str("---"),
            '‒' | '–' => s.push_str("--"),
            _ => s.push(ch),
        }
    }
    // Split on (,\s*)
    let mut chunks: Vec<String> = Vec::new();
    let mut last = 0;
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b',' {
            if i > last {
                chunks.push(s[last..i].to_owned());
            }
            let mut j = i + 1;
            while j < s.len() {
                let ch = s[j..].chars().next().unwrap();
                if is_js_ws(ch) {
                    j += ch.len_utf8();
                } else {
                    break;
                }
            }
            chunks.push(s[i..j].to_owned());
            last = j;
            i = j;
        } else {
            let ch = s[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    if last < s.len() {
        chunks.push(s[last..].to_owned());
    }

    let mut out = String::with_capacity(s.len());
    for chunk in chunks {
        if chunk.starts_with(',') {
            if chunk.len() > 1 {
                out.push_str(", ");
            } else {
                out.push(',');
            }
            continue;
        }
        out.push_str(&normalize_range_chunk(&chunk));
    }
    out
}

fn normalize_range_chunk(chunk: &str) -> String {
    // ^([0-9]+)\s*(-+)\s*([0-9]+)\s*$ -> $1$2$3
    // ^([0-9]+)-([0-9]+)$ -> $1--$2
    // ^([0-9]+)-{4,}([0-9]+)$ -> $1---$2
    let bytes = chunk.as_bytes();
    let mut p = 0;
    while p < bytes.len() && bytes[p].is_ascii_digit() {
        p += 1;
    }
    if p == 0 {
        return chunk.to_owned();
    }
    let left = &chunk[..p];
    let mut q = p;
    while q < chunk.len() && chunk[q..].chars().next().is_some_and(is_js_ws) {
        q += chunk[q..].chars().next().unwrap().len_utf8();
    }
    let dstart = q;
    while q < bytes.len() && bytes[q] == b'-' {
        q += 1;
    }
    if q == dstart {
        return chunk.to_owned();
    }
    let dash_count = q - dstart;
    while q < chunk.len() && chunk[q..].chars().next().is_some_and(is_js_ws) {
        q += chunk[q..].chars().next().unwrap().len_utf8();
    }
    let rstart = q;
    while q < bytes.len() && bytes[q].is_ascii_digit() {
        q += 1;
    }
    if q == rstart {
        return chunk.to_owned();
    }
    let right = &chunk[rstart..q];
    while q < chunk.len() && chunk[q..].chars().next().is_some_and(is_js_ws) {
        q += chunk[q..].chars().next().unwrap().len_utf8();
    }
    if q != chunk.len() {
        return chunk.to_owned();
    }
    let dashes = if dash_count == 1 {
        "--".to_owned()
    } else if dash_count >= 4 {
        "---".to_owned()
    } else {
        "-".repeat(dash_count)
    };
    format!("{left}{dashes}{right}")
}

fn iso_of(raw: &str) -> Option<String> {
    let s = raw.trim_matches(is_js_ws);
    if s.is_empty() {
        return None;
    }
    if let Some((a, b)) = split_date_range(s) {
        let ia = iso_of(a)?;
        let ib = iso_of(b)?;
        return Some(format!("{ia}/{ib}"));
    }
    let norm = normalize_date(s);
    if is_strict_iso(&norm) {
        return Some(norm);
    }
    if let Some(parts) = date_parts(s) {
        let trimmed = norm.trim_start_matches(is_js_ws);
        let b = trimmed.as_bytes();
        if b.len() >= 4
            && b[..4].iter().all(|c| c.is_ascii_digit())
            && (b.len() == 4 || !(b[4].is_ascii_alphanumeric() || b[4] == b'_'))
        {
            return Some(iso_date(parts[0], parts.get(1).copied(), parts.get(2).copied()));
        }
    }
    None
}

fn split_date_range(s: &str) -> Option<(&str, &str)> {
    // Split on /\s*\/\s*|\s+-\s+/ only if it yields exactly 2 parts
    let mut splits: Vec<&str> = Vec::new();
    let mut last = 0;
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'/' {
            let mut l = i;
            while l > last && s[..l].chars().next_back().is_some_and(is_js_ws) {
                l -= s[..l].chars().next_back().unwrap().len_utf8();
            }
            let mut r = i + 1;
            while r < b.len() && s[r..].chars().next().is_some_and(is_js_ws) {
                r += s[r..].chars().next().unwrap().len_utf8();
            }
            splits.push(&s[last..l]);
            last = r;
            i = r;
            continue;
        }
        if i > last && b[i] == b'-' && s[..i].chars().next_back().is_some_and(is_js_ws) {
            let mut l = i;
            while l > last && s[..l].chars().next_back().is_some_and(is_js_ws) {
                l -= s[..l].chars().next_back().unwrap().len_utf8();
            }
            let mut r = i + 1;
            let ws_after = s[r..].chars().next().is_some_and(is_js_ws);
            if ws_after {
                while r < b.len() && s[r..].chars().next().is_some_and(is_js_ws) {
                    r += s[r..].chars().next().unwrap().len_utf8();
                }
                splits.push(&s[last..l]);
                last = r;
                i = r;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    splits.push(&s[last..]);
    if splits.len() == 2 {
        Some((splits[0], splits[1]))
    } else {
        None
    }
}

fn is_strict_iso(s: &str) -> bool {
    let b = s.as_bytes();
    let d = |idx: usize| b.get(idx).is_some_and(|c| c.is_ascii_digit());
    match b.len() {
        4 => (0..4).all(d),
        7 => (0..4).all(d) && b[4] == b'-' && d(5) && d(6),
        10 => (0..4).all(d) && b[4] == b'-' && d(5) && d(6) && b[7] == b'-' && d(8) && d(9),
        _ => false,
    }
}

fn get_base_from_value(data: &Value, base: &str) -> String {
    if let Some(s) = data.get(base).and_then(Value::as_str) {
        if !s.is_empty() {
            return s.to_owned();
        }
    }
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if let Some(schema) = item_type_schemas().get(item_type) {
        if let Some(mapped) = schema.base_to_field.get(base) {
            if let Some(s) = data.get(mapped).and_then(Value::as_str) {
                if !s.is_empty() {
                    return s.to_owned();
                }
            }
        }
    }
    String::new()
}

fn norm_doi(s: &str) -> String {
    let trimmed = s.trim_matches(is_js_ws);
    let lower = trimmed.to_ascii_lowercase();
    for p in [
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "https://doi.org/",
        "http://doi.org/",
    ] {
        if lower.starts_with(p) {
            return trimmed[p.len()..].to_ascii_lowercase();
        }
    }
    if lower.starts_with("doi:") {
        let rest = trimmed[4..].trim_start_matches(is_js_ws);
        return rest.to_ascii_lowercase();
    }
    lower
}

fn strip_doi_url_prefix(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("https://doi.org/") {
        &s[16..]
    } else if lower.starts_with("http://doi.org/") {
        &s[15..]
    } else {
        s
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncMode {
    Literal,
    Verbatim,
    Raw,
}

#[derive(Debug, Clone, Default)]
struct AddOpts {
    enc: Option<EncMode>,
    protect: bool,
    bare: bool,
    replace: bool,
    html: Option<bool>,
}

struct FieldEntry {
    name: String,
    bibtex: String,
}

struct Entry<'a> {
    has: HashMap<String, FieldEntry>,
    item: &'a BbtExportItem,
    flavor: TexFlavor,
    st: &'a BbtSettings,
    entry_type: String,
    subtype: String,
    english: bool,
    tex: TexOptions,
    extra: ExtraFields,
}

impl<'a> Entry<'a> {
    fn new(item: &'a BbtExportItem, flavor: TexFlavor, st: &'a BbtSettings, ascii: bool) -> Self {
        let d = &item.data;
        let extra = parse_extra(d.get("extra").and_then(Value::as_str));
        let lang = d
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let english = lang.is_empty()
            || lang.starts_with("english")
            || lang == "en"
            || lang
                .strip_prefix("en")
                .is_some_and(|r| r.starts_with('-') || r.starts_with('_') || r.chars().next().is_some_and(|c| !c.is_alphanumeric()));
        let item_type = d.get("itemType").and_then(Value::as_str).unwrap_or("");
        let (entry_type, subtype) = if flavor == TexFlavor::Bibtex {
            (type_bibtex(item_type).to_owned(), String::new())
        } else {
            let (t, sub) = type_biblatex(item_type);
            (t.to_owned(), sub.to_owned())
        };
        Self {
            has: HashMap::new(),
            item,
            flavor,
            st,
            entry_type,
            subtype,
            english,
            tex: TexOptions {
                flavor,
                ascii,
                protect: false,
                creator: false,
            },
            extra,
        }
    }

    fn g(&self, name: &str) -> String {
        get_base_from_value(&self.item.data, name).trim_matches(is_js_ws).to_owned()
    }

    fn add(&mut self, name: &str, value: &str, o: AddOpts) {
        if value.trim_matches(is_js_ws).is_empty() {
            return;
        }
        if self.has.contains_key(name) && !o.replace {
            return;
        }
        let bibtex = if o.bare && !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric()) {
            value.to_owned()
        } else {
            let enc = o.enc.unwrap_or(EncMode::Literal);
            let body = match enc {
                EncMode::Raw => value.to_owned(),
                EncMode::Verbatim => verbatim(value),
                EncMode::Literal => {
                    let collapsed = collapse_newlines_to_space(value);
                    let opts = TexOptions {
                        protect: o.protect && self.english && self.st.export_brace_protection,
                        ..self.tex
                    };
                    text_to_latex(&collapsed, &opts, o.html.unwrap_or(true))
                }
            };
            format!("{{{}}}", body.trim_matches(is_js_ws))
        };
        self.has.insert(
            name.to_owned(),
            FieldEntry {
                name: name.to_owned(),
                bibtex,
            },
        );
    }

    fn remove(&mut self, name: &str) {
        self.has.remove(name);
    }

    fn enc(&self, text: &str, creator: bool) -> String {
        let opts = TexOptions {
            protect: false,
            creator,
            ..self.tex
        };
        text_to_latex(text, &opts, false)
    }

    fn enc_name(&self, c: &Value) -> String {
        let obj = match c.as_object() {
            Some(o) => o,
            None => return String::new(),
        };
        let s_of = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("");
        let name_f = s_of("name");
        let last_f = s_of("lastName");
        let first_f = s_of("firstName");
        let field_mode = obj.get("fieldMode").and_then(Value::as_i64);
        let is_single = (!name_f.is_empty() && last_f.is_empty() && first_f.is_empty())
            || (!last_f.is_empty() && first_f.is_empty() && field_mode == Some(1));
        if is_single {
            let raw = if !name_f.is_empty() { name_f } else { last_f };
            let n = collapse_ws(raw);
            if n == "others" {
                return n;
            }
            return format!("{{{}}}", self.enc(&n, false));
        }
        let last = collapse_ws(last_f);
        let first = collapse_ws(first_f);
        if last.is_empty() && first.is_empty() {
            return String::new();
        }
        let mut family = last.as_str();
        let mut braced = false;
        if last.len() >= 3 && last.starts_with('"') && last.ends_with('"') {
            family = &last[1..last.len() - 1];
            braced = true;
        } else if self.flavor == TexFlavor::Bibtex {
            braced = needs_bibtex_name_bracing(&last);
        }
        let mut out = self.enc(family, true);
        if braced {
            out = format!("{{{out}}}");
        }
        if !first.is_empty() {
            out.push_str(", ");
            out.push_str(&self.enc(&first, true));
        }
        out.replace(" and ", " {and} ")
    }

    fn names(&self, list: &[&Value]) -> String {
        list.iter()
            .map(|c| self.enc_name(c))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" and ")
    }

    fn creators_slice(&self) -> Vec<&Value> {
        self.item
            .data
            .get("creators")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    }

    fn has_creator(&self, ct: &str) -> bool {
        self.creators_slice()
            .iter()
            .any(|c| c.get("creatorType").and_then(Value::as_str) == Some(ct))
    }

    fn add_creators(&mut self) {
        let creators = self.creators_slice();
        if creators.is_empty() {
            return;
        }
        let mut author: Vec<&Value> = Vec::new();
        let mut editor: Vec<&Value> = Vec::new();
        let mut translator: Vec<&Value> = Vec::new();
        let mut bookauthor: Vec<&Value> = Vec::new();
        let mut commentator: Vec<&Value> = Vec::new();
        let mut editora: Vec<&Value> = Vec::new();
        let mut namea: Vec<&Value> = Vec::new();
        let video = self.entry_type == "video" || self.entry_type == "movie";

        for c in creators {
            let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
            match ct {
                "author" | "inventor" | "interviewer" | "programmer" | "artist" | "podcaster" | "presenter" => {
                    author.push(c);
                }
                "director" => {
                    if video && self.flavor == TexFlavor::Biblatex {
                        editor.push(c);
                    } else {
                        author.push(c);
                    }
                }
                "editor" => editor.push(c),
                "seriesEditor" => {
                    if self.flavor == TexFlavor::Biblatex {
                        editora.push(c);
                    } else {
                        editor.push(c);
                    }
                }
                "translator" => translator.push(c),
                "bookAuthor" => {
                    if self.flavor == TexFlavor::Biblatex {
                        bookauthor.push(c);
                    }
                }
                "commenter" => {
                    if self.flavor == TexFlavor::Biblatex {
                        commentator.push(c);
                    }
                }
                _ => {
                    if self.flavor == TexFlavor::Biblatex {
                        namea.push(c);
                    }
                }
            }
        }

        let formatted: Vec<(&str, String)> = [
            ("author", author),
            ("editor", editor),
            ("translator", translator),
            ("bookauthor", bookauthor),
            ("commentator", commentator),
            ("editora", editora),
            ("namea", namea),
        ]
        .into_iter()
        .filter_map(|(field, list)| {
            if list.is_empty() {
                return None;
            }
            let v = self.names(&list);
            if v.is_empty() { None } else { Some((field, v)) }
        })
        .collect();

        self.has.remove("author");
        for (field, v) in formatted {
            self.has.insert(
                field.to_owned(),
                FieldEntry {
                    name: field.to_owned(),
                    bibtex: format!("{{{v}}}"),
                },
            );
            if field == "editora" {
                self.add("editoratype", "redactor", AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
            }
            if field == "namea" {
                self.add("nameatype", "collaborator", AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
            }
        }
        if self.flavor == TexFlavor::Bibtex {
            self.remove("bookauthor");
        }
    }

    fn add_date(&mut self) {
        let raw = self
            .item
            .data
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_matches(is_js_ws)
            .to_owned();
        if self.flavor == TexFlavor::Biblatex {
            if !raw.is_empty() {
                if let Some(iso) = iso_of(&raw) {
                    self.add("date", &iso, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
                } else {
                    self.add("year", &raw, AddOpts::default());
                }
            }
            if let Some(orig) = self.extra.kv.get("originaldate").cloned() {
                if let Some(iso) = iso_of(&orig) {
                    self.add("origdate", &iso, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
                }
            }
        } else if !raw.is_empty() {
            if let Some(parts) = date_parts(&raw) {
                self.add("year", &parts[0].to_string(), AddOpts { bare: true, ..Default::default() });
                if let Some(&m) = parts.get(1) {
                    if (1..=12).contains(&(m as usize)) {
                        self.add("month", MONTHS[(m - 1) as usize], AddOpts { bare: true, ..Default::default() });
                    }
                }
            } else {
                self.add("year", &raw, AddOpts::default());
            }
        }
    }

    fn apply_tex(&mut self) {
        let tex_items: Vec<_> = self.extra.tex.clone();
        for (name, f) in tex_items {
            if let Some(only) = f.only {
                if only != self.flavor {
                    continue;
                }
            }
            if name == "entrytype" || name == "referencetype" {
                self.entry_type = f.value;
                continue;
            }
            if f.value.is_empty() {
                self.remove(&name);
                continue;
            }
            let field = match name.as_str() {
                "mr" => "mrnumber",
                "zbl" => "zmnumber",
                other => other,
            };
            if self.flavor == TexFlavor::Biblatex
                && matches!(name.as_str(), "pmid" | "arxiv" | "jstor" | "hdl")
                && !self.has.contains_key("eprinttype")
            {
                let et = if name == "arxiv" { "arXiv" } else { name.as_str() };
                self.add("eprinttype", et, AddOpts { replace: true, ..Default::default() });
                self.add("eprint", &f.value, AddOpts { replace: true, enc: Some(EncMode::Verbatim), ..Default::default() });
                continue;
            }
            if f.mode == TexMode::Raw {
                self.add(field, &f.value, AddOpts { enc: Some(EncMode::Raw), replace: true, ..Default::default() });
            } else {
                self.add(
                    field,
                    &f.value,
                    AddOpts {
                        replace: true,
                        protect: f.mode == TexMode::Cased,
                        html: Some(false),
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn complete(&mut self) -> String {
        let mut keys: Vec<String> = self.has.keys().cloned().collect();
        keys.sort_by(|a, b| field_compare(a, b));
        if self.has.contains_key("url") && self.has.contains_key("doi") {
            match self.st.doi_and_url {
                DoiAndUrl::Url => {
                    self.has.remove("doi");
                }
                DoiAndUrl::Doi => {
                    self.has.remove("url");
                    self.has.remove("urldate");
                }
                DoiAndUrl::Both => {}
            }
        }
        let mut body: Vec<String> = keys
            .into_iter()
            .filter_map(|k| self.has.get(&k).map(|fe| format!("  {} = {}", fe.name, fe.bibtex)))
            .collect();
        if body.is_empty() {
            body.push(format!("  type = {{{}}}", self.entry_type));
        }
        body.join(",\n")
    }
}

fn collapse_newlines_to_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\r' || b[i] == b'\n' {
            while i < b.len() && (b[i] == b'\r' || b[i] == b'\n') {
                i += 1;
            }
            out.push(' ');
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.trim_matches(is_js_ws).chars() {
        if is_js_ws(ch) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            out.push(ch);
        }
    }
    out
}

fn needs_bibtex_name_bracing(last: &str) -> bool {
    let mut prev_ws = true;
    for ch in last.chars() {
        if matches!(ch, '-' | '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2012}') {
            return true;
        }
        if prev_ws && is_ll(ch) {
            return true;
        }
        prev_ws = is_js_ws(ch);
    }
    false
}

fn bibtex_entry(e: &mut Entry<'_>) {
    let t = e.item.data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if t == "report" && e.g("type").to_ascii_lowercase().contains("manual") {
        e.entry_type = "manual".to_owned();
    }
    if t == "bookSection" && e.has_creator("bookAuthor") {
        e.entry_type = "inbook".to_owned();
    }
    let place = e.g("place");
    let event_place = e.g("eventPlace");
    e.add(
        "address",
        if t == "conferencePaper" && place.is_empty() { &event_place } else { &place },
        AddOpts::default(),
    );
    e.add("chapter", &e.g("section"), AddOpts::default());
    e.add("edition", &e.g("edition"), AddOpts::default());
    e.add("type", &e.g("type"), AddOpts::default());
    let series = {
        let s = e.g("series");
        if s.is_empty() { e.g("seriesTitle") } else { s }
    };
    e.add("series", &series, AddOpts { protect: true, ..Default::default() });
    e.add("title", &e.g("title"), AddOpts { protect: true, ..Default::default() });
    e.add("copyright", &e.g("rights"), AddOpts::default());
    e.add("isbn", &e.g("ISBN"), AddOpts::default());
    e.add("issn", &e.g("ISSN"), AddOpts::default());
    e.add("lccn", &e.g("callNumber"), AddOpts::default());
    e.add("shorttitle", &e.g("shortTitle"), AddOpts { protect: true, ..Default::default() });
    e.add("abstract", &e.g("abstractNote"), AddOpts::default());
    e.add("nationality", &e.g("country"), AddOpts::default());
    e.add("assignee", &e.g("assignee"), AddOpts::default());
    e.add("volume", &normalize_dashes(&e.g("volume")), AddOpts::default());
    if !matches!(e.entry_type.as_str(), "book" | "inbook" | "incollection" | "proceedings" | "inproceedings")
        || !e.has.contains_key("volume")
    {
        let num = [e.g("number"), e.g("issue"), e.g("seriesNumber")]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        e.add("number", &num, AddOpts::default());
    }
    let access = e.g("accessDate");
    if !access.is_empty() {
        let urldate = strip_access_time(&access);
        let trimmed: String = urldate.chars().take(10).collect();
        e.add("urldate", &trimmed, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
    }
    let abbr = e.g("journalAbbreviation");
    let pub_title = e.g("publicationTitle");
    if t == "conferencePaper" || t == "bookSection" {
        let bt = if !pub_title.is_empty() { pub_title } else { e.g("conferenceName") };
        e.add("booktitle", &bt, AddOpts { protect: true, ..Default::default() });
    } else {
        let j = if !pub_title.is_empty() { pub_title } else { abbr };
        e.add("journal", &j, AddOpts::default());
    }
    let pub_val = e.g("publisher");
    match t {
        "thesis" => e.add("school", &pub_val, AddOpts::default()),
        "report" => e.add("institution", &pub_val, AddOpts::default()),
        "computerProgram" => e.add("howpublished", &pub_val, AddOpts::default()),
        _ => e.add("publisher", &pub_val, AddOpts::default()),
    }
    let doi_raw = {
        let d = e.g("DOI");
        if d.is_empty() { e.extra.kv.get("doi").cloned().unwrap_or_default() } else { d }
    };
    let doi = norm_doi(&doi_raw);
    let url = {
        let u = e.g("url");
        if u.is_empty() { e.extra.kv.get("url").cloned().unwrap_or_default() } else { u }
    };
    if matches!(t, "webpage" | "blogPost" | "forumPost") {
        e.add("howpublished", &url, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
    }
    e.add("doi", &doi, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
    if t == "thesis" {
        if let Some(tt) = thesis_type(&e.g("type"), "phdthesis", "mastersthesis", None, None) {
            e.entry_type = tt.to_owned();
            e.remove("type");
        }
    }
    if e.entry_type == "inproceedings" {
        let sponsors: Vec<String> = e
            .creators_slice()
            .into_iter()
            .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("sponsor"))
            .map(|c| {
                c.get("lastName")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim_matches(is_js_ws)
                    .to_owned()
            })
            .collect();
        e.add("organization", &sponsors.join(" and "), AddOpts::default());
    }
    e.add_creators();
    if e.entry_type == "inbook" && e.has.contains_key("author") && e.has.contains_key("editor") {
        e.remove("editor");
    }
    e.add_date();
    e.add("pmid", &e.g("PMID"), AddOpts::default());
    e.add("pmcid", &e.g("PMCID"), AddOpts::default());
    if let Some(arxiv) = e.extra.kv.get("arxiv").cloned() {
        e.add("eprint", &arxiv, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
        e.add("archiveprefix", "arXiv", AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
    }
    e.add("pages", &normalize_dashes(&e.g("pages")), AddOpts::default());
}

fn strip_access_time(access: &str) -> &str {
    // access.replace(/\s*T?\d+:\d+:\d+.*/, "")
    let b = access.as_bytes();
    for i in 0..b.len() {
        let mut p = i;
        while p < b.len() && access[p..].chars().next().is_some_and(is_js_ws) {
            p += access[p..].chars().next().unwrap().len_utf8();
        }
        if p < b.len() && b[p] == b'T' {
            p += 1;
        }
        let d1 = p;
        while p < b.len() && b[p].is_ascii_digit() {
            p += 1;
        }
        if p > d1 && p < b.len() && b[p] == b':' {
            p += 1;
            let d2 = p;
            while p < b.len() && b[p].is_ascii_digit() {
                p += 1;
            }
            if p > d2 && p < b.len() && b[p] == b':' {
                p += 1;
                if p < b.len() && b[p].is_ascii_digit() {
                    return &access[..i];
                }
            }
        }
    }
    access
}

fn biblatex_entry(e: &mut Entry<'_>) {
    let t = e.item.data.get("itemType").and_then(Value::as_str).unwrap_or("");
    if e.entry_type == "incollection" && e.has_creator("bookAuthor") {
        e.entry_type = "inbook".to_owned();
    }
    if e.entry_type == "book" && !e.g("numberOfVolumes").is_empty() {
        e.entry_type = "mvbook".to_owned();
    }
    if e.entry_type == "report" && e.g("type").to_ascii_lowercase().contains("manual") {
        e.entry_type = "manual".to_owned();
    }
    let pubstate = if t == "preprint" {
        "prepublished".to_owned()
    } else {
        e.extra.kv.get("status").cloned().unwrap_or_default()
    };
    e.add("pubstate", &pubstate, AddOpts::default());
    let sub = e.subtype.clone();
    e.add("entrysubtype", &sub, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
    if e.entry_type == "unpublished" && t == "presentation" {
        e.add("venue", &e.g("place"), AddOpts::default());
    } else {
        let loc = {
            let p = e.g("place");
            if p.is_empty() { e.extra.kv.get("publisherplace").cloned().unwrap_or_default() } else { p }
        };
        e.add("location", &loc, AddOpts::default());
        if t == "conferencePaper" && !e.has.contains_key("venue") {
            e.add("venue", &e.g("eventPlace"), AddOpts::default());
        }
    }
    e.add("title", &e.g("title"), AddOpts { protect: true, ..Default::default() });
    let edition = strip_edition_ordinal(&e.g("edition"));
    e.add("edition", &edition, AddOpts::default());
    e.add("isbn", &e.g("ISBN"), AddOpts::default());
    e.add("issn", &e.g("ISSN"), AddOpts::default());
    let url = {
        let u = e.g("url");
        if u.is_empty() { e.extra.kv.get("url").cloned().unwrap_or_default() } else { u }
    };
    e.add("url", &url, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
    let doi_raw = {
        let d = e.g("DOI");
        if d.is_empty() { e.extra.kv.get("doi").cloned().unwrap_or_default() } else { d }
    };
    let doi_norm = norm_doi(&doi_raw);
    let doi = strip_doi_url_prefix(&doi_norm);
    e.add("doi", doi, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
    e.add("shorttitle", &e.g("shortTitle"), AddOpts { protect: true, ..Default::default() });
    e.add("abstract", &e.g("abstractNote"), AddOpts::default());
    e.add("volumes", &e.g("numberOfVolumes"), AddOpts::default());
    e.add("version", &e.g("versionNumber"), AddOpts::default());
    let ev = {
        let c = e.g("conferenceName");
        if c.is_empty() { e.g("meetingName") } else { c }
    };
    e.add("eventtitle", &ev, AddOpts { protect: true, ..Default::default() });
    e.add("pagetotal", &e.g("numPages"), AddOpts::default());

    let pre = t == "preprint";
    let arxiv = pre
        && format!("{} {} {}", e.g("publisher"), e.g("repository"), e.g("archive"))
            .to_ascii_lowercase()
            .contains("arxiv");
    if arxiv || e.extra.kv.contains_key("arxiv") {
        e.add("eprinttype", "arXiv", AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
        let eprint = e
            .extra
            .kv
            .get("arxiv")
            .cloned()
            .unwrap_or_else(|| strip_arxiv_prefix(&e.g("number")));
        e.add("eprint", &eprint, AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
    }
    let num_field = e.g("number");
    if !(num_field.to_ascii_lowercase().contains("arxiv") && e.has.contains_key("eprint")) {
        if t == "patent" {
            e.add("number", &normalize_dashes(&num_field), AddOpts::default());
        } else {
            e.add("number", &normalize_dashes(&e.g("seriesNumber")), AddOpts::default());
            let issue = normalize_dashes(&e.g("issue"));
            let numberish = is_numberish(&issue);
            let field_for_issue = if !(numberish && !e.has.contains_key("number")) && e.entry_type == "article" {
                "issue"
            } else {
                "number"
            };
            e.add(field_for_issue, &issue, AddOpts::default());
            let field_for_num = if e.has.contains_key("number") && !pre {
                "eid"
            } else {
                "number"
            };
            e.add(field_for_num, &normalize_dashes(&num_field), AddOpts::default());
        }
    }
    let pub_title = e.g("publicationTitle");
    let abbr = e.g("journalAbbreviation");
    match e.entry_type.as_str() {
        "jurisdiction" => {
            let jt = {
                let r = e.g("reporter");
                if r.is_empty() { pub_title } else { r }
            };
            e.add("journaltitle", &jt, AddOpts::default());
        }
        "legislation" => {
            let jt = {
                let c = e.g("code");
                if c.is_empty() { pub_title } else { c }
            };
            e.add("journaltitle", &jt, AddOpts::default());
        }
        "incollection" | "inproceedings" | "inreference" | "movie" | "video" | "inbook" => {
            e.add("booktitle", &pub_title, AddOpts { protect: true, ..Default::default() });
        }
        "online" => e.add("organization", &pub_title, AddOpts::default()),
        "article" => {
            let jt = if !pub_title.is_empty() { pub_title.clone() } else { abbr.clone() };
            e.add("journaltitle", &jt, AddOpts::default());
            if e.subtype == "newspaper" {
                e.add("journalsubtitle", &e.g("section"), AddOpts::default());
            } else if !pub_title.is_empty() {
                e.add("shortjournal", &abbr, AddOpts::default());
            }
        }
        _ => {
            if !pub_title.is_empty() && pub_title != e.g("title") {
                e.add("journaltitle", &pub_title, AddOpts::default());
            }
        }
    }
    let series = {
        let s = e.g("series");
        if s.is_empty() { e.g("seriesTitle") } else { s }
    };
    e.add("series", &series, AddOpts { protect: true, ..Default::default() });
    match e.entry_type.as_str() {
        "report" | "thesis" => e.add("institution", &e.g("publisher"), AddOpts::default()),
        "jurisdiction" => {
            let inst = {
                let c = e.g("court");
                if c.is_empty() { e.g("authority") } else { c }
            };
            e.add("institution", &inst, AddOpts::default());
        }
        "software" | "misc" => e.add("organization", &e.g("publisher"), AddOpts::default()),
        _ => {
            if !pre {
                e.add("publisher", &e.g("publisher"), AddOpts::default());
            }
        }
    }
    match e.entry_type.as_str() {
        "letter" => {
            let tv = {
                let g = e.g("type");
                if !g.is_empty() {
                    g
                } else if t == "email" {
                    "E-mail".to_owned()
                } else {
                    "Letter".to_owned()
                }
            };
            e.add("type", &tv, AddOpts::default());
        }
        "thesis" => {
            let raw_t = e.g("type");
            let tt = thesis_type(&raw_t, "phdthesis", "mathesis", Some("bathesis"), Some("candthesis"))
                .map(str::to_owned)
                .unwrap_or(raw_t);
            e.add("type", &tt, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
        }
        "report" => e.add("type", &e.g("type"), AddOpts::default()),
        "dataset" => {
            let tv = {
                let g = e.g("type");
                if g.is_empty() { e.g("medium") } else { g }
            };
            e.add("type", &tv, AddOpts::default());
        }
        _ => {
            if e.entry_type == "unpublished" && t != "presentation" {
                e.add("howpublished", &e.g("type"), AddOpts::default());
            } else {
                e.add("type", &e.g("type"), AddOpts::default());
            }
        }
    }
    let access = e.g("accessDate");
    if !access.is_empty() && !url.is_empty() {
        let first10: String = access.chars().take(10).collect();
        if let Some(iso) = iso_of(&first10) {
            e.add("urldate", &iso, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
        }
    }
    e.add_date();
    e.add("pages", &normalize_dashes(&e.g("pages")), AddOpts::default());
    e.add("volume", &normalize_dashes(&e.g("volume")), AddOpts::default());
    e.add_creators();
    e.add("pmid", &e.g("PMID"), AddOpts::default());
    e.add("pmcid", &e.g("PMCID"), AddOpts::default());
    if !e.has.contains_key("eprint") && !e.g("archive").is_empty() && !e.g("archiveLocation").is_empty() {
        let a = e.g("archive").to_ascii_lowercase();
        if matches!(a.as_str(), "jstor" | "pubmed" | "hdl" | "arxiv") {
            let et = if a == "arxiv" { "arXiv".to_owned() } else { a };
            e.add("eprinttype", &et, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
            e.add("eprint", &e.g("archiveLocation"), AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
        }
    }
    if e.has.contains_key("pmid") && !e.has.contains_key("eprint") {
        e.add("eprinttype", "pubmed", AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
        e.add("eprint", &e.g("PMID"), AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
        e.remove("pmid");
    }
    if let Some(cn) = e.extra.kv.get("callnumber").cloned() {
        e.add("lccn", &cn, AddOpts::default());
    }
}

fn strip_edition_ordinal(s: &str) -> String {
    let b = s.as_bytes();
    let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if d > 0 && s.len() == d + 2 {
        let suf = &s[d..];
        if suf == "st" || suf == "nd" || suf == "th" {
            return s[..d].to_owned();
        }
    }
    s.to_owned()
}

fn strip_arxiv_prefix(s: &str) -> String {
    if s.len() >= 6 && s.as_bytes()[..6].eq_ignore_ascii_case(b"arxiv:") {
        s[6..].trim_start_matches(is_js_ws).to_owned()
    } else {
        s.to_owned()
    }
}

fn is_numberish(s: &str) -> bool {
    // /^[A-Z]?[0-9]+(\.[0-9]+)?([-–]+[A-Z]?[0-9]+)?$/i
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    if chars.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
        i += 1;
    }
    let d1 = i;
    while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    if i == d1 {
        return false;
    }
    if chars.get(i) == Some(&'.') {
        i += 1;
        let d2 = i;
        while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        if i == d2 {
            return false;
        }
    }
    if i < chars.len() {
        let ds = i;
        while chars.get(i).is_some_and(|&c| c == '-' || c == '–') {
            i += 1;
        }
        if i == ds {
            return false;
        }
        if chars.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
            i += 1;
        }
        let d3 = i;
        while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        if i == d3 {
            return false;
        }
    }
    i == chars.len()
}

/// The text of one entry (no trailing newline).
pub fn bib_entry(
    item: &BbtExportItem,
    key: &str,
    flavor: TexFlavor,
    st: &BbtSettings,
    opts: &BibOptions,
) -> String {
    let ascii = opts.ascii.unwrap_or(match flavor {
        TexFlavor::Bibtex => st.ascii_bibtex,
        TexFlavor::Biblatex => st.ascii_biblatex,
    });
    let mut e = Entry::new(item, flavor, st, ascii);
    match flavor {
        TexFlavor::Bibtex => bibtex_entry(&mut e),
        TexFlavor::Biblatex => biblatex_entry(&mut e),
    }

    let mut seen_tags = HashSet::new();
    let mut keywords = Vec::new();
    for t in &item.tags {
        if seen_tags.insert(t.as_str()) {
            let cleaned: String = t.chars().filter(|&c| c != '#' && c != '%').collect();
            let trimmed = cleaned.trim_matches(is_js_ws).to_owned();
            if !trimmed.is_empty() {
                keywords.push(trimmed);
            }
        }
    }
    if !keywords.is_empty() {
        let tex_opts = TexOptions {
            flavor,
            ascii,
            protect: false,
            creator: false,
        };
        let mut enc: Vec<String> = keywords
            .into_iter()
            .map(|t| {
                let no_braces: String = t.chars().filter(|&c| !matches!(c, '{' | ',' | '}')).collect();
                encode_chars(&no_braces, &tex_opts)
            })
            .collect();
        enc.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
        e.add("keywords", &enc.join(","), AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
    }

    if let Some(files) = &item.files {
        let non_empty: Vec<&str> = files.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
        if non_empty.len() == 1 {
            e.add("file", non_empty[0], AddOpts { enc: Some(EncMode::Verbatim), ..Default::default() });
        } else if non_empty.len() > 1 {
            let joined = non_empty
                .into_iter()
                .map(|p| {
                    let mut out = String::with_capacity(p.len());
                    for ch in p.chars() {
                        if matches!(ch, '\\' | '{' | '}' | ':' | ';') {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                    out
                })
                .collect::<Vec<_>>()
                .join(";");
            e.add("file", &joined, AddOpts { enc: Some(EncMode::Raw), ..Default::default() });
        }
    }

    if opts.include_notes.unwrap_or(false) || st.export_notes {
        if let Some(notes) = &item.note_html {
            let joined = notes.join("</p><p>");
            if !joined.is_empty() {
                e.add("note", &joined, AddOpts { html: Some(true), ..Default::default() });
            }
        }
    }

    if st.export_extra_as_note {
        if let Some(extra_str) = item.data.get("extra").and_then(Value::as_str) {
            let rest: Vec<&str> = extra_str
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .filter(|l| !l.trim_matches(is_js_ws).is_empty() && !is_extra_bbt_line(l))
                .collect();
            if !rest.is_empty() {
                e.add("annotation", &rest.join("\n"), AddOpts::default());
            }
        }
    }

    e.apply_tex();
    let body = e.complete();
    format!("@{}{{{key},\n{body}\n}}", e.entry_type)
}

fn is_extra_bbt_line(line: &str) -> bool {
    let s = line.trim_start_matches(is_js_ws);
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("citation") {
        let rest = s[8..].trim_start_matches(is_js_ws);
        if rest.len() >= 3 && rest.as_bytes()[..3].eq_ignore_ascii_case(b"key") {
            return true;
        }
    }
    lower.starts_with("tex.")
        || lower.starts_with("bibtex.")
        || lower.starts_with("biblatex.")
}

pub fn export_better_bib(
    items: &[BbtExportItem],
    keys: &[String],
    flavor: TexFlavor,
    st: &BbtSettings,
    opts: &BibOptions,
) -> String {
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let key = keys.get(i).map(String::as_str).unwrap_or("");
        out.push(bib_entry(it, key, flavor, st, opts));
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n\n"))
    }
}

// ---------------------------------------------------------------- CSL JSON / YAML (core/src/cite/csl.ts + bbt/export/csl.ts)

fn csl_type_of(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "graphic",
        "attachment" | "document" | "note" => "document",
        "audioRecording" => "song",
        "bill" => "bill",
        "blogPost" => "post-weblog",
        "book" => "book",
        "bookSection" => "chapter",
        "case" => "legal_case",
        "computerProgram" => "software",
        "conferencePaper" => "paper-conference",
        "dataset" => "dataset",
        "dictionaryEntry" => "entry-dictionary",
        "email" | "instantMessage" | "letter" => "personal_communication",
        "encyclopediaArticle" => "entry-encyclopedia",
        "film" | "videoRecording" => "motion_picture",
        "forumPost" => "post",
        "hearing" => "hearing",
        "interview" => "interview",
        "journalArticle" => "article-journal",
        "magazineArticle" => "article-magazine",
        "manuscript" => "manuscript",
        "map" => "map",
        "newspaperArticle" => "article-newspaper",
        "patent" => "patent",
        "podcast" | "radioBroadcast" | "tvBroadcast" => "broadcast",
        "preprint" => "article",
        "presentation" => "speech",
        "report" => "report",
        "standard" => "standard",
        "statute" => "legislation",
        "thesis" => "thesis",
        "webpage" => "webpage",
        _ => "document",
    }
}

fn csl_name_var(item_type: &str, creator_type: &str) -> Option<&'static str> {
    let mapped = match creator_type {
        "author" | "creator" => Some("author"),
        "bookAuthor" => Some("container-author"),
        "chair" => Some("chair"),
        "castMember" => Some("performer"),
        "composer" => Some("composer"),
        "contributor" => Some("contributor"),
        "director" => Some("director"),
        "editor" => Some("editor"),
        "executiveProducer" => Some("executive-producer"),
        "guest" => Some("guest"),
        "host" | "podcaster" => Some("host"),
        "interviewer" => Some("interviewer"),
        "narrator" => Some("narrator"),
        "originalCreator" => Some("original-author"),
        "organizer" => Some("organizer"),
        "producer" => Some("producer"),
        "recipient" => Some("recipient"),
        "reviewedAuthor" => Some("reviewed-author"),
        "seriesCreator" => Some("series-creator"),
        "seriesEditor" => Some("collection-editor"),
        "scriptwriter" => Some("script-writer"),
        "translator" => Some("translator"),
        _ => None,
    };
    if mapped.is_some() {
        return mapped;
    }
    let is_primary = get_schema()
        .item_types
        .iter()
        .find(|t| t.item_type == item_type)
        .and_then(|t| t.creator_types.iter().find(|c| c.primary))
        .is_some_and(|c| c.creator_type == creator_type);
    if is_primary { Some("author") } else { None }
}

const CSL_TEXT_MAP: &[(&str, &[&str])] = &[
    ("title", &["title"]),
    (
        "container-title",
        &[
            "publicationTitle",
            "reporter",
            "code",
            "bookTitle",
            "proceedingsTitle",
            "encyclopediaTitle",
            "dictionaryTitle",
            "websiteTitle",
            "blogTitle",
            "forumTitle",
            "programTitle",
        ],
    ),
    ("collection-title", &["seriesTitle", "series"]),
    ("collection-number", &["seriesNumber"]),
    (
        "publisher",
        &[
            "publisher",
            "distributor",
            "institution",
            "university",
            "studio",
            "label",
            "company",
            "repository",
        ],
    ),
    ("publisher-place", &["place"]),
    ("authority", &["authority", "court", "legislativeBody", "issuingAuthority"]),
    ("page", &["pages"]),
    ("volume", &["volume", "codeNumber", "codeVolume", "reporterVolume"]),
    ("issue", &["issue", "priorityNumbers"]),
    ("number-of-volumes", &["numberOfVolumes"]),
    ("number-of-pages", &["numPages"]),
    ("edition", &["edition"]),
    ("version", &["versionNumber"]),
    ("section", &["section", "committee"]),
    (
        "genre",
        &[
            "type",
            "programmingLanguage",
            "reportType",
            "thesisType",
            "letterType",
            "manuscriptType",
            "mapType",
            "presentationType",
            "websiteType",
            "postType",
            "genre",
        ],
    ),
    ("medium", &["medium", "system", "interviewMedium", "artworkMedium", "audioFileType"]),
    ("archive", &["archive"]),
    ("archive_location", &["archiveLocation"]),
    ("event", &["meetingName", "conferenceName"]),
    ("event-title", &["conferenceName", "meetingName"]),
    ("original-publisher", &["originalPublisher"]),
    ("original-publisher-place", &["originalPlace"]),
    ("part-number", &["partNumber"]),
    ("part-title", &["partTitle"]),
    ("source", &["libraryCatalog"]),
    ("license", &["rights"]),
    ("citation-key", &["citationKey"]),
    ("PMID", &["PMID"]),
    ("PMCID", &["PMCID"]),
    ("abstract", &["abstractNote"]),
    ("URL", &["url"]),
    ("DOI", &["DOI"]),
    ("ISBN", &["ISBN"]),
    ("ISSN", &["ISSN"]),
    ("call-number", &["callNumber", "applicationNumber"]),
    ("note", &["extra"]),
    (
        "number",
        &[
            "number",
            "patentNumber",
            "reportNumber",
            "billNumber",
            "docketNumber",
            "documentNumber",
            "publicLawNumber",
            "episodeNumber",
            "archiveID",
            "identifier",
            "issueNumber",
        ],
    ),
    ("chapter-number", &["session"]),
    ("references", &["history", "references"]),
    ("title-short", &["shortTitle"]),
    ("container-title-short", &["journalAbbreviation"]),
    ("status", &["status", "legalStatus"]),
    ("language", &["language"]),
    ("dimensions", &["artworkSize", "runningTime"]),
    ("scale", &["scale"]),
    ("jurisdiction", &["jurisdiction"]),
];

const CSL_DATE_MAP: &[(&str, &str)] = &[
    ("date", "issued"),
    ("dateDecided", "issued"),
    ("dateEnacted", "issued"),
    ("issueDate", "issued"),
    ("accessDate", "accessed"),
    ("filingDate", "submitted"),
    ("originalDate", "original-date"),
];

fn csl_month_number(s: &str) -> Option<i64> {
    let t = s.to_ascii_lowercase();
    let t = t.strip_suffix('.').unwrap_or(&t);
    if t.len() < 3 {
        return None;
    }
    const FULL: [&str; 12] = [
        "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december",
    ];
    for (i, &m) in FULL.iter().enumerate() {
        if m == t || (t.len() == 3 && m.starts_with(t)) || (t == "sept" && m == "september") {
            return Some((i + 1) as i64);
        }
    }
    None
}

fn parse_signed_int(s: &str) -> Option<i64> {
    s.parse::<i64>().ok()
}

fn parse_single_csl_date(s: &str) -> Option<Vec<i64>> {
    let cleaned = collapse_ws(&s.replace(',', " "));
    let tokens: Vec<&str> = cleaned.split(' ').filter(|x| !x.is_empty()).collect();

    // 1. ^(-?\d{1,4})(?:[-/.](\d{1,2})(?:[-/.](\d{1,2}))?)?$
    if tokens.len() == 1 {
        let t = tokens[0];
        let segs: Vec<&str> = t.split(|c| matches!(c, '-' | '/' | '.')).collect();
        let (y_s, m_s, d_s) = if let Some(rest) = t.strip_prefix('-') {
            let sub: Vec<&str> = rest.split(|c| matches!(c, '-' | '/' | '.')).collect();
            if (1..=3).contains(&sub.len()) && (1..=4).contains(&sub[0].len()) && sub[0].bytes().all(|b| b.is_ascii_digit()) {
                let y = -parse_signed_int(sub[0])?;
                let mo = sub.get(1).and_then(|x| if (1..=2).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit()) { x.parse::<i64>().ok() } else { None });
                let dy = sub.get(2).and_then(|x| if (1..=2).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit()) { x.parse::<i64>().ok() } else { None });
                if sub.len() >= 2 && mo.is_none() || sub.len() == 3 && dy.is_none() {
                    (None, None, None)
                } else {
                    (Some(y), mo, dy)
                }
            } else {
                (None, None, None)
            }
        } else if (1..=3).contains(&segs.len()) && (1..=4).contains(&segs[0].len()) && segs[0].bytes().all(|b| b.is_ascii_digit()) {
            let y = segs[0].parse::<i64>().ok()?;
            let mo = if segs.len() >= 2 {
                if (1..=2).contains(&segs[1].len()) && segs[1].bytes().all(|b| b.is_ascii_digit()) {
                    Some(segs[1].parse::<i64>().ok()?)
                } else {
                    None
                }
            } else {
                None
            };
            let dy = if segs.len() == 3 {
                if (1..=2).contains(&segs[2].len()) && segs[2].bytes().all(|b| b.is_ascii_digit()) {
                    Some(segs[2].parse::<i64>().ok()?)
                } else {
                    None
                }
            } else {
                None
            };
            if (segs.len() >= 2 && mo.is_none()) || (segs.len() == 3 && dy.is_none()) {
                (None, None, None)
            } else {
                (Some(y), mo, dy)
            }
        } else {
            (None, None, None)
        };
        if let Some(y) = y_s {
            if let Some(mo) = m_s {
                if !(1..=12).contains(&mo) {
                    return None;
                }
            }
            if let Some(dy) = d_s {
                if !(1..=31).contains(&dy) {
                    return None;
                }
            }
            let mut out = vec![y];
            if let Some(mo) = m_s {
                out.push(mo);
            }
            if let Some(dy) = d_s {
                out.push(dy);
            }
            return Some(out);
        }
    }

    // 2. Zotero multipart "YYYY-MM-DD ..."
    if cleaned.len() >= 11 && cleaned.as_bytes()[10] == b' ' {
        let b = cleaned.as_bytes();
        if b[0..4].iter().all(|c| c.is_ascii_digit())
            && b[4] == b'-'
            && b[5..7].iter().all(|c| c.is_ascii_digit())
            && b[7] == b'-'
            && b[8..10].iter().all(|c| c.is_ascii_digit())
        {
            let y: i64 = cleaned[0..4].parse().ok()?;
            let mo: i64 = cleaned[5..7].parse().ok()?;
            let dy: i64 = cleaned[8..10].parse().ok()?;
            let mut out = vec![y];
            if mo > 0 {
                out.push(mo);
                if dy > 0 {
                    out.push(dy);
                }
            }
            return Some(out);
        }
    }

    // 3. "May 4 2020", "4 May 2020", "May 2020"
    if tokens.len() == 3 {
        if let Some(mo) = csl_month_number(tokens[0]) {
            if let (Some(dy), Some(yr)) = (strip_ord_digits(tokens[1]), parse_signed_year(tokens[2])) {
                return Some(vec![yr, mo, dy]);
            }
        }
        if let Some(mo) = csl_month_number(tokens[1]) {
            if let (Some(dy), Some(yr)) = (strip_ord_digits(tokens[0]), parse_signed_year(tokens[2])) {
                return Some(vec![yr, mo, dy]);
            }
        }
    } else if tokens.len() == 2 {
        if let Some(mo) = csl_month_number(tokens[0]) {
            if let Some(yr) = parse_signed_year(tokens[1]) {
                return Some(vec![yr, mo]);
            }
        }
    }

    // 4. d/m/y vs m/d/y
    if tokens.len() == 1 {
        let parts: Vec<&str> = tokens[0].split(|c| matches!(c, '/' | '.' | '-')).collect();
        if parts.len() == 3
            && (1..=2).contains(&parts[0].len())
            && (1..=2).contains(&parts[1].len())
            && parts[2].len() == 4
            && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
        {
            let a: i64 = parts[0].parse().ok()?;
            let b: i64 = parts[1].parse().ok()?;
            let y: i64 = parts[2].parse().ok()?;
            if a > 12 && b <= 12 {
                return Some(vec![y, b, a]);
            }
            if a <= 12 && b <= 31 {
                return Some(vec![y, a, b]);
            }
        }
    }
    None
}

fn strip_ord_digits(s: &str) -> Option<i64> {
    let dlen = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=2).contains(&dlen) {
        return None;
    }
    let rest = &s[dlen..];
    if rest.is_empty() || matches!(rest.to_ascii_lowercase().as_str(), "st" | "nd" | "rd" | "th") {
        s[..dlen].parse().ok()
    } else {
        None
    }
}

fn parse_signed_year(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn to_csl_date(raw: &str) -> Option<Value> {
    let s = raw.trim_matches(is_js_ws);
    if s.is_empty() {
        return None;
    }
    if let Some(single) = parse_single_csl_date(s) {
        let mut m = Map::new();
        m.insert("date-parts".to_owned(), Value::Array(vec![Value::Array(single.into_iter().map(Value::from).collect())]));
        return Some(Value::Object(m));
    }
    // Check year range ^(\d{4})\s*[-/–—]\s*(\d{4})$
    let chars: Vec<char> = s.chars().collect();
    if let Some(sep_idx) = chars.iter().position(|&c| matches!(c, '-' | '/' | '–' | '—')) {
        let left: String = chars[..sep_idx].iter().collect();
        let right: String = chars[sep_idx + 1..].iter().collect();
        let lt = left.trim_matches(is_js_ws);
        let rt = right.trim_matches(is_js_ws);
        if lt.len() == 4 && rt.len() == 4 && lt.bytes().all(|b| b.is_ascii_digit()) && rt.bytes().all(|b| b.is_ascii_digit()) {
            let y1: i64 = lt.parse().unwrap();
            let y2: i64 = rt.parse().unwrap();
            let mut m = Map::new();
            m.insert(
                "date-parts".to_owned(),
                Value::Array(vec![Value::Array(vec![Value::from(y1)]), Value::Array(vec![Value::from(y2)])]),
            );
            return Some(Value::Object(m));
        }
    }
    // Range split on /\s+[-–—]\s+|(?<=\d)[–—](?=\d)/
    for pat in [" - ", " – ", " — "] {
        let parts: Vec<&str> = s.split(pat).collect();
        if parts.len() == 2 {
            if let (Some(a), Some(b)) = (parse_single_csl_date(parts[0]), parse_single_csl_date(parts[1])) {
                let mut m = Map::new();
                m.insert(
                    "date-parts".to_owned(),
                    Value::Array(vec![
                        Value::Array(a.into_iter().map(Value::from).collect()),
                        Value::Array(b.into_iter().map(Value::from).collect()),
                    ]),
                );
                return Some(Value::Object(m));
            }
        }
    }
    let mut m = Map::new();
    if has_4digit_year(s) {
        m.insert("raw".to_owned(), Value::String(s.to_owned()));
    } else {
        m.insert("literal".to_owned(), Value::String(s.to_owned()));
    }
    Some(Value::Object(m))
}

fn has_4digit_year(s: &str) -> bool {
    let mut run = 0;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            run += 1;
            if run == 4 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn to_csl_access_date(v: &str) -> Option<Value> {
    let b = v.as_bytes();
    if b.len() >= 16
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit())
        && (b[10] == b'T' || b[10] == b' ')
    {
        if let (Ok(y), Ok(mo), Ok(dy)) = (
            v[0..4].parse::<i64>(),
            v[5..7].parse::<i64>(),
            v[8..10].parse::<i64>(),
        ) {
            if (1..=12).contains(&mo) && (1..=31).contains(&dy) {
                let mut m = Map::new();
                m.insert(
                    "date-parts".to_owned(),
                    Value::Array(vec![Value::Array(vec![Value::from(y), Value::from(mo), Value::from(dy)])]),
                );
                return Some(Value::Object(m));
            }
        }
    }
    to_csl_date(v)
}

fn to_csl_name(c: &Value) -> Option<Value> {
    let obj = c.as_object()?;
    if let Some(name) = obj.get("name").and_then(Value::as_str) {
        if !name.is_empty() {
            let mut m = Map::new();
            m.insert("literal".to_owned(), Value::String(name.to_owned()));
            return Some(Value::Object(m));
        }
    }
    let family = obj.get("lastName").and_then(Value::as_str).unwrap_or("").trim_matches(is_js_ws);
    let given = obj.get("firstName").and_then(Value::as_str).unwrap_or("").trim_matches(is_js_ws);
    if family.is_empty() && given.is_empty() {
        return None;
    }
    let mut m = Map::new();
    m.insert("family".to_owned(), Value::String(family.to_owned()));
    m.insert("given".to_owned(), Value::String(given.to_owned()));
    Some(Value::Object(m))
}

#[derive(Debug, Clone, Copy)]
enum CslExtraKind {
    Text,
    Date,
    Name,
    Type,
}

fn csl_extra_spec(canon: &str) -> Option<(&'static str, CslExtraKind)> {
    let aliased = match canon {
        "original-container-title" => "original-title",
        "pmid" => "pmid",
        "pmcid" => "pmcid",
        "doi" => "doi",
        "isbn" => "isbn",
        "issn" => "issn",
        "url" => "url",
        other => other,
    };
    let text_name = match aliased {
        "abstract" => Some("abstract"),
        "annote" => Some("annote"),
        "archive" => Some("archive"),
        "archive-location" | "archive_location" => Some("archive_location"),
        "archive-place" => Some("archive-place"),
        "authority" => Some("authority"),
        "call-number" => Some("call-number"),
        "chapter-number" => Some("chapter-number"),
        "citation-key" => Some("citation-key"),
        "citation-label" => Some("citation-label"),
        "collection-number" => Some("collection-number"),
        "collection-title" => Some("collection-title"),
        "container-title" => Some("container-title"),
        "container-title-short" => Some("container-title-short"),
        "dimensions" => Some("dimensions"),
        "division" => Some("division"),
        "doi" => Some("DOI"),
        "event" => Some("event"),
        "event-title" => Some("event-title"),
        "event-place" => Some("event-place"),
        "genre" => Some("genre"),
        "isbn" => Some("ISBN"),
        "issn" => Some("ISSN"),
        "issue" => Some("issue"),
        "jurisdiction" => Some("jurisdiction"),
        "keyword" => Some("keyword"),
        "language" => Some("language"),
        "license" => Some("license"),
        "locator" => Some("locator"),
        "medium" => Some("medium"),
        "names" => Some("names"),
        "number" => Some("number"),
        "number-of-pages" => Some("number-of-pages"),
        "number-of-volumes" => Some("number-of-volumes"),
        "original-publisher" => Some("original-publisher"),
        "original-publisher-place" => Some("original-publisher-place"),
        "original-title" => Some("original-title"),
        "page" => Some("page"),
        "page-first" => Some("page-first"),
        "pmcid" => Some("PMCID"),
        "pmid" => Some("PMID"),
        "publisher" => Some("publisher"),
        "publisher-place" => Some("publisher-place"),
        "references" => Some("references"),
        "reviewed-genre" => Some("reviewed-genre"),
        "reviewed-title" => Some("reviewed-title"),
        "scale" => Some("scale"),
        "section" => Some("section"),
        "source" => Some("source"),
        "status" => Some("status"),
        "title" => Some("title"),
        "title-short" => Some("title-short"),
        "url" => Some("URL"),
        "version" => Some("version"),
        "volume" => Some("volume"),
        "volume-title" => Some("volume-title"),
        "year-suffix" => Some("year-suffix"),
        _ => None,
    };
    if let Some(n) = text_name {
        return Some((n, CslExtraKind::Text));
    }
    let date_name = match aliased {
        "accessed" => Some("accessed"),
        "available-date" => Some("available-date"),
        "event-date" => Some("event-date"),
        "issued" => Some("issued"),
        "original-date" => Some("original-date"),
        "submitted" => Some("submitted"),
        _ => None,
    };
    if let Some(n) = date_name {
        return Some((n, CslExtraKind::Date));
    }
    let name_var = match aliased {
        "author" => Some("author"),
        "chair" => Some("chair"),
        "collection-editor" => Some("collection-editor"),
        "compiler" => Some("compiler"),
        "composer" => Some("composer"),
        "container-author" => Some("container-author"),
        "contributor" => Some("contributor"),
        "curator" => Some("curator"),
        "director" => Some("director"),
        "editor" => Some("editor"),
        "editorial-director" => Some("editorial-director"),
        "executive-producer" => Some("executive-producer"),
        "guest" => Some("guest"),
        "host" => Some("host"),
        "illustrator" => Some("illustrator"),
        "interviewer" => Some("interviewer"),
        "narrator" => Some("narrator"),
        "organizer" => Some("organizer"),
        "original-author" => Some("original-author"),
        "performer" => Some("performer"),
        "producer" => Some("producer"),
        "recipient" => Some("recipient"),
        "reviewed-author" => Some("reviewed-author"),
        "script-writer" => Some("script-writer"),
        "series-creator" => Some("series-creator"),
        "translator" => Some("translator"),
        _ => None,
    };
    if let Some(n) = name_var {
        return Some((n, CslExtraKind::Name));
    }
    if aliased == "type" {
        return Some(("type", CslExtraKind::Type));
    }
    None
}

fn is_valid_csl_type(v: &str) -> bool {
    matches!(
        v,
        "article"
            | "article-journal"
            | "article-magazine"
            | "article-newspaper"
            | "bill"
            | "book"
            | "broadcast"
            | "chapter"
            | "dataset"
            | "document"
            | "entry"
            | "entry-dictionary"
            | "entry-encyclopedia"
            | "figure"
            | "graphic"
            | "hearing"
            | "interview"
            | "legal_case"
            | "legislation"
            | "manuscript"
            | "map"
            | "motion_picture"
            | "musical_score"
            | "pamphlet"
            | "paper-conference"
            | "patent"
            | "personal_communication"
            | "post"
            | "post-weblog"
            | "report"
            | "review"
            | "review-book"
            | "song"
            | "speech"
            | "standard"
            | "thesis"
            | "treaty"
            | "webpage"
    )
}

struct ParsedCslExtra {
    text: Vec<(String, String)>,
    dates: Vec<(String, String)>,
    names: Vec<(String, Vec<Value>)>,
    csl_type: Option<String>,
    rest: String,
}

fn parse_csl_extra(extra: &str) -> ParsedCslExtra {
    let mut out = ParsedCslExtra {
        text: Vec::new(),
        dates: Vec::new(),
        names: Vec::new(),
        csl_type: None,
        rest: String::new(),
    };
    if extra.is_empty() {
        return out;
    }
    let mut rest_lines = Vec::new();
    for line in extra.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        let trimmed = line.trim_start_matches(is_js_ws);
        let mut matched = false;
        if let Some(colon) = trimmed.find(':') {
            let before = trimmed[..colon].trim_end_matches(is_js_ws);
            let mut b = before.bytes();
            let valid_label = b.next().is_some_and(|c| c.is_ascii_alphabetic())
                && b.all(|c| c.is_ascii_alphabetic() || c == b' ' || c == b'_' || c == b'-');
            let val = trimmed[colon + 1..].trim_matches(is_js_ws);
            if valid_label && !val.is_empty() {
                let mut canon = String::with_capacity(before.len());
                let mut in_sep = false;
                for ch in before.trim_matches(is_js_ws).chars() {
                    if is_js_ws(ch) || ch == '_' {
                        if !in_sep {
                            canon.push('-');
                            in_sep = true;
                        }
                    } else {
                        in_sep = false;
                        canon.push(ch.to_ascii_lowercase());
                    }
                }
                if let Some((spec_name, kind)) = csl_extra_spec(&canon) {
                    matched = true;
                    match kind {
                        CslExtraKind::Text => {
                            if !out.text.iter().any(|(k, _)| k == spec_name) {
                                out.text.push((spec_name.to_owned(), val.to_owned()));
                            }
                        }
                        CslExtraKind::Date => {
                            if !out.dates.iter().any(|(k, _)| k == spec_name) {
                                out.dates.push((spec_name.to_owned(), val.to_owned()));
                            }
                        }
                        CslExtraKind::Name => {
                            let mut parts = val.split("||").map(|s| s.trim_matches(is_js_ws));
                            if let Some(a) = parts.next() {
                                if !a.is_empty() {
                                    let mut nm = Map::new();
                                    if let Some(b) = parts.next() {
                                        nm.insert("family".to_owned(), Value::String(a.to_owned()));
                                        nm.insert("given".to_owned(), Value::String(b.to_owned()));
                                    } else {
                                        nm.insert("literal".to_owned(), Value::String(a.to_owned()));
                                    }
                                    if let Some((_, list)) = out.names.iter_mut().find(|(k, _)| k == spec_name) {
                                        list.push(Value::Object(nm));
                                    } else {
                                        out.names.push((spec_name.to_owned(), vec![Value::Object(nm)]));
                                    }
                                }
                            }
                        }
                        CslExtraKind::Type => {
                            if is_valid_csl_type(val) {
                                out.csl_type = Some(val.to_owned());
                            }
                        }
                    }
                }
            }
        }
        if !matched {
            rest_lines.push(line);
        }
    }
    out.rest = rest_lines.join("\n").trim_matches(is_js_ws).to_owned();
    out
}

fn note_to_title(text: &str) -> String {
    let mut s = text.trim_matches(is_js_ws).to_owned();
    // Replace </h\d|p|div> with self + \n, <br...> with ' ', strip tags, decode entities
    let mut with_breaks = String::with_capacity(s.len());
    let mut i = 0;
    // Once no `>` exists after some point, none exists later: stop rescanning.
    let mut no_gt = false;
    while i < s.len() {
        if !no_gt && s.as_bytes()[i] == b'<' {
            let found = s[i..].find('>');
            if found.is_none() {
                no_gt = true;
            }
            if let Some(gt_rel) = found {
                let tag = &s[i..i + gt_rel + 1];
                let inner = tag[1..tag.len() - 1].trim_matches(is_js_ws).to_ascii_lowercase();
                if inner == "br" || inner.starts_with("br ") || inner == "br/" || inner.starts_with("br /") {
                    with_breaks.push(' ');
                    i += gt_rel + 1;
                    continue;
                }
                if inner == "/p" || inner == "/div" || (inner.starts_with("/h") && inner.len() == 3 && inner.as_bytes()[2].is_ascii_digit()) {
                    with_breaks.push('\n');
                    i += gt_rel + 1;
                    continue;
                }
                i += gt_rel + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        with_breaks.push(ch);
        i += ch.len_utf8();
    }
    s = crate::text::decode_entities(&with_breaks);
    let max = 120;
    let first: String = s.chars().take(max).collect();
    if let Some(nl) = first.find('\n') {
        first[..nl].to_owned()
    } else {
        first
    }
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn first_isbn(v: &str) -> &str {
    // /^(?:97[89]-?)?(?:\d-?){9}[\dx](?!-)\b/i
    let mut i = 0;
    let b = v.as_bytes();
    if b.len() >= 3 && (&b[..3] == b"978" || &b[..3] == b"979") {
        i = 3;
        if i < b.len() && b[i] == b'-' {
            i += 1;
        }
    }
    let mut digits = 0;
    let saved = i;
    for _ in 0..9 {
        if i < b.len() && b[i].is_ascii_digit() {
            digits += 1;
            i += 1;
            if i < b.len() && b[i] == b'-' {
                i += 1;
            }
        } else {
            break;
        }
    }
    if digits == 9 && i < b.len() && (b[i].is_ascii_digit() || b[i] == b'x' || b[i] == b'X') {
        i += 1;
        if i == b.len() || !(b[i] == b'-' || b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            return &v[..i];
        }
    }
    let _ = saved;
    if v.len() >= 10 {
        // retry without 978/979 prefix
        let mut p = 0;
        let mut d = 0;
        for _ in 0..9 {
            if p < b.len() && b[p].is_ascii_digit() {
                d += 1;
                p += 1;
                if p < b.len() && b[p] == b'-' {
                    p += 1;
                }
            } else {
                break;
            }
        }
        if d == 9 && p < b.len() && (b[p].is_ascii_digit() || b[p] == b'x' || b[p] == b'X') {
            p += 1;
            if p == b.len() || !(b[p] == b'-' || b[p].is_ascii_alphanumeric() || b[p] == b'_') {
                return &v[..p];
            }
        }
    }
    v
}

pub fn item_to_csl(data: &Value) -> Map<String, Value> {
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    let item_key = data.get("key").and_then(Value::as_str).unwrap_or("");
    let extra_raw = val_str(data.get("extra"));
    let extra = parse_csl_extra(&extra_raw);

    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(item_key.to_owned()));
    out.insert(
        "type".to_owned(),
        Value::String(extra.csl_type.unwrap_or_else(|| csl_type_of(item_type).to_owned())),
    );

    // withBaseFields
    let mut view: HashMap<String, Value> = HashMap::new();
    if let Some(obj) = data.as_object() {
        for (k, v) in obj {
            view.insert(k.clone(), v.clone());
        }
    }
    if let Some(schema) = item_type_schemas().get(item_type) {
        for (field, base) in &schema.field_to_base {
            let base_empty = val_str(view.get(base)).trim_matches(is_js_ws).is_empty();
            if base_empty {
                if let Some(fv) = data.get(field) {
                    if !val_str(Some(fv)).trim_matches(is_js_ws).is_empty() {
                        view.insert(base.clone(), fv.clone());
                    }
                }
            }
        }
    }

    for &(csl_var, fields) in CSL_TEXT_MAP {
        for &f in fields {
            let raw = val_str(view.get(f));
            let mut v = raw.trim_matches(is_js_ws).to_owned();
            if !v.is_empty() {
                if f == "ISBN" {
                    v = first_isbn(&v).to_owned();
                }
                if v.len() > 1 && v.starts_with('"') && v[1..].find('"') == Some(v.len() - 2) {
                    v = v[1..v.len() - 1].to_owned();
                }
                out.insert(csl_var.to_owned(), Value::String(v));
                break;
            }
        }
    }

    if !extra.rest.is_empty() {
        out.insert("note".to_owned(), Value::String(extra.rest));
    } else {
        out.remove("note");
    }

    if item_type != "conferencePaper" && item_type != "presentation" {
        out.remove("event-title");
        if !out.contains_key("event") {
            out.remove("event");
        }
    }

    let place = val_str(data.get("place")).trim_matches(is_js_ws).to_owned();
    let event_place = val_str(data.get("eventPlace")).trim_matches(is_js_ws).to_owned();
    if matches!(item_type, "audioRecording" | "presentation" | "videoRecording") {
        out.remove("publisher-place");
        if !place.is_empty() {
            out.insert("event-place".to_owned(), Value::String(place));
        }
    } else if !event_place.is_empty() {
        out.insert("event-place".to_owned(), Value::String(event_place));
    } else if item_type == "conferencePaper" && !place.is_empty() {
        out.insert("event-place".to_owned(), Value::String(place));
    }

    if item_type != "note" && item_type != "attachment" {
        if let Some(creators) = data.get("creators").and_then(Value::as_array) {
            for c in creators {
                let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
                let Some(csl_var) = csl_name_var(item_type, ct) else {
                    continue;
                };
                let Some(n) = to_csl_name(c) else {
                    continue;
                };
                let entry = out
                    .entry(csl_var.to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(arr) = entry.as_array_mut() {
                    arr.push(n);
                }
            }
        }
    }

    for &(field, csl_var) in CSL_DATE_MAP {
        if out.contains_key(csl_var) {
            continue;
        }
        let v = val_str(view.get(field)).trim_matches(is_js_ws).to_owned();
        if v.is_empty() {
            continue;
        }
        let d = if field == "accessDate" {
            to_csl_access_date(&v)
        } else {
            to_csl_date(&v)
        };
        if let Some(dv) = d {
            out.insert(csl_var.to_owned(), dv);
        }
    }

    for (k, v) in extra.text {
        if k == "note" || (k == "title" && out.contains_key("title")) {
            continue;
        }
        out.insert(k, Value::String(v));
    }
    for (k, v) in extra.dates {
        if let Some(dv) = to_csl_date(&v) {
            out.insert(k, dv);
        }
    }
    for (k, v) in extra.names {
        out.insert(k, Value::Array(v));
    }
    if out.contains_key("archive-place") && !out.contains_key("archive_location") {
        out.remove("archive-place");
    }
    if item_type == "note" {
        let nt = val_str(data.get("note"));
        if !nt.is_empty() {
            out.insert("title".to_owned(), Value::String(note_to_title(&nt)));
        }
    }
    out
}

pub fn better_csl_items(items: &[BbtExportItem], keys: &[String]) -> Vec<Map<String, Value>> {
    items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let mut data = it.data.clone();
            if let Some(obj) = data.as_object_mut() {
                if let Some(extra) = obj.get("extra").and_then(Value::as_str) {
                    let cleaned = strip_citation_key_line(extra);
                    obj.insert("extra".to_owned(), Value::String(cleaned));
                }
            }
            let mut csl = item_to_csl(&data);
            let k = keys.get(i).cloned().unwrap_or_default();
            csl.insert("id".to_owned(), Value::String(k.clone()));
            csl.insert("citation-key".to_owned(), Value::String(k));
            if !it.tags.is_empty() {
                csl.insert("keyword".to_owned(), Value::String(it.tags.join(", ")));
            }
            csl
        })
        .collect()
}

pub fn export_better_csl_json(items: &[BbtExportItem], keys: &[String]) -> String {
    let list: Vec<Value> = better_csl_items(items, keys).into_iter().map(Value::Object).collect();
    let json = serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_owned());
    format!("{json}\n")
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => {
            let plain_chars = !s.is_empty()
                && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b' ' | b'.' | b'/' | b'(' | b')' | b'-'));
            let reserved = matches!(
                s.to_ascii_lowercase().as_str(),
                "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
            ) || is_yaml_num_like(s);
            if plain_chars && !reserved && !s.ends_with(' ') && !s.contains(": ") {
                s.clone()
            } else {
                serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
            }
        }
        other => serde_json::to_string(&other.to_string()).unwrap_or_default(),
    }
}

fn is_yaml_num_like(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_digit()
        && b[1..].iter().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'))
}

fn yaml_key(k: &str) -> String {
    let plain = !k.is_empty()
        && k.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if plain {
        k.to_owned()
    } else {
        serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""))
    }
}

fn yaml_emit(v: &Value, indent: &str, out: &mut Vec<String>) {
    match v {
        Value::Array(arr) => {
            if arr.is_empty() {
                return;
            }
            let deeper = format!("{indent}  ");
            for el in arr {
                if el.is_object() || el.is_array() {
                    let mut lines = Vec::new();
                    yaml_emit(el, &deeper, &mut lines);
                    let rest: Vec<String> = lines
                        .into_iter()
                        .enumerate()
                        .filter(|(i, l)| !(*i == 0 && l.is_empty()))
                        .map(|(_, l)| l)
                        .collect();
                    if let Some(first) = rest.first() {
                        let tail = first.get(indent.len() + 2..).unwrap_or(first);
                        out.push(format!("{indent}- {tail}"));
                        for l in &rest[1..] {
                            out.push(l.clone());
                        }
                    }
                } else {
                    out.push(format!("{indent}- {}", yaml_scalar(el)));
                }
            }
        }
        Value::Object(map) => {
            let deeper = format!("{indent}  ");
            for (k, x) in map {
                if x.is_null() || x.as_str() == Some("") {
                    continue;
                }
                if let Some(arr) = x.as_array() {
                    if arr.is_empty() {
                        continue;
                    }
                    out.push(format!("{indent}{}:", yaml_key(k)));
                    yaml_emit(x, indent, out);
                } else if x.is_object() {
                    out.push(format!("{indent}{}:", yaml_key(k)));
                    yaml_emit(x, &deeper, out);
                } else {
                    out.push(format!("{indent}{}: {}", yaml_key(k), yaml_scalar(x)));
                }
            }
        }
        _ => {}
    }
}

/// `---\nreferences:\n- id: ...\n...` as Better CSL YAML does.
pub fn export_better_csl_yaml(items: &[BbtExportItem], keys: &[String]) -> String {
    let refs = better_csl_items(items, keys);
    let mut out = vec!["---".to_owned(), "references:".to_owned()];
    for r in refs {
        let mut lines = Vec::new();
        yaml_emit(&Value::Object(r), "  ", &mut lines);
        if lines.is_empty() {
            continue;
        }
        let first = lines[0].get(2..).unwrap_or(&lines[0]);
        out.push(format!("- {first}"));
        for l in &lines[1..] {
            out.push(l.clone());
        }
    }
    out.push("...".to_owned());
    out.push(String::new());
    out.join("\n")
}

// ---------------------------------------------------------------- coarse JSON entrypoint

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportInputItem {
    data: Value,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    note_html: Option<Vec<String>>,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    citation_key: Option<String>,
}

fn resolve_keys(items: &[ExportInputItem], settings: &BbtSettings) -> Result<Vec<String>, String> {
    let mut used_exact = HashSet::new();
    let mut used_lower = HashSet::new();
    let is_taken = |cand: &str, exact: &HashSet<String>, lower: &HashSet<String>| -> bool {
        if settings.key_case_insensitive {
            lower.contains(&cand.to_ascii_lowercase())
        } else {
            exact.contains(cand)
        }
    };
    let mut out: Vec<Option<String>> = vec![None; items.len()];
    for (i, it) in items.iter().enumerate() {
        if let Some(explicit) = it.key.as_deref().or(it.citation_key.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
            used_exact.insert(explicit.to_owned());
            used_lower.insert(explicit.to_ascii_lowercase());
            out[i] = Some(explicit.to_owned());
            continue;
        }
        let pin = pinned_key_of(&it.data);
        if !pin.is_empty() {
            used_exact.insert(pin.clone());
            used_lower.insert(pin.to_ascii_lowercase());
            out[i] = Some(pin);
        }
    }

    let need_gen = out.iter().any(Option::is_none);
    if !need_gen {
        return Ok(out.into_iter().map(|x| x.unwrap_or_default()).collect());
    }

    let compiled = compile(&settings.citekey_format).map_err(|e| e.message)?;
    let cfg = formula_config_from_settings(settings);

    for (i, it) in items.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        let item_key = it.data.get("key").and_then(Value::as_str).unwrap_or("");
        let g = generate(&compiled, &it.data, &cfg).map_err(|e| e.message)?;
        let template = if valid_postfix(&g.postfix.template) {
            g.postfix.template.as_str()
        } else {
            "%(a)s"
        };
        let plain: String = g.text.chars().filter(|&c| c != MARK).collect();
        let resolved = if plain.is_empty() {
            let base = item_key.to_ascii_lowercase();
            let mut chosen = base.clone();
            for n in -1..100000 {
                let cand = if n < 0 {
                    base.clone()
                } else {
                    format!("{base}{}", format_postfix("%(a)s", n as f64))
                };
                if !is_taken(&cand, &used_exact, &used_lower) {
                    chosen = cand;
                    break;
                }
            }
            chosen
        } else {
            let start_i = if g.postfix.offset > 0 { g.postfix.offset - 1 } else { -1 };
            let mut chosen = None;
            let mut idx = start_i;
            for _ in 0..100000 {
                let post = if idx < 0 {
                    String::new()
                } else {
                    format_postfix(template, idx as f64)
                };
                let cand = g.text.replace(MARK, &post);
                if !is_taken(&cand, &used_exact, &used_lower) {
                    chosen = Some(cand);
                    break;
                }
                idx += 1;
            }
            chosen.unwrap_or_else(|| g.text.replace(MARK, &format!("-{item_key}")))
        };
        used_exact.insert(resolved.clone());
        used_lower.insert(resolved.to_ascii_lowercase());
        out[i] = Some(resolved);
    }

    Ok(out.into_iter().map(|x| x.unwrap_or_default()).collect())
}

pub fn export_bbt_json(format: &str, items_json: &str, settings_json: &str) -> String {
    let Some(fmt) = BbtExportFormat::from_str_name(format) else {
        return serde_json::json!({
            "ok": false,
            "error": format!("unsupported BBT format: {format}"),
        })
        .to_string();
    };
    let raw_items: Vec<ExportInputItem> = match serde_json::from_str(items_json) {
        Ok(v) => v,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": format!("invalid items JSON: {e}"),
            })
            .to_string();
        }
    };
    let settings: BbtSettings = if settings_json.trim().is_empty() {
        BbtSettings::default()
    } else {
        match serde_json::from_str(settings_json) {
            Ok(s) => s,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "error": format!("invalid settings JSON: {e}"),
                })
                .to_string();
            }
        }
    };
    let keys = match resolve_keys(&raw_items, &settings) {
        Ok(k) => k,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": e,
            })
            .to_string();
        }
    };
    let items: Vec<BbtExportItem> = raw_items
        .into_iter()
        .map(|it| {
            let tags = it.tags.unwrap_or_else(|| {
                it.data
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| t.get("tag").and_then(Value::as_str).map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            BbtExportItem {
                data: it.data,
                tags,
                note_html: it.note_html,
                files: it.files,
            }
        })
        .collect();

    let text = match fmt {
        BbtExportFormat::BetterBibtex => export_better_bib(&items, &keys, TexFlavor::Bibtex, &settings, &BibOptions::default()),
        BbtExportFormat::BetterBiblatex => export_better_bib(&items, &keys, TexFlavor::Biblatex, &settings, &BibOptions::default()),
        BbtExportFormat::BetterCslJson => export_better_csl_json(&items, &keys),
        BbtExportFormat::BetterCslYaml => export_better_csl_yaml(&items, &keys),
    };
    serde_json::json!({
        "ok": true,
        "text": text,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bib(d: Value, flavor: TexFlavor, mut st: BbtSettings, tags: Vec<&str>) -> String {
        let mut obj = d.as_object().cloned().unwrap();
        obj.entry("key").or_insert_with(|| json!("K"));
        let item = BbtExportItem {
            data: Value::Object(obj),
            tags: tags.into_iter().map(str::to_owned).collect(),
            note_html: None,
            files: None,
        };
        let _ = &mut st;
        export_better_bib(&[item], &["key1".to_owned()], flavor, &st, &BibOptions::default())
            .trim_end()
            .to_owned()
    }

    #[test]
    fn case_protection_and_html() {
        let st = BbtSettings::default();
        assert_eq!(
            bib(
                json!({ "itemType": "journalArticle", "title": "Technical Report: Towards a Formally Verified Proof Assistant" }),
                TexFlavor::Biblatex,
                st.clone(),
                vec![]
            ),
            "@article{key1,\n  title = {Technical {{Report}}: {{Towards}} a {{Formally Verified Proof Assistant}}}\n}"
        );
        assert_eq!(
            bib(
                json!({ "itemType": "journalArticle", "title": "ELUDE: Generating explanations with GPT-3 on DNA" }),
                TexFlavor::Bibtex,
                st.clone(),
                vec![]
            ),
            "@article{key1,\n  title = {{{ELUDE}}: {{Generating}} explanations with {{GPT-3}} on {{DNA}}}\n}"
        );

        let mut st_no_prot = st.clone();
        st_no_prot.export_brace_protection = false;
        assert!(bib(json!({ "itemType": "book", "title": "The Big Idea" }), TexFlavor::Biblatex, st_no_prot, vec![])
            .contains("title = {The Big Idea}"));
        assert!(bib(
            json!({ "itemType": "book", "title": "Formes Normales Semi-Classiques", "language": "fr" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("title = {Formes Normales Semi-Classiques}"));

        assert!(bib(
            json!({ "itemType": "book", "title": "On <i>Homo sapiens</i> and <span class=\"nocase\">iPhone</span> use" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("title = {On \\mkbibemph{{{Homo}} sapiens} and {{iPhone}} use}"));
        assert!(bib(
            json!({ "itemType": "book", "title": "On <i>Homo</i> use" }),
            TexFlavor::Bibtex,
            st,
            vec![]
        )
        .contains("\\emph{{{Homo}}}"));
    }

    #[test]
    fn unicode_and_creators() {
        let st = BbtSettings::default();
        let item = json!({
            "itemType": "journalArticle",
            "title": "café society: naïve ångström über-ideas",
            "creators": [
                { "creatorType": "author", "firstName": "Vũ", "lastName": "Ngọc" },
                { "creatorType": "author", "firstName": "José", "lastName": "García-Márquez" }
            ],
            "publicationTitle": "Études & Éclats"
        });
        let out_bib = bib(item.clone(), TexFlavor::Bibtex, st.clone(), vec![]);
        assert!(out_bib.contains("title = {caf\\'e society: na\\\"{\\i}ve {\\aa}ngstr\\\"om \\\"uber-ideas}"));
        assert!(out_bib.contains("author = {Ng{\\d{o}}c, V{\\~u} and {Garc{\\'{\\i}}a-M{\\'a}rquez}, Jos{\\'e}}"));
        assert!(out_bib.contains("journal = {\\'Etudes \\& \\'Eclats}"));

        let out_blx = bib(item.clone(), TexFlavor::Biblatex, st.clone(), vec![]);
        assert!(out_blx.contains("title = {café society: naïve ångström über-ideas}"));
        assert!(out_blx.contains("author = {Ngọc, Vũ and García-Márquez, José}"));
        assert!(out_blx.contains("journaltitle = {Études \\& Éclats}"));

        let mut st_flip = st.clone();
        st_flip.ascii_biblatex = true;
        st_flip.ascii_bibtex = false;
        assert!(bib(item.clone(), TexFlavor::Biblatex, st_flip.clone(), vec![]).contains("caf\\'e"));
        assert!(bib(item, TexFlavor::Bibtex, st_flip, vec![]).contains("title = {café society"));

        let urls = bib(
            json!({
                "itemType": "journalArticle",
                "title": "50% of r&d_cost #1 $5",
                "url": "http://x.org/a_b?c=1&d=2#frag",
                "DOI": "10.1000/a_b"
            }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![],
        );
        assert!(urls.contains("title = {50\\% of r\\&d\\_cost \\#1 \\$5}"));
        assert!(urls.contains("url = {http://x.org/a_b?c=1&d=2#frag}"));
        assert!(urls.contains("doi = {10.1000/a_b}"));

        let creators = json!([
            { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
            { "creatorType": "author", "name": "World Health Organization" },
            { "creatorType": "author", "firstName": "Jan", "lastName": "van der Berg" },
            { "creatorType": "editor", "firstName": "Ed", "lastName": "Itor" },
            { "creatorType": "translator", "firstName": "Tran", "lastName": "Slator" }
        ]);
        let blx_c = bib(json!({ "itemType": "book", "title": "x", "creators": creators }), TexFlavor::Biblatex, st.clone(), vec![]);
        assert!(blx_c.contains("author = {Smith, Ann and {World Health Organization} and van der Berg, Jan}"));
        assert!(blx_c.contains("editor = {Itor, Ed}"));
        assert!(blx_c.contains("translator = {Slator, Tran}"));
        let bib_c = bib(json!({ "itemType": "book", "title": "x", "creators": creators }), TexFlavor::Bibtex, st.clone(), vec![]);
        assert!(bib_c.contains("author = {Smith, Ann and {World Health Organization} and {van der Berg}, Jan}"));

        let other_c = bib(
            json!({
                "itemType": "book",
                "title": "x",
                "creators": [
                    { "creatorType": "author", "lastName": "A", "firstName": "B" },
                    { "creatorType": "contributor", "lastName": "C", "firstName": "D" },
                    { "creatorType": "seriesEditor", "lastName": "E", "firstName": "F" },
                    { "creatorType": "bookAuthor", "lastName": "G", "firstName": "H" }
                ]
            }),
            TexFlavor::Biblatex,
            st,
            vec![],
        );
        assert!(other_c.contains("namea = {C, D}"));
        assert!(other_c.contains("nameatype = {collaborator}"));
        assert!(other_c.contains("editora = {E, F}"));
        assert!(other_c.contains("bookauthor = {G, H}"));
    }

    #[test]
    fn entry_types_fields_dates_and_extra() {
        let st = BbtSettings::default();
        assert_eq!(
            bib(
                json!({ "itemType": "bookSection", "title": "Ch", "publicationTitle": "The Book", "pages": "10-20" }),
                TexFlavor::Biblatex,
                st.clone(),
                vec![]
            ),
            "@incollection{key1,\n  title = {Ch},\n  booktitle = {The {{Book}}},\n  pages = {10--20}\n}"
        );
        assert!(bib(
            json!({ "itemType": "thesis", "title": "T", "thesisType": "PhD thesis", "type": "PhD thesis", "publisher": "Uni" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("@thesis{key1,"));
        assert!(bib(
            json!({ "itemType": "thesis", "title": "T", "type": "Master's thesis", "publisher": "Uni" }),
            TexFlavor::Bibtex,
            st.clone(),
            vec![]
        )
        .contains("@mastersthesis{key1,"));
        assert!(bib(
            json!({ "itemType": "webpage", "title": "W", "url": "http://a.b/", "accessDate": "2024-03-05T10:00:00Z" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("urldate = {2024-03-05}"));
        assert!(bib(
            json!({ "itemType": "magazineArticle", "title": "M", "publicationTitle": "Mag" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("entrysubtype = {magazine}"));
        assert!(bib(
            json!({ "itemType": "report", "title": "R", "publisher": "Inst" }),
            TexFlavor::Bibtex,
            st.clone(),
            vec![]
        )
        .contains("@techreport{key1,"));

        let d_url = json!({ "itemType": "journalArticle", "title": "T", "DOI": "https://doi.org/10.1/X", "url": "http://x.org" });
        assert!(bib(d_url.clone(), TexFlavor::Biblatex, st.clone(), vec![]).contains("doi = {10.1/x}"));
        let mut st_doi = st.clone();
        st_doi.doi_and_url = DoiAndUrl::Doi;
        assert!(!bib(d_url.clone(), TexFlavor::Biblatex, st_doi, vec![]).contains("url ="));
        let mut st_url = st.clone();
        st_url.doi_and_url = DoiAndUrl::Url;
        assert!(!bib(d_url, TexFlavor::Biblatex, st_url, vec![]).contains("doi ="));

        assert!(bib(
            json!({ "itemType": "book", "title": "x" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec!["phusis", "Aristotle", "Aristotle's Physics"]
        )
        .contains("keywords = {Aristotle,Aristotle's Physics,phusis}"));

        let ordered = bib(
            json!({
                "itemType": "journalArticle",
                "title": "T",
                "creators": [{ "creatorType": "author", "lastName": "A", "firstName": "B" }],
                "date": "2020",
                "publicationTitle": "J",
                "volume": "3",
                "pages": "1-2",
                "DOI": "10.1/x"
            }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![],
        );
        let field_names: Vec<&str> = ordered
            .lines()
            .skip(1)
            .take_while(|l| *l != "}")
            .map(|l| l.trim().split(' ').next().unwrap())
            .collect();
        assert_eq!(field_names, vec!["title", "author", "date", "journaltitle", "volume", "pages", "doi"]);

        // Dates
        assert!(bib(json!({ "itemType": "journalArticle", "title": "T", "date": "2014-05-01" }), TexFlavor::Biblatex, st.clone(), vec![])
            .contains("date = {2014-05-01}"));
        assert!(bib(json!({ "itemType": "journalArticle", "title": "T", "date": "March 2022" }), TexFlavor::Biblatex, st.clone(), vec![])
            .contains("date = {2022-03}"));
        assert!(bib(json!({ "itemType": "journalArticle", "title": "T", "date": "2022" }), TexFlavor::Biblatex, st.clone(), vec![])
            .contains("date = {2022}"));
        assert!(bib(json!({ "itemType": "journalArticle", "title": "T", "date": "2014-05-01" }), TexFlavor::Bibtex, st.clone(), vec![])
            .contains("year = 2014,\n  month = may"));
        assert!(bib(json!({ "itemType": "journalArticle", "title": "T", "date": "2022" }), TexFlavor::Bibtex, st.clone(), vec![])
            .contains("year = 2022"));
        assert!(bib(
            json!({ "itemType": "book", "title": "T", "date": "2010/2012", "extra": "Original Date: 1856" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("date = {2010/2012},\n  origdate = {1856}"));
        assert!(bib(
            json!({ "itemType": "book", "title": "T", "date": "sometime in spring" }),
            TexFlavor::Biblatex,
            st.clone(),
            vec![]
        )
        .contains("year = {sometime in spring}"));

        // Extra
        let extra_item = json!({
            "itemType": "journalArticle",
            "title": "T",
            "extra": "Citation Key: pinned\ntex.corp: Black & Decker\ntex.formula= $\\sum_i x_i$\nbibtex.onlybibtex: yes\nbiblatex.onlybiblatex: yes\nTeX.cased: Some Words\nOriginal Date: 1990\nplain line: ignored"
        });
        let ex_blx = bib(extra_item.clone(), TexFlavor::Biblatex, st.clone(), vec![]);
        assert!(ex_blx.contains("corp = {Black \\& Decker}"));
        assert!(ex_blx.contains("formula = {$\\sum_i x_i$}"));
        assert!(ex_blx.contains("onlybiblatex = {yes}"));
        assert!(!ex_blx.contains("onlybibtex"));
        assert!(ex_blx.contains("cased = {Some {{Words}}}"));
        assert!(!ex_blx.contains("plain line"));
        assert!(!ex_blx.contains("Citation"));
        assert!(bib(extra_item, TexFlavor::Bibtex, st.clone(), vec![]).contains("onlybibtex = {yes}"));

        assert_eq!(
            bib(
                json!({ "itemType": "journalArticle", "title": "T", "date": "2020", "extra": "tex.entrytype: book\ntex.date:" }),
                TexFlavor::Biblatex,
                st.clone(),
                vec![]
            ),
            "@book{key1,\n  title = {T}\n}"
        );

        let mut st_note = st;
        st_note.export_extra_as_note = true;
        assert!(bib(
            json!({ "itemType": "book", "title": "T", "extra": "Citation Key: k\nsome note" }),
            TexFlavor::Biblatex,
            st_note,
            vec![]
        )
        .contains("annotation = {some note}"));
    }

    #[test]
    fn csl_json_and_yaml_and_coarse_export() {
        let items = vec![BbtExportItem {
            data: json!({
                "key": "K",
                "itemType": "journalArticle",
                "title": "T: x",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "name": "WHO" }
                ],
                "date": "2014-05-01",
                "publicationTitle": "J",
                "extra": "Citation Key: z"
            }),
            tags: vec!["a".to_owned(), "b".to_owned()],
            note_html: None,
            files: None,
        }];
        let j_str = export_better_csl_json(&items, &["smith2014".to_owned()]);
        let j: Value = serde_json::from_str(&j_str).unwrap();
        assert_eq!(j[0]["id"], json!("smith2014"));
        assert_eq!(j[0]["citation-key"], json!("smith2014"));
        assert_eq!(j[0]["type"], json!("article-journal"));
        assert_eq!(j[0]["issued"]["date-parts"][0], json!([2014, 5, 1]));
        assert_eq!(j[0]["author"], json!([{ "family": "Smith", "given": "Ann" }, { "literal": "WHO" }]));
        assert_eq!(j[0]["keyword"], json!("a, b"));

        let y = export_better_csl_yaml(&items, &["smith2014".to_owned()]);
        assert!(y.starts_with("---\nreferences:\n- id: smith2014\n"));
        assert!(y.contains("  author:\n  - family: Smith\n    given: Ann\n  - literal: WHO\n"));
        assert!(y.contains("    date-parts:\n    - - 2014\n      - 5\n      - 1\n"));
        assert!(y.trim_end().ends_with("..."));

        // Coarse export_bbt_json with auto-generated & disambiguated keys
        let export_items_json = json!([
            {
                "data": {
                    "key": "AAAAAAA1",
                    "itemType": "journalArticle",
                    "title": "Deep learning for radiology",
                    "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                    "date": "2020-05-01"
                },
                "tags": []
            },
            {
                "data": {
                    "key": "BBBBBBB2",
                    "itemType": "journalArticle",
                    "title": "Deep learning for radiology",
                    "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                    "date": "2020-06-01",
                    "citationKey": "pinned2020"
                },
                "tags": []
            },
            {
                "data": {
                    "key": "CCCCCCC3",
                    "itemType": "journalArticle",
                    "title": "Deep learning for radiology",
                    "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                    "date": "2020-07-01"
                },
                "tags": []
            }
        ])
        .to_string();
        let res: Value = serde_json::from_str(&export_bbt_json("betterbiblatex", &export_items_json, "")).unwrap();
        assert_eq!(res["ok"], json!(true));
        let text = res["text"].as_str().unwrap();
        assert!(text.contains("@article{smithDeepLearningRadiology2020,"));
        assert!(text.contains("@article{pinned2020,"));
        assert!(text.contains("@article{smithDeepLearningRadiology2020a,"));

        let res_bib: Value = serde_json::from_str(&export_bbt_json("betterbibtex", &export_items_json, "")).unwrap();
        assert!(res_bib["text"].as_str().unwrap().contains("@article{pinned2020,"));

        let res_csl: Value = serde_json::from_str(&export_bbt_json("bettercsljson", &export_items_json, "")).unwrap();
        let csl_arr: Value = serde_json::from_str(res_csl["text"].as_str().unwrap()).unwrap();
        assert_eq!(csl_arr.as_array().unwrap().len(), 3);

        let res_yml: Value = serde_json::from_str(&export_bbt_json("bettercslyaml", &export_items_json, "")).unwrap();
        assert!(res_yml["text"].as_str().unwrap().starts_with("---\nreferences:\n"));

        let res_bad: Value = serde_json::from_str(&export_bbt_json("ris", &export_items_json, "")).unwrap();
        assert_eq!(res_bad["ok"], json!(false));
    }
}
