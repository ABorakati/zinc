use std::collections::HashMap;

pub use zn_base::schema::ItemTypeSchema;

pub(crate) fn get_schema() -> &'static HashMap<String, ItemTypeSchema> {
    zn_base::schema::item_type_schemas()
}

pub(crate) fn has_field(schema: &HashMap<String, ItemTypeSchema>, item_type: &str, field: &str) -> bool {
    schema
        .get(item_type)
        .map(|t| t.direct_fields.contains(field))
        .unwrap_or(false)
}

pub(crate) fn field_for<'a>(
    schema: &'a HashMap<String, ItemTypeSchema>,
    item_type: &str,
    base: &'a str,
) -> Option<&'a str> {
    let t = schema.get(item_type)?;
    if t.direct_fields.contains(base) {
        return Some(base);
    }
    t.base_to_field.get(base).map(|s| s.as_str())
}

pub(crate) fn creator_type_for<'a>(
    schema: &'a HashMap<String, ItemTypeSchema>,
    item_type: &str,
    wanted: &'a str,
    fallbacks: &[&'a str],
) -> &'a str {
    let Some(t) = schema.get(item_type) else {
        return wanted;
    };
    let has = |c: &str| t.creator_types.iter().any(|(ct, _)| ct == c);
    if has(wanted) {
        return wanted;
    }
    for &fb in fallbacks {
        if has(fb) {
            return fb;
        }
    }
    if let Some((ct, _)) = t.creator_types.iter().find(|(_, p)| *p) {
        return ct.as_str();
    }
    t.creator_types.first().map(|(ct, _)| ct.as_str()).unwrap_or(wanted)
}

const MONTHS: [&str; 12] = [
    "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november",
    "december",
];

pub(crate) fn month_num(s: &str) -> Option<u32> {
    let t = s.trim().to_ascii_lowercase();
    let t = t.strip_suffix('.').unwrap_or(&t);
    if !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit()) {
        let n: u32 = t.parse().ok()?;
        return if (1..=12).contains(&n) { Some(n) } else { None };
    }
    if t.len() < 3 {
        return None;
    }
    for (i, &m) in MONTHS.iter().enumerate() {
        if m == t || (t.len() == 3 && m.starts_with(t)) || (t == "sept" && m == "september") {
            return Some((i + 1) as u32);
        }
    }
    None
}

pub fn iso_date(y: u32, m: Option<u32>, d: Option<u32>) -> String {
    match (m, d) {
        (Some(mo), Some(day)) if mo > 0 && day > 0 => format!("{:04}-{:02}-{:02}", y, mo, day),
        (Some(mo), _) if mo > 0 => format!("{:04}-{:02}", y, mo),
        _ => format!("{:04}", y),
    }
}

pub(crate) fn parse_u32_digits(s: &str) -> Option<u32> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn is_ordinal_suffix(b: &[u8]) -> bool {
    b.len() == 2
        && (b.eq_ignore_ascii_case(b"st")
            || b.eq_ignore_ascii_case(b"nd")
            || b.eq_ignore_ascii_case(b"rd")
            || b.eq_ignore_ascii_case(b"th"))
}

