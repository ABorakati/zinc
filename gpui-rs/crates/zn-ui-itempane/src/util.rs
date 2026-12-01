use std::collections::HashMap;
use std::path::Path;

use gpui::{Hsla, rgb, rgba};
use serde_json::Value;
use zn_ui_state::{ChildSummary, Collection, ItemDetail};
use zn_ui_theme::parse_hex_color;

pub const MAX_HEADER_AUTHORS: usize = 6;

const MONTH_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const MONTHS_FULL: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

#[derive(Debug, Clone)]
pub struct CreatorDisplay {
    pub creator_type: String,
    pub label: String,
    pub full_name: String,
}

#[derive(Debug, Clone)]
pub struct ParsedDate {
    pub year: String,
    pub month: Option<usize>,
}

pub fn data_str<'a>(detail: &'a ItemDetail, field: &str) -> &'a str {
    detail
        .data
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub fn creator_type_label(ty: &str) -> &'static str {
    match ty {
        "author" => "Author",
        "editor" => "Editor",
        "translator" => "Translator",
        "contributor" => "Contributor",
        "bookAuthor" => "Book Author",
        "seriesEditor" => "Series Editor",
        "reviewedAuthor" => "Reviewed Author",
        "presenter" => "Presenter",
        "inventor" => "Inventor",
        "director" => "Director",
        "interviewer" => "Interviewer",
        "interviewee" => "Interviewee",
        "recipient" => "Recipient",
        _ => "Creator",
    }
}

/// One creator as shown and edited in the Info section: either two fields (last name + first name)
/// or a single field (an organisation or other full name, Zotero's `fieldMode` 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatorRow {
    pub creator_type: String,
    pub two_field: bool,
    /// Last name, or the whole name when `two_field` is false.
    pub last: String,
    /// First name; always empty when `two_field` is false.
    pub first: String,
}

impl CreatorRow {
    pub fn is_empty(&self) -> bool {
        self.last.is_empty() && self.first.is_empty()
    }
}

/// Reads a stored creator object. A creator saved with `name`, or with `fieldMode` 1 and only a
/// last name, is single-field; everything else is two-field.
pub fn creator_row_from_json(c: &Value) -> CreatorRow {
    let text = |key: &str| {
        c.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let creator_type = c
        .get("creatorType")
        .and_then(Value::as_str)
        .unwrap_or("author")
        .to_owned();
    let name = text("name");
    let first = text("firstName");
    let last = text("lastName");
    let field_mode_one = match c.get("fieldMode") {
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => s == "1",
        _ => false,
    };
    if !name.is_empty() {
        CreatorRow {
            creator_type,
            two_field: false,
            last: name,
            first: String::new(),
        }
    } else if field_mode_one && first.is_empty() {
        CreatorRow {
            creator_type,
            two_field: false,
            last,
            first: String::new(),
        }
    } else {
        CreatorRow {
            creator_type,
            two_field: true,
            last,
            first,
        }
    }
}

/// Builds the stored creator object. Two-field creators keep `firstName` and `lastName`;
/// single-field creators keep only `name`. Returns `None` when there is nothing to store.
pub fn creator_to_json(creator_type: &str, two_field: bool, last: &str, first: &str) -> Option<Value> {
    let last = last.trim();
    let first = first.trim();
    if two_field {
        if last.is_empty() && first.is_empty() {
            return None;
        }
        Some(serde_json::json!({
            "creatorType": creator_type,
            "firstName": first,
            "lastName": last,
        }))
    } else {
        if last.is_empty() {
            return None;
        }
        Some(serde_json::json!({
            "creatorType": creator_type,
            "name": last,
        }))
    }
}

/// Joins a first and last name into one name ("First Last") when switching to single-field mode.
pub fn join_creator_name(first: &str, last: &str) -> String {
    let first = first.trim();
    let last = last.trim();
    match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_owned(),
        (true, false) => last.to_owned(),
        (true, true) => String::new(),
    }
}

/// Splits a single name at its last space into `(first, last)` when switching to two-field mode.
pub fn split_creator_name(full: &str) -> (String, String) {
    let trimmed = full.trim();
    match trimmed.rfind(char::is_whitespace) {
        Some(pos) => (
            trimmed[..pos].trim().to_owned(),
            trimmed[pos..].trim().to_owned(),
        ),
        None => (String::new(), trimmed.to_owned()),
    }
}

