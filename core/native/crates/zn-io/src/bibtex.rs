use std::collections::{HashMap, HashSet};

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, attachment_from_raw, creator_type_for,
    get_schema, has_field, month_num, normalize_attachment_mime, normalize_date, parse_name, parse_u32_digits,
    strip_doi_prefix, text_to_note_html, write_json_str, write_parsed_item_full_json,
};
use super::latex::{from_latex, from_latex_verbatim};
use super::xml::parse_xml_str;

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct BibRecord {
    rec_type: String,
    key: String,
    fields: HashMap<String, String>,
}

fn is_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn skip_ws(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    while pos < b.len() {
        if b[pos] < 0x80 {
            if matches!(b[pos], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                pos += 1;
            } else {
                break;
            }
        } else {
            let Some(ch) = s[pos..].chars().next() else {
                break;
            };
            if is_ws(ch) {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    pos
}

/// [`skip_ws`] plus `%` comments, which run to the end of their line. For use between the parts
/// of an entry only: inside braces and quotes `%` is ordinary text.
fn skip_ws_and_comments(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    loop {
        pos = skip_ws(s, pos);
        if b.get(pos) != Some(&b'%') {
            return pos;
        }
        pos = memchr::memchr(b'\n', &b[pos..]).map_or(b.len(), |nl| pos + nl + 1);
    }
}

fn read_braced<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let start = *pos + 1;
    let mut i = *pos;
    while i < b.len() {
        let Some(rel) = memchr::memchr3(b'\\', b'{', b'}', &b[i..]) else {
            break;
        };
        let hit = i + rel;
        match b[hit] {
            b'\\' => {
                if hit + 1 < b.len() {
                    let ch_len = s[hit + 1..].chars().next().map_or(1, char::len_utf8);
                    i = hit + 1 + ch_len;
                } else {
                    break;
                }
            }
            b'{' => {
                depth += 1;
                i = hit + 1;
            }
            _ => {
                depth -= 1;
                if depth == 0 {
                    *pos = hit + 1;
                    return Ok(&s[start..hit]);
                }
                i = hit + 1;
            }
        }
    }
    *pos = b.len();
    Err("unbalanced braces".to_owned())
}

fn read_quoted<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
    let b = s.as_bytes();
    let mut depth = 0usize;
    let start = *pos + 1;
    let mut i = *pos + 1;
    while i < b.len() {
        let rel = if depth == 0 {
            memchr::memchr3(b'\\', b'{', b'"', &b[i..])
        } else {
            memchr::memchr3(b'\\', b'{', b'}', &b[i..])
        };
        let Some(rel) = rel else {
            break;
        };
        let hit = i + rel;
        match b[hit] {
            b'\\' => {
                if hit + 1 < b.len() {
                    let ch_len = s[hit + 1..].chars().next().map_or(1, char::len_utf8);
                    i = hit + 1 + ch_len;
                } else {
                    break;
                }
            }
            b'{' => {
                depth += 1;
                i = hit + 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i = hit + 1;
            }
            _ => {
                *pos = hit + 1;
                return Ok(&s[start..hit]);
            }
        }
    }
    *pos = b.len();
    Err("unterminated string".to_owned())
}

fn read_value(s: &str, pos: &mut usize, end: u8, macros: &HashMap<String, String>) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = String::new();
    loop {
        *pos = skip_ws_and_comments(s, *pos);
        if *pos >= b.len() {
            return Err("unexpected end of input".to_owned());
        }
        let c = b[*pos];
        if c == b'{' {
            out.push_str(read_braced(s, pos)?);
        } else if c == b'"' {
            out.push_str(read_quoted(s, pos)?);
        } else {
            let start = *pos;
            let limit = (start + 200).min(b.len());
            let mut p = start;
            while p < limit {
                if b[p] < 0x80 {
                    if matches!(
                        b[p],
                        b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | b',' | b'#' | b'{' | b'}' | b'(' | b')' | b'"' | b'='
                    ) {
                        break;
                    }
                    p += 1;
                } else {
                    let Some(ch) = s[p..].chars().next() else {
                        break;
                    };
                    if is_ws(ch) {
                        break;
                    }
                    p += ch.len_utf8();
                }
            }
            if p == start {
                if let Some(ch) = s[*pos..].chars().next() {
                    return Err(format!("unexpected \"{}\"", ch));
                }
                return Err("unexpected end of input".to_owned());
            }
            let tok = &s[start..p];
            *pos = p;
            if let Some(m) = macros.get(&tok.to_ascii_lowercase()) {
                out.push_str(m);
            } else {
                out.push_str(tok);
            }
        }
        *pos = skip_ws_and_comments(s, *pos);
        if *pos < b.len() && b[*pos] == b'#' {
            *pos += 1;
            continue;
        }
        if *pos < b.len() && (b[*pos] == b',' || b[*pos] == end) {
            return Ok(out);
        }
        let got = if *pos < b.len() {
            s[*pos..]
                .chars()
                .next()
                .map_or_else(|| "end".to_owned(), |c| c.to_string())
        } else {
            "end".to_owned()
        };
        return Err(format!("unexpected \"{}\" after value", got));
    }
}

fn find_next_entry_start(s: &str, from: usize) -> Option<usize> {
    // \n\s*@[A-Za-z]+\s*[{(]
    let b = s.as_bytes();
    let mut i = from;
    while i < b.len() {
        let rel = memchr::memchr(b'\n', &b[i..])?;
        let nl = i + rel;
        let mut p = skip_ws(s, nl + 1);
        if p < b.len() && b[p] == b'@' {
            p += 1;
            let a_start = p;
            while p < b.len() && b[p].is_ascii_alphabetic() {
                p += 1;
            }
            if p > a_start {
                p = skip_ws(s, p);
                if p < b.len() && (b[p] == b'{' || b[p] == b'(') {
                    return Some(nl);
                }
            }
        }
        i = nl + 1;
    }
    None
}