/// Exact port of `normalizeDate` in `core/src/io/common.ts`.
pub fn normalize_date(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    let b = s.as_bytes();

    // 1. ^(\d{4})[-/.](\d{1,2})(?:[-/.](\d{1,2}))?$
    if b.len() >= 6 && b[0..4].iter().all(|c| c.is_ascii_digit()) && matches!(b[4], b'-' | b'/' | b'.') {
        let rest = &s[5..];
        let sep2 = rest.find(|c| matches!(c, '-' | '/' | '.'));
        if let Some(i) = sep2 {
            let m_s = &rest[..i];
            let d_s = &rest[i + 1..];
            if (1..=2).contains(&m_s.len()) && (1..=2).contains(&d_s.len()) {
                if let (Some(y), Some(mo), Some(d)) =
                    (parse_u32_digits(&s[..4]), parse_u32_digits(m_s), parse_u32_digits(d_s))
                {
                    return iso_date(y, Some(mo), Some(d));
                }
            }
        } else if (1..=2).contains(&rest.len()) {
            if let (Some(y), Some(mo)) = (parse_u32_digits(&s[..4]), parse_u32_digits(rest)) {
                return iso_date(y, Some(mo), None);
            }
        }
    }

    // 2. ^(\d{4})\s+([A-Za-z]{3,9})\.?(?:\s+(\d{1,2}))?
    if b.len() >= 8 && b[0..4].iter().all(|c| c.is_ascii_digit()) {
        let mut p = 4;
        let ws_start = p;
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        if p > ws_start {
            let m_start = p;
            while p < b.len() && b[p].is_ascii_alphabetic() {
                p += 1;
            }
            let m_len = p - m_start;
            if (3..=9).contains(&m_len) {
                let m_str = &s[m_start..p];
                if let Some(mo) = month_num(m_str) {
                    if p < b.len() && b[p] == b'.' {
                        p += 1;
                    }
                    let mut day: Option<u32> = None;
                    let ws2 = p;
                    while p < b.len() && b[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p > ws2 {
                        let d_start = p;
                        while p < b.len() && b[p].is_ascii_digit() && p - d_start < 2 {
                            p += 1;
                        }
                        if p > d_start {
                            day = parse_u32_digits(&s[d_start..p]);
                        }
                    }
                    let y: u32 = s[..4].parse().unwrap();
                    return iso_date(y, Some(mo), day);
                }
            }
        }
    }

    // 3. ^([A-Za-z]{3,9})\.?\s+(?:(\d{1,2})(?:st|nd|rd|th)?,?\s+)?(\d{4})$
    {
        let mut p = 0;
        while p < b.len() && b[p].is_ascii_alphabetic() {
            p += 1;
        }
        if (3..=9).contains(&p) {
            if let Some(mo) = month_num(&s[..p]) {
                if p < b.len() && b[p] == b'.' {
                    p += 1;
                }
                let ws1 = p;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p > ws1 {
                    let rem = &s[p..];
                    if rem.len() == 4 && rem.bytes().all(|c| c.is_ascii_digit()) {
                        return iso_date(rem.parse().unwrap(), Some(mo), None);
                    }
                    let d_start = p;
                    while p < b.len() && b[p].is_ascii_digit() && p - d_start < 2 {
                        p += 1;
                    }
                    if p > d_start {
                        let day = parse_u32_digits(&s[d_start..p]);
                        if p + 2 <= b.len() && is_ordinal_suffix(&b[p..p + 2]) {
                            p += 2;
                        }
                        if p < b.len() && b[p] == b',' {
                            p += 1;
                        }
                        let ws2 = p;
                        while p < b.len() && b[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p > ws2 && b.len() - p == 4 && b[p..].iter().all(|c| c.is_ascii_digit()) {
                            return iso_date(s[p..].parse().unwrap(), Some(mo), day);
                        }
                    }
                }
            }
        }
    }

    // 4. ^(\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]{3,9})\.?,?\s+(\d{4})$
    {
        let mut p = 0;
        while p < b.len() && b[p].is_ascii_digit() && p < 2 {
            p += 1;
        }
        if p > 0 {
            let day = parse_u32_digits(&s[..p]);
            if p + 2 <= b.len() && is_ordinal_suffix(&b[p..p + 2]) {
                p += 2;
            }
            let ws1 = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws1 {
                let m_start = p;
                while p < b.len() && b[p].is_ascii_alphabetic() {
                    p += 1;
                }
                if (3..=9).contains(&(p - m_start)) {
                    if let Some(mo) = month_num(&s[m_start..p]) {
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
                        if p > ws2 && b.len() - p == 4 && b[p..].iter().all(|c| c.is_ascii_digit()) {
                            return iso_date(s[p..].parse().unwrap(), Some(mo), day);
                        }
                    }
                }
            }
        }
    }

    s.to_owned()
}

pub(crate) fn replace_hyphen_runs_with_endash(s: &str) -> String {
    if !s.contains('-') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 4);
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let mut j = i;
        while j < chars.len() && (chars[j].is_whitespace() || chars[j] == '\u{FEFF}') {
            j += 1;
        }
        if j < chars.len() && chars[j] == '-' {
            j += 1;
            while j < chars.len() && (chars[j].is_whitespace() || chars[j] == '\u{FEFF}') {
                j += 1;
            }
            out.push('\u{2013}');
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn strip_doi_prefix(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    for p in ["https://dx.doi.org/", "http://dx.doi.org/", "https://doi.org/", "http://doi.org/"] {
        if lower.starts_with(p) {
            return &s[p.len()..];
        }
    }
    if lower.starts_with("doi:") {
        let mut p = 4;
        let b = s.as_bytes();
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        return &s[p..];
    }
    s
}

pub(crate) fn is_valid_doi_start(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 8 || &b[..3] != b"10." {
        return false;
    }
    let mut p = 3;
    while p < b.len() && b[p].is_ascii_digit() {
        p += 1;
    }
    let dlen = p - 3;
    (4..=9).contains(&dlen) && p < b.len() && b[p] == b'/'
}

pub(crate) fn is_issn(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 8 {
        b[..7].iter().all(|c| c.is_ascii_digit()) && (b[7].is_ascii_digit() || b[7] == b'X' || b[7] == b'x')
    } else if b.len() == 9 && b[4] == b'-' {
        b[..4].iter().all(|c| c.is_ascii_digit())
            && b[5..8].iter().all(|c| c.is_ascii_digit())
            && (b[8].is_ascii_digit() || b[8] == b'X' || b[8] == b'x')
    } else {
        false
    }
}

fn escape_html_to(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("<br/>"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn text_to_note_html(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut paras: Vec<&str> = Vec::new();
    let mut start = 0;
    let bytes = normalized.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            let chunk = normalized[start..i].trim();
            if !chunk.is_empty() {
                paras.push(chunk);
            }
            while i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = normalized[start..].trim();
    if !tail.is_empty() {
        paras.push(tail);
    }
    if paras.is_empty() {
        return "<p></p>".to_owned();
    }
    let mut out = String::with_capacity(text.len() + paras.len() * 8);
    for p in paras {
        out.push_str("<p>");
        escape_html_to(&mut out, p);
        out.push_str("</p>");
    }
    out
}

pub(crate) enum CreatorEntry {
    Split {
        creator_type: String,
        last_name: String,
        first_name: Option<String>,
    },
    Single {
        creator_type: String,
        name: String,
    },
}

fn is_lower_word_start(s: &str) -> bool {
    match s.chars().next() {
        Some(c) => ('a'..='z').contains(&c) || ('\u{00E0}'..='\u{00FF}').contains(&c),
        None => false,
    }
}

/// Exact port of `parseName` in `core/src/io/common.ts`.
pub(crate) fn parse_name(raw: &str, creator_type: &str) -> Option<CreatorEntry> {
    // s = raw.trim().replace(/\s+/g, " ")
    let mut s = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            if !s.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                s.push(' ');
                in_ws = false;
            }
            s.push(ch);
        }
    }
    if s.is_empty() || s.eq_ignore_ascii_case("others") {
        return None;
    }
    if s.contains(',') {
        let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
        // Only commas and spaces (",", ", ,", ",,,"): there is no name to keep.
        if parts.iter().all(|p| p.is_empty()) {
            return None;
        }
        let last = if parts.len() >= 3 {
            format!("{} {}", parts[0], parts[1]).trim().to_owned()
        } else {
            parts[0].to_owned()
        };
        let first = if parts.len() >= 3 {
            parts[2..].join(", ")
        } else {
            parts[1..].join(", ")
        };
        if first.is_empty() {
            return Some(CreatorEntry::Single {
                creator_type: creator_type.to_owned(),
                name: last,
            });
        }
        return Some(CreatorEntry::Split {
            creator_type: creator_type.to_owned(),
            last_name: last,
            first_name: Some(first),
        });
    }
    let tokens: Vec<&str> = s.split(' ').collect();
    if tokens.len() == 1 {
        return Some(CreatorEntry::Split {
            creator_type: creator_type.to_owned(),
            last_name: s,
            first_name: Some(String::new()),
        });
    }
    let mut first_lower: Option<usize> = None;
    for i in 1..tokens.len() - 1 {
        if is_lower_word_start(tokens[i]) {
            first_lower = Some(i);
            break;
        }
    }
    let cut = first_lower.unwrap_or(tokens.len() - 1);
    Some(CreatorEntry::Split {
        creator_type: creator_type.to_owned(),
        last_name: tokens[cut..].join(" "),
        first_name: Some(tokens[..cut].join(" ")),
    })
}

pub(crate) enum FieldVal {
    Str(String),
    Creators(Vec<CreatorEntry>),
    Tags(Vec<String>),
    TypedTags(Vec<(String, Option<u32>)>),
    Relations(Vec<String>),
}

pub(crate) struct ItemFields {
    pub(crate) item_type: String,
    pub(crate) entries: Vec<(String, FieldVal)>,
}

impl ItemFields {
    pub(crate) fn new(item_type: &str) -> Self {
        Self {
            item_type: item_type.to_owned(),
            entries: vec![("itemType".to_owned(), FieldVal::Str(item_type.to_owned()))],
        }
    }

    pub(crate) fn set_base(
        &mut self,
        schema: &HashMap<String, ItemTypeSchema>,
        base: &str,
        value: &str,
        overwrite: bool,
    ) -> bool {
        let v = value.trim();
        if v.is_empty() {
            return false;
        }
        let Some(f) = field_for(schema, &self.item_type, base) else {
            return false;
        };
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == f) {
            if !overwrite {
                if let FieldVal::Str(s) = existing {
                    if !s.is_empty() {
                        return true;
                    }
                }
            }
            *existing = FieldVal::Str(v.to_owned());
            return true;
        }
        self.entries.push((f.to_owned(), FieldVal::Str(v.to_owned())));
        true
    }

    pub(crate) fn set_first(
        &mut self,
        schema: &HashMap<String, ItemTypeSchema>,
        bases: &[&str],
        value: &str,
    ) -> bool {
        for &b in bases {
            if self.set_base(schema, b, value, false) {
                return true;
            }
        }
        false
    }

    pub(crate) fn append_extra(&mut self, line: &str) {
        if let Some((_, FieldVal::Str(cur))) = self.entries.iter_mut().find(|(k, _)| k == "extra") {
            if cur.split('\n').any(|l| l == line) {
                return;
            }
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(line);
        } else {
            self.entries.push(("extra".to_owned(), FieldVal::Str(line.to_owned())));
        }
    }

    pub(crate) fn has_nonempty_str(&self, key: &str) -> bool {
        self.entries
            .iter()
            .any(|(k, v)| k == key && matches!(v, FieldVal::Str(s) if !s.is_empty()))
    }

    pub(crate) fn get_str(&self, key: &str) -> Option<&str> {
        self.entries.iter().find_map(|(k, v)| {
            if k == key {
                if let FieldVal::Str(s) = v {
                    return Some(s.as_str());
                }
            }
            None
        })
    }

    pub(crate) fn get_base(&self, schema: &HashMap<String, ItemTypeSchema>, base: &str) -> String {
        if let Some(v) = self.get_str(base) {
            if !v.is_empty() {
                return v.to_owned();
            }
        }
        if let Some(t) = schema.get(&self.item_type) {
            if let Some(mapped) = t.base_to_field.get(base) {
                if let Some(v) = self.get_str(mapped) {
                    if !v.is_empty() {
                        return v.to_owned();
                    }
                }
            }
        }
        String::new()
    }

    pub(crate) fn set_raw_str(&mut self, key: &str, value: String) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == key) {
            *existing = FieldVal::Str(value);
        } else {
            self.entries.push((key.to_owned(), FieldVal::Str(value)));
        }
    }

    pub(crate) fn push_creators(&mut self, mut more: Vec<CreatorEntry>) {
        if more.is_empty() {
            return;
        }
        if let Some((_, FieldVal::Creators(cs))) = self.entries.iter_mut().find(|(k, _)| k == "creators") {
            cs.append(&mut more);
        } else {
            self.entries.push(("creators".to_owned(), FieldVal::Creators(more)));
        }
    }
}