/// Valid creator types `(type, label)` for an item type, in Zotero's order and wording.
pub fn valid_creator_types(item_type: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = zn_base::schema::get_schema()
        .item_types
        .iter()
        .find(|t| t.item_type == item_type)
        .map(|t| {
            t.creator_types
                .iter()
                .map(|c| (c.creator_type.clone(), c.label.clone()))
                .collect()
        })
        .unwrap_or_default();
    if out.is_empty() {
        for ty in ["author", "editor", "contributor", "translator"] {
            out.push((ty.to_owned(), creator_type_label(ty).to_owned()));
        }
    }
    out
}

/// The item type's main creator type (e.g. `author`, `director`, `inventor`).
pub fn primary_creator_type(item_type: &str) -> String {
    zn_base::schema::get_schema()
        .item_types
        .iter()
        .find(|t| t.item_type == item_type)
        .and_then(|t| {
            t.creator_types
                .iter()
                .find(|c| c.primary)
                .or_else(|| t.creator_types.first())
                .map(|c| c.creator_type.clone())
        })
        .unwrap_or_else(|| "author".to_owned())
}

/// Display label for a creator type of the given item type.
pub fn creator_label_for(item_type: &str, creator_type: &str) -> String {
    valid_creator_types(item_type)
        .into_iter()
        .find(|(t, _)| t == creator_type)
        .map(|(_, label)| label)
        .unwrap_or_else(|| creator_type_label(creator_type).to_owned())
}

pub fn extract_creators(detail: &ItemDetail) -> Vec<CreatorDisplay> {
    let Some(arr) = detail.data.get("creators").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|c| {
            let creator_type = c
                .get("creatorType")
                .and_then(Value::as_str)
                .unwrap_or("author")
                .to_owned();
            let full_name = if let Some(name) = c.get("name").and_then(Value::as_str) {
                name.trim().to_owned()
            } else {
                let first = c.get("firstName").and_then(Value::as_str).unwrap_or("").trim();
                let last = c.get("lastName").and_then(Value::as_str).unwrap_or("").trim();
                match (first.is_empty(), last.is_empty()) {
                    (false, false) => format!("{first} {last}"),
                    (false, true) => first.to_owned(),
                    (true, false) => last.to_owned(),
                    (true, true) => String::new(),
                }
            };
            if full_name.is_empty() {
                return None;
            }
            let label = creator_type_label(&creator_type).to_owned();
            Some(CreatorDisplay {
                creator_type,
                label,
                full_name,
            })
        })
        .collect()
}

/// Primary creators for the header subtitle line (authors first, else non-contributors, else all).
pub fn header_authors(detail: &ItemDetail) -> Vec<String> {
    let all = extract_creators(detail);
    let mut pick: Vec<String> = all
        .iter()
        .filter(|c| c.creator_type == "author")
        .map(|c| c.full_name.clone())
        .collect();
    if pick.is_empty() {
        pick = all
            .iter()
            .filter(|c| c.creator_type != "contributor")
            .map(|c| c.full_name.clone())
            .collect();
    }
    if pick.is_empty() {
        pick = all.into_iter().map(|c| c.full_name).collect();
    }
    pick
}

/// Publication / container title shown in green (`theme.journal`) in the header.
pub fn container_venue(detail: &ItemDetail) -> &str {
    for key in [
        "publicationTitle",
        "bookTitle",
        "proceedingsTitle",
        "websiteTitle",
        "blogTitle",
        "publisher",
    ] {
        let v = data_str(detail, key).trim();
        if !v.is_empty() {
            return v;
        }
    }
    ""
}

fn month_index(word: &str) -> Option<usize> {
    let lower = word.trim_end_matches('.').to_ascii_lowercase();
    if lower.len() < 3 {
        return None;
    }
    MONTHS_FULL
        .iter()
        .position(|m| m.starts_with(&lower))
        .map(|i| i + 1)
}