fn parse_bib_records_with_comments(text: &str) -> (Vec<BibRecord>, Vec<String>, Vec<String>) {
    let mut records: Vec<BibRecord> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut comments: Vec<String> = Vec::new();
    let mut macros: HashMap<String, String> = HashMap::from([
        ("jan".into(), "January".into()),
        ("feb".into(), "February".into()),
        ("mar".into(), "March".into()),
        ("apr".into(), "April".into()),
        ("may".into(), "May".into()),
        ("jun".into(), "June".into()),
        ("jul".into(), "July".into()),
        ("aug".into(), "August".into()),
        ("sep".into(), "September".into()),
        ("oct".into(), "October".into()),
        ("nov".into(), "November".into()),
        ("dec".into(), "December".into()),
    ]);

    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut unbalanced_errors = 0usize;

    while i < n {
        let Some(rel_at) = memchr::memchr(b'@', &b[i..]) else {
            break;
        };
        let at = i + rel_at;
        i = at + 1;
        let ws1 = skip_ws(text, i);
        let t_start = ws1;
        let mut p = t_start;
        while p < n && b[p].is_ascii_alphabetic() {
            p += 1;
        }
        if p == t_start || p - i > 64 {
            continue;
        }
        let rec_type = text[t_start..p].to_ascii_lowercase();
        i = skip_ws(text, p);
        if i >= n || (b[i] != b'{' && b[i] != b'(') {
            continue;
        }
        let open = b[i];
        let end = if open == b'(' { b')' } else { b'}' };

        let res: Result<(), String> = (|| {
            if rec_type == "comment" || rec_type == "preamble" {
                if open == b'{' {
                    let body = read_braced(text, &mut i)?;
                    if rec_type == "comment" {
                        comments.push(body.to_owned());
                    }
                }
                return Ok(());
            }
            i += 1;
            if rec_type == "string" {
                i = skip_ws(text, i);
                let nm_start = i;
                let limit = (i + 100).min(n);
                while i < limit && !b[i].is_ascii_whitespace() && b[i] != b'=' {
                    // advance by whole chars so `i` always stays on a boundary
                    i += if b[i] < 0x80 { 1 } else { text[i..].chars().next().map_or(1, char::len_utf8) };
                }
                if i == nm_start {
                    return Err("bad @string".to_owned());
                }
                let nm = text[nm_start..i].to_ascii_lowercase();
                i = skip_ws(text, i);
                if i >= n || b[i] != b'=' {
                    return Err("bad @string".to_owned());
                }
                i += 1;
                let val = read_value(text, &mut i, end, &macros)?;
                macros.insert(nm, val);
                i = skip_ws(text, i);
                if i < n && b[i] == end {
                    i += 1;
                }
                return Ok(());
            }

            i = skip_ws_and_comments(text, i);
            let k_start = i;
            let k_lim = (i + 300).min(n);
            while i < k_lim {
                if b[i] < 0x80 {
                    if matches!(
                        b[i],
                        b',' | b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | b'{' | b'}' | b'(' | b')' | b'"' | b'='
                    ) {
                        break;
                    }
                    i += 1;
                } else {
                    let Some(ch) = text[i..].chars().next() else {
                        break;
                    };
                    if is_ws(ch) {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            let key = text[k_start..i].to_owned();
            i = skip_ws_and_comments(text, i);
            if i < n && b[i] == b',' {
                i += 1;
            }
            let mut fields: HashMap<String, String> = HashMap::new();
            loop {
                i = skip_ws_and_comments(text, i);
                while i < n && b[i] == b',' {
                    i += 1;
                    i = skip_ws_and_comments(text, i);
                }
                if i >= n {
                    return Err(format!(
                        "entry {} is not closed",
                        if key.is_empty() { "(no key)" } else { &key }
                    ));
                }
                if b[i] == end {
                    i += 1;
                    break;
                }
                let f_start = i;
                let f_lim = (i + 100).min(n);
                while i < f_lim {
                    if b[i] < 0x80 {
                        if matches!(
                            b[i],
                            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | b'=' | b',' | b'{' | b'}' | b'(' | b')' | b'"'
                        ) {
                            break;
                        }
                        i += 1;
                    } else {
                        let Some(ch) = text[i..].chars().next() else {
                            break;
                        };
                        if is_ws(ch) {
                            break;
                        }
                        i += ch.len_utf8();
                    }
                }
                if i == f_start {
                    return Err(format!("bad field in {}", key));
                }
                let raw_fname = &text[f_start..i];
                i = skip_ws_and_comments(text, i);
                if i >= n || b[i] != b'=' {
                    return Err(format!("missing \"=\" after {} in {}", raw_fname, key));
                }
                i += 1;
                let v = read_value(text, &mut i, end, &macros)?;
                let name = raw_fname.to_ascii_lowercase();
                fields.entry(name).or_insert(v);
                i = skip_ws(text, i);
                if i < n && b[i] == b',' {
                    i += 1;
                }
            }
            records.push(BibRecord { rec_type, key, fields });
            Ok(())
        })();

        if let Err(msg) = res {
            // Each unbalanced-brace failure rescans to EOF; bound the total work.
            if msg == "unbalanced braces" {
                unbalanced_errors += 1;
            }
            let mut ci = i.min(n);
            while !text.is_char_boundary(ci) {
                ci -= 1;
            }
            let utf16_pos = text[..ci].encode_utf16().count();
            errors.push(format!("{} (near character {})", msg, utf16_pos));
            if unbalanced_errors > 64 {
                errors.push("too many unbalanced braces; stopped parsing".to_owned());
                break;
            }
            if let Some(nx) = find_next_entry_start(text, at + 1) {
                i = nx;
            } else {
                break;
            }
        }
    }

    (records, errors, comments)
}

#[cfg(test)]
fn parse_bib_records(text: &str) -> (Vec<BibRecord>, Vec<String>) {
    let (records, errors, _comments) = parse_bib_records_with_comments(text);
    (records, errors)
}

fn split_and(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
        }
        if depth == 0 && is_ws(ch) {
            let ws1 = skip_ws(s, i);
            if ws1 + 3 <= b.len() && b[ws1..ws1 + 3].eq_ignore_ascii_case(b"and") {
                let ws2 = skip_ws(s, ws1 + 3);
                if ws2 > ws1 + 3 {
                    let t = cur.trim();
                    if !t.is_empty() {
                        out.push(t.to_owned());
                    }
                    cur.clear();
                    i = ws2;
                    continue;
                }
            }
        }
        cur.push(ch);
        i += ch.len_utf8();
    }
    let t = cur.trim();
    if !t.is_empty() {
        out.push(t.to_owned());
    }
    out
}

fn top_level_comma_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

fn is_one_braced_group(s: &str) -> bool {
    if !s.starts_with('{') || !s.ends_with('}') {
        return false;
    }
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == b'{' {
            depth += 1;
        } else if b[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return i == b.len() - 1;
            }
        }
        i += 1;
    }
    false
}

fn bib_names(raw: &str, creator_type: &str) -> Vec<CreatorEntry> {
    let mut out = Vec::new();
    for name in split_and(raw) {
        let t = name.trim();
        if is_one_braced_group(t) {
            let lit = from_latex(&t[1..t.len() - 1]);
            if !lit.is_empty() {
                out.push(CreatorEntry::Single {
                    creator_type: creator_type.to_owned(),
                    name: lit,
                });
            }
            continue;
        }
        let parts: Vec<String> = top_level_comma_split(t).into_iter().map(|p| from_latex(&p)).collect();
        if let Some(c) = parse_name(&parts.join(", "), creator_type) {
            out.push(c);
        }
    }
    out
}

fn bib_type_map(ty: &str) -> &'static str {
    match ty {
        "article" | "suppperiodical" | "review" => "journalArticle",
        "book" | "booklet" | "proceedings" | "mvproceedings" | "collection" | "mvbook" | "mvcollection" => "book",
        "inbook" | "incollection" | "bookinbook" | "suppbook" | "suppcollection" => "bookSection",
        "inproceedings" | "conference" => "conferencePaper",
        "phdthesis" | "mastersthesis" | "thesis" => "thesis",
        "techreport" | "report" | "manual" => "report",
        "online" | "electronic" | "www" => "webpage",
        "unpublished" => "manuscript",
        "patent" => "patent",
        "software" => "computerProgram",
        "dataset" => "dataset",
        "periodical" => "magazineArticle",
        "standard" => "standard",
        _ => "document",
    }
}

fn clean(raw: Option<&String>) -> String {
    raw.map(|s| from_latex(s)).unwrap_or_default()
}

