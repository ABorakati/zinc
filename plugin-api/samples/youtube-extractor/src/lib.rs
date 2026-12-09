//! YouTube Video Extractor: a clean-room, data-only `zinc:plugin/web-extractor@0.1.0` sample.
//!
//! Built against the `plugin-extractor` world (`features = ["extractor"]`), requiring zero host
//! capabilities (`permissions.capabilities = []`). Receives a page URL and HTML snapshot over the
//! sandboxed WIT ABI and returns Zotero-compatible `videoRecording` metadata.
//!
//! Extraction layers (highest precedence first):
//! 1. Embedded `ytInitialPlayerResponse` JSON (`videoDetails` + `microformat.playerMicroformatRenderer`)
//! 2. Schema.org `VideoObject` microdata (`itemprop="..."`) and JSON-LD (`application/ld+json`)
//! 3. OpenGraph (`og:*`) and standard HTML `<meta>` / `<title>` / `<link rel="canonical">` fallbacks

use zinc_plugin::json::{json, serde_json, Value};
use zinc_plugin::prelude::*;

/// Display label reported by `detect` and declared in `manifest.json`.
pub const EXTRACTOR_LABEL: &str = "YouTube Video Extractor";
/// Site-specific extractor priority (lower runs first; 100 is standard default).
pub const EXTRACTOR_PRIORITY: u16 = 50;
const MAX_TAGS: usize = 20;

/// Extracted YouTube video metadata before serialization into a Zotero `videoRecording` item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YoutubeMetadata {
    pub video_id: Option<String>,
    pub canonical_url: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub running_time: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
}

/// Parses a YouTube video ID from a watch, shorts, or `youtu.be` URL.
///
/// Returns `None` for non-YouTube domains and non-video YouTube pages (home, search, channels,
/// playlists, etc.).
pub fn parse_youtube_video_id(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = strip_http_scheme(trimmed)?;
    let (authority, path_and_query) = split_authority_and_rest(rest);
    let host = strip_port_and_userinfo(authority).to_ascii_lowercase();

    let without_fragment = path_and_query.split('#').next().unwrap_or("");
    let (path, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_fragment, None),
    };

    if matches!(host.as_str(), "youtu.be" | "www.youtu.be") {
        let seg = path.trim_start_matches('/').split('/').next()?;
        return validate_video_id(seg);
    }

    if matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    ) {
        let norm_path = path.trim_start_matches('/');
        if norm_path == "watch" || norm_path == "watch/" {
            let q = query?;
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "v" {
                        return validate_video_id(v);
                    }
                }
            }
            return None;
        }
        if let Some(after_shorts) = norm_path.strip_prefix("shorts/") {
            let seg = after_shorts.split('/').next()?;
            return validate_video_id(seg);
        }
    }

    None
}

/// Formats an ISO-8601 duration (for example `PT3M33S`, `PT1H02M05S`, `P1DT2H3M4S`) into a
/// human-readable Zotero `runningTime` string (`3:33`, `1:02:05`, `26:03:04`).
pub fn format_iso8601_duration(raw: &str) -> Option<String> {
    let s = raw.trim();
    let rest = s.strip_prefix('P').or_else(|| s.strip_prefix('p'))?;
    if rest.is_empty() {
        return None;
    }

    let (date_part, time_part) = match rest.find(['T', 't']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };

    let mut total_secs: u64 = 0;
    let mut saw_unit = false;

    if !date_part.is_empty() {
        let mut num = String::new();
        for ch in date_part.chars() {
            if ch.is_ascii_digit() {
                num.push(ch);
            } else {
                let val: u64 = num.parse().ok()?;
                num.clear();
                match ch.to_ascii_uppercase() {
                    'D' => {
                        total_secs = total_secs.checked_add(val.checked_mul(86_400)?)?;
                        saw_unit = true;
                    }
                    'W' => {
                        total_secs = total_secs.checked_add(val.checked_mul(604_800)?)?;
                        saw_unit = true;
                    }
                    _ => return None,
                }
            }
        }
        if !num.is_empty() {
            return None;
        }
    }

    if let Some(tp) = time_part {
        if tp.is_empty() {
            return None;
        }
        let mut num = String::new();
        for ch in tp.chars() {
            if ch.is_ascii_digit() || ch == '.' || ch == ',' {
                num.push(if ch == ',' { '.' } else { ch });
            } else {
                let whole = num.split('.').next().unwrap_or("");
                let val: u64 = whole.parse().ok()?;
                num.clear();
                match ch.to_ascii_uppercase() {
                    'H' => {
                        total_secs = total_secs.checked_add(val.checked_mul(3_600)?)?;
                        saw_unit = true;
                    }
                    'M' => {
                        total_secs = total_secs.checked_add(val.checked_mul(60)?)?;
                        saw_unit = true;
                    }
                    'S' => {
                        total_secs = total_secs.checked_add(val)?;
                        saw_unit = true;
                    }
                    _ => return None,
                }
            }
        }
        if !num.is_empty() {
            return None;
        }
    }

    if !saw_unit {
        return None;
    }

    Some(format_seconds(total_secs))
}