pub fn parse_date(raw: &str) -> Option<ParsedDate> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    // YYYY-MM-DD or YYYY-MM
    let mut dash_parts = s.split('-');
    if let Some(y) = dash_parts.next() {
        if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) {
            let month = dash_parts
                .next()
                .and_then(|m| {
                    let digits: String = m.chars().take_while(|c| c.is_ascii_digit()).collect();
                    digits.parse::<usize>().ok()
                })
                .filter(|m| (1..=12).contains(m));
            return Some(ParsedDate {
                year: y.to_owned(),
                month,
            });
        }
    }

    // Search for a 4-digit year and optional month word
    let mut found_year: Option<String> = None;
    let mut found_month: Option<usize> = None;
    for token in s.split(|c: char| !c.is_alphanumeric()) {
        if token.len() == 4 && token.chars().all(|c| c.is_ascii_digit()) && found_year.is_none() {
            found_year = Some(token.to_owned());
        } else if found_month.is_none() {
            if let Some(m) = month_index(token) {
                found_month = Some(m);
            }
        }
    }

    found_year.map(|year| ParsedDate {
        year,
        month: found_month,
    })
}

/// Secondary publication metadata parts: `volume(issue)`, `pages`, `Month Year`.
pub fn venue_rest_parts(detail: &ItemDetail) -> Vec<String> {
    let mut parts = Vec::new();
    let vol = data_str(detail, "volume").trim();
    let iss = data_str(detail, "issue").trim();
    let vi = match (vol.is_empty(), iss.is_empty()) {
        (false, false) => format!("{vol}({iss})"),
        (false, true) => vol.to_owned(),
        (true, false) => format!("({iss})"),
        (true, true) => String::new(),
    };
    if !vi.is_empty() {
        parts.push(vi);
    }
    let pages = data_str(detail, "pages").trim();
    if !pages.is_empty() {
        parts.push(pages.to_owned());
    }
    if let Some(d) = parse_date(data_str(detail, "date")) {
        let when = match d.month {
            Some(m) if (1..=12).contains(&m) => format!("{} {}", MONTH_ABBR[m - 1], d.year),
            _ => d.year,
        };
        parts.push(when);
    }
    parts
}

fn is_reader_content_type(ct: Option<&str>) -> bool {
    let lower = ct.unwrap_or("").to_ascii_lowercase();
    lower.contains("pdf") || lower.contains("epub") || lower.contains("html")
}

pub fn primary_attachment(children: &[ChildSummary]) -> Option<&ChildSummary> {
    let mut best: Option<(u8, &ChildSummary)> = None;
    for c in children {
        if c.item_type != "attachment" {
            continue;
        }
        if c.link_mode.as_deref() == Some("linked_url") {
            continue;
        }
        if !is_reader_content_type(c.content_type.as_deref()) {
            continue;
        }
        let ct = c.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
        let rank = if ct.contains("pdf") {
            0
        } else if ct.contains("epub") {
            1
        } else {
            2
        };
        if best.map(|(r, _)| rank < r).unwrap_or(true) {
            best = Some((rank, c));
        }
    }
    best.map(|(_, c)| c)
}

pub fn has_pdf_attachment(children: &[ChildSummary]) -> bool {
    children.iter().any(|c| {
        c.item_type == "attachment"
            && c.link_mode.as_deref() != Some("linked_url")
            && c.content_type
                .as_deref()
                .map(|ct| ct.to_ascii_lowercase().contains("pdf"))
                .unwrap_or(false)
    })
}

pub fn reader_button_label(att: &ChildSummary) -> &'static str {
    let ct = att.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    if ct.contains("pdf") {
        "Open PDF"
    } else if ct.contains("epub") {
        "Open EPUB"
    } else {
        "Open snapshot"
    }
}

pub fn attachment_icon_and_color(att: &ChildSummary, muted: Hsla) -> (&'static str, Hsla) {
    if att.link_mode.as_deref() == Some("linked_url") {
        return ("link", rgb(0x0EA5E9).into());
    }
    let ct = att.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    if ct.contains("pdf") {
        ("file-text", rgb(0xEF4444).into())
    } else if ct.contains("epub") {
        ("book-open", rgb(0x10B981).into())
    } else if ct.starts_with("image/") {
        ("image", rgb(0x8B5CF6).into())
    } else if ct.contains("html") {
        ("globe", rgb(0x0EA5E9).into())
    } else {
        ("paperclip", muted)
    }
}

pub fn first_note_title(html: &str) -> String {
    let (_, title) = zn_notes::note_plain_text_and_title(html);
    if title.is_empty() {
        "Untitled note".to_owned()
    } else {
        title
    }
}

