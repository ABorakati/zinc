//! Shared mapping between Zotero's EAV tables and Zotero Web API item JSON,
//! plus environment / prefs.js / lock-probing helpers
//! (`core/src/zotero-db/mapping.ts` and `core/src/zotero-db/env.ts`).

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use zn_base::annotation::stored_tag;
use zn_base::date::str_to_multipart;
use zn_base::error::CoreError;
use crate::import::resolve_files::zotero_raw_path_filename;
use zn_base::traits::Clock;
use zn_base::types::Creator;
use zn_base::util::platform_dirs::join_path;

pub const LINK_MODES: [&str; 4] = [
    "imported_file",
    "imported_url",
    "linked_file",
    "linked_url",
];

pub const PUBLICATION_FIELDS: [&str; 11] = [
    "publicationTitle",
    "bookTitle",
    "proceedingsTitle",
    "websiteTitle",
    "blogTitle",
    "forumTitle",
    "encyclopediaTitle",
    "dictionaryTitle",
    "programTitle",
    "university",
    "publisher",
];

pub const DEFAULT_ANNOTATION_COLOR: &str = "#ffd400";
pub const NOTE_PREFIX: &str = "<div class=\"zotero-note znv1\">";
pub const NOTE_SUFFIX: &str = "</div>";
pub const KEY_CHARS: &str = "23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";

pub fn annotation_type_name(id: i64) -> String {
    match id {
        1 => "highlight".to_owned(),
        2 => "note".to_owned(),
        3 => "image".to_owned(),
        4 => "ink".to_owned(),
        5 => "underline".to_owned(),
        6 => "text".to_owned(),
        other => format!("type{other}"),
    }
}