/// Formats a duration in seconds as `M:SS` (under 1 hour) or `H:MM:SS` (1 hour or longer).
pub fn format_seconds(total_secs: u64) -> String {
    let hours = total_secs / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Pure detection helper for YouTube video pages.
pub fn detect_video(url: &str, _html: &str) -> Option<DetectResult> {
    parse_youtube_video_id(url)?;
    Some(DetectResult {
        item_type: "videoRecording".to_owned(),
        label: Some(EXTRACTOR_LABEL.to_owned()),
        priority: EXTRACTOR_PRIORITY,
        multi_item: false,
    })
}

/// Pure extraction helper returning structured metadata for a YouTube video page.
pub fn extract_youtube_metadata(url: &str, html: &str) -> Option<YoutubeMetadata> {
    let url_video_id = parse_youtube_video_id(url);
    let player = extract_player_response(html);
    let microdata = extract_microdata(html);
    let jsonld = extract_jsonld_video(html);
    let og = extract_opengraph_and_html(html);

    let video_id = url_video_id
        .or(player.video_id)
        .or(microdata.video_id)
        .or_else(|| og.canonical_url.as_deref().and_then(parse_youtube_video_id));

    // If neither URL nor page metadata yields a YouTube video ID, do not claim the page.
    let video_id_str = video_id.as_deref()?;

    let canonical_url = format!("https://www.youtube.com/watch?v={video_id_str}");

    let title = player
        .title
        .or(microdata.title)
        .or(jsonld.title)
        .or(og.title)
        .and_then(|t| clean_youtube_title(&t));

    let author = player
        .author
        .or(microdata.author)
        .or(jsonld.author)
        .or(og.author)
        .and_then(|a| non_empty_trimmed(&a));

    let date = player
        .date
        .or(microdata.date)
        .or(jsonld.date)
        .and_then(|d| normalize_date(&d));

    let running_time = player
        .running_time
        .or(microdata.running_time)
        .or(jsonld.running_time);

    let description = player
        .description
        .or(microdata.description)
        .or(jsonld.description)
        .or(og.description)
        .and_then(|d| non_empty_trimmed(&d));

    let tags = if !player.tags.is_empty() {
        player.tags
    } else {
        og.tags
    };

    Some(YoutubeMetadata {
        video_id,
        canonical_url,
        title,
        author,
        date,
        running_time,
        description,
        tags,
    })
}

/// Converts extracted [`YoutubeMetadata`] into a WIT [`ExtractedItem`] carrying Zotero-compatible
/// `videoRecording` item JSON.
pub fn metadata_to_extracted_item(meta: &YoutubeMetadata) -> ExtractedItem {
    let mut obj = serde_json::Map::new();
    obj.insert("itemType".to_owned(), Value::String("videoRecording".to_owned()));

    if let Some(title) = &meta.title {
        obj.insert("title".to_owned(), Value::String(title.clone()));
    }
    if let Some(author) = &meta.author {
        obj.insert(
            "creators".to_owned(),
            json!([{ "creatorType": "creator", "name": author }]),
        );
    }
    if let Some(date) = &meta.date {
        obj.insert("date".to_owned(), Value::String(date.clone()));
    }
    if let Some(running_time) = &meta.running_time {
        obj.insert("runningTime".to_owned(), Value::String(running_time.clone()));
    }
    obj.insert("url".to_owned(), Value::String(meta.canonical_url.clone()));
    if let Some(description) = &meta.description {
        obj.insert("abstractNote".to_owned(), Value::String(description.clone()));
    }
    obj.insert("libraryCatalog".to_owned(), Value::String("YouTube".to_owned()));

    if let Some(video_id) = &meta.video_id {
        obj.insert(
            "extra".to_owned(),
            Value::String(format!("YouTube Video ID: {video_id}")),
        );
    }
    if !meta.tags.is_empty() {
        let tags: Vec<Value> = meta.tags.iter().map(|t| json!({ "tag": t })).collect();
        obj.insert("tags".to_owned(), Value::Array(tags));
    }

    let snapshot_title = meta.title.as_ref().map(|t| format!("{t} — YouTube"));

    ExtractedItem {
        item_json: Value::Object(obj).to_string(),
        pdf_urls: Vec::new(),
        snapshot_title,
    }
}

/// Extracts a single `videoRecording` item from a YouTube page, or returns an empty `Vec`.
pub fn extract_video(url: &str, html: &str) -> Vec<ExtractedItem> {
    match extract_youtube_metadata(url, html) {
        Some(meta) if meta.title.is_some() || meta.author.is_some() || meta.video_id.is_some() => {
            vec![metadata_to_extracted_item(&meta)]
        }
        _ => Vec::new(),
    }
}

// ============================================================================
// Partial Source Extractors
// ============================================================================

#[derive(Default)]
struct PartialMeta {
    video_id: Option<String>,
    canonical_url: Option<String>,
    title: Option<String>,
    author: Option<String>,
    date: Option<String>,
    running_time: Option<String>,
    description: Option<String>,
    tags: Vec<String>,
}

/// Extracts metadata from `var ytInitialPlayerResponse = {...};` embedded in YouTube HTML.
fn extract_player_response(html: &str) -> PartialMeta {
    let mut out = PartialMeta::default();
    let Some(json_slice) = find_assigned_json_object(html, "ytInitialPlayerResponse") else {
        return out;
    };
    let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
        return out;
    };

    if let Some(vd) = val.get("videoDetails").and_then(Value::as_object) {
        out.video_id = vd
            .get("videoId")
            .and_then(Value::as_str)
            .and_then(validate_video_id);
        out.title = vd.get("title").and_then(Value::as_str).and_then(non_empty_trimmed);
        out.author = vd.get("author").and_then(Value::as_str).and_then(non_empty_trimmed);
        out.description = vd
            .get("shortDescription")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed);
        out.running_time = vd
            .get("lengthSeconds")
            .and_then(parse_seconds_value)
            .map(format_seconds);
        if let Some(keywords) = vd.get("keywords").and_then(Value::as_array) {
            out.tags = dedup_tags(keywords.iter().filter_map(Value::as_str));
        }
    }

    if let Some(mf) = val
        .get("microformat")
        .and_then(|m| m.get("playerMicroformatRenderer"))
        .and_then(Value::as_object)
    {
        if out.title.is_none() {
            out.title = mf
                .get("title")
                .and_then(|t| t.get("simpleText"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
        }
        if out.author.is_none() {
            out.author = mf
                .get("ownerChannelName")
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
        }
        if out.description.is_none() {
            out.description = mf
                .get("description")
                .and_then(|d| d.get("simpleText"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
        }
        if out.running_time.is_none() {
            out.running_time = mf
                .get("lengthSeconds")
                .and_then(parse_seconds_value)
                .map(format_seconds);
        }
        out.date = mf
            .get("publishDate")
            .or_else(|| mf.get("uploadDate"))
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed);
        out.canonical_url = mf
            .get("canonicalUrl")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed);
    }

    out
}

/// Extracts Schema.org `VideoObject` HTML microdata (`itemprop="..."`), tracking nested
/// `itemprop="author"` spans so the channel name does not overwrite the video title.
fn extract_microdata(html: &str) -> PartialMeta {
    let mut out = PartialMeta::default();
    let mut author_depth: usize = 0;

    for tag in scan_html_tags(html) {
        if tag.is_closing {
            if author_depth > 0 && tag.name.eq_ignore_ascii_case("span") {
                author_depth -= 1;
            }
            continue;
        }

        let itemprop = tag.attr("itemprop");
        if tag.name.eq_ignore_ascii_case("span") {
            if author_depth > 0 {
                if !tag.is_self_closing {
                    author_depth += 1;
                }
            } else if itemprop.is_some_and(|p| p.eq_ignore_ascii_case("author")) {
                if !tag.is_self_closing {
                    author_depth = 1;
                }
                if let Some(content) = tag.attr("content").and_then(non_empty_trimmed) {
                    if out.author.is_none() {
                        out.author = Some(content);
                    }
                }
                continue;
            }
        }

        let Some(prop) = itemprop else { continue };
        let value = tag
            .attr("content")
            .or_else(|| tag.attr("href"))
            .and_then(non_empty_trimmed);
        let Some(val) = value else { continue };

        if author_depth > 0 {
            if prop.eq_ignore_ascii_case("name") && out.author.is_none() {
                out.author = Some(val);
            }
            continue;
        }

        match prop.to_ascii_lowercase().as_str() {
            "name" if out.title.is_none() => out.title = Some(val),
            "identifier" | "videoid" if out.video_id.is_none() => {
                out.video_id = validate_video_id(&val);
            }
            "duration" if out.running_time.is_none() => {
                out.running_time = format_iso8601_duration(&val);
            }
            "datepublished" if out.date.is_none() => out.date = Some(val),
            "uploaddate" if out.date.is_none() => out.date = Some(val),
            "description" if out.description.is_none() => out.description = Some(val),
            "url" if out.canonical_url.is_none() => out.canonical_url = Some(val),
            _ => {}
        }
    }

    out
}

/// Extracts Schema.org `VideoObject` fields from `<script type="application/ld+json">` blocks.
fn extract_jsonld_video(html: &str) -> PartialMeta {
    let mut out = PartialMeta::default();
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find("<script") {
        let start = cursor + rel;
        let Some(open_end_rel) = lower[start..].find('>') else {
            break;
        };
        let open_end = start + open_end_rel;
        let open_tag = &html[start..=open_end];

        let Some(close_rel) = lower[open_end + 1..].find("</script") else {
            break;
        };
        let body = html[open_end + 1..open_end + 1 + close_rel].trim();
        cursor = open_end + 1 + close_rel + "</script".len();

        if !open_tag.to_ascii_lowercase().contains("application/ld+json") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(body) else {
            continue;
        };

        if let Some(video_obj) = find_video_object(&val) {
            if out.title.is_none() {
                out.title = video_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed);
            }
            if out.author.is_none() {
                out.author = extract_jsonld_author(video_obj.get("author"));
            }
            if out.date.is_none() {
                out.date = video_obj
                    .get("datePublished")
                    .or_else(|| video_obj.get("uploadDate"))
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed);
            }
            if out.running_time.is_none() {
                out.running_time = video_obj
                    .get("duration")
                    .and_then(Value::as_str)
                    .and_then(format_iso8601_duration);
            }
            if out.description.is_none() {
                out.description = video_obj
                    .get("description")
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed);
            }
            if out.canonical_url.is_none() {
                out.canonical_url = video_obj
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed);
            }
        }
    }

    out
}