pub fn fmt_timestamp(iso: &str) -> String {
    let trimmed = iso.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Format `2026-04-12T14:30:00Z` -> `2026-04-12 14:30`
    if let Some((date, rest)) = trimmed.split_once('T') {
        let time: String = rest.chars().take(5).collect();
        if !time.is_empty() {
            return format!("{date} {time}");
        }
        return date.to_owned();
    }
    trimmed.to_owned()
}

pub fn citation_key_of(detail: &ItemDetail) -> String {
    let direct = data_str(detail, "citationKey").trim();
    if !direct.is_empty() {
        return direct.to_owned();
    }
    for line in data_str(detail, "extra").lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Citation Key:")
            .or_else(|| trimmed.strip_prefix("citation key:"))
        {
            let ck = rest.trim();
            if !ck.is_empty() {
                return ck.to_owned();
            }
        }
    }
    String::new()
}

/// Resolves a collection key into its ancestor-first breadcrumb path (e.g. `["Parent", "Child"]`).
pub fn collection_path(key: &str, collections: &[Collection]) -> Vec<String> {
    let by_key: HashMap<&str, &Collection> = collections
        .iter()
        .map(|c| (c.key.as_str(), c))
        .collect();
    let mut path = Vec::new();
    let mut cur = Some(key);
    let mut guard = 0;
    while let Some(k) = cur {
        guard += 1;
        if guard > 32 {
            break;
        }
        if let Some(col) = by_key.get(k) {
            path.push(col.name.clone());
            cur = col.parent_key.as_deref();
        } else {
            if path.is_empty() {
                path.push(k.to_owned());
            }
            break;
        }
    }
    path.reverse();
    path
}

// ---------------------------------------------------------------------------
// CSS Color Parsing (for Rich Notes)
// ---------------------------------------------------------------------------

pub fn parse_css_color(raw: &str) -> Option<Hsla> {
    let s = raw.trim();
    if s.starts_with('#') {
        return parse_hex_color(s);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<f32>().ok()?.clamp(0.0, 255.0) as u32;
            let g = parts[1].parse::<f32>().ok()?.clamp(0.0, 255.0) as u32;
            let b = parts[2].parse::<f32>().ok()?.clamp(0.0, 255.0) as u32;
            let a = if let Some(a_str) = parts.get(3) {
                let f = if let Some(pct) = a_str.strip_suffix('%') {
                    pct.parse::<f32>().ok()? / 100.0
                } else {
                    a_str.parse::<f32>().ok()?
                };
                (f.clamp(0.0, 1.0) * 255.0).round() as u32
            } else {
                255
            };
            return Some(rgba((r << 24) | (g << 16) | (b << 8) | a).into());
        }
    }
    match lower.as_str() {
        "yellow" => Some(rgb(0xFFD400).into()),
        "green" => Some(rgb(0x5FB236).into()),
        "blue" => Some(rgb(0x2EA8E5).into()),
        "pink" | "magenta" => Some(rgb(0xE56EEE).into()),
        "red" => Some(rgb(0xFF6666).into()),
        "purple" | "violet" => Some(rgb(0xA28AE5).into()),
        "orange" => Some(rgb(0xF19837).into()),
        "gray" | "grey" => Some(rgb(0xAAAAAA).into()),
        "black" => Some(rgb(0x000000).into()),
        "white" => Some(rgb(0xFFFFFF).into()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Attachment Helpers: Canonical Naming, Types, File Size, Explorer Reveal
// ---------------------------------------------------------------------------

pub fn infer_content_type_from_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain",
        _ => "application/octet-stream",
    }
}

