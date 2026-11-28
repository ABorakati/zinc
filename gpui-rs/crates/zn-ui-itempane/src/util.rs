use std::collections::HashMap;

use gpui::{Hsla, rgb};
use serde_json::Value;
use zn_ui_state::{ChildSummary, Collection, ItemDetail};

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