/// Extracts OpenGraph (`og:*`) and standard HTML `<meta>`, `<link rel="canonical">`, and `<title>`.
fn extract_opengraph_and_html(html: &str) -> PartialMeta {
    let mut out = PartialMeta::default();
    let mut fallback_title: Option<String> = None;
    let mut fallback_desc: Option<String> = None;

    for tag in scan_html_tags(html) {
        if tag.is_closing {
            continue;
        }
        if tag.name.eq_ignore_ascii_case("meta") {
            let key = tag.attr("property").or_else(|| tag.attr("name"));
            let content = tag.attr("content").and_then(non_empty_trimmed);
            if let (Some(k), Some(v)) = (key, content) {
                match k.to_ascii_lowercase().as_str() {
                    "og:title" if out.title.is_none() => out.title = Some(v),
                    "title" | "twitter:title" if fallback_title.is_none() => fallback_title = Some(v),
                    "og:description" if out.description.is_none() => out.description = Some(v),
                    "description" | "twitter:description" if fallback_desc.is_none() => {
                        fallback_desc = Some(v);
                    }
                    "og:url" if out.canonical_url.is_none() => out.canonical_url = Some(v),
                    "author" if out.author.is_none() => out.author = Some(v),
                    "keywords" if out.tags.is_empty() => {
                        out.tags = dedup_tags(v.split(','));
                    }
                    _ => {}
                }
            }
        } else if tag.name.eq_ignore_ascii_case("link")
            && tag.attr("rel").is_some_and(|r| r.eq_ignore_ascii_case("canonical"))
            && out.canonical_url.is_none()
        {
            out.canonical_url = tag.attr("href").and_then(non_empty_trimmed);
        }
    }

    if out.title.is_none() {
        out.title = fallback_title.or_else(|| extract_title_element(html));
    }
    if out.description.is_none() {
        out.description = fallback_desc;
    }

    out
}