pub fn is_image_attachment(att: &ChildSummary, path: Option<&str>) -> bool {
    if att
        .content_type
        .as_deref()
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("image/"))
    {
        return true;
    }
    let check_ext = |s: &str| {
        matches!(
            Path::new(s)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
        )
    };
    path.is_some_and(check_ext) || check_ext(&att.title)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn sanitize_filename_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = false;
    for ch in raw.chars() {
        let forbidden = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || ch.is_control();
        if forbidden {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim_matches(|c: char| c == ' ' || c == '.').to_owned()
}

fn first_author_lastname(detail: &ItemDetail) -> String {
    let Some(arr) = detail.data.get("creators").and_then(Value::as_array) else {
        return String::new();
    };
    let pick = arr
        .iter()
        .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
        .or_else(|| arr.first());
    let Some(creator) = pick else {
        return String::new();
    };
    let raw = creator
        .get("lastName")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            creator
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            creator
                .get("firstName")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or("");
    sanitize_filename_segment(raw)
}

fn attachment_extension(att: &ChildSummary) -> String {
    if let Some(ext) = Path::new(&att.title).extension().and_then(|e| e.to_str()) {
        let clean: String = ext
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if !clean.is_empty() && clean.len() <= 6 {
            return clean;
        }
    }
    let ct = att.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    if ct.contains("pdf") {
        "pdf".into()
    } else if ct.contains("epub") {
        "epub".into()
    } else if ct.contains("html") {
        "html".into()
    } else if ct.contains("png") {
        "png".into()
    } else if ct.contains("jpeg") || ct.contains("jpg") {
        "jpg".into()
    } else {
        "pdf".into()
    }
}

/// Generates a canonical cross-platform-safe Zotero attachment filename:
/// `FirstAuthor - Year - ShortTitle.ext`.
pub fn canonical_attachment_filename(detail: &ItemDetail, att: &ChildSummary) -> String {
    let author = first_author_lastname(detail);
    let year = parse_date(data_str(detail, "date"))
        .map(|d| d.year)
        .unwrap_or_default();
    let title_clean = sanitize_filename_segment(data_str(detail, "title"));
    let short_title: String = if title_clean.chars().count() > 64 {
        let mut s: String = title_clean.chars().take(64).collect();
        if let Some(pos) = s.rfind(' ') {
            if pos >= 24 {
                s.truncate(pos);
            }
        }
        s.trim_end_matches(|c: char| c == ' ' || c == '-' || c == '.')
            .to_owned()
    } else {
        title_clean
    };

    let mut parts = Vec::new();
    if !author.is_empty() {
        parts.push(author);
    }
    if !year.is_empty() {
        parts.push(year);
    }
    if !short_title.is_empty() {
        parts.push(short_title);
    }
    let stem = if parts.is_empty() {
        let raw_stem = Path::new(&att.title)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&att.title);
        let fallback = sanitize_filename_segment(raw_stem);
        if fallback.is_empty() {
            "Attachment".to_owned()
        } else {
            fallback
        }
    } else {
        parts.join(" - ")
    };

    let ext = attachment_extension(att);
    format!("{stem}.{ext}")
}

// ---------------------------------------------------------------------------
// Locate / OpenURL Engine URL Builders & OS Launchers
// ---------------------------------------------------------------------------

pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

pub fn normalize_doi(raw: &str) -> String {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("https://doi.org/") {
        return s["https://doi.org/".len()..].trim().to_owned();
    }
    if lower.starts_with("http://doi.org/") {
        return s["http://doi.org/".len()..].trim().to_owned();
    }
    if lower.starts_with("https://dx.doi.org/") {
        return s["https://dx.doi.org/".len()..].trim().to_owned();
    }
    if lower.starts_with("http://dx.doi.org/") {
        return s["http://dx.doi.org/".len()..].trim().to_owned();
    }
    if lower.starts_with("doi:") {
        return s[4..].trim().to_owned();
    }
    s.to_owned()
}

fn extract_extra_field(detail: &ItemDetail, prefix: &str) -> String {
    let lower_prefix = prefix.to_ascii_lowercase();
    for line in data_str(detail, "extra").lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_lowercase().starts_with(&lower_prefix) {
            let val = trimmed[prefix.len()..].trim();
            if !val.is_empty() {
                return val.to_owned();
            }
        }
    }
    String::new()
}

pub fn build_doi_url(detail: &ItemDetail) -> Option<String> {
    let raw = {
        let d = data_str(detail, "DOI").trim();
        if !d.is_empty() {
            d.to_owned()
        } else {
            extract_extra_field(detail, "DOI:")
        }
    };
    let doi = normalize_doi(&raw);
    if doi.is_empty() {
        None
    } else {
        Some(format!("https://doi.org/{doi}"))
    }
}

pub fn build_item_url(detail: &ItemDetail) -> Option<String> {
    let url = data_str(detail, "url").trim();
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(url.to_owned())
    } else {
        None
    }
}