pub(crate) struct AttachmentEntry {
    pub(crate) title: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) content_type: Option<String>,
}

pub(crate) fn is_web_url(s: &str) -> bool {
    let lower = s.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("ftp://")
}

pub(crate) fn normalize_attachment_mime(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t.contains('/') {
        return Some(t.to_owned());
    }
    let lower = t.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "pdf" => "application/pdf",
        "html" | "htm" | "xhtml" => "text/html",
        "txt" | "text" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "epub" => "application/epub+zip",
        "djvu" | "djv" => "image/vnd.djvu",
        "ps" | "postscript" => "application/postscript",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "odt" => "application/vnd.oasis.opendocument.text",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "zip" => "application/zip",
        _ => return None,
    };
    Some(mapped.to_owned())
}

pub(crate) fn guess_attachment_mime(path_or_url: &str) -> Option<String> {
    let clean = path_or_url.split(['?', '#']).next().unwrap_or(path_or_url);
    let file = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    let (_, ext) = file.rsplit_once('.')?;
    normalize_attachment_mime(ext)
}

pub(crate) fn attachment_from_raw(
    raw: &str,
    title: Option<String>,
    content_type: Option<String>,
) -> Option<AttachmentEntry> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let title = title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let ct = content_type
        .as_deref()
        .and_then(normalize_attachment_mime)
        .or_else(|| guess_attachment_mime(trimmed));
    if is_web_url(trimmed) {
        Some(AttachmentEntry {
            title,
            path: None,
            url: Some(trimmed.to_owned()),
            content_type: ct,
        })
    } else {
        Some(AttachmentEntry {
            title,
            path: Some(trimmed.to_owned()),
            url: None,
            content_type: ct,
        })
    }
}