// ============================================================================
// Low-Level HTML, URL, and JSON Helpers
// ============================================================================

fn strip_http_scheme(url: &str) -> Option<&str> {
    if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        Some(&url[8..])
    } else if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        Some(&url[7..])
    } else {
        None
    }
}

fn split_authority_and_rest(rest: &str) -> (&str, &str) {
    match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    }
}

fn strip_port_and_userinfo(authority: &str) -> &str {
    let hostport = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    match hostport.split_once(':') {
        Some((host, _)) => host,
        None => hostport,
    }
}

fn validate_video_id(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.len() < 6 || trimmed.len() > 32 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn clean_youtube_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_suffix(" - YouTube")
        .or_else(|| trimmed.strip_suffix(" — YouTube"))
        .unwrap_or(trimmed)
        .trim();
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

fn normalize_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Trim ISO-8601 time/timezone suffix when a clean YYYY-MM-DD date prefix is present.
    if trimmed.len() >= 10 {
        let prefix = &trimmed[..10];
        let b = prefix.as_bytes();
        let is_ymd = b[0..4].iter().all(u8::is_ascii_digit)
            && b[4] == b'-'
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[7] == b'-'
            && b[8..10].iter().all(u8::is_ascii_digit);
        if is_ymd && (trimmed.len() == 10 || matches!(trimmed.as_bytes()[10], b'T' | b't' | b' ')) {
            return Some(prefix.to_owned());
        }
    }
    Some(trimmed.to_owned())
}