fn item_search_query(detail: &ItemDetail) -> Option<String> {
    let title = data_str(detail, "title").trim();
    if !title.is_empty() {
        return Some(title.to_owned());
    }
    let doi = normalize_doi(data_str(detail, "DOI"));
    if !doi.is_empty() {
        return Some(doi);
    }
    None
}

pub fn build_google_scholar_url(detail: &ItemDetail) -> Option<String> {
    let q = item_search_query(detail)?;
    Some(format!(
        "https://scholar.google.com/scholar?q={}",
        percent_encode_component(&q)
    ))
}

pub fn build_semantic_scholar_url(detail: &ItemDetail) -> Option<String> {
    let q = item_search_query(detail)?;
    Some(format!(
        "https://www.semanticscholar.org/search?q={}",
        percent_encode_component(&q)
    ))
}

pub fn build_pubmed_url(detail: &ItemDetail) -> Option<String> {
    let pmid = {
        let direct = data_str(detail, "PMID").trim();
        if !direct.is_empty() {
            direct.to_owned()
        } else {
            extract_extra_field(detail, "PMID:")
        }
    };
    if !pmid.is_empty() {
        return Some(format!(
            "https://pubmed.ncbi.nlm.nih.gov/?term={}",
            percent_encode_component(&pmid)
        ));
    }
    let q = item_search_query(detail)?;
    Some(format!(
        "https://pubmed.ncbi.nlm.nih.gov/?term={}",
        percent_encode_component(&q)
    ))
}

pub fn build_crossref_url(detail: &ItemDetail) -> Option<String> {
    let doi = normalize_doi(data_str(detail, "DOI"));
    let q = if !doi.is_empty() {
        doi
    } else {
        item_search_query(detail)?
    };
    Some(format!(
        "https://search.crossref.org/?q={}",
        percent_encode_component(&q)
    ))
}

/// Builds a Z39.88-2004 (OpenURL 1.0 KEV) resolver link matching `gpui-ui/src/locate/openurl.ts`.
pub fn build_openurl(detail: &ItemDetail, resolver: &str) -> Option<String> {
    let base = resolver.trim();
    let lower = base.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }

    let title = data_str(detail, "title").trim();
    let doi = normalize_doi(data_str(detail, "DOI"));
    let issn = data_str(detail, "ISSN").trim();
    let isbn = data_str(detail, "ISBN").trim();
    let jtitle = container_venue(detail).trim();
    if title.is_empty() && doi.is_empty() && issn.is_empty() && isbn.is_empty() && jtitle.is_empty()
    {
        return None;
    }

    let item_type = data_str(detail, "itemType");
    let is_book = matches!(
        item_type,
        "book" | "bookSection" | "encyclopediaArticle" | "dictionaryEntry" | "thesis" | "report"
    );
    let genre = match item_type {
        "journalArticle" | "magazineArticle" | "newspaperArticle" => "article",
        "conferencePaper" => "conference",
        "preprint" => "preprint",
        "book" => "book",
        "bookSection" | "encyclopediaArticle" | "dictionaryEntry" => "bookitem",
        "thesis" => "dissertation",
        "report" => "report",
        _ => "document",
    };

    let mut params: Vec<(&str, String)> = vec![
        ("url_ver", "Z39.88-2004".into()),
        ("ctx_ver", "Z39.88-2004".into()),
        (
            "rft_val_fmt",
            if is_book {
                "info:ofi/fmt:kev:mtx:book".into()
            } else {
                "info:ofi/fmt:kev:mtx:journal".into()
            },
        ),
        ("rft.genre", genre.into()),
    ];

    if !is_book {
        if !title.is_empty() {
            params.push(("rft.atitle", title.to_owned()));
        }
        if !jtitle.is_empty() {
            params.push(("rft.jtitle", jtitle.to_owned()));
        }
    } else if matches!(
        item_type,
        "bookSection" | "encyclopediaArticle" | "dictionaryEntry"
    ) {
        if !title.is_empty() {
            params.push(("rft.atitle", title.to_owned()));
        }
        let bt = data_str(detail, "bookTitle").trim();
        if !bt.is_empty() {
            params.push(("rft.btitle", bt.to_owned()));
        }
    } else if !title.is_empty() {
        params.push(("rft.btitle", title.to_owned()));
    }

    for (k, f) in [
        ("rft.volume", "volume"),
        ("rft.issue", "issue"),
        ("rft.date", "date"),
        ("rft.issn", "ISSN"),
        ("rft.isbn", "ISBN"),
    ] {
        let v = data_str(detail, f).trim();
        if !v.is_empty() {
            params.push((k, v.to_owned()));
        }
    }

    let pages = data_str(detail, "pages").trim();
    if !pages.is_empty() {
        if let Some((s, e)) = pages
            .split_once('-')
            .or_else(|| pages.split_once('–'))
            .or_else(|| pages.split_once('—'))
        {
            if !s.trim().is_empty() {
                params.push(("rft.spage", s.trim().to_owned()));
            }
            if !e.trim().is_empty() {
                params.push(("rft.epage", e.trim().to_owned()));
            }
        } else {
            params.push(("rft.spage", pages.to_owned()));
        }
    }

    let last = first_author_lastname(detail);
    if !last.is_empty() {
        params.push(("rft.aulast", last));
    }
    if !doi.is_empty() {
        params.push(("rft_id", format!("info:doi/{doi}")));
    }

    let query = params
        .into_iter()
        .map(|(k, v)| format!("{k}={}", percent_encode_component(&v)))
        .collect::<Vec<_>>()
        .join("&");

    let (head, frag) = match base.find('#') {
        Some(pos) => (&base[..pos], &base[pos..]),
        None => (base, ""),
    };
    let sep = if head.contains('?') {
        if head.ends_with('?') || head.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    Some(format!("{head}{sep}{query}{frag}"))
}