#[inline]
fn swar_has_json_escape(w: u64) -> bool {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const SP: u64 = 0x2020_2020_2020_2020;
    const QUOTE: u64 = LO * (b'"' as u64);
    const BACKSLASH: u64 = LO * (b'\\' as u64);

    let lt20 = w.wrapping_sub(SP) & !w & HI;
    let xq = w ^ QUOTE;
    let has_q = xq.wrapping_sub(LO) & !xq & HI;
    let xb = w ^ BACKSLASH;
    let has_b = xb.wrapping_sub(LO) & !xb & HI;
    (lt20 | has_q | has_b) != 0
}

pub(crate) fn write_json_str(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(s.len() + 2);
    out.push('"');
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut clean_start = 0usize;
    let mut i = 0usize;
    while i < len {
        while i + 8 <= len {
            let Ok(chunk) = <[u8; 8]>::try_from(&bytes[i..i + 8]) else {
                break;
            };
            if swar_has_json_escape(u64::from_ne_bytes(chunk)) {
                break;
            }
            i += 8;
        }
        let end_scan = (i + 8).min(len);
        while i < end_scan {
            let b = bytes[i];
            if b == b'"' || b == b'\\' || b < 0x20 {
                if clean_start < i {
                    out.push_str(&s[clean_start..i]);
                }
                match b {
                    b'"' => out.push_str("\\\""),
                    b'\\' => out.push_str("\\\\"),
                    b'\n' => out.push_str("\\n"),
                    b'\r' => out.push_str("\\r"),
                    b'\t' => out.push_str("\\t"),
                    0x08 => out.push_str("\\b"),
                    0x0c => out.push_str("\\f"),
                    _ => {
                        let buf = [
                            b'\\',
                            b'u',
                            b'0',
                            b'0',
                            HEX[(b >> 4) as usize],
                            HEX[(b & 0x0f) as usize],
                        ];
                        if let Ok(esc) = std::str::from_utf8(&buf) {
                            out.push_str(esc);
                        }
                    }
                }
                i += 1;
                clean_start = i;
                break;
            }
            i += 1;
        }
    }
    if clean_start < len {
        out.push_str(&s[clean_start..]);
    }
    out.push('"');
}