fn parse_seconds_value(val: &Value) -> Option<u64> {
    match val {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn dedup_tags<'a>(iter: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in iter {
        let t = raw.trim();
        if t.is_empty() || out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(t)) {
            continue;
        }
        out.push(t.to_owned());
        if out.len() >= MAX_TAGS {
            break;
        }
    }
    out
}

fn find_video_object(val: &Value) -> Option<&serde_json::Map<String, Value>> {
    match val {
        Value::Object(map) => {
            if is_video_object_type(map.get("@type")) {
                return Some(map);
            }
            if let Some(graph) = map.get("@graph").and_then(Value::as_array) {
                for node in graph {
                    if let Some(found) = find_video_object(node) {
                        return Some(found);
                    }
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_video_object),
        _ => None,
    }
}

fn is_video_object_type(ty: Option<&Value>) -> bool {
    match ty {
        Some(Value::String(s)) => s.eq_ignore_ascii_case("VideoObject"),
        Some(Value::Array(arr)) => arr
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("VideoObject"))),
        _ => false,
    }
}

fn extract_jsonld_author(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => non_empty_trimmed(s),
        Value::Object(map) => map
            .get("name")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed),
        Value::Array(arr) => arr.iter().find_map(|v| extract_jsonld_author(Some(v))),
        _ => None,
    }
}

/// Finds `<ident> = { ... }` in HTML/JS and returns the balanced JSON object slice, respecting
/// quoted JSON strings and escape sequences.
fn find_assigned_json_object<'a>(html: &'a str, ident: &str) -> Option<&'a str> {
    let mut search_from = 0;
    while let Some(rel) = html[search_from..].find(ident) {
        let after_ident = search_from + rel + ident.len();
        search_from = after_ident;

        let mut tail = html[after_ident..].trim_start();
        // Support `window["ytInitialPlayerResponse"] = {...}` and `window['ytInitialPlayerResponse'] = {...}`.
        if let Some(after_bracket) = tail
            .strip_prefix("\"]")
            .or_else(|| tail.strip_prefix("']"))
        {
            tail = after_bracket.trim_start();
        }
        let Some(after_eq) = tail.strip_prefix('=') else {
            continue;
        };
        let after_eq_trimmed = after_eq.trim_start();
        if !after_eq_trimmed.starts_with('{') {
            continue;
        }
        let start_offset = html.len() - after_eq_trimmed.len();
        if let Some(end_offset) = scan_balanced_json_object(&html[start_offset..]) {
            return Some(&html[start_offset..start_offset + end_offset]);
        }
    }
    None
}

fn scan_balanced_json_object(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'{') {
        return None;
    }
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_title_element(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = start + lower[start..].find('>')? + 1;
    let close = open_end + lower[open_end..].find("</title")?;
    non_empty_trimmed(&decode_html_entities(&html[open_end..close]))
}

struct HtmlTag {
    name: String,
    is_closing: bool,
    is_self_closing: bool,
    attrs: Vec<(String, String)>,
}

impl HtmlTag {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Lightweight single-pass HTML tag scanner (skips `<script>` / `<style>` bodies and comments).
fn scan_html_tags(html: &str) -> Vec<HtmlTag> {
    let mut tags = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let Some(rel) = html[i..].find('<') else {
            break;
        };
        i += rel;

        // Skip HTML comments (`<!-- ... -->`)
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            } else {
                break;
            }
        }

        let Some(tag_end) = find_tag_end(html, i + 1) else {
            break;
        };
        let raw_inner = html[i + 1..tag_end].trim();
        i = tag_end + 1;

        if raw_inner.is_empty() || raw_inner.starts_with('!') || raw_inner.starts_with('?') {
            continue;
        }

        let is_closing = raw_inner.starts_with('/');
        let body = if is_closing {
            raw_inner[1..].trim_start()
        } else {
            raw_inner
        };

        let is_self_closing = !is_closing && body.ends_with('/');
        let body = if is_self_closing {
            body[..body.len() - 1].trim_end()
        } else {
            body
        };

        let name_end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = body[..name_end].to_owned();
        if name.is_empty() {
            continue;
        }

        // Skip raw `<script>` and `<style>` bodies so embedded JS HTML strings are ignored.
        if !is_closing
            && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style"))
        {
            let close_needle = format!("</{}", name.to_ascii_lowercase());
            if let Some(close_rel) = html[i..].to_ascii_lowercase().find(&close_needle) {
                i += close_rel;
            }
            continue;
        }

        let attrs = if is_closing {
            Vec::new()
        } else {
            parse_attributes(&body[name_end..])
        };

        tags.push(HtmlTag {
            name,
            is_closing,
            is_self_closing,
            attrs,
        });
    }

    tags
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut quote: Option<u8> = None;
    for (offset, &b) in bytes[start..].iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(start + offset),
            None => {}
        }
    }
    None
}