fn bib_date(f: &HashMap<String, String>) -> String {
    if let Some(d) = f.get("date") {
        if !d.is_empty() {
            return normalize_date(&from_latex(d));
        }
    }
    let year = clean(f.get("year"));
    if year.is_empty() {
        return String::new();
    }
    let mo = f.get("month").and_then(|m| month_num(&from_latex(m)));
    let day = f.get("day").and_then(|d| {
        let dt = d.trim();
        if (1..=2).contains(&dt.len()) {
            parse_u32_digits(dt)
        } else {
            None
        }
    });
    if let Some(m) = mo {
        if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) {
            let combined = match day {
                Some(d) => format!("{}-{}-{}", year, m, d),
                None => format!("{}-{}", year, m),
            };
            return normalize_date(&combined);
        }
    }
    year
}

fn has_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("http://") || lower.contains("https://")
}

fn extract_http_url(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let idx = lower.find("https://").or_else(|| lower.find("http://"))?;
    let mut end = idx;
    let b = s.as_bytes();
    while end < b.len() && !b[end].is_ascii_whitespace() {
        end += 1;
    }
    Some(s[idx..end].trim_end_matches(|c: char| c == '}' || c.is_whitespace()).to_owned())
}

struct ParsedBibMetadata {
    /// JabRef group name -> full hierarchical collection path (e.g. "ML" -> ["Research", "ML"]).
    jabref_group_paths: HashMap<String, Vec<String>>,
    /// Citation key -> collection paths (from BibDesk Static Groups or legacy JabRef ExplicitGroup).
    key_collections: HashMap<String, Vec<Vec<String>>>,
}

