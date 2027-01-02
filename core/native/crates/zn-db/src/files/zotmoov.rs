//! ZotMoov-style filename/subfolder pattern engine and organize commands
//! (`core/src/files/{pattern,organize}.ts` and `baseNameFor` from `maintenance/rename-files.ts`).

use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::db::attachments::{FILE_NAME_COLUMN, is_agent_file, row_file_name};
use crate::files::name_template;
use crate::files::storage::{
    FileUses, FilesConfig, MoveItem, MovePlan, MoveSample, MoveSkip, MoveTarget, RelocateOptions,
    StorageView, ext_allowed, is_inside, is_windows_reserved_filename, now_iso_utc, plan_relocate,
    resolve_stored_path, safe_filename, stored_form_for_new_link,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::files::storage::{MoveReport, own_storage_dir, planned_name, storage_view};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

pub const PATTERN_HELP: &str = r#"{{ firstCreator }}: Smith et al. {{ authors }}: all authors. {{ authors max="1" }}: the first author. {{ authors max="-1" }}: the last author. Also {{ year }}, {{ title }}, {{ journalAbbreviation }}, {{ publicationTitle }}, {{ volume }}, {{ issue }}, {{ pages }}, {{ citationKey }}, {{ collectionPath }} and every other field of a paper. Options: {{ year prefix="(" suffix=")" }}, {{ title truncate="60" }}. Conditions: {{ if authorsCount > 2 }} … {{ else }} … {{ endif }}."#;

pub const TOKENS: &str = "abIFAdDLlytTjpwsvefcYmrMRU";
const LEGACY_TOKENS: &str = "aytjTF";
const SEP: char = '\u{0001}';

fn is_token(c: char) -> bool {
    c.is_ascii() && TOKENS.as_bytes().contains(&(c as u8))
}

fn is_legacy_token(c: char) -> bool {
    c.is_ascii() && LEGACY_TOKENS.as_bytes().contains(&(c as u8))
}

/// `None` when the pattern is acceptable, else an error message explaining why not.
pub fn validate_pattern(p: &str) -> Option<String> {
    if p.trim().starts_with(['/', '\\']) {
        return Some("the pattern must be relative to the storage folder".to_owned());
    }
    if name_template::is_template(p) {
        return name_template::mistake(p);
    }
    if p.chars().count() > 200 {
        return Some("the pattern is too long".to_owned());
    }
    let mut depth: i32 = 0;
    for ch in p.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth < 0 || depth > 1 {
            return Some("unfinished placeholder".to_owned());
        }
    }
    if depth != 0 {
        return Some("unfinished placeholder".to_owned());
    }
    let bytes = p.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1].is_ascii_alphabetic() {
            let tok = bytes[i + 1] as char;
            if !is_token(tok) {
                return Some(format!("unknown placeholder %{tok}"));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    let trimmed = p.trim();
    let tb = trimmed.as_bytes();
    let starts_abs = trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (tb.len() >= 2 && tb[0].is_ascii_alphabetic() && tb[1] == b':');
    if starts_abs {
        return Some("the pattern must be relative to the storage folder".to_owned());
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatternMeta {
    pub author: String,
    pub year: String,
    pub title: String,
    pub publication: String,
    pub item_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citekey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_initials: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_last_f: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_initials: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_abbrev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<String>,
    /// Month of the item's own date, two digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<String>,
    /// Day of the item's own date, two digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_month: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_day: Option<String>,
    /// Collection names from the top collection down to the one the item is filed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_path: Option<Vec<String>>,
    /// "Smith", "Smith and Jones" or "Smith et al."
    #[serde(skip)]
    pub creators_summary: String,
    /// All fields of the item, for [`name_template`].
    #[serde(skip)]
    pub data: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatternOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undefined_str: Option<String>,
    #[serde(default)]
    pub strip_diacritics: bool,
}

pub fn strip_accents(s: &str) -> String {
    s.nfd()
        .filter(|&c| !('\u{0300}'..='\u{036f}').contains(&c))
        .collect()
}

pub fn clean_segment(s: &str, max: usize) -> String {
    let mut cleaned = String::with_capacity(s.len());
    let mut in_ws = true;
    for c in s.chars() {
        let c = if (c as u32) <= 0x1f || c == '\x7f' {
            ' '
        } else {
            c
        };
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        if c.is_whitespace() || c == '\u{feff}' {
            if !in_ws {
                cleaned.push(' ');
                in_ws = true;
            }
        } else {
            cleaned.push(c);
            in_ws = false;
        }
    }
    let mut out = cleaned
        .trim()
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned();
    if out.chars().count() > max {
        let truncated: String = out.chars().take(max).collect();
        out = truncated
            .trim()
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
            .to_owned();
    }
    if is_windows_reserved_filename(&out) {
        out = format!("_{out}");
    }
    out
}

/// Port of `sanitizeFileName` in `core/src/maintenance/rename-files.ts`.
pub fn sanitize_file_name(s: &str, keep_dots: bool) -> String {
    let mut cleaned = String::with_capacity(s.len());
    let mut in_ws = true;
    for c in s.chars() {
        let c = if (c as u32) <= 0x1f || c == '\x7f' {
            ' '
        } else {
            c
        };
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        if c.is_whitespace() || c == '\u{feff}' {
            if !in_ws {
                cleaned.push(' ');
                in_ws = true;
            }
        } else {
            cleaned.push(c);
            in_ws = false;
        }
    }
    let trimmed = cleaned.trim();
    let mut out = if keep_dots {
        trimmed.to_owned()
    } else {
        trimmed
            .trim_matches(|c: char| c == '.' || c.is_whitespace())
            .to_owned()
    };
    if is_windows_reserved_filename(&out) {
        out = format!("_{out}");
    }
    out
}

pub(super) fn truncate_word_boundary(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max).collect();
    if let Some(sp) = cut.rfind(' ') {
        let sp_chars = cut[..sp].chars().count();
        if (sp_chars as f64) > (max as f64) * 0.6 {
            return cut[..sp].trim().to_owned();
        }
    }
    cut.trim().to_owned()
}

/// Base file name (no extension) from a configured file name pattern such as
/// `{ %a - }{%y}{ - %t}`; `None` when the pattern leaves nothing usable.
pub fn pattern_file_name(
    db: &dyn SqlBackend,
    pattern: &str,
    parent_key: Option<&str>,
    undefined_str: &str,
    strip_diacritics: bool,
) -> CoreResult<Option<String>> {
    let Some(pk) = parent_key.filter(|k| !k.is_empty()) else {
        return Ok(None);
    };
    let meta = meta_for_names(db, pk, None, pattern)?;
    Ok(file_name_of(pattern, &meta, undefined_str, strip_diacritics))
}

/// [`pattern_file_name`] for a paper that was read before.
pub fn file_name_of(pattern: &str, meta: &PatternMeta, undefined_str: &str, strip_diacritics: bool) -> Option<String> {
    if name_template::is_template(pattern) {
        let name = sanitize_file_name(&name_template::expand(pattern, meta), false);
        let name = if strip_diacritics { strip_accents(&name) } else { name };
        return (!name.is_empty()).then_some(name);
    }
    let segs = expand_pattern(
        pattern,
        meta,
        &PatternOptions {
            undefined_str: Some(undefined_str.to_owned()),
            strip_diacritics,
        },
    );
    let name = sanitize_file_name(&segs.join(" "), false);
    (!name.is_empty()).then_some(name)
}

/// The file name that the settings give to a file of this paper, without extension.
pub fn name_from_paper(db: &dyn SqlBackend, s: &StorageView, paper: Option<&str>) -> CoreResult<Option<String>> {
    let name = |pattern: &str| pattern_file_name(db, pattern, paper, &s.undefined_str, s.strip_diacritics);
    Ok(name(&s.file_pattern)?.or(name(name_template::DEFAULT_FILE_NAME)?))
}

fn first_upper_char(s: &str) -> String {
    s.chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

fn raw_token(t: char, m: &PatternMeta, undef: &str) -> String {
    match t {
        'a' => m.author.clone(),
        'b' => m.citekey.clone().unwrap_or_default(),
        'I' => m.author_initials.as_deref().unwrap_or("").to_uppercase(),
        'A' | 'F' => {
            if m.author.is_empty() {
                String::new()
            } else {
                first_upper_char(&m.author)
            }
        }
        'd' => m.editor.clone().unwrap_or_default(),
        'D' => m
            .editor
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(first_upper_char)
            .unwrap_or_default(),
        'L' => m.editor_last_f.clone().unwrap_or_default(),
        'l' => m.editor_initials.clone().unwrap_or_default(),
        'y' => m.year.clone(),
        't' => m.title.clone(),
        'T' => m.item_type.clone(),
        'j' => m.publication.clone(),
        'p' => m.publisher.clone().unwrap_or_default(),
        'w' => {
            if !m.publication.is_empty() {
                m.publication.clone()
            } else {
                m.publisher.clone().unwrap_or_default()
            }
        }
        's' => m.journal_abbrev.clone().unwrap_or_default(),
        'v' => m.volume.clone().unwrap_or_default(),
        'e' => m.issue.clone().unwrap_or_default(),
        'f' => m.pages.clone().unwrap_or_default(),
        'c' => m
            .collection_path
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|n| clean_segment(n, 80))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(&SEP.to_string()),
        'Y' => m.added_year.clone().unwrap_or_default(),
        'M' => m.added_month.clone().unwrap_or_default(),
        'R' => m.added_day.clone().unwrap_or_default(),
        'm' => m.month.clone().unwrap_or_default(),
        'r' => m.day.clone().unwrap_or_default(),
        'U' => undef.to_owned(),
        _ => String::new(),
    }
}

fn legacy_fallback(t: char, m: &PatternMeta) -> String {
    match t {
        'a' => "Unknown author".to_owned(),
        'y' => "undated".to_owned(),
        't' => "Untitled".to_owned(),
        'j' => "No publication".to_owned(),
        'T' => {
            if m.item_type.is_empty() {
                "item".to_owned()
            } else {
                m.item_type.clone()
            }
        }
        'F' => "?".to_owned(),
        _ => String::new(),
    }
}

/// Replace `(%[a-zA-Z])([^|]*)\|/` -> `$1|` and `\|([^%]*)(%[a-zA-Z])/` -> `|$2`,
/// matching `group()` in `pattern.ts`.
fn normalize_group_pipes(inner: &str) -> String {
    // Pass 1: (%[a-zA-Z])([^|]*)| -> $1|
    let mut pass1 = String::with_capacity(inner.len());
    let b = inner.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'%' && b[i + 1].is_ascii_alphabetic() {
            let mut j = i + 2;
            while j < b.len() && b[j] != b'|' {
                j += 1;
            }
            if j < b.len() && b[j] == b'|' {
                pass1.push_str(&inner[i..i + 2]);
                pass1.push('|');
                i = j + 1;
                continue;
            }
        }
        let ch = inner[i..].chars().next().unwrap();
        pass1.push(ch);
        i += ch.len_utf8();
    }

    // Pass 2: |([^%]*)(%[a-zA-Z]) -> |$2
    let mut pass2 = String::with_capacity(pass1.len());
    let b2 = pass1.as_bytes();
    let mut k = 0;
    while k < b2.len() {
        if b2[k] == b'|' {
            let mut m = k + 1;
            while m < b2.len() && b2[m] != b'%' {
                m += 1;
            }
            if m + 1 < b2.len() && b2[m] == b'%' && b2[m + 1].is_ascii_alphabetic() {
                pass2.push('|');
                pass2.push_str(&pass1[m..m + 2]);
                k = m + 2;
                continue;
            }
        }
        let ch = pass1[k..].chars().next().unwrap();
        pass2.push(ch);
        k += ch.len_utf8();
    }
    pass2
}

fn eval_group(inner: &str, m: &PatternMeta, undef: &str) -> String {
    let ib = inner.as_bytes();
    if ib.len() == 2 && ib[0] == b'%' && ib[1].is_ascii_alphabetic() {
        let tok = ib[1] as char;
        if is_legacy_token(tok) {
            let v = raw_token(tok, m, undef);
            return if v.is_empty() {
                legacy_fallback(tok, m)
            } else {
                v
            };
        }
    }

    let pre = normalize_group_pipes(inner);
    let mut parts: Vec<&str> = Vec::new();
    let pb = pre.as_bytes();
    let mut last = 0;
    let mut i = 0;
    while i < pb.len() {
        if pb[i] == b'|' {
            if i > last {
                parts.push(&pre[last..i]);
            }
            parts.push(&pre[i..i + 1]);
            i += 1;
            last = i;
        } else if i + 1 < pb.len() && pb[i] == b'%' && pb[i + 1].is_ascii_alphabetic() {
            if i > last {
                parts.push(&pre[last..i]);
            }
            parts.push(&pre[i..i + 2]);
            i += 2;
            last = i;
        } else {
            let ch = pre[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    if last < pre.len() {
        parts.push(&pre[last..]);
    }

    let optional = parts.contains(&"|");
    let mut substituted = false;
    let mut out = String::new();
    for part in parts {
        if optional && substituted && part.starts_with('%') {
            continue;
        }
        if part.len() == 2 && part.as_bytes()[0] == b'%' && part.as_bytes()[1].is_ascii_alphabetic()
        {
            let v = raw_token(part.as_bytes()[1] as char, m, undef);
            if !v.is_empty() {
                substituted = true;
                out.push_str(&v);
            } else if !optional {
                return String::new();
            }
        } else if part != "|" {
            out.push_str(part);
        }
    }
    if substituted { out } else { String::new() }
}

fn split_top(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth: usize = 0;
    for ch in p.chars() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);
        }
        if depth == 0 && (ch == '/' || ch == '\\') {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

fn replace_segment(seg: &str, m: &PatternMeta, undef: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    let b = seg.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' {
            if let Some(rel_close) = b[i + 1..].iter().position(|&c| c == b'}' || c == b'{')
                && b[i + 1 + rel_close] == b'}'
            {
                let inner = &seg[i + 1..i + 1 + rel_close];
                out.push_str(&eval_group(inner, m, undef));
                i = i + 1 + rel_close + 1;
                continue;
            }
        } else if i + 1 < b.len() && b[i] == b'%' && b[i + 1].is_ascii_alphabetic() {
            let tok = b[i + 1] as char;
            if is_token(tok) {
                out.push_str(&raw_token(tok, m, undef));
            } else {
                out.push('%');
                out.push(tok);
            }
            i += 2;
            continue;
        }
        let ch = seg[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Folder names for a pattern such as `"{%a}/{%y}"`.
pub fn expand_pattern(pattern: &str, meta: &PatternMeta, opts: &PatternOptions) -> Vec<String> {
    let undef = opts.undefined_str.as_deref().unwrap_or("undefined");
    let mut out = Vec::new();
    if name_template::is_template(pattern) {
        let names = name_template::expand(pattern, meta);
        out.extend(names.split(name_template::FOLDER).map(|name| clean_segment(name, 80)).filter(|name| !name.is_empty()));
        if opts.strip_diacritics {
            out.iter_mut().for_each(|name| *name = strip_accents(name));
        }
        return out;
    }
    for seg in split_top(pattern) {
        let text = replace_segment(&seg, meta, undef);
        for piece in text.split(SEP) {
            let mut s = clean_segment(piece, 80);
            if opts.strip_diacritics {
                s = strip_accents(&s);
            }
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    out
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn month_index(s: &str) -> Option<u32> {
    let prefix: String = s.chars().take(3).collect::<String>().to_ascii_lowercase();
    MONTHS
        .iter()
        .position(|&m| m == prefix)
        .map(|i| (i + 1) as u32)
}

fn two_digits(n: u32) -> String {
    format!("{n:02}")
}

fn is_ord_suffix(b: &[u8]) -> bool {
    b.len() >= 2
        && (b[..2].eq_ignore_ascii_case(b"st")
            || b[..2].eq_ignore_ascii_case(b"nd")
            || b[..2].eq_ignore_ascii_case(b"rd")
            || b[..2].eq_ignore_ascii_case(b"th"))
}

/// Month and day (two digits, `""` when unknown) of a Zotero date string.
pub fn month_day_of(date: Option<&str>) -> (String, String) {
    let Some(date) = date else {
        return (String::new(), String::new());
    };
    let b = date.as_bytes();

    // 1. (?<!\d)(\d{4})-(\d{1,2})(?:-(\d{1,2}))?(?!\d)
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut d = 0;
            while i + d < b.len() && b[i + d].is_ascii_digit() {
                d += 1;
            }
            if d == 4 && i + 4 < b.len() && b[i + 4] == b'-' {
                let mut p = i + 5;
                let m_start = p;
                while p < b.len() && b[p].is_ascii_digit() && p - m_start < 2 {
                    p += 1;
                }
                if p > m_start {
                    let mut day_str = String::new();
                    let mut end = p;
                    let mut ok = p == b.len() || !b[p].is_ascii_digit();
                    if p < b.len() && b[p] == b'-' {
                        let d_start = p + 1;
                        let mut q = d_start;
                        while q < b.len() && b[q].is_ascii_digit() && q - d_start < 2 {
                            q += 1;
                        }
                        if q > d_start && (q == b.len() || !b[q].is_ascii_digit()) {
                            let dv: u32 = date[d_start..q].parse().unwrap_or(0);
                            day_str = two_digits(dv);
                            end = q;
                            ok = true;
                        } else if q > d_start {
                            ok = false;
                        }
                    }
                    if ok && (end == b.len() || !b[end].is_ascii_digit()) {
                        let mv: u32 = date[m_start..p].parse().unwrap_or(0);
                        return (two_digits(mv), day_str);
                    }
                }
            }
            i += d;
        } else {
            i += 1;
        }
    }

    // 2. ([A-Za-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+\d{4}
    for pos in 0..b.len() {
        if !b[pos].is_ascii_alphabetic() {
            continue;
        }
        let mut p = pos;
        while p < b.len() && b[p].is_ascii_alphabetic() && p - pos < 9 {
            p += 1;
        }
        if (3..=9).contains(&(p - pos))
            && let Some(mon) = month_index(&date[pos..p])
        {
            if p < b.len() && b[p] == b'.' {
                p += 1;
            }
            let ws1 = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws1 {
                let d_start = p;
                while p < b.len() && b[p].is_ascii_digit() && p - d_start < 2 {
                    p += 1;
                }
                if p > d_start {
                    let day: u32 = date[d_start..p].parse().unwrap_or(0);
                    if p + 2 <= b.len() && is_ord_suffix(&b[p..]) {
                        p += 2;
                    }
                    if p < b.len() && b[p] == b',' {
                        p += 1;
                    }
                    let ws2 = p;
                    while p < b.len() && b[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p > ws2 && p + 4 <= b.len() && b[p..p + 4].iter().all(u8::is_ascii_digit) {
                        return (two_digits(mon), two_digits(day));
                    }
                }
            }
        }
    }

    // 3. (\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]{3,9})\.?,?\s+\d{4}
    for pos in 0..b.len() {
        if !b[pos].is_ascii_digit() {
            continue;
        }
        let mut p = pos;
        while p < b.len() && b[p].is_ascii_digit() && p - pos < 2 {
            p += 1;
        }
        let day: u32 = date[pos..p].parse().unwrap_or(0);
        if p + 2 <= b.len() && is_ord_suffix(&b[p..]) {
            p += 2;
        }
        let ws1 = p;
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        if p > ws1 {
            let m_start = p;
            while p < b.len() && b[p].is_ascii_alphabetic() && p - m_start < 9 {
                p += 1;
            }
            if (3..=9).contains(&(p - m_start))
                && let Some(mon) = month_index(&date[m_start..p])
            {
                if p < b.len() && b[p] == b'.' {
                    p += 1;
                }
                if p < b.len() && b[p] == b',' {
                    p += 1;
                }
                let ws2 = p;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p > ws2 && p + 4 <= b.len() && b[p..p + 4].iter().all(u8::is_ascii_digit) {
                    return (two_digits(mon), two_digits(day));
                }
            }
        }
    }

    // 4. ([A-Za-z]{3,9})\.?,?\s+\d{4}
    for pos in 0..b.len() {
        if !b[pos].is_ascii_alphabetic() {
            continue;
        }
        let mut p = pos;
        while p < b.len() && b[p].is_ascii_alphabetic() && p - pos < 9 {
            p += 1;
        }
        if (3..=9).contains(&(p - pos))
            && let Some(mon) = month_index(&date[pos..p])
        {
            if p < b.len() && b[p] == b'.' {
                p += 1;
            }
            if p < b.len() && b[p] == b',' {
                p += 1;
            }
            let ws = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws && p + 4 <= b.len() && b[p..p + 4].iter().all(u8::is_ascii_digit) {
                return (two_digits(mon), String::new());
            }
        }
    }

    (String::new(), String::new())
}

fn collection_path_of(
    db: &dyn SqlBackend,
    item_key: &str,
    preferred: Option<&str>,
) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut start = rows[0].get_str("collection_key").unwrap_or("").to_owned();
    if let Some(pref) = preferred
        && rows
            .iter()
            .any(|r| r.get_str("collection_key") == Some(pref))
    {
        start = pref.to_owned();
    }
    let mut names = Vec::new();
    let mut cur = Some(start);
    for _ in 0..10 {
        let Some(ck) = cur else {
            break;
        };
        let crows = db.query_rows(
            "SELECT name, parent_key FROM collections WHERE key = ?",
            &[SqlValue::Text(ck)],
        )?;
        let Some(c) = crows.first() else {
            break;
        };
        let name = c.get_str("name").unwrap_or("").to_owned();
        names.insert(0, name);
        cur = c.get_str("parent_key").map(str::to_owned);
    }
    Ok(names)
}

/// Makes the citation key of a paper when it has none yet, or an old one. The formula for the keys is in a crate above
/// this one.
pub type MakeCitationKey = fn(&dyn SqlBackend, &str) -> CoreResult<()>;
static MAKE_CITATION_KEY: OnceLock<MakeCitationKey> = OnceLock::new();

/// Without this, a file that is named in the moment when its paper is added finds no citation key.
pub fn make_citation_keys_with(make: MakeCitationKey) {
    // Every library that is opened says the same.
    let _ = MAKE_CITATION_KEY.set(make);
}

/// [`meta_of_item`] with a citation key that is up to date, when the pattern asks for one.
pub(crate) fn meta_for_names(
    db: &dyn SqlBackend,
    item_key: &str,
    collection_key: Option<&str>,
    pattern: &str,
) -> CoreResult<PatternMeta> {
    if let Some(make) = MAKE_CITATION_KEY.get().filter(|_| pattern.contains("citationKey") || pattern.contains("%b")) {
        make(db, item_key)?;
    }
    meta_of_item(db, Some(item_key), collection_key)
}

fn extract_extra_citekey(extra: &str) -> Option<String> {
    for line in extra.lines() {
        if let Some(rest) = line.strip_prefix("Citation Key:") {
            let trimmed = rest.trim_start();
            let token = trimmed.split_whitespace().next().unwrap_or("");
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}

pub fn meta_of_item(
    db: &dyn SqlBackend,
    item_key: Option<&str>,
    collection_key: Option<&str>,
) -> CoreResult<PatternMeta> {
    let Some(key) = item_key.filter(|k| !k.is_empty()) else {
        return Ok(PatternMeta::default());
    };
    let rows = db.query_rows(
        "SELECT item_type, title, creators_summary, year, publication, data, date_added,
                (SELECT k.key FROM bbt_keys k WHERE k.item_key = items.key) AS citation_key
         FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(PatternMeta::default());
    };
    let mut meta = PatternMeta {
        author: String::new(),
        year: row
            .get_i64("year")
            .filter(|&y| y != 0)
            .map(|y| y.to_string())
            .unwrap_or_default(),
        title: row.get_str("title").unwrap_or("").to_owned(),
        publication: row.get_str("publication").unwrap_or("").to_owned(),
        item_type: row.get_str("item_type").unwrap_or("").to_owned(),
        creators_summary: row.get_str("creators_summary").unwrap_or("").to_owned(),
        ..Default::default()
    };

    let data_val: Value = row
        .get_str("data")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    if let Some(d) = data_val.as_object() {
        let creators = d
            .get("creators")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let author = creators
            .iter()
            .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
            .or_else(|| creators.first());
        if let Some(a) = author {
            let first = a.get("firstName").and_then(Value::as_str).unwrap_or("");
            let last = a.get("lastName").and_then(Value::as_str);
            let name = a.get("name").and_then(Value::as_str);
            meta.author = last
                .filter(|s| !s.is_empty())
                .or(name.filter(|s| !s.is_empty()))
                .or(if first.is_empty() { None } else { Some(first) })
                .unwrap_or("")
                .trim()
                .to_owned();
            let f_init = first
                .chars()
                .next()
                .map(|c| c.to_string())
                .unwrap_or_default();
            let l_init = last
                .or(name)
                .unwrap_or("")
                .chars()
                .next()
                .map(|c| c.to_string())
                .unwrap_or_default();
            meta.author_initials = Some(format!("{f_init}{l_init}"));
        } else {
            meta.author_initials = Some(String::new());
        }

        if let Some(e) = creators
            .iter()
            .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("editor"))
        {
            let first = e.get("firstName").and_then(Value::as_str).unwrap_or("");
            let last = e.get("lastName").and_then(Value::as_str);
            let name = e.get("name").and_then(Value::as_str);
            let ed = last
                .filter(|s| !s.is_empty())
                .or(name.filter(|s| !s.is_empty()))
                .unwrap_or("")
                .trim()
                .to_owned();
            let f_up = first_upper_char(first);
            let l_up = first_upper_char(last.unwrap_or(""));
            meta.editor_last_f = Some(format!("{ed}{f_up}"));
            meta.editor_initials = Some(format!("{f_up}{l_up}"));
            meta.editor = Some(ed);
        }

        let str_field = |k: &str| -> String {
            d.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned()
        };
        meta.publisher = Some(str_field("publisher"));
        meta.journal_abbrev = Some(str_field("journalAbbreviation"));
        meta.volume = Some(str_field("volume"));
        meta.issue = Some(str_field("issue"));
        meta.pages = Some(str_field("pages"));
        // The stored key is the one that Zinc shows: pinned, or made from the formula in the settings.
        let stored = row.get_str("citation_key").map(str::to_owned).filter(|key| !key.is_empty());
        meta.citekey = stored
            .or_else(|| Some(str_field("citationKey")).filter(|key| !key.is_empty()))
            .or_else(|| extract_extra_citekey(&str_field("extra")))
            .or_else(|| Some(String::new()));
        let (mo, day) = month_day_of(d.get("date").and_then(Value::as_str));
        meta.month = Some(mo);
        meta.day = Some(day);
    }

    if let Some(added) = row.get_str("date_added")
        && added.len() >= 10
        && added.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && added.as_bytes()[4] == b'-'
        && added.as_bytes()[5..7].iter().all(u8::is_ascii_digit)
        && added.as_bytes()[7] == b'-'
        && added.as_bytes()[8..10].iter().all(u8::is_ascii_digit)
    {
        meta.added_year = Some(added[..4].to_owned());
        meta.added_month = Some(added[5..7].to_owned());
        meta.added_day = Some(added[8..10].to_owned());
    }

    meta.data = data_val;
    meta.collection_path = Some(collection_path_of(db, key, collection_key)?);
    Ok(meta)
}

// ---------------------------------------------------------------- organize commands

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrganizeAction {
    Move,
    Copy,
    ToStored,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeRequest {
    pub action: OrganizeAction,
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_key: Option<String>,
}

/// The attachment keys behind a selection: an attachment is itself, any other item stands for
/// its (not trashed) attachments. Agent files are left out there: they must keep their name.
pub fn attachment_keys_of(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<String>> {
    let mut seen_in = HashSet::new();
    let mut out = Vec::new();
    let mut out_set = HashSet::new();
    for k in keys {
        if !seen_in.insert(k.clone()) {
            continue;
        }
        let rows = db.query_rows(
            "SELECT item_type FROM items WHERE key = ?",
            &[SqlValue::Text(k.clone())],
        )?;
        let Some(row) = rows.first() else {
            continue;
        };
        if row.get_str("item_type") == Some("attachment") {
            if out_set.insert(k.clone()) {
                out.push(k.clone());
            }
        } else {
            let children = db.query_rows(
                &format!(
                    "SELECT i.key, {FILE_NAME_COLUMN} FROM items i LEFT JOIN attachments a ON a.item_key = i.key
                     WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0 ORDER BY i.date_added, i.key"
                ),
                &[SqlValue::Text(k.clone())],
            )?;
            for c in children.iter().filter(|c| !is_agent_file(row_file_name(c))) {
                if let Some(ck) = c.get_str("key")
                    && out_set.insert(ck.to_owned())
                {
                    out.push(ck.to_owned());
                }
            }
        }
    }
    Ok(out)
}

/// The agent files that [`attachment_keys_of`] leaves out for these keys.
pub fn agent_files_left_out(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<Vec<String>> {
    let mut out = Vec::new();
    for key in keys {
        let children = db.query_rows(
            &format!(
                "SELECT i.key, {FILE_NAME_COLUMN} FROM items i LEFT JOIN attachments a ON a.item_key = i.key
                 WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0 ORDER BY i.date_added, i.key"
            ),
            &[SqlValue::Text(key.clone())],
        )?;
        for child in children.iter().filter(|child| is_agent_file(row_file_name(child))) {
            out.extend(child.get_str("key").map(str::to_owned).filter(|child| !keys.contains(child)));
        }
    }
    Ok(out)
}

/// Portable organize planner over `FsBackend`.
pub fn plan_organize_with(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    req: &OrganizeRequest,
    exists: &dyn Fn(&str) -> bool,
    is_dir: &dyn Fn(&str) -> bool,
    is_online_only: &dyn Fn(&str) -> bool,
    file_size: &dyn Fn(&str) -> u64,
) -> CoreResult<MovePlan> {
    let mut keys = attachment_keys_of(db, &req.keys)?;
    if req.action == OrganizeAction::ToStored {
        // The way back for agent files that were moved out.
        for key in agent_files_left_out(db, &req.keys)? {
            let linked = "SELECT 1 FROM attachments WHERE item_key = ? AND link_mode = 'linked_file'";
            if !db.query_rows(linked, &[SqlValue::Text(key.clone())])?.is_empty() {
                keys.push(key);
            }
        }
    }
    if keys.is_empty() {
        return Err(CoreError::http(
            400,
            "none of the selected items has an attachment",
        ));
    }
    if let Some(d) = &req.dir {
        if d.trim().is_empty() {
            return Err(CoreError::http(400, "dir must be a folder path"));
        }
        if exists(d) && !is_dir(d) {
            return Err(CoreError::http(400, "that path is a file, not a folder"));
        }
    }
    let opts = RelocateOptions {
        keys: Some(keys),
        dir: req.dir.clone(),
        collection_key: req.collection_key.clone(),
        to_own: req.action == OrganizeAction::ToStored,
        behavior: match req.action {
            OrganizeAction::Copy => Some("copy".to_owned()),
            OrganizeAction::Move => Some("move".to_owned()),
            OrganizeAction::ToStored => None,
        },
        ..Default::default()
    };
    plan_relocate(
        db,
        cfg,
        own_dir,
        zotero_base,
        &opts,
        exists,
        is_online_only,
        file_size,
    )
    .map_err(|e| match e {
        CoreError::Http { .. } => e,
        other => CoreError::http(400, other.to_string()),
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn plan_organize(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    req: &OrganizeRequest,
) -> CoreResult<MovePlan> {
    let cfg = crate::files::storage::read_config(db_file);
    let own = own_storage_dir(db_file);
    let z_base = crate::files::storage::zotero_base_pref(profiles_dir);
    plan_organize_with(
        db,
        &cfg,
        own.as_deref(),
        z_base.as_deref(),
        req,
        &|p| std::path::Path::new(p).exists(),
        &|p| std::path::Path::new(p).is_dir(),
        &crate::files::storage::is_online_only,
        &|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run_organize(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    req: &OrganizeRequest,
) -> CoreResult<MoveReport> {
    let plan = plan_organize(db, db_file, profiles_dir, req)?;
    crate::files::storage::run_move(db, db_file, profiles_dir, &plan, Default::default())
}

// ---------------------------------------------------------------- rename files

/// The name a file gets when the user or a plugin asks for `typed`: cleaned of characters a file name cannot
/// have, and with the extension `ext` (`.pdf`) of the file, which a rename never changes. macOS and Linux allow 255
/// bytes; the name leaves room for ` (2)` and for the `.zn-part` of a copy.
pub fn requested_file_name(typed: &str, ext: &str) -> CoreResult<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(CoreError::http(400, "enter a file name"));
    }
    let bare = if !ext.is_empty()
        && typed
            .get(typed.len().saturating_sub(ext.len())..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(ext))
    {
        &typed[..typed.len() - ext.len()]
    } else {
        typed
    };
    let mut cleaned = clean_segment(bare, 150);
    cleaned.truncate(cleaned.floor_char_boundary(235_usize.saturating_sub(ext.len())));
    cleaned.truncate(cleaned.trim_end_matches(|c: char| c == '.' || c.is_whitespace()).len());
    if cleaned.is_empty() {
        return Err(CoreError::http(400, "that is not a usable file name"));
    }
    Ok(format!("{cleaned}{ext}"))
}

/// The title of an attachment after its file was renamed, when it changes too. As in Zotero, a title that was only the
/// name of the file, with or without its ending, follows. Any other title stays.
pub fn title_after_rename(title: &str, old_name: &str, new_name: &str) -> Option<String> {
    let stem = old_name.strip_suffix(crate::files::storage::path_extname(old_name));
    (!title.is_empty() && (title == old_name || Some(title) == stem)).then(|| new_name.to_owned())
}

/// A file that was renamed: the attachment, the file name before and after, and the same for the title when it changed
/// too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedFile {
    pub key: String,
    pub name: (String, String),
    pub title: Option<(String, String)>,
}

enum NewName<'a> {
    /// From the configured pattern.
    Pattern,
    /// Typed by the user.
    Typed(&'a str),
    /// The name and the title that each file had before the rename (`back`), or after it.
    Renamed { files: &'a [RenamedFile], back: bool },
}

/// `new_name`: a name typed by the user (`None` = from the configured pattern).
#[allow(clippy::too_many_arguments)]
pub fn plan_rename_with(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    keys: &[String],
    new_name: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
    file_size: &dyn Fn(&str) -> u64,
) -> CoreResult<MovePlan> {
    let new_name = new_name.map_or(NewName::Pattern, NewName::Typed);
    plan_names(db, cfg, own_dir, zotero_base, keys, &new_name, exists, file_size)
}

#[allow(clippy::too_many_arguments)]
fn plan_names(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    keys: &[String],
    new_name: &NewName<'_>,
    exists: &dyn Fn(&str) -> bool,
    file_size: &dyn Fn(&str) -> u64,
) -> CoreResult<MovePlan> {
    let s = crate::files::storage::storage_view_with(cfg, None, None);
    let mut wanted: HashSet<String> = HashSet::new();
    for k in attachment_keys_of(db, keys)? {
        wanted.insert(k);
    }
    if wanted.is_empty() {
        return Err(CoreError::http(
            400,
            "none of the selected items has an attachment",
        ));
    }

    let rows = db.query_rows(
        "SELECT a.item_key AS key, a.link_mode, a.path, a.content_type, i.title, i.parent_key, i.library_id, i.deleted
         FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE a.link_mode IN ('imported_file', 'imported_url', 'linked_file') AND a.path IS NOT NULL
         ORDER BY i.date_added, i.key",
        &[],
    )?;

    // Also the attachments in the Trash: they can be restored, and then need their file.
    let mut uses = FileUses::default();
    for r in &rows {
        if let Some(path) = resolve_stored_path(cfg, zotero_base, r.get_str("path")) {
            uses.add(&path);
        }
    }

    let mut plan = MovePlan {
        target: MoveTarget {
            dir: String::new(),
            subfolder: String::new(),
            linked: s.linked,
        },
        items: Vec::new(),
        count: 0,
        total_bytes: 0,
        skipped: Vec::new(),
        online_only: 0,
        sample: Vec::new(),
    };
    let mut taken: HashSet<String> = HashSet::new();

    for r in &rows {
        let key = r.get_str("key").unwrap_or("");
        if !wanted.contains(key) || r.get_i64("deleted") == Some(1) {
            continue;
        }
        let link_mode = r.get_str("link_mode").unwrap_or("");
        let raw_path = r.get_str("path").unwrap_or("");
        let parent_key = r.get_str("parent_key");
        let library_id = r.get_i64("library_id").unwrap_or(1);
        let mut push_skip = |reason: &str, path: &str| {
            plan.skipped.push(MoveSkip {
                key: key.to_owned(),
                path: path.to_owned(),
                reason: reason.to_owned(),
                online_only: None,
                locked: None,
            });
        };
        let Some(from) = resolve_stored_path(cfg, zotero_base, Some(raw_path)) else {
            push_skip(
                "the base directory for this relative path is not set",
                raw_path,
            );
            continue;
        };
        if !exists(&from) {
            push_skip("file is missing", &from);
            continue;
        }
        if let Err(e) = crate::files::storage::assert_files_writable(db, library_id) {
            push_skip(&e.to_string(), &from);
            continue;
        }
        if library_id != 1 {
            push_skip(
                "group library file: Zinc leaves it where sync keeps it",
                &from,
            );
            continue;
        }
        // A stored file outside Zinc's own storage is Zotero's, which would lose track of it.
        if link_mode != "linked_file" && !own_dir.is_some_and(|o| is_inside(&from, o)) {
            push_skip(
                "stored in Zotero's own folder; Zinc leaves it where Zotero keeps it",
                &from,
            );
            continue;
        }
        if uses.is_shared(&from) {
            push_skip("the same file is used by another attachment", &from);
            continue;
        }
        if crate::files::storage::is_online_only(&from) {
            plan.online_only += 1;
            push_skip("online-only OneDrive file (not downloaded)", &from);
            continue;
        }

        let dir = crate::files::storage::path_dirname(&from);
        let current = crate::files::storage::path_basename(&from).to_owned();
        let ext = crate::files::storage::path_extname(&from);
        let mut title = None;
        let name = match new_name {
            NewName::Typed(typed) => requested_file_name(typed, ext)?,
            // The file had this name on this disk, so it stays as it was.
            NewName::Renamed { files, back } => {
                let Some(file) = files.iter().find(|file| file.key == key) else { continue };
                let turn = |(before, after): &(String, String)| {
                    if *back { (after.clone(), before.clone()) } else { (before.clone(), after.clone()) }
                };
                title = file.title.as_ref().map(turn).filter(|(now, _)| r.get_str("title") == Some(now)).map(|(_, then)| then);
                turn(&file.name).1
            }
            NewName::Pattern => {
                let base = name_from_paper(db, &s, parent_key)?;
                let Some(base) = base else {
                    push_skip(
                        "the item has no title, author, or year to name the file from",
                        &from,
                    );
                    continue;
                };
                format!("{base}{ext}")
            }
        };
        let name = crate::files::storage::fit_name(&dir, &name);
        if name == current {
            push_skip("the file already has this name", &from);
            continue;
        }
        let unique = crate::files::storage::unique_name_for_plan(
            &dir, &name, &taken, &from, exists, file_size,
        );
        let to = zn_base::util::platform_dirs::join_path(&dir, &[&unique]);
        taken.insert(crate::files::storage::path_cmp_key(&to));
        let size = file_size(&from);
        if plan.target.dir.is_empty() {
            plan.target.dir = dir.clone();
        }
        plan.items.push(MoveItem {
            key: key.to_owned(),
            kind: if link_mode == "linked_file" {
                "linked".to_owned()
            } else {
                "imported".to_owned()
            },
            from_mode: link_mode.to_owned(),
            from,
            to,
            size,
            becomes_linked: false,
            copy_only: false,
            to_own: false,
            title: match new_name {
                NewName::Renamed { .. } => title,
                _ => title_after_rename(r.get_str("title").unwrap_or(""), &current, &unique),
            },
            tag: None,
        });
        plan.total_bytes += size;
    }

    plan.count = plan.items.len();
    plan.sample = plan
        .items
        .iter()
        .take(10)
        .map(|i| MoveSample {
            key: i.key.clone(),
            from: i.from.clone(),
            to: i.to.clone(),
        })
        .collect();
    Ok(plan)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn plan_rename(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    keys: &[String],
    new_name: Option<&str>,
) -> CoreResult<MovePlan> {
    plan_names_here(db, db_file, profiles_dir, keys, &new_name.map_or(NewName::Pattern, NewName::Typed))
}

#[cfg(not(target_arch = "wasm32"))]
fn plan_names_here(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    keys: &[String],
    new_name: &NewName<'_>,
) -> CoreResult<MovePlan> {
    let cfg = crate::files::storage::read_config(db_file);
    let own = own_storage_dir(db_file);
    let z_base = crate::files::storage::zotero_base_pref(profiles_dir);
    plan_names(
        db,
        &cfg,
        own.as_deref(),
        z_base.as_deref(),
        keys,
        new_name,
        &|p| std::path::Path::new(p).exists(),
        &|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run_rename(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    keys: &[String],
    new_name: Option<&str>,
) -> CoreResult<(MovePlan, MoveReport)> {
    run_names(db, db_file, profiles_dir, plan_rename(db, db_file, profiles_dir, keys, new_name)?)
}

/// Gives renamed files the names and titles back that they had before (`back`), or the new ones again.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_rename_back(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    files: &[RenamedFile],
    back: bool,
) -> CoreResult<(MovePlan, MoveReport)> {
    let keys: Vec<String> = files.iter().map(|file| file.key.clone()).collect();
    run_names(db, db_file, None, plan_names_here(db, db_file, None, &keys, &NewName::Renamed { files, back })?)
}

#[cfg(not(target_arch = "wasm32"))]
fn run_names(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    plan: MovePlan,
) -> CoreResult<(MovePlan, MoveReport)> {
    if plan.items.is_empty() {
        // Nothing to rename: keep the reasons, so the caller can say why.
        return Ok((
            plan.clone(),
            MoveReport {
                skipped: plan.skipped.clone(),
                online_only: plan.online_only,
                ..Default::default()
            },
        ));
    }
    let report =
        crate::files::storage::run_move(db, db_file, profiles_dir, &plan, Default::default())?;
    Ok((plan, report))
}

// ---------------------------------------------------------------- attach newest file

const PARTIAL_EXTS: &[&str] = &[
    "crdownload",
    "part",
    "partial",
    "tmp",
    "download",
    "opdownload",
    "filepart",
];
const JUNK_NAMES: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewestFile {
    pub path: String,
    pub size: u64,
    pub modified: String,
}

fn is_partial_download(name: &str) -> bool {
    if let Some((_, ext)) = name.rsplit_once('.') {
        PARTIAL_EXTS.contains(&ext.to_ascii_lowercase().as_str())
    } else {
        false
    }
}

pub fn is_candidate_newest_file(name: &str, allowed_ext: &[String]) -> bool {
    if name.starts_with('.') || name.starts_with("~$") {
        return false;
    }
    if JUNK_NAMES.contains(&name.to_ascii_lowercase().as_str()) {
        return false;
    }
    if is_partial_download(name) {
        return false;
    }
    ext_allowed(name, allowed_ext)
}

#[derive(Debug, Clone)]
pub struct DirFileCandidate {
    pub path: String,
    pub name: String,
    pub is_file: bool,
    pub size: u64,
    pub mtime_ms: i64,
    pub online_only: bool,
}

/// Pure selection of the newest regular file from directory candidates.
pub fn select_newest_file(
    candidates: &[DirFileCandidate],
    allowed_ext: &[String],
) -> Option<NewestFile> {
    let mut best: Option<&DirFileCandidate> = None;
    for c in candidates {
        if !c.is_file || !is_candidate_newest_file(&c.name, allowed_ext) {
            continue;
        }
        if c.size == 0 || c.online_only {
            continue;
        }
        if best.is_none_or(|b| c.mtime_ms > b.mtime_ms) {
            best = Some(c);
        }
    }
    best.map(|b| NewestFile {
        path: b.path.clone(),
        size: b.size,
        modified: crate::files::storage::ms_to_iso_utc(b.mtime_ms),
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn find_newest_file(dir: &str, allowed_ext: &[String]) -> Option<NewestFile> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut cands = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_candidate_newest_file(&name, allowed_ext) {
            continue;
        }
        let path = entry.path().to_string_lossy().into_owned();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let size = meta.len();
        if size == 0 || crate::files::storage::is_online_only(&path) {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        cands.push(DirFileCandidate {
            path,
            name,
            is_file: true,
            size,
            mtime_ms,
            online_only: false,
        });
    }
    select_newest_file(&cands, allowed_ext)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachNewestRequest {
    pub parent_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachNewestPreview {
    pub source: String,
    pub size: u64,
    pub modified: String,
    pub proposed_name: String,
    pub dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachNewestResult {
    pub source: String,
    pub size: u64,
    pub modified: String,
    pub proposed_name: String,
    pub dir: String,
    pub attachment_key: String,
    pub link_mode: String,
    pub stored_path: String,
    pub title: String,
    pub source_removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn check_regular_top_parent(db: &dyn SqlBackend, parent_key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT item_type, parent_key FROM items WHERE key = ? AND deleted = 0",
        &[SqlValue::Text(parent_key.to_owned())],
    )?;
    let Some(parent) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let item_type = parent.get_str("item_type").unwrap_or("");
    let has_parent = parent.get_str("parent_key").is_some_and(|s| !s.is_empty());
    if has_parent || item_type == "attachment" || item_type == "note" {
        return Err(CoreError::http(400, "choose a regular top-level item"));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn preview_attach_newest(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    parent_key: &str,
) -> CoreResult<AttachNewestPreview> {
    let cfg = crate::files::storage::read_config(db_file);
    let s = storage_view(&cfg, db_file, profiles_dir);
    let Some(attach_dir) = s.attach_dir.as_deref() else {
        return Err(CoreError::http(
            400,
            "choose the folder to attach files from first (Settings > Files and folders)",
        ));
    };
    let dir = crate::files::storage::resolve_path_native(attach_dir);
    if !std::path::Path::new(&dir).is_dir() {
        return Err(CoreError::http(404, format!("{dir} is not a folder")));
    }
    check_regular_top_parent(db, parent_key)?;
    let Some(file) = find_newest_file(&dir, &s.allowed_ext) else {
        let suffix = if s.allowed_ext.is_empty() {
            String::new()
        } else {
            format!(" (allowed types: {})", s.allowed_ext.join(", "))
        };
        return Err(CoreError::http(
            404,
            format!("no file to attach in {dir}{suffix}"),
        ));
    };
    let base = crate::files::storage::path_basename(&file.path).to_owned();
    let p = planned_name(db, &s, &base, Some(parent_key))?;
    Ok(AttachNewestPreview {
        source: file.path,
        size: file.size,
        modified: file.modified,
        proposed_name: p.name,
        dir,
    })
}

/// Portable implementation of `attachNewest` over `FsBackend` + callbacks.
#[allow(clippy::too_many_arguments)]
pub fn attach_newest_with(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    own_dir: Option<&str>,
    zotero_base: Option<&str>,
    req: &AttachNewestRequest,
    s: &StorageView,
    preview: AttachNewestPreview,
    is_locked: &dyn Fn(&str) -> bool,
    fs: &dyn FsBackend,
    copy_verified: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<AttachNewestResult> {
    let source = preview.source.clone();
    if is_locked(&source) {
        return Err(CoreError::http(
            409,
            "the newest file is open in another program (is it still downloading?)",
        ));
    }
    let ext = crate::files::storage::path_extname(&source);
    let mut name = preview.proposed_name.clone();
    let mut renamed = name != crate::files::storage::path_basename(&source);
    if let Some(req_name) = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let stem_in = if !ext.is_empty()
            && req_name.len() >= ext.len()
            && req_name[req_name.len() - ext.len()..].eq_ignore_ascii_case(ext)
        {
            &req_name[..req_name.len() - ext.len()]
        } else {
            req_name
        };
        let base = clean_segment(stem_in, 150);
        if base.is_empty() {
            return Err(CoreError::http(400, "that is not a usable file name"));
        }
        name = format!("{base}{ext}");
        renamed = name != crate::files::storage::path_basename(&source);
    }

    let lib_rows = db.query_rows(
        "SELECT library_id FROM items WHERE key = ?",
        &[SqlValue::Text(req.parent_key.clone())],
    )?;
    let lib = lib_rows
        .first()
        .and_then(|r| r.get_i64("library_id"))
        .unwrap_or(1);
    crate::files::storage::assert_files_writable(db, lib)?;

    let mut key = crate::files::storage::generate_key();
    while !db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?
        .is_empty()
    {
        key = crate::files::storage::generate_key();
    }

    let target = crate::files::storage::storage_target_for_with(
        db,
        s,
        own_dir,
        &crate::files::storage::TargetRequest {
            key: key.clone(),
            name: safe_filename(&name),
            parent_key: Some(req.parent_key.clone()),
            collection_key: None,
            force: true,
            keep_name: true,
        },
        &|p| fs.exists(p),
    )?;

    fs.create_dir_all(&target.dir)?;
    copy_verified(&source, &target.path)?;

    if let Some(copy_to) = &target.copy_to {
        let _ = fs.create_dir_all(&copy_to.dir);
        let _ = copy_verified(&target.path, &copy_to.path);
    }

    let final_mode = target.mode.clone();
    let stored = target.path.clone();
    let file_name = crate::files::storage::path_basename(&stored).to_owned();
    let content_type = crate::files::storage::guess_content_type(&file_name);
    let db_path = if final_mode == "linked_file" {
        stored_form_for_new_link(cfg, zotero_base, &stored)
    } else {
        stored.clone()
    };
    let title = if renamed && s.rename_title && final_mode == "linked_file" {
        file_name.clone()
    } else {
        target.title.clone().unwrap_or_else(|| file_name.clone())
    };
    let now = now_iso_utc();

    let mut data = serde_json::Map::new();
    data.insert("key".to_owned(), Value::String(key.clone()));
    data.insert(
        "itemType".to_owned(),
        Value::String("attachment".to_owned()),
    );
    data.insert("linkMode".to_owned(), Value::String(final_mode.clone()));
    data.insert("title".to_owned(), Value::String(title.clone()));
    data.insert(
        "contentType".to_owned(),
        Value::String(content_type.clone()),
    );
    data.insert("filename".to_owned(), Value::String(file_name.clone()));
    data.insert("tags".to_owned(), Value::Array(Vec::new()));
    data.insert("relations".to_owned(), Value::Object(Default::default()));
    data.insert("collections".to_owned(), Value::Array(Vec::new()));
    data.insert("dateAdded".to_owned(), Value::String(now.clone()));
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    data.insert(
        "parentItem".to_owned(),
        Value::String(req.parent_key.clone()),
    );
    if final_mode == "linked_file" {
        data.insert("path".to_owned(), Value::String(stored.clone()));
    }
    let data_json = Value::Object(data).to_string();

    db.begin_transaction()?;
    let res = (|| -> CoreResult<()> {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(req.parent_key.clone()),
                SqlValue::Text(title.clone()),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now),
                SqlValue::Integer(lib),
            ],
        )?;
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, NULL)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(final_mode.clone()),
                SqlValue::Text(content_type),
                SqlValue::Text(db_path.clone()),
            ],
        )?;
        if let Some(tag) = &target.tag {
            crate::files::storage::add_tags(db, &key, std::slice::from_ref(tag))?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        let _ = db.rollback();
        let _ = fs.remove_file(&stored);
        return Err(e);
    }
    db.commit()?;

    let mut result = AttachNewestResult {
        source: source.clone(),
        size: preview.size,
        modified: preview.modified,
        proposed_name: name,
        dir: preview.dir.clone(),
        attachment_key: key,
        link_mode: final_mode,
        stored_path: stored,
        title,
        source_removed: false,
        note: None,
    };

    let resolved = resolve_stored_path(cfg, zotero_base, Some(&db_path));
    if let Some(s_dir) = &s.dir
        && is_inside(&source, s_dir)
    {
        result.note = Some("the file already was in the storage folder".to_owned());
        return Ok(result);
    }
    match resolved {
        Some(ref copy_path) if fs.exists(copy_path) => {
            if let Err(e) = fs.remove_file(&source) {
                result.note = Some(format!("the original stays in {}: {e}", preview.dir));
            } else {
                result.source_removed = true;
            }
        }
        _ => {
            result.note = Some(format!(
                "the original stays in {}: the stored copy could not be found",
                preview.dir
            ));
        }
    }
    Ok(result)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn attach_newest(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    req: &AttachNewestRequest,
) -> CoreResult<AttachNewestResult> {
    let cfg = crate::files::storage::read_config(db_file);
    let s = storage_view(&cfg, db_file, profiles_dir);
    let preview = preview_attach_newest(db, db_file, profiles_dir, &req.parent_key)?;
    let own = own_storage_dir(db_file);
    let z_base = crate::files::storage::zotero_base_pref(profiles_dir);
    let fs = crate::files::storage::NativeFs;
    attach_newest_with(
        db,
        &cfg,
        own.as_deref(),
        z_base.as_deref(),
        req,
        &s,
        preview,
        &crate::files::storage::is_file_locked,
        &fs,
        &crate::files::storage::copy_verified_sync,
    )
}

/// Deduplicate and keep insertion order helper for extension sets if needed.
#[allow(dead_code)]
fn _unused_btreeset_marker() -> BTreeSet<String> {
    BTreeSet::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;

    #[test]
    fn agent_files_go_into_a_folder_for_each_paper() {
        use crate::files::storage::{StoragePatch, set_storage};
        use std::path::PathBuf;

        let dir = std::env::temp_dir().join(format!("zn-agent-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        let own = PathBuf::from(own_storage_dir(Some(&db_file)).unwrap());
        let insert = "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified)
                      VALUES(?1, ?2, ?3, ?4, '', ?5, ?6, ?1, '')";
        // Two papers with the same authors, year and title, and one about which nothing is known.
        for (paper, title, year) in [("PAPERAA2", "Quiet rooms", 2020), ("PAPERAA3", "Quiet rooms", 2020), ("PAPERAA4", "", 0)] {
            let text = |text: &str| SqlValue::Text(text.to_owned());
            let creators = r#"{"creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Quarles"}]}"#;
            let (year, data) = if year == 0 { (SqlValue::Null, "{}") } else { (SqlValue::Integer(year), creators) };
            let values = [text(paper), text("journalArticle"), SqlValue::Null, text(title), year, text(data)];
            db.execute(insert, &values).unwrap();
            for (prefix, name) in [("NOTES", "AGENTS.md"), ("OTHER", "AGENTS-methods.md")] {
                let key = format!("{prefix}{}", &paper[5..]);
                let file = own.join(&key).join(name);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, format!("{name} of {paper}{}", "!".repeat(paper[7..].parse().unwrap()))).unwrap();
                let values = [text(&key), text("attachment"), text(paper), text("AI notes"), SqlValue::Null, text("{}")];
                db.execute(insert, &values).unwrap();
                db.execute(
                    "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', 'text/markdown', ?)",
                    &[text(&key), text(&file.to_string_lossy())],
                )
                .unwrap();
            }
        }
        let run = |action: OrganizeAction, to: &str, keys: &[&str]| {
            let keys = keys.iter().map(|key| key.to_string()).collect();
            let to = (action != OrganizeAction::ToStored).then(|| dir.join(to).to_string_lossy().into_owned());
            run_organize(&db, Some(&db_file), None, &OrganizeRequest { action, keys, dir: to, collection_key: None }).unwrap()
        };
        let all = ["NOTESAA2", "OTHERAA2", "NOTESAA3", "OTHERAA3", "NOTESAA4", "OTHERAA4"];
        let check = |to: &str, folders: [&str; 3]| {
            for (folder, paper) in [(folders[0], 2), (folders[1], 3), (folders[2], 4)] {
                for name in ["AGENTS.md", "AGENTS-methods.md"] {
                    let text = std::fs::read_to_string(dir.join(to).join(folder).join(name)).unwrap();
                    assert_eq!(text, format!("{name} of PAPERAA{paper}{}", "!".repeat(paper)), "{to}/{folder}");
                }
            }
            assert_eq!(std::fs::read_dir(dir.join(to)).unwrap().count(), 3, "{to}");
        };

        let folders = [
            "AGENTS Quarles 2020 Quiet rooms",
            "AGENTS Quarles 2020 Quiet rooms (2)",
            "AGENTS",
        ];

        // They keep their name also when Zinc renames files after the paper.
        for rename in [false, true] {
            set_storage(Some(&db_file), &StoragePatch { rename: Some(rename), ..Default::default() }).unwrap();
            let to = format!("copy-{rename}");
            assert_eq!(run(OrganizeAction::Copy, &to, &all).copied, 6);
            check(&to, folders);
        }
        // Another pattern, without a word that is the same for every paper: the last one has nothing to fill in.
        let set = |pattern: &str| set_storage(Some(&db_file), &StoragePatch { agent_folder: Some(pattern.to_owned()), ..Default::default() });
        set("{%y - }{%t}").unwrap();
        assert_eq!(run(OrganizeAction::Copy, "own", &all).copied, 6);
        check("own", ["2020 - Quiet rooms", "2020 - Quiet rooms (2)", "Untitled"]);
        set("{%b}").unwrap();
        assert_eq!(run(OrganizeAction::Copy, "keys", &all).copied, 6);
        check("keys", ["PAPERAA2", "PAPERAA3", "PAPERAA4"]);
        // An empty pattern is the usual one again.
        set("").unwrap();
        assert_eq!(run(OrganizeAction::Move, "moved", &all).moved, 6);
        check("moved", folders);
        assert_eq!(run(OrganizeAction::Move, "moved", &all).moved, 0, "they are there already");
        check("moved", folders);
        let papers = ["PAPERAA2".to_owned()];
        assert_eq!(agent_files_left_out(&db, &papers).unwrap(), ["NOTESAA2", "OTHERAA2"], "still agent files");

        // Another paper with the same text, moved later. A new file of a paper goes to the others.
        set("{%t}").unwrap();
        let moved = |key: &str| {
            let rows = db.query_rows("SELECT path FROM attachments WHERE item_key = ?", &[SqlValue::Text(key.to_owned())]);
            let path = PathBuf::from(rows.unwrap()[0].get_str("path").unwrap());
            assert!(path.exists());
            path.strip_prefix(dir.join("later")).unwrap().to_string_lossy().replace('\\', "/")
        };
        assert_eq!(run(OrganizeAction::ToStored, "", &["PAPERAA2", "PAPERAA3"]).moved, 4);
        for (key, name) in [("NOTESAA2", "AGENTS.md"), ("NOTESAA3", "AGENTS.md"), ("OTHERAA3", "AGENTS-methods.md")] {
            std::fs::write(own.join(key).join(name), "the same").unwrap();
        }
        for (keys, folders) in [
            (["OTHERAA2"].as_slice(), ["Quiet rooms/AGENTS-methods.md"].as_slice()),
            (&["NOTESAA3"], &["Quiet rooms (2)/AGENTS.md"]),
            (&["NOTESAA2", "OTHERAA3"], &["Quiet rooms/AGENTS.md", "Quiet rooms (2)/AGENTS-methods.md"]),
        ] {
            assert_eq!(run(OrganizeAction::Move, "later", keys).moved, keys.len());
            assert_eq!(keys.iter().map(|key| moved(key)).collect::<Vec<_>>(), folders);
        }
        // Also when the two papers have files with different names.
        assert_eq!(run(OrganizeAction::Copy, "names", &["NOTESAA2", "OTHERAA3"]).copied, 2);
        assert_eq!(std::fs::read_dir(dir.join("names")).unwrap().count(), 2);
        // The same again makes no second copy; with a changed file, all files go into a new folder.
        for folders in [2, 2, 3] {
            run(OrganizeAction::Copy, "again", &["NOTESAA2", "OTHERAA2", "NOTESAA3", "OTHERAA3"]);
            assert_eq!(std::fs::read_dir(dir.join("again")).unwrap().count(), folders);
            if std::fs::metadata(dir.join("once")).is_ok() {
                std::fs::write(dir.join("later/Quiet rooms/AGENTS.md"), "changed").unwrap();
            }
            std::fs::write(dir.join("once"), "").unwrap();
        }

        // "Convert to stored" on the paper takes them back, and leaves no empty folder.
        assert_eq!(run(OrganizeAction::ToStored, "", &["PAPERAA2"]).moved, 2);
        assert_eq!(std::fs::read_to_string(own.join("NOTESAA2/AGENTS.md")).unwrap(), "changed");
        assert!(!dir.join("later/Quiet rooms").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_moved_file_takes_its_new_name_as_title_only_when_the_settings_say_so() {
        use crate::files::storage::{StoragePatch, set_storage};

        let dir = std::env::temp_dir().join(format!("zn-move-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        let file = dir.join("scan.pdf");
        std::fs::write(&file, "pdf").unwrap();
        db.execute_batch(&format!(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
               VALUES('PAPERAA2', 'journalArticle', 'Quiet rooms', 'Quarles', 2020, '{{}}', '', '');
             INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
               VALUES('SCANAAA2', 'attachment', 'PAPERAA2', 'PDF', '{{}}', '', '');
             INSERT INTO attachments(item_key, link_mode, content_type, path)
               VALUES('SCANAAA2', 'linked_file', 'application/pdf', '{}');",
            file.to_string_lossy()
        ))
        .unwrap();
        for (action, rename, rename_title, follows) in [
            (OrganizeAction::Move, true, true, true),
            (OrganizeAction::Move, true, false, false),
            (OrganizeAction::Move, false, true, false),
            (OrganizeAction::Copy, true, true, false),
        ] {
            let patch = StoragePatch { rename: Some(rename), rename_title: Some(rename_title), ..Default::default() };
            set_storage(Some(&db_file), &patch).unwrap();
            let to = Some(dir.join("papers").to_string_lossy().into_owned());
            let request = OrganizeRequest { action, keys: vec!["SCANAAA2".to_owned()], dir: to, collection_key: None };
            let plan = plan_organize(&db, Some(&db_file), None, &request).unwrap();
            let name = if rename { "Quarles - 2020 - Quiet rooms.pdf" } else { "scan.pdf" };
            assert_eq!(crate::files::storage::path_basename(&plan.items[0].to), name);
            assert_eq!(plan.items[0].title.as_deref(), follows.then_some(name), "{rename} {rename_title}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_requested_name_fits_into_a_file_name() {
        let long = "\u{6f22}".repeat(150);
        let name = requested_file_name(&long, ".pdf").unwrap();
        assert!(name.len() <= 235 && name.ends_with(".pdf"), "{}", name.len());
        assert!(long.starts_with(name.trim_end_matches(".pdf")));
        assert_eq!(requested_file_name("Paper.PDF", ".pdf").unwrap(), "Paper.pdf");
        // A name that is cut after a full stop and a space does not end with them.
        let start = format!("{}x", "\u{6f22}".repeat(76));
        let name = requested_file_name(&format!("{start}. {start}"), ".pdf").unwrap();
        assert_eq!(name, format!("{start}.pdf"));
    }

    #[test]
    fn the_files_of_a_paper_do_not_include_its_agent_files() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch("INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES('PAPERAA2', 'journalArticle', '', '{}', '', '')")
            .unwrap();
        let files = ["AGENTS.md", "agents-methods.md", "AGENTS-data.csv", "methods.md", "paper.pdf"];
        for (i, name) in files.iter().enumerate() {
            let key = SqlValue::Text(format!("FILEAAA{}", i + 2));
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified) VALUES(?, 'attachment', 'PAPERAA2', '', '{}', '', '')",
                std::slice::from_ref(&key),
            )
            .unwrap();
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, path) VALUES(?, 'imported_file', ?)",
                &[key, SqlValue::Text(format!("/library/storage/{name}"))],
            )
            .unwrap();
        }
        assert_eq!(attachment_keys_of(&db, &["PAPERAA2".to_owned()]).unwrap(), ["FILEAAA4", "FILEAAA5", "FILEAAA6"]);
        assert_eq!(attachment_keys_of(&db, &["FILEAAA2".to_owned()]).unwrap(), ["FILEAAA2"], "chosen by itself");
        let left_out = |keys: [&str; 2]| agent_files_left_out(&db, &keys.map(str::to_owned)).unwrap();
        assert_eq!(left_out(["PAPERAA2", "FILEAAA6"]), ["FILEAAA2", "FILEAAA3"].map(str::to_owned));
        assert_eq!(left_out(["PAPERAA2", "FILEAAA2"]), ["FILEAAA3"], "the other one is chosen by itself");
    }

    #[test]
    fn reserved_names_with_dot_suffix_are_prefixed() {
        assert_eq!(requested_file_name("CON.2024.pdf", ".pdf").unwrap(), "_CON.2024.pdf");
        assert_eq!(requested_file_name("NUL.notes", ".pdf").unwrap(), "_NUL.notes.pdf");
        assert_eq!(requested_file_name("COM1.draft.pdf", ".pdf").unwrap(), "_COM1.draft.pdf");
        assert_eq!(requested_file_name("congress.pdf", ".pdf").unwrap(), "congress.pdf");
        assert_eq!(sanitize_file_name("CON.2024", true), "_CON.2024");
    }

    #[test]
    fn rename_plan_shortens_long_names_for_deep_directories() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let deep_dir = format!("/tmp/{}", "d".repeat(150));
        let from = format!("{deep_dir}/old.pdf");
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ATTLONG1', 'attachment', 'old.pdf', '{\"key\":\"ATTLONG1\",\"itemType\":\"attachment\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATTLONG1', 'linked_file', 'application/pdf', ?)",
            &[SqlValue::Text(from.clone())],
        )
        .unwrap();
        let typed = format!("{}.pdf", "a".repeat(150));
        let expected = crate::files::storage::fit_name(&deep_dir, &typed);
        assert!(expected.chars().count() < typed.chars().count());
        let plan = plan_rename_with(
            &db,
            &FilesConfig::default(),
            None,
            None,
            &["ATTLONG1".to_owned()],
            Some(&typed),
            &|p| p == from,
            &|_| 128,
        )
        .unwrap();
        assert_eq!(plan.count, 1);
        assert_eq!(crate::files::storage::path_basename(&plan.items[0].to), expected);
        assert!(plan.items[0].to.chars().count() <= 250);
        assert!(plan.items[0].to.ends_with(".pdf"));
    }

    #[test]
    fn pattern_validation() {
        assert_eq!(validate_pattern("{%a}/{%y}"), None);
        assert_eq!(validate_pattern(""), None);
        assert!(
            validate_pattern("{%z}")
                .unwrap()
                .contains("unknown placeholder")
        );
        assert!(validate_pattern("C:\\abs").unwrap().contains("relative"));
        assert!(validate_pattern("/abs").unwrap().contains("relative"));
        assert!(validate_pattern("{%y").unwrap().contains("unfinished"));
        assert!(
            validate_pattern("%q")
                .unwrap()
                .contains("unknown placeholder")
        );
        assert_eq!(validate_pattern("{%c}/{%b | %I}/{%Y}{-%M}"), None);
    }

    #[test]
    fn pattern_expansion_and_sanitization() {
        let meta = PatternMeta {
            author: "Smith".to_owned(),
            year: "2020".to_owned(),
            title: "A: \"title\"/with*bad?chars".to_owned(),
            publication: "J. Med".to_owned(),
            item_type: "journalArticle".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            expand_pattern("{%a}/{%y}", &meta, &PatternOptions::default()),
            vec!["Smith", "2020"]
        );
        assert_eq!(
            expand_pattern("{%F}\\{%a} {%y}", &meta, &PatternOptions::default()),
            vec!["S", "Smith 2020"]
        );
        assert_eq!(
            expand_pattern("{%t}", &meta, &PatternOptions::default()),
            vec!["A titlewithbadchars"]
        );
        assert_eq!(
            expand_pattern("../{%a}/..", &meta, &PatternOptions::default()),
            vec!["Smith"]
        );
        assert_eq!(
            expand_pattern(
                "{%a}/{%y}",
                &PatternMeta::default(),
                &PatternOptions::default()
            ),
            vec!["Unknown author", "undated"]
        );
        let con_meta = PatternMeta {
            author: "con".to_owned(),
            ..meta.clone()
        };
        assert_eq!(
            expand_pattern("{%a}", &con_meta, &PatternOptions::default()),
            vec!["_con"]
        );
    }

    #[test]
    fn pattern_wildcards_groups_and_diacritics() {
        let meta = PatternMeta {
            author: "Smith".to_owned(),
            year: "2020".to_owned(),
            title: "Deep learning".to_owned(),
            publication: "J Med AI".to_owned(),
            item_type: "journalArticle".to_owned(),
            citekey: Some("smith2020".to_owned()),
            author_initials: Some("AS".to_owned()),
            editor: Some("Lee".to_owned()),
            editor_last_f: Some("LeeK".to_owned()),
            editor_initials: Some("KL".to_owned()),
            publisher: Some("Acme".to_owned()),
            journal_abbrev: Some("JMAI".to_owned()),
            volume: Some("7".to_owned()),
            issue: Some("2".to_owned()),
            pages: Some("10-20".to_owned()),
            month: Some("05".to_owned()),
            day: Some("01".to_owned()),
            added_year: Some("2024".to_owned()),
            added_month: Some("03".to_owned()),
            added_day: Some("09".to_owned()),
            collection_path: Some(vec!["Radiology".to_owned(), "Sub/Folder".to_owned()]),
            ..PatternMeta::default()
        };

        assert_eq!(
            expand_pattern(
                "{%a}/{%y}/{%A}/{%b}/{%I}",
                &meta,
                &PatternOptions::default()
            ),
            vec!["Smith", "2020", "S", "smith2020", "AS"]
        );
        assert_eq!(
            expand_pattern("{%d}/{%D}/{%L}/{%l}", &meta, &PatternOptions::default()),
            vec!["Lee", "L", "LeeK", "KL"]
        );
        assert_eq!(
            expand_pattern(
                "{%p}/{%s}/{%v}/{%e}/{%f}",
                &meta,
                &PatternOptions::default()
            ),
            vec!["Acme", "JMAI", "7", "2", "10-20"]
        );
        assert_eq!(
            expand_pattern("{%Y}-{%M}-{%R}", &meta, &PatternOptions::default()),
            vec!["2024-03-09"]
        );
        assert_eq!(
            expand_pattern("{%y}{-%m}{-%r}", &meta, &PatternOptions::default()),
            vec!["2020-05-01"]
        );
        assert_eq!(
            expand_pattern("{%c}", &meta, &PatternOptions::default()),
            vec!["Radiology", "SubFolder"]
        );
        assert_eq!(
            expand_pattern("{%c}/{%a}", &meta, &PatternOptions::default()),
            vec!["Radiology", "SubFolder", "Smith"]
        );

        let bare = PatternMeta {
            month: Some(String::new()),
            day: Some(String::new()),
            citekey: Some(String::new()),
            ..meta.clone()
        };
        assert_eq!(
            expand_pattern("{%y}{-%m}", &bare, &PatternOptions::default()),
            vec!["2020"]
        );
        assert_eq!(
            expand_pattern("{%b | %I}", &bare, &PatternOptions::default()),
            vec!["AS"]
        );
        assert_eq!(
            expand_pattern("{%b | %I}", &meta, &PatternOptions::default()),
            vec!["smith2020"]
        );
        assert_eq!(
            expand_pattern(
                "{%v | %U}",
                &PatternMeta {
                    volume: Some(String::new()),
                    ..meta.clone()
                },
                &PatternOptions {
                    undefined_str: Some("none".to_owned()),
                    strip_diacritics: false,
                }
            ),
            vec!["none"]
        );
        assert_eq!(
            expand_pattern("{vol. %v}", &meta, &PatternOptions::default()),
            vec!["vol. 7"]
        );
        assert_eq!(
            expand_pattern("%a - %y/%t", &meta, &PatternOptions::default()),
            vec!["Smith - 2020", "Deep learning"]
        );
        assert_eq!(
            expand_pattern(
                "{%a}",
                &PatternMeta {
                    author: "Müller-Łukasiewicz".to_owned(),
                    ..meta
                },
                &PatternOptions {
                    undefined_str: None,
                    strip_diacritics: true,
                }
            ),
            vec!["Muller-Łukasiewicz"]
        );
    }

    #[test]
    fn month_day_parsing() {
        assert_eq!(month_day_of(Some("2020-05-01")), ("05".into(), "01".into()));
        assert_eq!(month_day_of(Some("May 2020")), ("05".into(), "".into()));
        assert_eq!(
            month_day_of(Some("3 March 2022")),
            ("03".into(), "03".into())
        );
        assert_eq!(
            month_day_of(Some("Dec 25, 2019")),
            ("12".into(), "25".into())
        );
        assert_eq!(month_day_of(Some("2018")), ("".into(), "".into()));
    }

    #[test]
    fn meta_of_item_reads_fields_and_collection_path() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let data = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning for radiology",
            "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Smith"}],
            "date": "2020-05-01",
            "volume": "12",
            "publisher": "Acme",
            "extra": "Citation Key: smith2020x"
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning for radiology', 'Smith', 2020, 'J Med', ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z', 0, 1)",
            &[SqlValue::Text(data.to_string())],
        ).unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA1', 'Radiology', NULL, 1)",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA2', 'Sub', 'COLLAAA1', 1)",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES('COLLAAA1', 'AAAAAAA1'), ('COLLAAA2', 'AAAAAAA1')",
            &[],
        ).unwrap();

        let m = meta_of_item(&db, Some("AAAAAAA1"), Some("COLLAAA2")).unwrap();
        assert_eq!(m.author, "Smith");
        assert_eq!(m.author_initials.as_deref(), Some("AS"));
        assert_eq!(m.volume.as_deref(), Some("12"));
        assert_eq!(m.publisher.as_deref(), Some("Acme"));
        assert_eq!(m.citekey.as_deref(), Some("smith2020x"));
        assert_eq!(m.month.as_deref(), Some("05"));
        assert_eq!(m.day.as_deref(), Some("01"));
        assert_eq!(m.added_year.as_deref(), Some("2024"));
        assert_eq!(m.added_month.as_deref(), Some("03"));
        assert_eq!(
            m.collection_path.as_deref(),
            Some(&["Radiology".to_owned(), "Sub".to_owned()][..])
        );
        let fallback = meta_of_item(&db, Some("AAAAAAA1"), Some("NOPE")).unwrap();
        assert_eq!(
            fallback.collection_path.as_deref(),
            Some(&["Radiology".to_owned()][..])
        );
        assert_eq!(meta_of_item(&db, None, None).unwrap().author, "");
    }

    #[test]
    fn a_title_follows_a_rename_only_when_it_was_the_file_name() {
        let after = |title| title_after_rename(title, "old.pdf", "new.pdf");
        assert_eq!(after("old.pdf").as_deref(), Some("new.pdf"));
        assert_eq!(after("old").as_deref(), Some("new.pdf"));
        for own in ["", "PDF", "Old.pdf", "old.pdf (supplement)"] {
            assert_eq!(after(own), None, "{own}");
        }
        assert_eq!(title_after_rename("README", "README", "NOTES").as_deref(), Some("NOTES"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn renamed_files_get_their_old_names_and_titles_back() {
        let dir = std::env::temp_dir().join(format!("zn-rename-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        // The title of the first file changed with its name; the user gave the second a title since.
        for (key, name, title) in [("ATT00001", "new.pdf", "new.pdf"), ("ATT00002", "second.pdf", "My own title")] {
            let path = dir.join(name).to_string_lossy().into_owned();
            std::fs::write(&path, key).unwrap();
            db.execute(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES(?, 'attachment', ?, '{}', '', '')",
                &[SqlValue::Text(key.to_owned()), SqlValue::Text(title.to_owned())],
            )
            .unwrap();
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
                &[SqlValue::Text(key.to_owned()), SqlValue::Text(path)],
            )
            .unwrap();
        }
        let pair = |before: &str, after: &str| (before.to_owned(), after.to_owned());
        let files = [
            RenamedFile { key: "ATT00001".to_owned(), name: pair("old.pdf", "new.pdf"), title: Some(pair("Main PDF", "new.pdf")) },
            RenamedFile { key: "ATT00002".to_owned(), name: pair("2.pdf", "second.pdf"), title: Some(pair("2.pdf", "second.pdf")) },
        ];
        let now = || -> Vec<(String, String)> {
            let sql = "SELECT i.title, a.path FROM items i JOIN attachments a ON a.item_key = i.key ORDER BY i.key";
            let rows = db.query_rows(sql, &[]).unwrap();
            rows.iter()
                .map(|r| {
                    let path = r.get_str("path").unwrap();
                    assert!(std::path::Path::new(path).exists(), "{path}");
                    let name = crate::files::storage::path_basename(path).to_owned();
                    (name, r.get_str("title").unwrap().to_owned())
                })
                .collect()
        };
        for (back, first, second) in
            [(true, pair("old.pdf", "Main PDF"), "2.pdf"), (false, pair("new.pdf", "new.pdf"), "second.pdf")]
        {
            let (_, report) = run_rename_back(&db, Some(&db_file), &files, back).unwrap();
            assert_eq!(report.moved, 2);
            assert_eq!(now(), [first, pair(second, "My own title")]);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rename_plan_uses_pattern_typed_name_and_skips_missing_files() {
        use crate::files::storage::{StoragePatch, own_storage_dir, read_config, set_storage};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-ren-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();

        let pdata = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning for radiology",
            "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Smith"}],
            "date": "2020-05-01"
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning for radiology', 'Smith', 2020, ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
            &[SqlValue::Text(pdata.to_string())],
        ).unwrap();

        let own = own_storage_dir(Some(&db_file)).unwrap();
        let att_dir = PathBuf::from(&own).join("ATT00002");
        std::fs::create_dir_all(&att_dir).unwrap();
        let orig = att_dir.join("orig.pdf").to_string_lossy().into_owned();
        std::fs::write(&orig, b"aaa").unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES('ATT00002', 'attachment', 'AAAAAAA1', 'orig.pdf', '{\"key\":\"ATT00002\",\"itemType\":\"attachment\",\"linkMode\":\"imported_file\"}', '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATT00002', 'imported_file', 'application/pdf', ?)",
            &[SqlValue::Text(orig.clone())],
        ).unwrap();

        // Default: creator, year, title
        let key = vec!["AAAAAAA1".to_owned()];
        let (plan, report) = run_rename(&db, Some(&db_file), None, &key, None).unwrap();
        assert_eq!(plan.count, 1);
        assert_eq!(report.moved, 1);
        let from_meta = att_dir.join("Smith - 2020 - Deep learning for radiology.pdf");
        assert!(from_meta.exists(), "renamed from parent metadata");
        let stored = db
            .query_rows(
                "SELECT path FROM attachments WHERE item_key = 'ATT00002'",
                &[],
            )
            .unwrap();
        assert_eq!(
            stored.first().and_then(|r| r.get_str("path")),
            Some(from_meta.to_string_lossy().as_ref())
        );

        // A configured file name pattern wins over the default
        set_storage(
            Some(&db_file),
            &StoragePatch {
                file_pattern: Some("{%y} {%a}".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            read_config(Some(&db_file))
                .storage
                .unwrap()
                .file_pattern
                .as_deref(),
            Some("{%y} {%a}")
        );
        let (_, report) = run_rename(&db, Some(&db_file), None, &key, None).unwrap();
        assert_eq!(report.moved, 1);
        let patterned = att_dir.join("2020 Smith.pdf");
        assert!(patterned.exists());

        // A name clash gets a unique suffix, and a typed name keeps the extension
        std::fs::write(att_dir.join("Notes.pdf"), b"other").unwrap();
        let (_, report) = run_rename(&db, Some(&db_file), None, &key, Some("Notes")).unwrap();
        assert_eq!(report.moved, 1);
        assert!(
            att_dir.join("Notes (2).pdf").exists(),
            "a second copy of the name"
        );
        let (_, report) =
            run_rename(&db, Some(&db_file), None, &key, Some("Notes (2).pdf")).unwrap();
        assert_eq!(report.moved, 0);
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.reason.contains("already has this name"))
        );

        // A missing file is skipped rather than fatal
        std::fs::remove_file(att_dir.join("Notes (2).pdf")).unwrap();
        let (plan, _) = run_rename(&db, Some(&db_file), None, &key, None).unwrap();
        assert_eq!(plan.count, 0);
        assert!(plan.skipped.iter().any(|s| s.reason == "file is missing"));

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn organize_move_copy_to_stored_and_attach_newest() {
        use crate::files::storage::{
            StoragePatch, apply_zotmoov_preset, own_storage_dir, set_storage,
        };
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-org-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let db_file = dir.join("lib.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        let dest = dir.join("Zotero Library").to_string_lossy().into_owned();
        let downloads = dir.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();

        apply_zotmoov_preset(Some(&db_file), &dest).unwrap();
        set_storage(
            Some(&db_file),
            &StoragePatch {
                rename: Some(false),
                add_tag: Some(false),
                attach_dir: Some(Some(downloads.to_string_lossy().into_owned())),
                ..Default::default()
            },
        )
        .unwrap();

        let pdata = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning for radiology",
            "creators": [
                {"creatorType": "author", "firstName": "Ada", "lastName": "Smith"},
                {"creatorType": "author", "firstName": "Bo", "lastName": "Jones"}
            ],
            "date": "2020-05-01"
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning for radiology', 'Smith and Jones', 2020, ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
            &[SqlValue::Text(pdata.to_string())],
        ).unwrap();

        let own = own_storage_dir(Some(&db_file)).unwrap();
        let att_dir = PathBuf::from(&own).join("ATT00002");
        std::fs::create_dir_all(&att_dir).unwrap();
        let orig = att_dir.join("orig.pdf").to_string_lossy().into_owned();
        std::fs::write(&orig, b"aaa").unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES('ATT00002', 'attachment', 'AAAAAAA1', 'orig.pdf', '{\"key\":\"ATT00002\",\"itemType\":\"attachment\",\"linkMode\":\"imported_file\"}', '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATT00002', 'imported_file', 'application/pdf', ?)",
            &[SqlValue::Text(orig)],
        ).unwrap();

        // Copy to another folder leaves attachment unchanged
        let other = dir.join("Share").to_string_lossy().into_owned();
        let copy_rep = run_organize(
            &db,
            Some(&db_file),
            None,
            &OrganizeRequest {
                action: OrganizeAction::Copy,
                keys: vec!["AAAAAAA1".to_owned()],
                dir: Some(other.clone()),
                collection_key: None,
            },
        )
        .unwrap();
        assert_eq!(copy_rep.copied, 1);
        assert_eq!(
            std::fs::read_to_string(PathBuf::from(&other).join("orig.pdf")).unwrap(),
            "aaa"
        );

        // Move to storage folder (rename + tag on)
        set_storage(
            Some(&db_file),
            &StoragePatch {
                rename: Some(true),
                add_tag: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        let move_rep = run_organize(
            &db,
            Some(&db_file),
            None,
            &OrganizeRequest {
                action: OrganizeAction::Move,
                keys: vec!["AAAAAAA1".to_owned()],
                dir: None,
                collection_key: None,
            },
        )
        .unwrap();
        assert_eq!(move_rep.moved, 1);
        let moved_path =
            PathBuf::from(&dest).join("Smith and Jones - 2020 - Deep learning for radiology.pdf");
        assert!(moved_path.exists());

        // Convert linked back to stored
        let to_stored = run_organize(
            &db,
            Some(&db_file),
            None,
            &OrganizeRequest {
                action: OrganizeAction::ToStored,
                keys: vec!["AAAAAAA1".to_owned()],
                dir: None,
                collection_key: None,
            },
        )
        .unwrap();
        assert_eq!(to_stored.moved, 1);
        assert!(!moved_path.exists());
        assert!(
            PathBuf::from(&own)
                .join("ATT00002")
                .join("Smith and Jones - 2020 - Deep learning for radiology.pdf")
                .exists()
        );

        // find_newest_file + attach_newest ignores partial downloads and junk
        std::fs::write(downloads.join("new.pdf"), b"downloaded").unwrap();
        std::fs::write(downloads.join("newest.pdf.crdownload"), b"partial").unwrap();
        std::fs::write(downloads.join("~$lock.docx"), b"lock").unwrap();
        std::fs::write(downloads.join("Thumbs.db"), b"junk").unwrap();

        let pv = preview_attach_newest(&db, Some(&db_file), None, "AAAAAAA1").unwrap();
        assert_eq!(
            pv.proposed_name,
            "Smith and Jones - 2020 - Deep learning for radiology.pdf"
        );
        let att_res = attach_newest(
            &db,
            Some(&db_file),
            None,
            &AttachNewestRequest {
                parent_key: "AAAAAAA1".to_owned(),
                name: None,
                preview: false,
            },
        )
        .unwrap();
        assert!(att_res.source_removed);
        assert!(!downloads.join("new.pdf").exists());
        assert!(PathBuf::from(&att_res.stored_path).exists());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_leaves_stored_files_in_zoteros_folder_alone() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, path) in [
            ("ATTZOT01", "/data/zotero/storage/ATTZOT01/paper.pdf"),
            ("ATTOWN01", "/data/zinc/storage/ATTOWN01/paper.pdf"),
        ] {
            db.execute(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
                 VALUES(?, 'attachment', 'Paper', ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(format!(r#"{{"key":"{key}","itemType":"attachment"}}"#)),
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', 'application/pdf', ?)",
                &[SqlValue::Text(key.to_owned()), SqlValue::Text(path.to_owned())],
            )
            .unwrap();
        }

        let plan = plan_rename_with(
            &db,
            &FilesConfig::default(),
            Some("/data/zinc/storage"),
            None,
            &["ATTZOT01".to_owned(), "ATTOWN01".to_owned()],
            Some("Renamed"),
            &|p| p.ends_with("paper.pdf"),
            &|_| 128,
        )
        .unwrap();

        let planned: Vec<&str> = plan.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(planned, ["ATTOWN01"]);
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].key, "ATTZOT01");
        assert!(plan.skipped[0].reason.contains("Zotero's own folder"));
    }

    #[test]
    fn rename_plan_respects_case_sensitive_paths_on_linux_and_insensitive_on_windows() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let upper = "/tmp/zn-case-test/Paper.pdf";
        let lower = "/tmp/zn-case-test/paper.pdf";

        for (key, path) in [("ATTUP001", upper), ("ATTLO002", lower)] {
            db.execute(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
                 VALUES(?, 'attachment', 'Paper', ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(format!(r#"{{"key":"{key}","itemType":"attachment"}}"#)),
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'linked_file', 'application/pdf', ?)",
                &[SqlValue::Text(key.to_owned()), SqlValue::Text(path.to_owned())],
            )
            .unwrap();
        }

        let cfg = FilesConfig::default();
        let plan = plan_rename_with(
            &db,
            &cfg,
            None,
            None,
            &["ATTUP001".to_owned()],
            Some("Renamed.pdf"),
            &|p| p == upper || p == lower,
            &|_| 128,
        )
        .unwrap();

        assert_eq!(plan.count + plan.skipped.len(), 1);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(plan.count, 1, "Linux must treat Paper.pdf and paper.pdf as distinct");
            assert!(plan.skipped.is_empty());
        }
        #[cfg(windows)]
        {
            assert_eq!(plan.count, 0, "Windows must treat Paper.pdf and paper.pdf as the same file");
            assert_eq!(plan.skipped.len(), 1);
            assert!(plan.skipped[0].reason.contains("another attachment"));
        }
    }
}