fn parse_attributes(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &input[name_start..i];
        if name.is_empty() {
            i += 1;
            continue;
        }

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let val = decode_html_entities(&input[val_start..i]);
                if i < len {
                    i += 1;
                }
                attrs.push((name.to_owned(), val));
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let val = decode_html_entities(&input[val_start..i]);
                attrs.push((name.to_owned(), val));
            }
        } else {
            attrs.push((name.to_owned(), String::new()));
        }
    }

    attrs
}

fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[..semi];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push_str(&decoded);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some("\u{00A0}".to_owned()),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let cp = u32::from_str_radix(&entity[2..], 16).ok()?;
            char::from_u32(cp).map(|c| c.to_string())
        }
        _ if entity.starts_with('#') => {
            let cp = entity[1..].parse::<u32>().ok()?;
            char::from_u32(cp).map(|c| c.to_string())
        }
        _ => None,
    }
}

// ============================================================================
// WIT Plugin Wiring (`zinc:plugin/plugin-extractor`)
// ============================================================================

pub struct YoutubeExtractor;

impl Plugin for YoutubeExtractor {
    fn detect_web(input: ExtractInput) -> Result<Option<DetectResult>, Error> {
        Ok(detect_video(&input.url, &input.html))
    }

    fn extract_web(input: ExtractInput) -> Result<Vec<ExtractedItem>, Error> {
        Ok(extract_video(&input.url, &input.html))
    }
}