pub fn annotation_type_id(name: &str) -> Option<i64> {
    match name {
        "highlight" => Some(1),
        "note" => Some(2),
        "image" => Some(3),
        "ink" => Some(4),
        "underline" => Some(5),
        "text" => Some(6),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_secs(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u32;
    let min = ((rem % 3600) / 60) as u32;
    let sec = (rem % 60) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hour, min, sec)
}

pub fn format_sql_utc(secs: i64) -> String {
    let (y, m, d, hh, mm, ss) = civil_from_secs(secs);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

pub fn is_sql_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 19
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b' '
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[13] == b':'
        && b[14..16].iter().all(u8::is_ascii_digit)
        && b[16] == b':'
        && b[17..19].iter().all(u8::is_ascii_digit)
}

/// Parse ISO-8601 / SQL UTC date/datetime strings into Unix milliseconds, returning `None` if unparseable.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let mut t = s.trim();
    if t.is_empty() {
        return None;
    }
    let b = t.as_bytes();
    // Optional leading sign on year? Standard Zotero dates are 4-digit years.
    if b.len() < 10
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || b[4] != b'-'
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || b[7] != b'-'
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i64 = t[0..4].parse().ok()?;
    let month: i64 = t[5..7].parse().ok()?;
    let day: i64 = t[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    t = &t[10..];
    if t.is_empty() {
        let days = days_from_civil(year, month, day);
        return Some(days * 86_400_000);
    }
    if !t.starts_with('T') && !t.starts_with('t') && !t.starts_with(' ') {
        return None;
    }
    t = &t[1..];
    let tb = t.as_bytes();
    if tb.len() < 5
        || !tb[0..2].iter().all(u8::is_ascii_digit)
        || tb[2] != b':'
        || !tb[3..5].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let hour: i64 = t[0..2].parse().ok()?;
    let min: i64 = t[3..5].parse().ok()?;
    if hour > 24 || min > 59 {
        return None;
    }
    t = &t[5..];
    let mut sec: i64 = 0;
    if let Some(after_colon) = t.strip_prefix(':') {
        let ab = after_colon.as_bytes();
        if ab.len() < 2 || !ab[0..2].iter().all(u8::is_ascii_digit) {
            return None;
        }
        sec = after_colon[0..2].parse().ok()?;
        if sec > 59 {
            return None;
        }
        t = &after_colon[2..];
    }
    let mut millis: i64 = 0;
    if let Some(after_dot) = t.strip_prefix('.') {
        let digits: usize = after_dot
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if digits == 0 {
            return None;
        }
        let frac = &after_dot[..digits];
        let mut m3 = 0i64;
        for (i, ch) in frac.bytes().take(3).enumerate() {
            let mult = match i {
                0 => 100,
                1 => 10,
                _ => 1,
            };
            m3 += i64::from(ch - b'0') * mult;
        }
        millis = m3;
        t = &after_dot[digits..];
    }
    let mut offset_secs: i64 = 0;
    if t.is_empty() || t == "Z" || t == "z" {
        // UTC
    } else if t.starts_with('+') || t.starts_with('-') {
        let sign = if t.starts_with('-') { -1 } else { 1 };
        let rest = &t[1..];
        let (oh, om) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
            (rest[0..2].parse::<i64>().ok()?, rest[3..5].parse::<i64>().ok()?)
        } else if rest.len() == 4 && rest.bytes().all(|c| c.is_ascii_digit()) {
            (rest[0..2].parse::<i64>().ok()?, rest[2..4].parse::<i64>().ok()?)
        } else if rest.len() == 2 && rest.bytes().all(|c| c.is_ascii_digit()) {
            (rest.parse::<i64>().ok()?, 0)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        offset_secs = sign * (oh * 3600 + om * 60);
    } else {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let total_secs = days * 86_400 + hour * 3600 + min * 60 + sec - offset_secs;
    Some(total_secs * 1000 + millis)
}

/// `"2026-05-27 21:24:45"` (UTC) -> `"2026-05-27T21:24:45Z"`.
pub fn to_iso(s: Option<&str>) -> String {
    match s.filter(|x| !x.is_empty()) {
        Some(v) => format!("{}Z", v.replace(' ', "T")),
        None => "1970-01-01T00:00:00Z".to_owned(),
    }
}

/// ISO (`"2026-05-27T21:24:45Z"` or with millis) -> Zotero SQL datetime `"2026-05-27 21:24:45"`.
pub fn iso_to_sql(s: Option<&str>) -> Option<String> {
    let s = s.filter(|x| !x.is_empty())?;
    if is_sql_datetime(s) {
        return Some(s.to_owned());
    }
    let ms = parse_iso_ms(s)?;
    Some(format_sql_utc(ms.div_euclid(1000)))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sql_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_sql_utc(secs)
}

pub fn sql_now_from_clock(clock: &dyn Clock) -> String {
    format_sql_utc(clock.now_ms().div_euclid(1000))
}

/// Zotero stores dates as `"YYYY-MM-DD original text"`; the API returns the original text.
pub fn date_for_api(v: &str) -> String {
    zn_base::date::multipart_to_str(v).to_owned()
}

pub fn parse_year(raw: Option<&str>) -> Option<i64> {
    let raw = raw.filter(|s| !s.is_empty())?;
    let b = raw.as_bytes();
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && &raw[0..4] != "0000"
    {
        return raw[0..4].parse().ok();
    }
    let api = date_for_api(raw);
    let ab = api.as_bytes();
    let mut i = 0;
    while i < ab.len() {
        if ab[i].is_ascii_digit() && (i == 0 || !ab[i - 1].is_ascii_digit()) {
            let mut d = 0;
            while i + d < ab.len() && ab[i + d].is_ascii_digit() {
                d += 1;
            }
            if d == 4 {
                return api[i..i + 4].parse().ok();
            }
            i += d;
        } else {
            i += 1;
        }
    }
    None
}

/// `Zotero.Date.strToMultipart`: `"YYYY-MM-DD <original text>"`.
pub fn date_to_multipart(text: &str, current_year: i32) -> String {
    str_to_multipart(text, current_year)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn date_to_multipart_now(text: &str) -> String {
    zn_base::date::str_to_multipart_now(text)
}

// ---------------------------------------------------------------------------------------------
// Search normalisation (Zotero.Utilities.Internal.normalizeForSearch / ...Storage)
// ---------------------------------------------------------------------------------------------

fn strip_search_formatting_tags(s: &str) -> String {
    const TAGS: [&str; 11] = [
        "<i>",
        "</i>",
        "<b>",
        "</b>",
        "<sub>",
        "</sub>",
        "<sup>",
        "</sup>",
        "<span style=\"font-variant:small-caps;\">",
        "<span class=\"nocase\">",
        "</span>",
    ];
    if !s.contains('<') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with('<')
            && let Some(tag) = TAGS.iter().find(|t| rest.starts_with(*t))
        {
            i += tag.len();
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn normalize_for_search(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let stripped = strip_search_formatting_tags(input);
    let mut mapped = String::with_capacity(stripped.len());
    for ch in stripped.nfkd() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        for lc in ch.to_lowercase() {
            match lc {
                'ø' => mapped.push('o'),
                'œ' => mapped.push_str("oe"),
                'æ' => mapped.push_str("ae"),
                'ł' => mapped.push('l'),
                'đ' | 'ð' => mapped.push('d'),
                'þ' => mapped.push_str("th"),
                'ß' => mapped.push_str("ss"),
                'ı' => mapped.push('i'),
                '\u{2044}' => mapped.push('/'),
                '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{2032}' => {
                    mapped.push('\'')
                }
                '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' => {
                    mapped.push('"')
                }
                '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
                | '\u{2212}' => mapped.push('-'),
                other => mapped.push(other),
            }
        }
    }
    mapped.nfc().collect()
}

/// Value for the `*Normalized` columns: `None` unless normalising changes more than ASCII case.
pub fn normalize_for_search_storage(value: Option<&str>) -> Option<String> {
    let v = value.filter(|s| !s.is_empty())?;
    let normalized = normalize_for_search(v);
    let ascii_lowercased: String = v
        .chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect();
    if normalized == ascii_lowercased {
        None
    } else {
        Some(normalized)
    }
}

// ---------------------------------------------------------------------------------------------
// Notes & filenames
// ---------------------------------------------------------------------------------------------

fn decode_entity(body: &str) -> Option<String> {
    if let Some(rest) = body.strip_prefix('#') {
        let code = if let Some(hex) = rest.strip_prefix(['x', 'X']) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            rest.parse::<u32>().ok()?
        };
        let ch = if code <= 0x10_FFFF {
            char::from_u32(code).unwrap_or('\u{FFFD}')
        } else {
            '\u{FFFD}'
        };
        return Some(ch.to_string());
    }
    if !body.bytes().all(|b| b.is_ascii_alphabetic()) || body.is_empty() {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let s = match lower.as_str() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        _ => return None,
    };
    Some(s.to_owned())
}

fn unescape_html(s: &str) -> String {
    // 1. Strip `<[^>]*>`
    let mut no_tags = String::with_capacity(s.len());
    let mut i = 0;
    // Once no `>` exists after some point, none exists later: stop rescanning.
    let mut no_gt = false;
    while i < s.len() {
        if !no_gt && s.as_bytes()[i] == b'<' {
            if let Some(rel) = s[i + 1..].find('>') {
                i += 1 + rel + 1;
                continue;
            }
            no_gt = true;
        }
        let ch = s[i..].chars().next().unwrap();
        no_tags.push(ch);
        i += ch.len_utf8();
    }
    // 2. Replace `&(#x[0-9a-f]+|#\d+|[a-z]+);` (case-insensitive)
    let mut out = String::with_capacity(no_tags.len());
    let mut j = 0;
    while j < no_tags.len() {
        if no_tags.as_bytes()[j] == b'&'
            && let Some(semi_rel) = no_tags.as_bytes()[j + 1..(j + 34).min(no_tags.len())]
                .iter()
                .position(|&c| c == b';')
        {
            let entity_body = &no_tags[j + 1..j + 1 + semi_rel];
            if let Some(decoded) = decode_entity(entity_body) {
                out.push_str(&decoded);
                j += 1 + semi_rel + 1;
                continue;
            }
        }
        let ch = no_tags[j..].chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }
    out
}

fn insert_newlines_after_closing_blocks(s: &str) -> String {
    // Matches `/(<\/(h\d|p|div)+>)/g`
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 2 < bytes.len() && bytes[i + 1] == b'/' {
            let mut p = i + 2;
            let mut count = 0;
            loop {
                let rem = &bytes[p..];
                if rem.starts_with(b"div") {
                    p += 3;
                    count += 1;
                } else if rem.starts_with(b"p") {
                    p += 1;
                    count += 1;
                } else if rem.len() >= 2 && rem[0] == b'h' && rem[1].is_ascii_digit() {
                    p += 2;
                    count += 1;
                } else {
                    break;
                }
            }
            if count > 0 && p < bytes.len() && bytes[p] == b'>' {
                out.push_str(&s[i..=p]);
                out.push('\n');
                i = p + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_br_with_space(s: &str) -> String {
    // Matches `/<br\s*\/?>/g`
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("<br") {
            let mut p = i + 3;
            while p < s.len() {
                let ch = s[p..].chars().next().unwrap();
                if ch.is_whitespace() || ch == '\u{FEFF}' {
                    p += ch.len_utf8();
                } else {
                    break;
                }
            }
            if s[p..].starts_with('/') {
                p += 1;
            }
            if s[p..].starts_with('>') {
                out.push(' ');
                i = p + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn orig_starts_with_non_self_closing_tag_nl(orig: &str) -> bool {
    // Matches `/^<[^>\n]+[^/]>\n/`
    if !orig.starts_with('<') {
        return false;
    }
    let Some(nl_pos) = orig.find(">\n") else {
        return false;
    };
    let inner = &orig[1..nl_pos];
    if inner.is_empty() || inner.contains('\n') || inner.contains('>') {
        return false;
    }
    // Needs at least 2 chars inside `<...>`: `[^>\n]+` then `[^/]`
    let mut chars = inner.chars();
    let _first = chars.next();
    let Some(last) = inner.chars().next_back() else {
        return false;
    };
    inner.chars().count() >= 2 && last != '/'
}

/// Port of `Zotero.Utilities.Item.noteToTitle`.
pub fn note_to_title(text: &str) -> String {
    const MAX: usize = 120;
    let orig = text;
    let t = text.trim();
    let t = insert_newlines_after_closing_blocks(t);
    let t = replace_br_with_space(&t);
    let mut t = unescape_html(&t);
    if orig_starts_with_non_self_closing_tag_nl(orig) {
        t = t.trim().to_owned();
    }
    let mut out = String::new();
    for (idx, ch) in t.chars().take(MAX).enumerate() {
        let _ = idx;
        if ch == '\n' {
            break;
        }
        out.push(ch);
    }
    out
}

/// `Item.setNote` text cleaning.
pub fn clean_note(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|&c| {
            let u = c as u32;
            !((u <= 0x08) || u == 0x0B || u == 0x0C || (0x0E..=0x1F).contains(&u) || u == 0x7F)
        })
        .collect();
    cleaned.trim().to_owned()
}

pub fn wrap_note(text: &str) -> String {
    if let Some(rest) = text.strip_prefix("<div class=\"zotero-note znv")
        && let Some(gt) = rest.find("\">")
        && !rest[..gt].is_empty()
        && rest[..gt].bytes().all(|b| b.is_ascii_digit())
        && text.ends_with("</div>")
    {
        return text.to_owned();
    }
    format!("{NOTE_PREFIX}{text}{NOTE_SUFFIX}")
}

/// Port of `Zotero.File.getValidFileName`.
pub fn valid_file_name(name: &str) -> String {
    let mut f = String::with_capacity(name.len());
    let mut in_tab_nl = false;
    for ch in name.chars() {
        let u = ch as u32;
        if matches!(ch, '/' | '\\' | '?' | '*' | ':' | '|' | '"' | '<' | '>') {
            in_tab_nl = false;
            continue;
        }
        if matches!(ch, '\r' | '\n' | '\t') {
            if !in_tab_nl {
                f.push(' ');
                in_tab_nl = true;
            }
            continue;
        }
        in_tab_nl = false;
        if (0x2000..=0x200A).contains(&u) || (0x2028..=0x2029).contains(&u) {
            f.push(' ');
            continue;
        }
        if (0x200B..=0x200E).contains(&u)
            || u <= 0x08
            || u == 0x0B
            || u == 0x0C
            || (0x0E..=0x1F).contains(&u)
            || u == 0xFFFE
            || u == 0xFFFF
        {
            continue;
        }
        f.push(ch);
    }
    let normalized: String = f
        .nfc()
        .filter(|&c| c != '\u{2068}' && c != '\u{2069}')
        .collect();
    let trimmed = normalized.strip_prefix('.').unwrap_or(&normalized);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_".to_owned()
    } else {
        trimmed.to_owned()
    }
}

// ---------------------------------------------------------------------------------------------
// Creators / summaries
// ---------------------------------------------------------------------------------------------

pub fn creators_summary(creators: &[Creator]) -> String {
    let authors: Vec<&Creator> = creators
        .iter()
        .filter(|c| c.creator_type == "author")
        .collect();
    let pool: Vec<&Creator> = if authors.is_empty() {
        creators.iter().take(1).collect()
    } else {
        authors
    };
    let names: Vec<&str> = pool
        .into_iter()
        .filter_map(|c| c.last_name.as_deref().or(c.name.as_deref()))
        .filter(|n| !n.is_empty())
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].to_owned(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

pub fn publication_of(fields: &BTreeMap<String, String>) -> Option<String> {
    for pf in PUBLICATION_FIELDS {
        if let Some(v) = fields.get(pf)
            && !v.is_empty()
        {
            return Some(v.clone());
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Row -> Web API JSON
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AttachmentInput {
    pub link_mode: i64,
    pub content_type: Option<String>,
    pub charset: String,
    pub raw_path: Option<String>,
    pub storage_hash: Option<String>,
    pub storage_mod_time: Option<i64>,
    pub filename: Option<String>,
    pub resolved_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ItemInput {
    pub key: String,
    pub version: i64,
    pub item_type: String,
    pub parent_key: Option<String>,
    pub fields: BTreeMap<String, String>,
    pub creators: Vec<Creator>,
    pub tags: Vec<(String, i64)>,
    pub collections: Vec<String>,
    pub relations: BTreeMap<String, Vec<String>>,
    pub date_added: String,
    pub date_modified: String,
    pub note_text: Option<String>,
    pub in_publications: bool,
    pub attachment: Option<AttachmentInput>,
}

pub fn build_item_data(it: &ItemInput) -> Map<String, Value> {
    build_item_data_with_lookups(it, None)
}

pub fn build_item_data_with_lookups(
    it: &ItemInput,
    lk: Option<&super::load::Lookups>,
) -> Map<String, Value> {
    let f = &it.fields;
    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(it.key.clone()));
    data.insert("version".to_owned(), Value::from(it.version));
    data.insert("itemType".to_owned(), Value::String(it.item_type.clone()));
    if let Some(pk) = &it.parent_key {
        data.insert("parentItem".to_owned(), Value::String(pk.clone()));
    }

    if let Some(a) = &it.attachment {
        let link_mode = LINK_MODES
            .get(a.link_mode as usize)
            .copied()
            .unwrap_or("imported_file");
        data.insert("linkMode".to_owned(), Value::String(link_mode.to_owned()));
        if let Some(t) = f.get("title") {
            data.insert("title".to_owned(), Value::String(t.clone()));
        }
        if let Some(ad) = f.get("accessDate").filter(|s| !s.is_empty()) {
            data.insert("accessDate".to_owned(), Value::String(ad.clone()));
        }
        if let Some(u) = f.get("url").filter(|s| !s.is_empty()) {
            data.insert("url".to_owned(), Value::String(u.clone()));
        }
        if let Some(n) = f.get("note").filter(|s| !s.is_empty()) {
            data.insert("note".to_owned(), Value::String(n.clone()));
        }
        data.insert(
            "contentType".to_owned(),
            Value::String(a.content_type.as_deref().unwrap_or("").to_owned()),
        );
        data.insert("charset".to_owned(), Value::String(a.charset.clone()));
        let filename = if link_mode == "linked_url" {
            None
        } else {
            a.filename
                .clone()
                .or_else(|| zotero_raw_path_filename(a.raw_path.as_deref()))
        };
        if let Some(fname) = filename.filter(|s| !s.is_empty()) {
            data.insert("filename".to_owned(), Value::String(fname));
        }
        if let Some(md5) = a.storage_hash.as_deref().filter(|s| !s.is_empty()) {
            data.insert("md5".to_owned(), Value::String(md5.to_owned()));
        }
        if let Some(mt) = a.storage_mod_time.filter(|&m| m != 0) {
            data.insert("mtime".to_owned(), Value::from(mt));
        }
        if link_mode == "linked_file"
            && let Some(p) = a
                .resolved_path
                .as_deref()
                .or(a.raw_path.as_deref())
                .filter(|s| !s.is_empty())
        {
            data.insert("path".to_owned(), Value::String(p.to_owned()));
        }
        if let Some(ex) = f.get("extra").filter(|s| !s.is_empty()) {
            data.insert("extra".to_owned(), Value::String(ex.clone()));
        }
    } else if it.item_type == "note" {
        data.insert(
            "note".to_owned(),
            Value::String(it.note_text.as_deref().unwrap_or("").to_owned()),
        );
    } else {
        for (k, v) in f {
            let is_date = lk.map_or_else(
                || zn_base::schema::is_date_field(k),
                |l| l.is_date_field(k),
            );
            let val = if is_date {
                date_for_api(v)
            } else {
                v.clone()
            };
            data.insert(k.clone(), Value::String(val));
        }
        let creators: Vec<Value> = it
            .creators
            .iter()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        data.insert("creators".to_owned(), Value::Array(creators));
    }

    let tags: Vec<Value> = it
        .tags
        .iter()
        .map(|(tag, ty)| {
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(tag.clone()));
            if *ty != 0 {
                m.insert("type".to_owned(), Value::from(*ty));
            }
            Value::Object(m)
        })
        .collect();
    data.insert("tags".to_owned(), Value::Array(tags));

    if it.parent_key.is_none() {
        let mut sorted = it.collections.clone();
        sorted.sort();
        data.insert(
            "collections".to_owned(),
            Value::Array(sorted.into_iter().map(Value::String).collect()),
        );
    }
    if it.in_publications {
        data.insert("inPublications".to_owned(), Value::Bool(true));
    }

    let mut rel_map = Map::new();
    for (pred, objs) in &it.relations {
        if objs.len() == 1 {
            rel_map.insert(pred.clone(), Value::String(objs[0].clone()));
        } else if objs.len() > 1 {
            rel_map.insert(
                pred.clone(),
                Value::Array(objs.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    data.insert("relations".to_owned(), Value::Object(rel_map));
    data.insert("dateAdded".to_owned(), Value::String(it.date_added.clone()));
    data.insert(
        "dateModified".to_owned(),
        Value::String(it.date_modified.clone()),
    );
    data
}

#[derive(Debug, Clone)]
pub struct AnnotationInput {
    pub key: String,
    pub annotation_type: i64,
    pub author_name: Option<String>,
    pub text: Option<String>,
    pub comment: Option<String>,
    pub color: Option<String>,
    pub page_label: Option<String>,
    pub sort_index: String,
    pub position: String,
    pub tags: Vec<(String, i64)>,
    pub date_modified: String,
    /// The PDF file itself has this annotation.
    pub is_external: bool,
}

pub fn build_annotation_data(a: &AnnotationInput) -> Option<Map<String, Value>> {
    let position: Value = serde_json::from_str(&a.position).ok()?;
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(a.key.clone()));
    map.insert(
        "type".to_owned(),
        Value::String(annotation_type_name(a.annotation_type)),
    );
    if let Some(color) = &a.color {
        map.insert("color".to_owned(), Value::String(color.clone()));
    }
    map.insert("sortIndex".to_owned(), Value::String(a.sort_index.clone()));
    map.insert("position".to_owned(), position);
    if let Some(text) = &a.text {
        map.insert("text".to_owned(), Value::String(text.clone()));
    }
    if let Some(comment) = &a.comment {
        map.insert("comment".to_owned(), Value::String(comment.clone()));
    }
    let tags: Vec<Value> = a
        .tags
        .iter()
        .map(|(tag, kind)| stored_tag(tag, *kind == 1))
        .collect();
    if a.is_external {
        map.insert("isExternal".to_owned(), Value::Bool(true));
    }
    map.insert("tags".to_owned(), Value::Array(tags));
    if let Some(pl) = &a.page_label {
        map.insert("pageLabel".to_owned(), Value::String(pl.clone()));
    }
    map.insert(
        "dateModified".to_owned(),
        Value::String(a.date_modified.clone()),
    );
    if let Some(an) = &a.author_name {
        map.insert("authorName".to_owned(), Value::String(an.clone()));
    }
    Some(map)
}

// ---------------------------------------------------------------------------------------------
// env.ts: portable helpers + native process/file/lock checks
// ---------------------------------------------------------------------------------------------

pub type IsRunningFn = fn() -> bool;

#[derive(Clone, Default)]
pub struct ZoteroDbOptions {
    pub data_dir: Option<String>,
    pub profiles_dir: Option<String>,
    pub is_running: Option<IsRunningFn>,
    pub library_id: Option<i64>,
    /// `None` = read from `prefs.js`, `Some(None)` = explicit null, `Some(Some(p))` = explicit path.
    pub base_attachment_path: Option<Option<String>>,
    pub keep_backups: Option<usize>,
}

pub fn parse_pref(prefs_text: &str, name: &str) -> Option<Value> {
    zn_db::files::storage::parse_pref(prefs_text, name)
}

pub fn is_busy_error_msg(msg: &str) -> bool {
    let upper = msg.to_ascii_uppercase();
    upper.contains("SQLITE_BUSY")
        || upper.contains("SQLITE_LOCKED")
        || upper.contains("DATABASE IS LOCKED")
        || upper.contains("SQLITE_CANTOPEN")
}

pub fn is_busy_error(err: &CoreError) -> bool {
    is_busy_error_msg(&err.to_string())
}

fn strip_ci_prefix_with_slash<'a>(path: &'a str, base: &str) -> Option<&'a str> {
    let mut pc = path.char_indices();
    for bc in base.chars() {
        let (_, ch) = pc.next()?;
        if !ch.to_lowercase().eq(bc.to_lowercase()) {
            return None;
        }
    }
    let rest = match pc.next() {
        Some((idx, '/')) => &path[idx + 1..],
        _ => return None,
    };
    Some(rest)
}

/// Resolved absolute path -> Zotero raw path with `'attachments:'` base-dir relativisation.
pub fn to_relative_attachment_path(path: &str, base_attachment_path: Option<&str>) -> String {
    let Some(base_raw) = base_attachment_path.filter(|s| !s.is_empty()) else {
        return path.to_owned();
    };
    if path.starts_with("attachments:") {
        return path.to_owned();
    }
    let base_norm = base_raw.replace('\\', "/");
    let base = base_norm.trim_end_matches('/');
    let p = path.replace('\\', "/");
    if let Some(rel) = strip_ci_prefix_with_slash(&p, base) {
        return format!("attachments:{rel}");
    }
    path.to_owned()
}

pub fn from_relative_attachment_path(
    raw: &str,
    base_attachment_path: Option<&str>,
) -> Option<String> {
    let Some(rel) = raw.strip_prefix("attachments:") else {
        return Some(raw.to_owned());
    };
    let base = base_attachment_path.filter(|s| !s.is_empty())?;
    Some(join_path(base, &[rel]))
}

#[cfg(not(target_arch = "wasm32"))]
pub use native_env::*;

#[cfg(not(target_arch = "wasm32"))]
mod native_env {
    use std::path::Path;
    use std::process::Command;

    use rusqlite::{Connection, OpenFlags};

    use super::*;
    use zn_base::error::CoreResult;
    use zn_db::files::storage::{ZoteroProfileInfo, list_zotero_profiles};
    use zn_base::util::platform_dirs::{DirInput, home_dir, zotero_profiles_dir};

    pub fn default_profiles_dir() -> String {
        zotero_profiles_dir(&DirInput::default())
    }

    pub fn read_zotero_pref(name: &str, profiles_dir: Option<&str>) -> Option<Value> {
        let dir = profiles_dir
            .map(str::to_owned)
            .unwrap_or_else(default_profiles_dir);
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path().join("prefs.js");
            if !p.exists() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            if let Some(v) = parse_pref(&text, name) {
                return Some(v);
            }
        }
        None
    }

    pub fn list_profiles(profiles_dir: Option<&str>) -> Vec<ZoteroProfileInfo> {
        list_zotero_profiles(profiles_dir)
    }

    pub fn find_zotero_data_dir(profiles_dir: Option<&str>) -> String {
        let dir = read_zotero_pref("extensions.zotero.dataDir", profiles_dir);
        let use_dir = read_zotero_pref("extensions.zotero.useDataDir", profiles_dir);
        if let Some(Value::String(d)) = dir
            && !d.is_empty()
            && !matches!(use_dir, Some(Value::Bool(false)))
            && Path::new(&d).join("zotero.sqlite").exists()
        {
            return d;
        }
        join_path(&home_dir(&DirInput::default()), &["Zotero"])
    }

    pub fn find_base_attachment_path(profiles_dir: Option<&str>) -> Option<String> {
        match read_zotero_pref("extensions.zotero.baseAttachmentPath", profiles_dir) {
            Some(Value::String(s)) if !s.is_empty() => Some(s),
            _ => None,
        }
    }

    /// True if any Zotero process exists. Returns `false` if the check itself cannot run.
    pub fn is_zotero_process_running() -> bool {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let Ok(out) = Command::new("tasklist")
                .args(["/FI", "IMAGENAME eq zotero.exe", "/FO", "CSV", "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            else {
                return false;
            };
            String::from_utf8_lossy(&out.stdout)
                .to_ascii_lowercase()
                .contains("\"zotero.exe\"")
        }
        #[cfg(not(target_os = "windows"))]
        {
            let Ok(out) = Command::new("pgrep")
                .args(["-xi", "zotero|zotero-bin"])
                .output()
            else {
                return false;
            };
            !String::from_utf8_lossy(&out.stdout).trim().is_empty()
        }
    }

    /// True if the SQLite file can be locked for writing right now.
    pub fn probe_writable(db_path: &str) -> bool {
        if !Path::new(db_path).exists() {
            return false;
        }
        let Ok(conn) = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        else {
            return false;
        };
        if conn
            .execute_batch("PRAGMA busy_timeout = 250; BEGIN IMMEDIATE; ROLLBACK;")
            .is_err()
        {
            return false;
        }
        true
    }

    /// Copy `zotero.sqlite` + `-wal` + `-shm` together into `dest_dir`.
    pub fn snapshot_copy(db_path: &str, dest_dir: &str) -> CoreResult<String> {
        std::fs::create_dir_all(dest_dir).map_err(|e| CoreError::Io(e.to_string()))?;
        for ext in ["", "-wal", "-shm"] {
            let src = format!("{db_path}{ext}");
            if !Path::new(&src).exists() {
                continue;
            }
            let dst = Path::new(dest_dir).join(format!("zotero.sqlite{ext}"));
            if let Err(e) = std::fs::copy(&src, &dst)
                && ext != "-shm"
            {
                return Err(CoreError::Io(e.to_string()));
            }
        }
        Ok(Path::new(dest_dir)
            .join("zotero.sqlite")
            .to_string_lossy()
            .into_owned())
    }

    pub fn mtime_ms(path: &str) -> f64 {
        let Ok(meta) = std::fs::metadata(path) else {
            return 0.0;
        };
        let Ok(mod_t) = meta.modified() else {
            return 0.0;
        };
        mod_t
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_to_multipart_and_date_for_api_round_trip() {
        let cases = [
            ("2024-04-16", "2024-04-16 2024-04-16"),
            ("2024/04/16", "2024-04-16 2024/04/16"),
            ("April 2024", "2024-04-00 April 2024"),
            ("16 April 2024", "2024-04-16 16 April 2024"),
            ("Apr 3, 2020", "2020-04-03 Apr 3, 2020"),
            ("2019", "2019-00-00 2019"),
            ("in press", "0000-00-00 in press"),
        ];
        for (raw, stored) in cases {
            assert_eq!(date_to_multipart(raw, 2026), stored);
            assert_eq!(date_for_api(stored), raw);
        }
    }

    #[test]
    fn build_item_data_strips_multipart_for_all_schema_date_fields_only() {
        let mut fields = BTreeMap::new();
        fields.insert("title".to_owned(), "Patent & Case".to_owned());
        fields.insert("dateDecided".to_owned(), "2016-05-17 May 17, 2016".to_owned());
        fields.insert("dateEnacted".to_owned(), "1998-00-00 1998".to_owned());
        fields.insert("issueDate".to_owned(), "2021-06-15 June 15, 2021".to_owned());
        fields.insert("filingDate".to_owned(), "2019-01-10 2019-01-10".to_owned());
        fields.insert("originalDate".to_owned(), "1859-00-00 1859".to_owned());
        fields.insert("priorityDate".to_owned(), "2018-05-01 May 1, 2018".to_owned());
        fields.insert("accessDate".to_owned(), "2024-04-16 12:34:56".to_owned());

        let input = ItemInput {
            key: "PATENT01".to_owned(),
            version: 1,
            item_type: "patent".to_owned(),
            parent_key: None,
            fields,
            creators: Vec::new(),
            tags: Vec::new(),
            collections: Vec::new(),
            relations: BTreeMap::new(),
            date_added: "2024-01-01T00:00:00Z".to_owned(),
            date_modified: "2024-01-01T00:00:00Z".to_owned(),
            note_text: None,
            in_publications: false,
            attachment: None,
        };
        let data = build_item_data(&input);
        assert_eq!(data["dateDecided"], "May 17, 2016");
        assert_eq!(data["dateEnacted"], "1998");
        assert_eq!(data["issueDate"], "June 15, 2021");
        assert_eq!(data["filingDate"], "2019-01-10");
        assert_eq!(data["originalDate"], "1859");
        assert_eq!(data["priorityDate"], "May 1, 2018");
        assert_eq!(data["accessDate"], "2024-04-16 12:34:56");

        // Plain Zotero 10 values without multipart prefix still read verbatim.
        let mut z10_fields = BTreeMap::new();
        z10_fields.insert("originalDate".to_owned(), "1859".to_owned());
        z10_fields.insert("priorityDate".to_owned(), "May 1, 2018".to_owned());
        let z10 = build_item_data(&ItemInput {
            fields: z10_fields,
            ..input
        });
        assert_eq!(z10["originalDate"], "1859");
        assert_eq!(z10["priorityDate"], "May 1, 2018");
    }

    #[test]
    fn note_to_title_strips_tags_entities_and_keeps_first_line() {
        assert_eq!(
            note_to_title("<div class=\"zotero-note znv1\"><p>Hello &amp; welcome</p><p>second</p></div>"),
            "Hello & welcome"
        );
        assert_eq!(note_to_title("<p>a<br/>b</p>"), "a b");
        assert_eq!(note_to_title(&format!("<p>{}</p>", "x".repeat(300))).len(), 120);
        assert_eq!(
            note_to_title("<div>\n  <p>Line 1</p>\n</div>"),
            "Line 1"
        );
        assert_eq!(note_to_title("&#x1F600; &#99999999;"), "😀 \u{FFFD}");
    }

    #[test]
    fn wrap_note_and_clean_note() {
        assert_eq!(
            wrap_note("<p>x</p>"),
            "<div class=\"zotero-note znv1\"><p>x</p></div>"
        );
        assert_eq!(
            wrap_note(&wrap_note("<p>x</p>")),
            "<div class=\"zotero-note znv1\"><p>x</p></div>"
        );
        assert_eq!(clean_note("  a\u{0001}b "), "ab");
    }

    #[test]
    fn normalize_for_search_storage_parity() {
        assert_eq!(normalize_for_search_storage(Some("Plain Title")), None);
        assert_eq!(
            normalize_for_search_storage(Some("Séance")).as_deref(),
            Some("seance")
        );
        assert_eq!(
            normalize_for_search_storage(Some("Straße")).as_deref(),
            Some("strasse")
        );
        assert_eq!(
            normalize_for_search_storage(Some("<i>Øresund</i>")).as_deref(),
            Some("oresund")
        );
        assert_eq!(
            normalize_for_search_storage(Some("<span class=\"nocase\">CPU</span>")).as_deref(),
            Some("cpu")
        );
    }

    #[test]
    fn valid_file_name_parity() {
        assert_eq!(valid_file_name("a/b:c*d?.pdf"), "abcd.pdf");
        assert_eq!(valid_file_name(".hidden"), "hidden");
        assert_eq!(valid_file_name(".."), "_");
        assert_eq!(valid_file_name(""), "_");
        assert_eq!(valid_file_name("hello\t\nworld.pdf"), "hello world.pdf");
    }

    #[test]
    fn iso_to_sql_and_parse_iso_ms() {
        assert_eq!(
            iso_to_sql(Some("2026-05-27T21:24:45Z")).as_deref(),
            Some("2026-05-27 21:24:45")
        );
        assert_eq!(
            iso_to_sql(Some("2026-05-27T21:24:45.789Z")).as_deref(),
            Some("2026-05-27 21:24:45")
        );
        assert_eq!(
            iso_to_sql(Some("2026-05-27 21:24:45")).as_deref(),
            Some("2026-05-27 21:24:45")
        );
        assert_eq!(
            iso_to_sql(Some("2026-05-27T23:30:00+02:00")).as_deref(),
            Some("2026-05-27 21:30:00")
        );
        assert_eq!(iso_to_sql(Some("not-a-date")), None);
        assert_eq!(to_iso(Some("2026-05-27 21:24:45")), "2026-05-27T21:24:45Z");
        assert_eq!(to_iso(None), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn relative_attachment_paths() {
        assert_eq!(
            to_relative_attachment_path("C:\\Base\\Sub\\a.pdf", Some("C:\\base\\")),
            "attachments:Sub/a.pdf"
        );
        assert_eq!(
            to_relative_attachment_path("attachments:Sub/a.pdf", Some("C:\\base")),
            "attachments:Sub/a.pdf"
        );
        assert_eq!(
            from_relative_attachment_path("attachments:Sub/a.pdf", Some("/base")),
            Some(join_path("/base", &["Sub/a.pdf"]))
        );
        assert_eq!(from_relative_attachment_path("attachments:a.pdf", None), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn probe_writable_detects_lock() {
        use zn_db::db::rusqlite_backend::RusqliteBackend;
        use zn_base::traits::SqlBackend;
        let dir = std::env::temp_dir().join(format!("zn-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("zotero.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        {
            let b = RusqliteBackend::open_file(&db_str).unwrap();
            b.execute_batch("CREATE TABLE libraries(libraryID INTEGER PRIMARY KEY); INSERT INTO libraries VALUES(1);")
                .unwrap();
        }
        assert!(probe_writable(&db_str));
        let other = RusqliteBackend::open_file(&db_str).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(!probe_writable(&db_str));
        other.execute_batch("ROLLBACK").unwrap();
        drop(other);
        assert!(probe_writable(&db_str));
        let _ = std::fs::remove_dir_all(&dir);
    }

    include!("names_parity_tests.rs");
}