pub(crate) fn write_parsed_item_json(out: &mut String, data: &ItemFields, notes: &[String]) {
    write_parsed_item_full_json(out, data, notes, &[], &[]);
}

pub(crate) fn write_parsed_item_full_json(
    out: &mut String,
    data: &ItemFields,
    notes: &[String],
    attachments: &[AttachmentEntry],
    collections: &[Vec<String>],
) {
    out.push_str("{\"data\":{");
    for (fi, (k, v)) in data.entries.iter().enumerate() {
        if fi > 0 {
            out.push(',');
        }
        write_json_str(out, k);
        out.push(':');
        match v {
            FieldVal::Str(s) => write_json_str(out, s),
            FieldVal::Creators(cs) => {
                out.push('[');
                for (ci, c) in cs.iter().enumerate() {
                    if ci > 0 {
                        out.push(',');
                    }
                    match c {
                        CreatorEntry::Split {
                            creator_type,
                            last_name,
                            first_name,
                        } => {
                            out.push_str("{\"creatorType\":");
                            write_json_str(out, creator_type);
                            out.push_str(",\"lastName\":");
                            write_json_str(out, last_name);
                            if let Some(fnm) = first_name {
                                out.push_str(",\"firstName\":");
                                write_json_str(out, fnm);
                            }
                            out.push('}');
                        }
                        CreatorEntry::Single { creator_type, name } => {
                            out.push_str("{\"creatorType\":");
                            write_json_str(out, creator_type);
                            out.push_str(",\"name\":");
                            write_json_str(out, name);
                            out.push('}');
                        }
                    }
                }
                out.push(']');
            }
            FieldVal::Tags(tags) => {
                out.push('[');
                for (ti, t) in tags.iter().enumerate() {
                    if ti > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"tag\":");
                    write_json_str(out, t);
                    out.push('}');
                }
                out.push(']');
            }
            FieldVal::TypedTags(tags) => {
                out.push('[');
                for (ti, (t, ty)) in tags.iter().enumerate() {
                    if ti > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"tag\":");
                    write_json_str(out, t);
                    if let Some(num) = ty {
                        out.push_str(",\"type\":");
                        out.push_str(&num.to_string());
                    }
                    out.push('}');
                }
                out.push(']');
            }
            FieldVal::Relations(rels) => {
                out.push_str("{\"dc:relation\":[");
                for (ri, r) in rels.iter().enumerate() {
                    if ri > 0 {
                        out.push(',');
                    }
                    write_json_str(out, r);
                }
                out.push_str("]}");
            }
        }
    }
    out.push_str("},\"notes\":[");
    for (ni, n) in notes.iter().enumerate() {
        if ni > 0 {
            out.push(',');
        }
        write_json_str(out, n);
    }
    out.push(']');
    if !attachments.is_empty() {
        out.push_str(",\"attachments\":[");
        for (ai, a) in attachments.iter().enumerate() {
            if ai > 0 {
                out.push(',');
            }
            out.push('{');
            let mut first = true;
            if let Some(t) = &a.title {
                out.push_str("\"title\":");
                write_json_str(out, t);
                first = false;
            }
            if let Some(p) = &a.path {
                if !first {
                    out.push(',');
                }
                out.push_str("\"path\":");
                write_json_str(out, p);
                first = false;
            }
            if let Some(u) = &a.url {
                if !first {
                    out.push(',');
                }
                out.push_str("\"url\":");
                write_json_str(out, u);
                first = false;
            }
            if let Some(ct) = &a.content_type {
                if !first {
                    out.push(',');
                }
                out.push_str("\"contentType\":");
                write_json_str(out, ct);
            }
            out.push('}');
        }
        out.push(']');
    }
    if !collections.is_empty() {
        out.push_str(",\"collections\":[");
        for (ci, path) in collections.iter().enumerate() {
            if ci > 0 {
                out.push(',');
            }
            out.push('[');
            for (pi, seg) in path.iter().enumerate() {
                if pi > 0 {
                    out.push(',');
                }
                write_json_str(out, seg);
            }
            out.push(']');
        }
        out.push(']');
    }
    out.push('}');
}