// Export the WIT component symbols on wasm32 targets (ELF linkers reject `:` / `#` in cdylib export names).
#[cfg(target_arch = "wasm32")]
zinc_plugin::export_plugin!(YoutubeExtractor);

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_youtube_watch_shorts_and_youtu_be() {
        let cases = [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
            "https://youtube.com/shorts/abcdefghijk",
            "https://www.youtube.com/shorts/abcdefghijk?feature=share",
            "https://youtu.be/dQw4w9WgXcQ?si=test123",
            "http://youtu.be/dQw4w9WgXcQ",
        ];

        for url in cases {
            let det = detect_video(url, "<html></html>")
                .unwrap_or_else(|| panic!("expected positive detection for {url}"));
            assert_eq!(det.item_type, "videoRecording");
            assert_eq!(det.label.as_deref(), Some(EXTRACTOR_LABEL));
            assert_eq!(det.priority, EXTRACTOR_PRIORITY);
            assert!(!det.multi_item);
        }
    }

    #[test]
    fn detect_rejects_non_youtube_and_non_video_urls() {
        let non_matches = [
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "https://notyoutube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be.evil.com/dQw4w9WgXcQ",
            "https://www.youtube.com/",
            "https://www.youtube.com/results?search_query=rust+wasm",
            "https://www.youtube.com/@rustlang",
            "https://www.youtube.com/playlist?list=PL1234567890",
            "https://www.youtube.com/watch?list=PL1234567890",
            "ftp://youtube.com/watch?v=dQw4w9WgXcQ",
        ];

        for url in non_matches {
            assert!(
                detect_video(url, "<html></html>").is_none(),
                "expected no detection for {url}"
            );
        }
    }

    #[test]
    fn formats_iso8601_durations() {
        assert_eq!(format_iso8601_duration("PT3M33S").as_deref(), Some("3:33"));
        assert_eq!(
            format_iso8601_duration("PT1H02M05S").as_deref(),
            Some("1:02:05")
        );
        assert_eq!(format_iso8601_duration("PT45S").as_deref(), Some("0:45"));
        assert_eq!(format_iso8601_duration("PT10M").as_deref(), Some("10:00"));
        assert_eq!(format_iso8601_duration("PT2H").as_deref(), Some("2:00:00"));
        assert_eq!(
            format_iso8601_duration("P1DT1H2M3S").as_deref(),
            Some("25:02:03")
        );
        assert_eq!(format_iso8601_duration("PT3M33.8S").as_deref(), Some("3:33"));
        assert_eq!(format_iso8601_duration("pt5m7s").as_deref(), Some("5:07"));

        assert_eq!(format_iso8601_duration(""), None);
        assert_eq!(format_iso8601_duration("3:33"), None);
        assert_eq!(format_iso8601_duration("P"), None);
        assert_eq!(format_iso8601_duration("PT"), None);
    }

    #[test]
    fn extract_from_yt_initial_player_response() {
        let html = r#"<!doctype html>
<html>
<head><title>Ignored Title - YouTube</title></head>
<body>
<script>
var ytInitialPlayerResponse = {
  "videoDetails": {
    "videoId": "dQw4w9WgXcQ",
    "title": "Introduction to WebAssembly Components",
    "lengthSeconds": "213",
    "keywords": ["Rust", "WebAssembly", "rust", "WIT"],
    "shortDescription": "A deep dive into \"WIT\" & {Component Model} plugins.",
    "author": "Zinc Labs"
  },
  "microformat": {
    "playerMicroformatRenderer": {
      "publishDate": "2025-11-04T15:30:00-08:00",
      "ownerChannelName": "Zinc Labs"
    }
  }
};
</script>
</body>
</html>"#;

        let items = extract_video("https://youtu.be/dQw4w9WgXcQ?t=12", html);
        assert_eq!(items.len(), 1);
        assert!(items[0].pdf_urls.is_empty());
        assert_eq!(
            items[0].snapshot_title.as_deref(),
            Some("Introduction to WebAssembly Components — YouTube")
        );

        let parsed: Value = serde_json::from_str(&items[0].item_json).expect("valid item JSON");
        assert_eq!(parsed["itemType"], "videoRecording");
        assert_eq!(parsed["title"], "Introduction to WebAssembly Components");
        assert_eq!(parsed["creators"], json!([{ "creatorType": "creator", "name": "Zinc Labs" }]));
        assert_eq!(parsed["date"], "2025-11-04");
        assert_eq!(parsed["runningTime"], "3:33");
        assert_eq!(parsed["url"], "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(
            parsed["abstractNote"],
            "A deep dive into \"WIT\" & {Component Model} plugins."
        );
        assert_eq!(parsed["libraryCatalog"], "YouTube");
        assert_eq!(parsed["extra"], "YouTube Video ID: dQw4w9WgXcQ");
        assert_eq!(
            parsed["tags"],
            json!([{"tag": "Rust"}, {"tag": "WebAssembly"}, {"tag": "WIT"}])
        );
    }

    #[test]
    fn extract_from_schema_org_microdata() {
        let html = r#"<!doctype html>
<html>
<body>
<div itemscope itemtype="http://schema.org/VideoObject">
  <meta itemprop="name" content="Rust &amp; GPUI Architecture">
  <meta itemprop="identifier" content="abcDEF12345">
  <span itemprop="author" itemscope itemtype="http://schema.org/Person">
    <link itemprop="name" content="Systems Engineering Channel">
  </span>
  <meta itemprop="duration" content="PT1H02M05S">
  <meta itemprop="datePublished" content="2024-03-15T10:00:00Z">
  <meta itemprop="description" content="Pure-Rust UI rendering &amp; layout.">
</div>
</body>
</html>"#;

        let items = extract_video("https://www.youtube.com/watch?v=abcDEF12345", html);
        assert_eq!(items.len(), 1);

        let parsed: Value = serde_json::from_str(&items[0].item_json).expect("valid item JSON");
        assert_eq!(parsed["itemType"], "videoRecording");
        assert_eq!(parsed["title"], "Rust & GPUI Architecture");
        assert_eq!(
            parsed["creators"],
            json!([{ "creatorType": "creator", "name": "Systems Engineering Channel" }])
        );
        assert_eq!(parsed["runningTime"], "1:02:05");
        assert_eq!(parsed["date"], "2024-03-15");
        assert_eq!(parsed["abstractNote"], "Pure-Rust UI rendering & layout.");
        assert_eq!(parsed["url"], "https://www.youtube.com/watch?v=abcDEF12345");
    }

    #[test]
    fn extract_from_opengraph_fallback() {
        let html = r#"<!doctype html>
<html>
<head>
  <meta property="og:title" content="Quick Tip: Cargo Nextest - YouTube">
  <meta property="og:description" content="Run Rust tests in parallel.">
  <meta property="og:url" content="https://www.youtube.com/watch?v=xyZ98765432">
  <meta name="author" content="Rustacean Weekly">
</head>
<body></body>
</html>"#;

        let items = extract_video("https://www.youtube.com/shorts/xyZ98765432", html);
        assert_eq!(items.len(), 1);

        let parsed: Value = serde_json::from_str(&items[0].item_json).expect("valid item JSON");
        assert_eq!(parsed["itemType"], "videoRecording");
        assert_eq!(parsed["title"], "Quick Tip: Cargo Nextest");
        assert_eq!(
            parsed["creators"],
            json!([{ "creatorType": "creator", "name": "Rustacean Weekly" }])
        );
        assert_eq!(parsed["abstractNote"], "Run Rust tests in parallel.");
        assert_eq!(parsed["url"], "https://www.youtube.com/watch?v=xyZ98765432");
    }

    #[test]
    fn extract_merges_layered_sources() {
        let html = r#"<!doctype html>
<html>
<head>
  <meta property="og:description" content="Fallback OG description">
</head>
<body>
  <meta itemprop="duration" content="PT3M33S">
  <meta itemprop="uploadDate" content="2025-01-20">
  <script>
    window["ytInitialPlayerResponse"] = {"videoDetails":{"videoId":"mErGe123456","title":"Merged Metadata Demo","author":"Demo Channel"}};
  </script>
</body>
</html>"#;

        let items = extract_video("https://www.youtube.com/watch?v=mErGe123456", html);
        assert_eq!(items.len(), 1);
        let parsed: Value = serde_json::from_str(&items[0].item_json).expect("valid item JSON");
        assert_eq!(parsed["title"], "Merged Metadata Demo");
        assert_eq!(
            parsed["creators"],
            json!([{ "creatorType": "creator", "name": "Demo Channel" }])
        );
        assert_eq!(parsed["runningTime"], "3:33");
        assert_eq!(parsed["date"], "2025-01-20");
        assert_eq!(parsed["abstractNote"], "Fallback OG description");
    }

    #[test]
    fn extract_from_jsonld_video_object() {
        let html = r#"<!doctype html>
<html>
<head>
<script type="application/ld+json">
{
  "@context": "https://schema.org",
  "@graph": [
    {
      "@type": "VideoObject",
      "name": "Wasmtime Sandboxing Deep Dive",
      "author": { "@type": "Person", "name": "Bytecode Talks" },
      "uploadDate": "2026-02-10T08:00:00Z",
      "duration": "PT14M09S",
      "description": "Fuel, epochs, and memory limits in Wasmtime."
    }
  ]
}
</script>
</head>
<body></body>
</html>"#;

        let items = extract_video("https://www.youtube.com/watch?v=jSnLd123456", html);
        assert_eq!(items.len(), 1);
        let parsed: Value = serde_json::from_str(&items[0].item_json).expect("valid item JSON");
        assert_eq!(parsed["itemType"], "videoRecording");
        assert_eq!(parsed["title"], "Wasmtime Sandboxing Deep Dive");
        assert_eq!(
            parsed["creators"],
            json!([{ "creatorType": "creator", "name": "Bytecode Talks" }])
        );
        assert_eq!(parsed["date"], "2026-02-10");
        assert_eq!(parsed["runningTime"], "14:09");
        assert_eq!(
            parsed["abstractNote"],
            "Fuel, epochs, and memory limits in Wasmtime."
        );
        assert!(extract_video("https://example.com/article", "<html></html>").is_empty());
    }

    #[test]
    fn plugin_trait_detect_and_extract_roundtrip() {
        let input = ExtractInput {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            html: r#"<meta property="og:title" content="Sample Talk - YouTube"><meta itemprop="duration" content="PT3M33S">"#.to_owned(),
            content_type: Some("text/html; charset=utf-8".to_owned()),
        };

        let det = YoutubeExtractor::detect_web(input.clone())
            .expect("detect_web ok")
            .expect("positive detection");
        assert_eq!(det.item_type, "videoRecording");
        assert_eq!(det.priority, 50);

        let items = YoutubeExtractor::extract_web(input).expect("extract_web ok");
        assert_eq!(items.len(), 1);
        let parsed: Value = serde_json::from_str(&items[0].item_json).unwrap();
        assert_eq!(parsed["title"], "Sample Talk");
        assert_eq!(parsed["runningTime"], "3:33");
    }

    #[test]
    fn manifest_satisfies_schema_contract() {
        let raw = include_str!("../manifest.json");
        let manifest: Value = serde_json::from_str(raw).expect("manifest.json must be valid JSON");

        assert_eq!(manifest["manifest_version"], 1);
        let id = manifest["id"].as_str().expect("id string");
        assert!(
            id.contains('@'),
            "manifest.schema.json requires email-like or GUID plugin id, got {id}"
        );
        assert_eq!(manifest["license"], "MIT OR Apache-2.0");
        assert_eq!(manifest["zinc"]["api_version"], "0.1");
        assert_eq!(manifest["main"]["wasm"], "plugin.wasm");
        assert_eq!(manifest["main"]["world"], "plugin-extractor");
        assert_eq!(manifest["main"]["language"], "rust");
        assert_eq!(manifest["activation_events"], json!(["onWebExtract"]));
        assert_eq!(manifest["permissions"]["capabilities"], json!([]));
        assert_eq!(manifest["web_extractor"]["label"], EXTRACTOR_LABEL);
        assert_eq!(manifest["web_extractor"]["priority"], EXTRACTOR_PRIORITY);
        let patterns = manifest["web_extractor"]["url_patterns"]
            .as_array()
            .expect("url_patterns array");
        assert_eq!(patterns.len(), 2);
    }
}