/// Split `s` on unescaped `sep`, unescaping `\\`, `\<sep>`, `\:`, `\,`.
/// Backslashes before other characters are preserved literally (useful for Windows paths).
fn split_escaped(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek()
                && (next == '\\' || next == sep || next == ':' || next == ';' || next == ',')
            {
                cur.push(next);
                chars.next();
                continue;
            }
            cur.push(ch);
        } else if ch == sep {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

/// Split a single BibTeX `file` entry on unescaped `:`, keeping Windows drive letters (`C:/`, `C:\`)
/// and URL schemes (`http://`, `https://`, `ftp://`, `file://`, `internal-pdf://`) intact.
fn split_file_entry_colons(entry: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let b = entry.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if i + 1 < b.len() && matches!(b[i + 1], b':' | b';' | b'\\') {
                cur.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            cur.push('\\');
            i += 1;
            continue;
        }
        if b[i] == b':' {
            let trimmed_cur = cur.trim_start();
            // Keep Windows drive letter like C:/ or C:\
            let is_win_drive = trimmed_cur.len() == 1
                && trimmed_cur.as_bytes()[0].is_ascii_alphabetic()
                && i + 1 < b.len()
                && matches!(b[i + 1], b'/' | b'\\');
            // Keep URL scheme like http://, https://, ftp://, file://, internal-pdf://
            let is_url_scheme = i + 2 < b.len()
                && b[i + 1] == b'/'
                && b[i + 2] == b'/'
                && (trimmed_cur.eq_ignore_ascii_case("http")
                    || trimmed_cur.eq_ignore_ascii_case("https")
                    || trimmed_cur.eq_ignore_ascii_case("ftp")
                    || trimmed_cur.eq_ignore_ascii_case("file")
                    || trimmed_cur.eq_ignore_ascii_case("internal-pdf"));
            if is_win_drive || is_url_scheme {
                cur.push(':');
                i += 1;
                continue;
            }
            out.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        let ch = entry[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    out.push(cur);
    out
}

fn looks_like_file_type_token(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.eq_ignore_ascii_case("url") || t.eq_ignore_ascii_case("web") {
        return true;
    }
    if t.contains('/') && !t.contains('\\') && !t.contains(' ') {
        let lower = t.to_ascii_lowercase();
        if lower.starts_with("application/")
            || lower.starts_with("text/")
            || lower.starts_with("image/")
            || lower.starts_with("audio/")
            || lower.starts_with("video/")
        {
            return true;
        }
    }
    normalize_attachment_mime(t).is_some()
}

/// Parse BibTeX `file` field (JabRef/Zotero/Mendeley `Desc:path:TYPE;...`, escaped `\:` and `\;`,
/// or plain paths/URLs).
fn parse_bibtex_file_field(raw: &str) -> Vec<AttachmentEntry> {
    let mut attachments = Vec::new();
    // Split entries on unescaped ';', keeping '\:' and '\\' intact for the inner colon splitter.
    let mut entries = Vec::new();
    let mut cur = String::new();
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            if b[i + 1] == b';' {
                cur.push(';');
                i += 2;
                continue;
            }
            // Preserve \: and \\ for the inner colon pass so we can distinguish escaped colons.
            if matches!(b[i + 1], b':' | b'\\') {
                cur.push('\\');
                cur.push(b[i + 1] as char);
                i += 2;
                continue;
            }
        }
        if b[i] == b';' {
            entries.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    entries.push(cur);

    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts = split_file_entry_colons(trimmed);
        let (title, path_or_url, mime_raw) = match parts.len() {
            0 => continue,
            1 => (None, parts[0].trim().to_owned(), None),
            2 => {
                if looks_like_file_type_token(&parts[1]) {
                    (None, parts[0].trim().to_owned(), Some(parts[1].trim().to_owned()))
                } else {
                    (
                        Some(parts[0].trim().to_owned()),
                        parts[1].trim().to_owned(),
                        None,
                    )
                }
            }
            _ => {
                let title = parts[0].trim().to_owned();
                let mime = parts.last().unwrap().trim().to_owned();
                let path = parts[1..parts.len() - 1].join(":");
                (
                    if title.is_empty() { None } else { Some(title) },
                    path.trim().to_owned(),
                    if mime.is_empty() { None } else { Some(mime) },
                )
            }
        };
        if let Some(att) = attachment_from_raw(&path_or_url, title, mime_raw) {
            attachments.push(att);
        }
    }
    attachments
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let (chunks, rem) = vals.as_chunks::<4>();
    for c in chunks {
        let n = ((c[0] as u32) << 18) | ((c[1] as u32) << 12) | ((c[2] as u32) << 6) | (c[3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    match rem.len() {
        0 => {}
        2 => {
            let n = ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        3 => {
            let n = ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12) | ((rem[2] as u32) << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => return None,
    }
    Some(out)
}

fn read_be_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | (b as u64);
    }
    Some(v)
}

fn bplist_read_len(data: &[u8], pos: usize, info: u8) -> Option<(usize, usize)> {
    if info < 0x0f {
        return Some((info as usize, pos));
    }
    let marker = *data.get(pos)?;
    if (marker & 0xf0) != 0x10 {
        return None;
    }
    let exp = (marker & 0x0f) as u32;
    if exp > 3 {
        return None;
    }
    let nbytes = 1usize << exp;
    let slice = data.get(pos + 1..pos + 1 + nbytes)?;
    let len = usize::try_from(read_be_uint(slice)?).ok()?;
    Some((len, pos + 1 + nbytes))
}

fn bplist_read_string(data: &[u8], offsets: &[usize], idx: usize) -> Option<String> {
    let pos = *offsets.get(idx)?;
    let marker = *data.get(pos)?;
    let kind = marker >> 4;
    let info = marker & 0x0f;
    match kind {
        0x5 => {
            let (len, start) = bplist_read_len(data, pos + 1, info)?;
            let end = start.checked_add(len)?;
            let slice = data.get(start..end)?;
            Some(String::from_utf8_lossy(slice).into_owned())
        }
        0x6 => {
            let (len_u16, start) = bplist_read_len(data, pos + 1, info)?;
            let byte_len = len_u16.checked_mul(2)?;
            let end = start.checked_add(byte_len)?;
            let slice = data.get(start..end)?;
            let units: Vec<u16> = slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

fn bplist_read_uid(data: &[u8], offsets: &[usize], idx: usize) -> Option<usize> {
    let pos = *offsets.get(idx)?;
    let marker = *data.get(pos)?;
    if (marker >> 4) != 0x8 {
        return None;
    }
    let nbytes = ((marker & 0x0f) as usize) + 1;
    if nbytes > 8 {
        return None;
    }
    let slice = data.get(pos + 1..pos + 1 + nbytes)?;
    usize::try_from(read_be_uint(slice)?).ok()
}

fn bplist_read_array(data: &[u8], offsets: &[usize], ref_size: usize, idx: usize) -> Option<Vec<usize>> {
    let pos = *offsets.get(idx)?;
    let marker = *data.get(pos)?;
    if (marker >> 4) != 0xA {
        return None;
    }
    let (count, start) = bplist_read_len(data, pos + 1, marker & 0x0f)?;
    if count > offsets.len() {
        return None;
    }
    let total = count.checked_mul(ref_size)?;
    let end = start.checked_add(total)?;
    if end > data.len() {
        return None;
    }
    let mut items = Vec::with_capacity(count);
    for k in 0..count {
        let s = start + k * ref_size;
        let r = usize::try_from(read_be_uint(&data[s..s + ref_size])?).ok()?;
        items.push(r);
    }
    Some(items)
}

fn bplist_read_dict(data: &[u8], offsets: &[usize], ref_size: usize, idx: usize) -> Option<Vec<(usize, usize)>> {
    let pos = *offsets.get(idx)?;
    let marker = *data.get(pos)?;
    if (marker >> 4) != 0xD {
        return None;
    }
    let (count, start) = bplist_read_len(data, pos + 1, marker & 0x0f)?;
    if count > offsets.len() {
        return None;
    }
    let half = count.checked_mul(ref_size)?;
    let vals_start = start.checked_add(half)?;
    let end = vals_start.checked_add(half)?;
    if end > data.len() {
        return None;
    }
    let mut pairs = Vec::with_capacity(count);
    for k in 0..count {
        let ks = start + k * ref_size;
        let vs = vals_start + k * ref_size;
        let kr = usize::try_from(read_be_uint(&data[ks..ks + ref_size])?).ok()?;
        let vr = usize::try_from(read_be_uint(&data[vs..vs + ref_size])?).ok()?;
        pairs.push((kr, vr));
    }
    Some(pairs)
}

/// Clean-room pure-Rust extractor for the `relativePath` string inside a BibDesk `Bdsk-File-N`
/// base64-encoded binary plist (`bplist00` / `NSKeyedArchiver`) or XML plist.
fn extract_bdsk_file_relative_path(base64_raw: &str) -> Option<String> {
    let bytes = decode_base64(base64_raw)?;
    if bytes.starts_with(b"<?xml") || bytes.starts_with(b"<plist") {
        let xml = std::str::from_utf8(&bytes).ok()?;
        let doc = parse_xml_str(xml);
        for dict_id in doc.descendants_named_ids(0, "dict") {
            let mut want_rel = false;
            for &cid in doc.node_children(dict_id) {
                let name = doc.node_local_str(cid);
                if name == "key" {
                    want_rel = doc.text_of_id(cid) == "relativePath";
                } else {
                    if want_rel && name == "string" {
                        let s = doc.text_of_id(cid);
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                    want_rel = false;
                }
            }
        }
        return None;
    }
    if bytes.len() < 40 || !bytes.starts_with(b"bplist0") {
        return None;
    }
    let trailer = bytes.len() - 32;
    let offset_int_size = bytes[trailer + 6] as usize;
    let object_ref_size = bytes[trailer + 7] as usize;
    if !matches!(offset_int_size, 1 | 2 | 4 | 8) || !matches!(object_ref_size, 1 | 2 | 4 | 8) {
        return None;
    }
    let num_objects = usize::try_from(read_be_uint(&bytes[trailer + 8..trailer + 16])?).ok()?;
    let top_object = usize::try_from(read_be_uint(&bytes[trailer + 16..trailer + 24])?).ok()?;
    let offset_table_offset = usize::try_from(read_be_uint(&bytes[trailer + 24..trailer + 32])?).ok()?;
    if num_objects == 0 || num_objects > 100_000 || top_object >= num_objects || offset_table_offset < 8 {
        return None;
    }
    let table_len = num_objects.checked_mul(offset_int_size)?;
    if offset_table_offset.checked_add(table_len)? > trailer {
        return None;
    }
    let mut offsets = Vec::with_capacity(num_objects);
    for k in 0..num_objects {
        let s = offset_table_offset + k * offset_int_size;
        let off = usize::try_from(read_be_uint(&bytes[s..s + offset_int_size])?).ok()?;
        if off < 8 || off >= offset_table_offset {
            return None;
        }
        offsets.push(off);
    }

    let top_dict = bplist_read_dict(&bytes, &offsets, object_ref_size, top_object)?;
    let objects_arr = top_dict.iter().find_map(|&(kr, vr)| {
        if bplist_read_string(&bytes, &offsets, kr).as_deref() == Some("$objects") {
            bplist_read_array(&bytes, &offsets, object_ref_size, vr)
        } else {
            None
        }
    });

    let resolve_val = |vr: usize, objs: Option<&[usize]>| -> Option<String> {
        if let Some(s) = bplist_read_string(&bytes, &offsets, vr)
            && !s.is_empty()
            && s != "$null"
        {
            return Some(s);
        }
        if let Some(objs) = objs
            && let Some(uid) = bplist_read_uid(&bytes, &offsets, vr)
            && let Some(&target_ref) = objs.get(uid)
            && let Some(s) = bplist_read_string(&bytes, &offsets, target_ref)
            && !s.is_empty()
            && s != "$null"
        {
            return Some(s);
        }
        None
    };

    // 1. Direct key in top-level dict (plain plist or flat archive)
    for &(kr, vr) in &top_dict {
        if bplist_read_string(&bytes, &offsets, kr).as_deref() == Some("relativePath")
            && let Some(path) = resolve_val(vr, objects_arr.as_deref())
        {
            return Some(path);
        }
    }

    // 2. NSKeyedArchiver `$objects` dicts
    if let Some(objs) = objects_arr.as_deref() {
        for &obj_ref in objs {
            if let Some(dict) = bplist_read_dict(&bytes, &offsets, object_ref_size, obj_ref) {
                for &(kr, vr) in &dict {
                    if bplist_read_string(&bytes, &offsets, kr).as_deref() == Some("relativePath")
                        && let Some(path) = resolve_val(vr, Some(objs))
                    {
                        return Some(path);
                    }
                }
            }
        }
    }

    None
}

fn parse_jabref_grouping_comment(body: &str, valid_keys: &HashSet<&str>, meta: &mut ParsedBibMetadata) {
    let trimmed = body.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(after_meta) = lower.strip_prefix("jabref-meta:") else {
        return;
    };
    let rest = &trimmed["jabref-meta:".len()..];
    let rest_trim = rest.trim_start();
    let rest_lower = after_meta.trim_start();
    let payload = if rest_lower.starts_with("grouping:") {
        &rest_trim["grouping:".len()..]
    } else if rest_lower.starts_with("groupstree:") {
        &rest_trim["groupstree:".len()..]
    } else {
        return;
    };

    // JabRef ends each group definition with an unescaped ';' and escapes internal ';' as '\;'.
    // Splitting on unescaped ';' unescapes one layer, leaving internal fields separated by ';'.
    let raw_nodes = split_escaped(payload, ';');
    let mut stack: Vec<(usize, String)> = Vec::new();

    for raw_node in raw_nodes {
        // Rejoin JabRef line-wrapped continuations.
        let compact: String = raw_node.chars().filter(|&c| c != '\r' && c != '\n').collect();
        let node = compact.trim();
        if node.is_empty() {
            continue;
        }
        let digit_end = node.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_end == 0 {
            continue;
        }
        let Ok(level) = node[..digit_end].parse::<usize>() else {
            continue;
        };
        let after_level = node[digit_end..].trim_start();
        let Some((group_type, rest_fields)) = after_level.split_once(':') else {
            continue;
        };
        let fields = split_escaped(rest_fields, ';');
        let name = fields.first().map(|s| s.trim()).unwrap_or("");

        if group_type.eq_ignore_ascii_case("AllEntriesGroup") {
            stack.clear();
            continue;
        }
        if name.is_empty() {
            continue;
        }

        while stack.last().is_some_and(|(lvl, _)| *lvl >= level) {
            stack.pop();
        }
        stack.push((level, name.to_owned()));
        let path: Vec<String> = stack.iter().map(|(_, n)| n.clone()).collect();
        meta.jabref_group_paths.entry(name.to_owned()).or_insert_with(|| path.clone());

        // Legacy JabRef ExplicitGroup lists citekeys in fields[2..].
        if group_type.eq_ignore_ascii_case("ExplicitGroup") && fields.len() > 2 {
            for candidate in &fields[2..] {
                let key = candidate.trim();
                if !key.is_empty() && valid_keys.contains(key) {
                    let list = meta.key_collections.entry(key.to_owned()).or_default();
                    if !list.contains(&path) {
                        list.push(path.clone());
                    }
                }
            }
        }
    }
}

fn parse_bibdesk_static_groups_comment(body: &str, meta: &mut ParsedBibMetadata) {
    let trimmed = body.trim();
    let Some(rest) = trimmed.strip_prefix("BibDesk Static Groups") else {
        return;
    };
    let rest = rest.trim();
    let inner = rest
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(rest)
        .trim();
    if !inner.contains("<plist") {
        return;
    }
    let doc = parse_xml_str(inner);
    for dict_id in doc.descendants_named_ids(0, "dict") {
        let mut group_name = String::new();
        let mut keys_raw = String::new();
        let mut cur_key: Option<String> = None;
        for &cid in doc.node_children(dict_id) {
            let tag = doc.node_local_str(cid);
            if tag == "key" {
                cur_key = Some(doc.text_of_id(cid));
            } else if let Some(k) = cur_key.take()
                && tag == "string"
            {
                if k == "group name" {
                    group_name = doc.text_of_id(cid);
                } else if k == "keys" {
                    keys_raw = doc.text_of_id(cid);
                }
            }
        }
        let group_name = group_name.trim();
        if group_name.is_empty() || keys_raw.is_empty() {
            continue;
        }
        let path = vec![group_name.to_owned()];
        for key in keys_raw.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            let list = meta.key_collections.entry(key.to_owned()).or_default();
            if !list.contains(&path) {
                list.push(path.clone());
            }
        }
    }
}

fn parse_bib_metadata(comments: &[String], records: &[BibRecord]) -> ParsedBibMetadata {
    let valid_keys: HashSet<&str> = records
        .iter()
        .map(|r| r.key.as_str())
        .filter(|k| !k.is_empty())
        .collect();
    let mut meta = ParsedBibMetadata {
        jabref_group_paths: HashMap::new(),
        key_collections: HashMap::new(),
    };
    for c in comments {
        parse_jabref_grouping_comment(c, &valid_keys, &mut meta);
        parse_bibdesk_static_groups_comment(c, &mut meta);
    }
    meta
}

fn push_unique_collection(collections: &mut Vec<Vec<String>>, path: Vec<String>) {
    if !path.is_empty() && !collections.contains(&path) {
        collections.push(path);
    }
}

fn parse_group_field_into(
    raw: &str,
    jabref_paths: &HashMap<String, Vec<String>>,
    collections: &mut Vec<Vec<String>>,
) {
    // Split on unescaped ',' or ';'
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek()
                && matches!(next, ',' | ';' | '\\')
            {
                cur.push(next);
                chars.next();
                continue;
            }
            cur.push(ch);
        } else if ch == ',' || ch == ';' {
            tokens.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    tokens.push(cur);

    for tok in tokens {
        let name = from_latex(tok.trim());
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(tree_path) = jabref_paths.get(name) {
            push_unique_collection(collections, tree_path.clone());
        } else if name.contains('/') {
            let segs: Vec<String> = name
                .split('/')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            push_unique_collection(collections, segs);
        } else if name.contains(" > ") {
            let segs: Vec<String> = name
                .split('>')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            push_unique_collection(collections, segs);
        } else {
            push_unique_collection(collections, vec![name.to_owned()]);
        }
    }
}

struct BibParsedItem {
    data: ItemFields,
    notes: Vec<String>,
    attachments: Vec<AttachmentEntry>,
    collections: Vec<Vec<String>>,
}

fn bib_record_to_item(
    r: &BibRecord,
    schema: &HashMap<String, ItemTypeSchema>,
    meta: &ParsedBibMetadata,
) -> Option<BibParsedItem> {
    let f = &r.fields;
    let mut item_type = bib_type_map(&r.rec_type);
    if item_type == "document" {
        let ap = clean(f.get("archiveprefix").or_else(|| f.get("eprinttype"))).to_ascii_lowercase();
        if f.get("eprint").is_some_and(|s| !s.is_empty()) && (ap == "arxiv" || ap.is_empty()) {
            item_type = "preprint";
        } else if f.get("url").is_some_and(|s| !s.is_empty())
            || f.get("howpublished").is_some_and(|s| has_http_url(s))
        {
            item_type = "webpage";
        } else if r.rec_type == "misc" && f.get("journal").is_some_and(|s| !s.is_empty()) {
            item_type = "journalArticle";
        }
    }
    if r.rec_type == "inbook" && !f.get("booktitle").is_some_and(|s| !s.is_empty()) {
        item_type = "bookSection";
    }

    let mut data = ItemFields::new(item_type);
    let mut notes: Vec<String> = Vec::new();

    let t1 = clean(f.get("title"));
    let t2 = clean(f.get("subtitle"));
    let full_title = match (!t1.is_empty(), !t2.is_empty()) {
        (true, true) => format!("{}: {}", t1, t2),
        (true, false) => t1,
        (false, true) => t2,
        (false, false) => String::new(),
    };
    data.set_base(schema, "title", &full_title, false);

    let how_pub = f
        .get("howpublished")
        .filter(|hp| !hp.is_empty() && !has_http_url(hp) && !hp.contains("\\url") && item_type == "webpage")
        .map(|s| s.as_str())
        .unwrap_or("");
    let container_raw = f
        .get("journaltitle")
        .or_else(|| f.get("journal"))
        .or_else(|| f.get("booktitle"))
        .or_else(|| f.get("maintitle"))
        .map(|s| s.as_str())
        .unwrap_or(how_pub);
    let container = from_latex(container_raw);

    if matches!(item_type, "journalArticle" | "magazineArticle" | "newspaperArticle") {
        let j = clean(f.get("journaltitle").or_else(|| f.get("journal")).or_else(|| f.get("booktitle")));
        data.set_base(schema, "publicationTitle", &j, false);
    } else {
        data.set_base(schema, "publicationTitle", &container, false);
    }
    if item_type == "conferencePaper" && !data.has_nonempty_str("proceedingsTitle") {
        data.set_base(schema, "publicationTitle", &container, false);
    }
    data.set_base(schema, "journalAbbreviation", &clean(f.get("shortjournal")), false);
    if f.get("eventtitle").is_some_and(|s| !s.is_empty()) {
        data.set_base(schema, "conferenceName", &clean(f.get("eventtitle")), false);
    }
    if !data.has_nonempty_str("title") {
        let fallback_title = if !container.is_empty() {
            container.clone()
        } else {
            clean(f.get("series"))
        };
        if !fallback_title.is_empty() {
            data.set_base(schema, "title", &fallback_title, false);
        }
    }

    let publisher = clean(
        f.get("publisher")
            .or_else(|| f.get("school"))
            .or_else(|| f.get("institution"))
            .or_else(|| f.get("organization")),
    );
    data.set_base(schema, "publisher", &publisher, false);
    data.set_base(
        schema,
        "place",
        &clean(f.get("address").or_else(|| f.get("location")).or_else(|| f.get("venue"))),
        false,
    );
    let date = bib_date(f);
    if !date.is_empty() {
        data.set_base(schema, "date", &date, false);
    }
    data.set_base(schema, "volume", &clean(f.get("volume")), false);
    data.set_first(
        schema,
        &["issue", "reportNumber", "patentNumber", "seriesNumber", "number"],
        &clean(f.get("number").or_else(|| f.get("issue"))),
    );
    data.set_first(schema, &["pages"], &clean(f.get("pages")));
    if f.get("pagetotal").is_some_and(|s| !s.is_empty()) {
        data.set_base(schema, "numPages", &clean(f.get("pagetotal")), false);
    }
    data.set_base(schema, "edition", &clean(f.get("edition")), false);
    data.set_first(schema, &["seriesTitle", "series"], &clean(f.get("series")));
    data.set_base(schema, "ISBN", &clean(f.get("isbn")), false);
    data.set_base(schema, "ISSN", &clean(f.get("issn")), false);
    data.set_base(schema, "abstractNote", &clean(f.get("abstract")), false);
    data.set_base(
        schema,
        "language",
        &clean(f.get("language").or_else(|| f.get("langid"))),
        false,
    );
    data.set_base(schema, "accessDate", &normalize_date(&clean(f.get("urldate"))), false);
    data.set_base(schema, "shortTitle", &clean(f.get("shorttitle")), false);

    // Addresses and identifiers keep `--`, quotes and `~` as written.
    let url_text = |v: Option<&String>| v.map(|s| from_latex_verbatim(s)).unwrap_or_default();
    let doi_cleaned = url_text(f.get("doi"));
    let doi = strip_doi_prefix(&doi_cleaned);
    if !data.set_base(schema, "DOI", doi, false) && !doi.is_empty() {
        data.append_extra(&format!("DOI: {}", doi));
    }

    let mut url = url_text(f.get("url"));
    if url.is_empty() && f.get("howpublished").is_some_and(|s| !s.is_empty()) {
        let hp = url_text(f.get("howpublished"));
        if let Some(u) = extract_http_url(&hp) {
            url = u;
        }
    }
    if url.is_empty() && doi.is_empty() && f.get("eprint").is_some_and(|s| !s.is_empty()) && item_type == "preprint" {
        url = format!("https://arxiv.org/abs/{}", clean(f.get("eprint")));
    }
    data.set_base(schema, "url", &url, false);

    if item_type == "thesis" {
        let t = clean(f.get("type"));
        let tl = t.to_ascii_lowercase();
        let tt = if r.rec_type == "phdthesis" {
            "PhD thesis"
        } else if r.rec_type == "mastersthesis" {
            "Master's thesis"
        } else if tl.starts_with("phd") {
            "PhD thesis"
        } else if tl.starts_with("ma") || tl.starts_with("master") || tl.starts_with("mathesis") {
            "Master's thesis"
        } else {
            &t
        };
        data.set_base(schema, "type", tt, false);
    } else if f.get("type").is_some_and(|s| !s.is_empty()) {
        data.set_first(schema, &["type"], &clean(f.get("type")));
    }

    if item_type == "preprint" {
        let ap = clean(f.get("archiveprefix").or_else(|| f.get("eprinttype"))).to_ascii_lowercase();
        let p = if ap.contains("arxiv") || publisher.is_empty() {
            "arXiv"
        } else {
            &publisher
        };
        data.set_base(schema, "publisher", p, true);
        data.set_base(schema, "number", &clean(f.get("eprint")), false);
    } else if f.get("eprint").is_some_and(|s| !s.is_empty()) {
        let ap = clean(f.get("archiveprefix").or_else(|| f.get("eprinttype")));
        let label = if ap.is_empty() { "eprint" } else { &ap };
        data.append_extra(&format!("{}: {}", label, clean(f.get("eprint"))));
    }

    if f.get("pmid").is_some_and(|s| !s.is_empty()) {
        let v = clean(f.get("pmid"));
        if !data.set_base(schema, "PMID", &v, false) {
            data.append_extra(&format!("PMID: {}", v));
        }
    }
    if f.get("pmcid").is_some_and(|s| !s.is_empty()) {
        let v = clean(f.get("pmcid"));
        if !data.set_base(schema, "PMCID", &v, false) {
            data.append_extra(&format!("PMCID: {}", v));
        }
    }
    if !r.key.is_empty() && !data.set_base(schema, "citationKey", &r.key, false) {
        data.append_extra(&format!("Citation Key: {}", r.key));
    }
    if f.get("note").is_some_and(|s| !s.is_empty()) {
        let note = clean(f.get("note"));
        if has_field(schema, item_type, "extra") {
            data.append_extra(&note);
        } else {
            notes.push(text_to_note_html(&note));
        }
    }
    if let Some(ann) = f.get("annote").filter(|s| !s.is_empty()).or_else(|| f.get("annotation").filter(|s| !s.is_empty())) {
        notes.push(text_to_note_html(&from_latex(ann)));
    }
    for note_field in ["comment", "review"] {
        if let Some(val) = f.get(note_field).filter(|s| !s.is_empty()) {
            let cleaned = from_latex(val);
            if !cleaned.is_empty() {
                notes.push(text_to_note_html(&cleaned));
            }
        }
    }

    let mut attachments: Vec<AttachmentEntry> = Vec::new();
    let mut seen_att_loc: HashSet<String> = HashSet::new();
    let mut push_att = |att: AttachmentEntry| {
        let key = att
            .path
            .as_deref()
            .or(att.url.as_deref())
            .unwrap_or("")
            .to_owned();
        if !key.is_empty() && seen_att_loc.insert(key) {
            attachments.push(att);
        }
    };
    if let Some(file_raw) = f.get("file").filter(|s| !s.trim().is_empty()) {
        for att in parse_bibtex_file_field(file_raw) {
            push_att(att);
        }
    }
    if let Some(local_url) = f.get("local-url").filter(|s| !s.trim().is_empty())
        && let Some(att) = attachment_from_raw(local_url, None, None)
    {
        push_att(att);
    }
    let mut bdsk_files: Vec<(usize, &str, &str)> = f
        .iter()
        .filter_map(|(k, v)| {
            let suffix = k.strip_prefix("bdsk-file-")?;
            let idx = suffix.parse::<usize>().unwrap_or(usize::MAX);
            Some((idx, k.as_str(), v.as_str()))
        })
        .collect();
    bdsk_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    for (_, _, b64) in bdsk_files {
        if let Some(rel_path) = extract_bdsk_file_relative_path(b64)
            && let Some(att) = attachment_from_raw(&rel_path, None, None)
        {
            push_att(att);
        }
    }

    let mut collections: Vec<Vec<String>> = Vec::new();
    for gfield in ["groups", "mendeley-groups"] {
        if let Some(raw) = f.get(gfield).filter(|s| !s.trim().is_empty()) {
            parse_group_field_into(raw, &meta.jabref_group_paths, &mut collections);
        }
    }
    if !r.key.is_empty()
        && let Some(paths) = meta.key_collections.get(&r.key)
    {
        for p in paths {
            push_unique_collection(&mut collections, p.clone());
        }
    }

    let mut creators: Vec<CreatorEntry> = Vec::new();
    let specs: [(&str, &str, &[&str]); 4] = [
        ("author", "author", &[]),
        ("editor", "editor", &["contributor"]),
        ("translator", "translator", &["contributor"]),
        ("bookauthor", "bookAuthor", &["contributor"]),
    ];
    for &(field_name, wanted, fb) in &specs {
        if let Some(raw) = f.get(field_name).filter(|s| !s.is_empty()) {
            let ct = creator_type_for(schema, item_type, wanted, fb);
            creators.extend(bib_names(raw, ct));
        }
    }
    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }

    if let Some(kw_raw) = f.get("keywords").filter(|s| !s.is_empty()).or_else(|| f.get("keyword").filter(|s| !s.is_empty())) {
        let cleaned = from_latex(kw_raw);
        let mut tags: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for part in cleaned.split(|c| matches!(c, ';' | ',' | '\n')) {
            let t = part.trim();
            if !t.is_empty() && seen.insert(t.to_owned()) {
                tags.push(t.to_owned());
            }
        }
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    if !data.has_nonempty_str("title") && !has_creators && date.is_empty() {
        return None;
    }
    Some(BibParsedItem {
        data,
        notes,
        attachments,
        collections,
    })
}

pub fn parse_bibtex_json(text: &str) -> String {
    let schema = get_schema();
    let (records, mut errors, comments) = parse_bib_records_with_comments(text);
    let meta = parse_bib_metadata(&comments, &records);

    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;

    for r in &records {
        if let Some(item) = bib_record_to_item(r, schema, &meta) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_full_json(
                &mut out,
                &item.data,
                &item.notes,
                &item.attachments,
                &item.collections,
            );
        } else {
            errors.push(format!(
                "entry {} has no title, author or date",
                if r.key.is_empty() { "(no key)" } else { &r.key }
            ));
        }
    }

    out.push_str("],\"errors\":[");
    for (ei, e) in errors.iter().enumerate() {
        if ei > 0 {
            out.push(',');
        }
        write_json_str(&mut out, e);
    }
    out.push_str("]}");
    out
}

#[cfg(test)]
mod utf8_safety_tests {
    use super::*;

    #[test]
    fn string_name_cut_mid_char_does_not_panic() {
        let text = format!("@string{{{}", "é".repeat(60));
        let (_r, errs) = parse_bib_records(&text);
        assert!(!errs.is_empty());
    }

    #[test]
    fn many_unclosed_comments_terminate() {
        let text = "@comment{ x\n".repeat(5000);
        let (_r, errs) = parse_bib_records(&text);
        assert!(errs.len() < 200);
    }

    #[test]
    fn comment_lines_between_fields_and_after_the_last_one_are_skipped() {
        let (records, errors) = parse_bib_records(
            "@article{a,\n  % checked by hand {\n  title = {One},\n  % between fields\n  year = 2020\n  % after the last field }\n}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(records[0].fields.len(), 2);
        assert_eq!(records[0].fields["title"], "One");
        assert_eq!(records[0].fields["year"], "2020");
    }

    #[test]
    fn a_percent_sign_inside_braces_or_quotes_is_text() {
        let (records, errors) = parse_bib_records(
            "@misc{b,\n  url = {https://example.com/a%20b},\n  title = \"50% of \\% cases\",\n  abstract = {first\n% not a comment}\n}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
        let fields = &records[0].fields;
        assert_eq!(fields["url"], "https://example.com/a%20b");
        assert_eq!(fields["title"], "50% of \\% cases");
        assert_eq!(fields["abstract"], "first\n% not a comment");
    }

    #[test]
    fn an_entry_on_a_single_line_is_read() {
        let (records, errors) = parse_bib_records(
            "@article{c, title = {50% off}, year = 2020}\n@book{d, title = {Next}}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].fields["title"], "50% off");
        assert_eq!(records[1].key, "d");
    }

    fn read_braced_scalar_ref<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
        let b = s.as_bytes();
        let mut depth = 0i32;
        let start = *pos + 1;
        let mut i = *pos;
        while i < b.len() {
            if b[i] == b'\\' {
                if i + 1 < b.len() {
                    i += 1 + s[i + 1..].chars().next().map_or(0, char::len_utf8);
                    continue;
                }
                break;
            }
            if b[i] == b'{' {
                depth += 1;
            } else if b[i] == b'}' {
                depth -= 1;
                if depth == 0 {
                    *pos = i + 1;
                    return Ok(&s[start..i]);
                }
            }
            i += if b[i] < 0x80 {
                1
            } else {
                s[i..].chars().next().map_or(1, char::len_utf8)
            };
        }
        *pos = b.len();
        Err("unbalanced braces".to_owned())
    }

    fn read_quoted_scalar_ref<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
        let b = s.as_bytes();
        let mut depth = 0usize;
        let start = *pos + 1;
        let mut i = *pos + 1;
        while i < b.len() {
            if b[i] == b'\\' {
                if i + 1 < b.len() {
                    i += 1 + s[i + 1..].chars().next().map_or(0, char::len_utf8);
                    continue;
                }
                break;
            }
            if b[i] == b'{' {
                depth += 1;
            } else if b[i] == b'}' && depth > 0 {
                depth -= 1;
            } else if b[i] == b'"' && depth == 0 {
                *pos = i + 1;
                return Ok(&s[start..i]);
            }
            i += if b[i] < 0x80 {
                1
            } else {
                s[i..].chars().next().map_or(1, char::len_utf8)
            };
        }
        *pos = b.len();
        Err("unterminated string".to_owned())
    }

    fn find_next_entry_start_scalar_ref(s: &str, from: usize) -> Option<usize> {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] == b'\n' {
                let mut p = skip_ws(s, i + 1);
                if p < b.len() && b[p] == b'@' {
                    p += 1;
                    let a_start = p;
                    while p < b.len() && b[p].is_ascii_alphabetic() {
                        p += 1;
                    }
                    if p > a_start {
                        p = skip_ws(s, p);
                        if p < b.len() && (b[p] == b'{' || b[p] == b'(') {
                            return Some(i);
                        }
                    }
                }
            }
            i += 1;
        }
        None
    }

    #[test]
    fn proof_simd_memchr_bibtex_braced_and_quoted_equivalence_and_utf8_safety() {
        let long_abstract = format!(
            "{{{}}}",
            "Clinical trial outcomes with café, naïve, 中文, and 🧪 markers. ".repeat(70)
        );
        let braced_cases: Vec<String> = vec![
            "{}".to_owned(),
            "{plain ascii text}".to_owned(),
            "{l1{l2{l3{l4{l5{l6{l7{l8}}}}}}}}".to_owned(),
            "{l1{l2{l3{l4{l5{l6{l7{l8}}}}}}}".to_owned(), // unbalanced depth 8
            r#"{escaped \{ brace \} and \\ backslash and \" quote}"#.to_owned(),
            r"{escaped utf8 \é \ü \中 \🧪 done}".to_owned(),
            r"{nested {\é {\ü {\中 {\🧪}}}} tail}".to_owned(),
            r"{trailing backslash\".to_owned(),
            "{".to_owned(),
            r"{\".to_owned(),
            long_abstract.clone(),
        ];

        for case in &braced_cases {
            let mut p_simd = 0usize;
            let mut p_ref = 0usize;
            let r_simd = read_braced(case, &mut p_simd);
            let r_ref = read_braced_scalar_ref(case, &mut p_ref);
            assert_eq!(r_simd, r_ref, "read_braced mismatch for {case:?}");
            assert_eq!(p_simd, p_ref, "read_braced pos mismatch for {case:?}");
            assert!(
                case.is_char_boundary(p_simd),
                "read_braced landed off UTF-8 boundary for {case:?}"
            );
        }

        let long_quoted = format!(
            "\"{}\"",
            "Long quoted abstract with {nested \"quotes\"} and \u{00e9}/\u{4e2d}/\u{1f9ea} ".repeat(70)
        );
        let quoted_cases: Vec<String> = vec![
            "\"\"".to_owned(),
            "\"plain quoted string\"".to_owned(),
            "\"depth8 {1{2{3{4{5{6{7{8 \"inside\"}}}}}}}} after\"".to_owned(),
            "\"unterminated depth8 {1{2{3{4{5{6{7{8}}}}}}}\"".to_owned(),
            r#""escaped \" quote \{ brace \} and \\ backslash""#.to_owned(),
            r#""escaped utf8 \é \ü \中 \🧪 and {nested \é \ü \中 \🧪 "ok"} end""#.to_owned(),
            r#""stray } at depth zero""#.to_owned(),
            "\"trailing backslash\\".to_owned(),
            "\"".to_owned(),
            "\"\\".to_owned(),
            long_quoted.clone(),
        ];

        for case in &quoted_cases {
            let mut p_simd = 0usize;
            let mut p_ref = 0usize;
            let r_simd = read_quoted(case, &mut p_simd);
            let r_ref = read_quoted_scalar_ref(case, &mut p_ref);
            assert_eq!(r_simd, r_ref, "read_quoted mismatch for {case:?}");
            assert_eq!(p_simd, p_ref, "read_quoted pos mismatch for {case:?}");
            assert!(
                case.is_char_boundary(p_simd),
                "read_quoted landed off UTF-8 boundary for {case:?}"
            );
        }

        // Verify find_next_entry_start parity at every valid UTF-8 offset
        let recovery_doc = concat!(
            "@article{broken, title = {unclosed brace\n",
            "  not an entry @123{nope}\n",
            "  @article{ok1, title = {Recovered One}, year = 2024}\n",
            "   @book (ok2, title = \"Recovered Two\", year = {2025})\n",
            "trailing text without newline"
        );
        for (idx, _) in recovery_doc.char_indices() {
            assert_eq!(
                find_next_entry_start(recovery_doc, idx),
                find_next_entry_start_scalar_ref(recovery_doc, idx),
                "find_next_entry_start mismatch at offset {idx}"
            );
        }

        // End-to-end BibTeX corpus with @comment, @preamble, @string, # concat, malformed entry, and 4 KB abstract
        let big_abs_body = "Evidence synthesis across oncology cohorts (café, naïve, 中文, 🧪) with {protected {ACRONYM}} and \\\"quoted\\\" terms. ".repeat(40);
        assert!(big_abs_body.len() > 4096);
        let full_doc = format!(
            concat!(
                "% leading note with stray @ sign\n",
                "@comment{{jabref-meta: groupsversion:3;}}\n",
                "@preamble{{\\newcommand{{\\noop}}[1]{{}}}}\n",
                "@string{{nejm = \"New England Journal of Medicine\"}}\n",
                "@article{{broken_entry, title = {{unclosed brace\n",
                "@article{{good1,\n",
                "  author = \"Lovelace, Ada and Turing, Alan\",\n",
                "  title = {{Nested {{Depth {{Three}}}} with \\é \\ü \\中 \\🧪}},\n",
                "  journal = nejm # \" (Boston)\",\n",
                "  abstract = {{{big_abs}}},\n",
                "  year = 2025,\n",
                "  month = feb,\n",
                "}}\n",
                "@book(good2, title = \"Quoted {{with \"inner\" and \\🧪}} title\", year = {{2026}})\n",
            ),
            big_abs = big_abs_body
        );

        let (records, errors, comments) = parse_bib_records_with_comments(&full_doc);
        assert_eq!(comments, vec!["jabref-meta: groupsversion:3;"]);
        assert_eq!(errors.len(), 1, "expected exactly 1 recovery error: {errors:?}");
        assert!(errors[0].contains("unbalanced braces"));
        assert_eq!(records.len(), 2, "both valid entries must parse after recovery");
        assert_eq!(records[0].rec_type, "article");
        assert_eq!(records[0].key, "good1");
        assert_eq!(records[0].fields["journal"], "New England Journal of Medicine (Boston)");
        assert_eq!(records[0].fields["month"], "February");
        assert_eq!(records[0].fields["abstract"], big_abs_body);
        assert_eq!(records[1].rec_type, "book");
        assert_eq!(records[1].key, "good2");
        assert_eq!(
            records[1].fields["title"],
            r#"Quoted {with "inner" and \🧪} title"#
        );
    }
}

#[cfg(test)]
#[path = "bibtex_parity_tests.rs"]
mod parity_tests;