#[cfg(test)]
mod parity_names_tests {
    use super::*;
    include!("parity_names_tests.rs");
}

#[cfg(test)]
mod json_str_proof_tests {
    use super::write_json_str;

    fn assert_matches_serde_json(s: &str) {
        let mut out = String::new();
        write_json_str(&mut out, s);
        let expected = serde_json::to_string(s).expect("serde_json::to_string");
        assert_eq!(out, expected, "JSON encoding mismatch for {s:?}");
        let decoded: String =
            serde_json::from_str(&out).expect("write_json_str must produce valid JSON");
        assert_eq!(decoded, s, "JSON round-trip mismatch for {s:?}");
    }

    #[test]
    fn proof_write_json_str_fast_span_matches_serde_json() {
        // 1. Clean ASCII strings across all lengths 0..=129 (covers every SWAR lane alignment)
        for len in 0..=129 {
            let s: String = (0..len)
                .map(|idx| (b'A' + (idx % 26) as u8) as char)
                .collect();
            assert_matches_serde_json(&s);
        }

        // 2. Every control byte 0x00..=0x1F plus `"` and `\` across all 8 SWAR lane offsets
        let mut specials: Vec<u8> = (0x00u8..=0x1fu8).collect();
        specials.push(b'"');
        specials.push(b'\\');
        for &sp in &specials {
            let ch = sp as char;
            assert_matches_serde_json(&ch.to_string());
            for prefix_len in 0..=16 {
                let mut s = "x".repeat(prefix_len);
                s.push(ch);
                s.push_str("tail_clean_span_1234567890");
                assert_matches_serde_json(&s);
            }
        }

        // 3. Combined escapes: \b, \f, \n, \r, \t, \u0000, \u001f, ", \
        let mixed = "prefix\u{0008}\u{000c}\n\r\t\u{0000}\u{001f}\"\\middle_clean_0123456789abcdef\"\\suffix";
        assert_matches_serde_json(mixed);

        // 4. Multi-byte UTF-8 (2-, 3-, and 4-byte codepoints across SWAR word boundaries)
        for pad in 0..=8 {
            let s = format!(
                "{}café naïve 中文 Ελληνικά 🧪 \"quote\" \\slash\n\u{0000}\u{001f}{}",
                "a".repeat(pad),
                "日本語🧪".repeat(12)
            );
            assert_matches_serde_json(&s);
        }
    }
}