pub fn open_external_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty URL".into());
    }
    #[cfg(target_arch = "wasm32")]
    {
        zn_ui_theme::platform::open_external_url(trimmed)
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Platform-appropriate compact button label for revealing an attachment on disk.
pub fn file_manager_button_label() -> &'static str {
    if cfg!(target_os = "windows") {
        "Explorer"
    } else if cfg!(target_os = "macos") {
        "Reveal"
    } else {
        "Show in Files"
    }
}

/// Platform-appropriate file manager display name for user-facing status toasts.
pub fn file_manager_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Explorer"
    } else if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "Files"
    }
}

pub fn reveal_in_file_manager(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("No file path available".into());
    }
    #[cfg(target_arch = "wasm32")]
    {
        zn_ui_theme::platform::reveal_in_file_manager(Path::new(trimmed))
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        let normalized = trimmed.replace('/', "\\");
        std::process::Command::new("explorer")
            .arg(format!("/select,{normalized}"))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        std::process::Command::new("open")
            .args(["-R", trimmed])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        let p = Path::new(trimmed);
        let target = if p.is_dir() {
            trimmed
        } else {
            p.parent().and_then(|parent| parent.to_str()).unwrap_or(trimmed)
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Backward-compatible alias for [`reveal_in_file_manager`].
#[allow(dead_code)]
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    reveal_in_file_manager(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, json};

    fn sample_detail() -> ItemDetail {
        let mut data = Map::new();
        data.insert("key".into(), json!("ABCD1234"));
        data.insert("itemType".into(), json!("journalArticle"));
        data.insert(
            "title".into(),
            json!("Liver Transplant: Outcomes <2025> / A*B?C|D"),
        );
        data.insert("date".into(), json!("2025-04-12"));
        data.insert("DOI".into(), json!("https://doi.org/10.1056/NEJMoa2400123"));
        data.insert("url".into(), json!("https://example.org/paper/123"));
        data.insert(
            "publicationTitle".into(),
            json!("New England Journal of Medicine"),
        );
        data.insert("volume".into(), json!("392"));
        data.insert("issue".into(), json!("14"));
        data.insert("pages".into(), json!("1201-1215"));
        data.insert(
            "creators".into(),
            json!([
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
            ]),
        );
        ItemDetail {
            data,
            children: Vec::new(),
            collections: Vec::new(),
            tags: Vec::new(),
            related: None,
        }
    }

    fn sample_att(title: &str, ct: &str) -> ChildSummary {
        ChildSummary {
            key: "ATT12345".into(),
            item_type: "attachment".into(),
            title: title.into(),
            content_type: Some(ct.into()),
            link_mode: Some("imported_file".into()),
            has_file: true,
            annotation_count: 0,
        }
    }

    #[test]
    fn creator_names_join_split_and_round_trip_modes() {
        assert_eq!(join_creator_name("Jane", "Smith"), "Jane Smith");
        assert_eq!(join_creator_name("", "Smith"), "Smith");
        assert_eq!(
            split_creator_name("Mary Jane Watson"),
            ("Mary Jane".to_owned(), "Watson".to_owned())
        );
        assert_eq!(split_creator_name("Aristotle"), (String::new(), "Aristotle".to_owned()));

        let two = creator_row_from_json(&json!({"creatorType": "editor", "firstName": "A", "lastName": "B"}));
        assert!(two.two_field && two.first == "A" && two.last == "B" && two.creator_type == "editor");
        let named = creator_row_from_json(&json!({"creatorType": "author", "name": "WHO"}));
        assert!(!named.two_field && named.last == "WHO");
        let flagged = creator_row_from_json(&json!({"creatorType": "author", "lastName": "ACME", "fieldMode": 1}));
        assert!(!flagged.two_field && flagged.last == "ACME");

        assert_eq!(
            creator_to_json("author", false, "WHO", ""),
            Some(json!({"creatorType": "author", "name": "WHO"}))
        );
        assert_eq!(
            creator_to_json("author", true, "Smith", "Jane"),
            Some(json!({"creatorType": "author", "firstName": "Jane", "lastName": "Smith"}))
        );
        assert_eq!(creator_to_json("author", true, " ", ""), None);
        assert!(valid_creator_types("journalArticle").iter().any(|(t, _)| t == "editor"));
        assert_eq!(primary_creator_type("patent"), "inventor");
    }

    #[test]
    fn canonical_filename_sanitizes_windows_chars() {
        let det = sample_detail();
        let att = sample_att("download.pdf", "application/pdf");
        let name = canonical_attachment_filename(&det, &att);
        assert_eq!(name, "Smith - 2025 - Liver Transplant Outcomes 2025 A B C D.pdf");
        for bad in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
            assert!(!name.contains(bad), "filename contained forbidden char {bad}");
        }
    }

    #[test]
    fn canonical_filename_handles_missing_metadata() {
        let mut data = Map::new();
        data.insert("key".into(), json!("EMPTY001"));
        data.insert("itemType".into(), json!("document"));
        let det = ItemDetail {
            data,
            children: Vec::new(),
            collections: Vec::new(),
            tags: Vec::new(),
            related: None,
        };
        let att = sample_att("report:final?.epub", "application/epub+zip");
        assert_eq!(canonical_attachment_filename(&det, &att), "report final.epub");
    }

    #[test]
    fn locate_engine_url_builders() {
        let det = sample_detail();
        assert_eq!(
            build_doi_url(&det).as_deref(),
            Some("https://doi.org/10.1056/NEJMoa2400123")
        );
        assert_eq!(
            build_item_url(&det).as_deref(),
            Some("https://example.org/paper/123")
        );
        let gs = build_google_scholar_url(&det).unwrap();
        assert!(gs.starts_with("https://scholar.google.com/scholar?q="));
        assert!(gs.contains("Liver%20Transplant"));

        let s2 = build_semantic_scholar_url(&det).unwrap();
        assert!(s2.starts_with("https://www.semanticscholar.org/search?q="));

        let pm = build_pubmed_url(&det).unwrap();
        assert!(pm.starts_with("https://pubmed.ncbi.nlm.nih.gov/?term="));

        let cr = build_crossref_url(&det).unwrap();
        assert_eq!(
            cr,
            "https://search.crossref.org/?q=10.1056%2FNEJMoa2400123"
        );

        let openurl = build_openurl(&det, "https://library.example.edu/openurl?sid=zinc#top")
            .unwrap();
        assert!(openurl.starts_with("https://library.example.edu/openurl?sid=zinc&url_ver=Z39.88-2004"));
        assert!(openurl.contains("rft.genre=article"));
        assert!(openurl.contains("rft.aulast=Smith"));
        assert!(openurl.contains("rft.spage=1201&rft.epage=1215"));
        assert!(openurl.contains("rft_id=info%3Adoi%2F10.1056%2FNEJMoa2400123"));
        assert!(openurl.ends_with("#top"));

        // Invalid or empty resolver returns None
        assert!(build_openurl(&det, "").is_none());
        assert!(build_openurl(&det, "ftp://invalid.example").is_none());
    }
}
