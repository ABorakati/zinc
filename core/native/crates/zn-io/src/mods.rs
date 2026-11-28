use std::collections::{HashMap, HashSet};

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, creator_type_for, get_schema, normalize_date,
    replace_hyphen_runs_with_endash, text_to_note_html, write_json_str, write_parsed_item_full_json,
};
use super::xml::{XmlDoc, parse_xml_str};

fn from_marc_genre(s: &str) -> Option<&'static str> {
    match s {
        "art reproduction" | "chart" | "comic strip" | "diorama" | "graphic" | "kit" | "microscope slide" | "model"
        | "picture" | "realia" | "slide" | "transparency" | "art original" => Some("artwork"),
        "article" | "journal" | "law report or digest" | "law report" | "digest" | "law digest" | "legal article"
        | "periodical" => Some("journalArticle"),
        "autobiography" | "bibliography" | "biography" | "book" | "comic or graphic novel" | "comic"
        | "graphic novel" | "drama" | "festschrift" | "fiction" | "folktale" | "handbook" | "history" | "hymnal"
        | "humor" | "satire" | "memoir" | "novel" | "script" | "yearbook" => Some("book"),
        "conference publication" => Some("conferencePaper"),
        "dictionary" => Some("dictionaryEntry"),
        "encyclopedia" => Some("encyclopediaArticle"),
        "filmstrip" | "videorecording" => Some("videoRecording"),
        "globe" | "map" => Some("map"),
        "legal case and case notes" | "legal case" | "case notes" => Some("case"),
        "legislation" => Some("statute"),
        "loose-leaf" => Some("manuscript"),
        "online system or service" | "online system" | "service" | "online service" | "web site" => Some("webpage"),
        "patent" => Some("patent"),
        "sound" | "speech" => Some("audioRecording"),
        "standard or specification" | "standard" | "technical report" | "government publication" => Some("report"),
        "newspaper" => Some("newspaperArticle"),
        "theses" | "thesis" => Some("thesis"),
        "letter" => Some("letter"),
        "motion picture" => Some("film"),
        _ => None,
    }
}

fn from_dct_genre(s: &str) -> Option<&'static str> {
    match s {
        "image" | "stillimage" => Some("artwork"),
        "interactiveresource" => Some("webpage"),
        "movingimage" => Some("videoRecording"),
        "software" => Some("computerProgram"),
        "sound" => Some("audioRecording"),
        _ => None,
    }
}

fn from_type_of_resource(s: &str) -> Option<&'static str> {
    match s {
        "cartographic" => Some("map"),
        "sound recording-musical" | "sound recording-nonmusical" | "sound recording" => Some("audioRecording"),
        "still image" => Some("artwork"),
        "moving image" => Some("videoRecording"),
        "software, multimedia" => Some("computerProgram"),
        _ => None,
    }
}

fn marc_relator(code: &str) -> Option<&'static str> {
    match code {
        "aut" | "cre" => Some("author"),
        "edt" => Some("editor"),
        "ctb" => Some("contributor"),
        "pbd" => Some("seriesEditor"),
        "trl" => Some("translator"),
        "cmp" => Some("composer"),
        "lyr" => Some("wordsBy"),
        "prf" => Some("performer"),
        "rcp" => Some("recipient"),
        _ => None,
    }
}

fn title_of(doc: &XmlDoc, ti: Option<u32>) -> String {
    let Some(ti) = ti else {
        return String::new();
    };
    let mut title = doc
        .children_named_ids(ti, "title")
        .first()
        .map(|&id| doc.text_of_id(id))
        .unwrap_or_default();
    let subtitle = doc
        .children_named_ids(ti, "subTitle")
        .first()
        .map(|&id| doc.text_of_id(id))
        .unwrap_or_default();
    if !subtitle.is_empty() {
        let base = title.strip_suffix(':').unwrap_or(&title);
        title = format!("{}: {}", base, subtitle);
    }
    let non_sort = doc
        .children_named_ids(ti, "nonSort")
        .first()
        .map(|&id| doc.text_of_id(id))
        .unwrap_or_default();
    if !non_sort.is_empty() {
        title = format!("{} {}", non_sort, title);
    }
    let part_num = doc
        .children_named_ids(ti, "partNumber")
        .first()
        .map(|&id| doc.text_of_id(id))
        .unwrap_or_default();
    let part_name = doc
        .children_named_ids(ti, "partName")
        .first()
        .map(|&id| doc.text_of_id(id))
        .unwrap_or_default();
    if !part_num.is_empty() && !part_name.is_empty() {
        let base = title.strip_suffix('.').unwrap_or(&title);
        title = format!("{}. {}: {}", base, part_num, part_name);
    } else if !part_num.is_empty() {
        let base = title.strip_suffix('.').unwrap_or(&title);
        title = format!("{}. {}", base, part_num);
    } else if !part_name.is_empty() {
        let base = title.strip_suffix('.').unwrap_or(&title);
        title = format!("{}. {}", base, part_name);
    }
    title.trim().to_owned()
}

fn title_from(doc: &XmlDoc, ctx: u32) -> String {
    let infos = doc.children_named_ids(ctx, "titleInfo");
    if let Some(&plain) = infos
        .iter()
        .find(|&&t| doc.node_attr_str(t, "type").is_none() && !doc.children_named_ids(t, "title").is_empty())
    {
        return title_of(doc, Some(plain));
    }
    if let Some(&untyped) = infos.iter().find(|&&t| doc.node_attr_str(t, "type").is_none()) {
        return title_of(doc, Some(untyped));
    }
    title_of(doc, infos.first().copied())
}

fn contains_ci_words(haystack: &str, w1: &str, w2: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let mut start = 0;
    while let Some(idx) = lower[start..].find(w1) {
        let after = lower[start + idx + w1.len()..].trim_start();
        if after.starts_with(w2) {
            return true;
        }
        start += idx + 1;
    }
    false
}

fn contains_word_prefix_ci(haystack: &str, word: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let b = lower.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut start = 0;
    while let Some(idx) = lower[start..].find(word) {
        let abs = start + idx;
        if abs == 0 || !is_word(b[abs - 1]) {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn genre_type(doc: &XmlDoc, ctx: u32, schema: &HashMap<String, ItemTypeSchema>) -> Option<String> {
    let genres = doc.children_named_ids(ctx, "genre");
    for &g in &genres {
        if doc.node_attr_str(g, "authority") == Some("local") {
            let t = doc.text_of_id(g);
            if schema.contains_key(&t) {
                return Some(t);
            }
        }
    }
    for &g in &genres {
        if matches!(doc.node_attr_str(g, "authority"), Some("marcgt" | "marc")) {
            let t = doc.text_of_id(g).to_ascii_lowercase();
            if let Some(m) = from_marc_genre(&t) {
                return Some(m.to_owned());
            }
        }
    }
    for &g in &genres {
        if doc.node_attr_str(g, "authority") == Some("dct") {
            let compact: String = doc.text_of_id(g).to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
            if let Some(m) = from_dct_genre(&compact) {
                return Some(m.to_owned());
            }
        }
    }
    for &g in &genres {
        let raw = doc.text_of_id(g);
        if schema.contains_key(&raw) {
            return Some(raw);
        }
        let lower = raw.to_ascii_lowercase();
        if let Some(m) = from_marc_genre(&lower) {
            return Some(m.to_owned());
        }
        let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(m) = from_dct_genre(&compact) {
            return Some(m.to_owned());
        }
        if contains_ci_words(&raw, "journal", "article") {
            return Some("journalArticle".to_owned());
        }
        if contains_ci_words(&raw, "magazine", "article") {
            return Some("magazineArticle".to_owned());
        }
        if contains_ci_words(&raw, "newspaper", "article") {
            return Some("newspaperArticle".to_owned());
        }
        if contains_word_prefix_ci(&raw, "blog") {
            return Some("blogPost".to_owned());
        }
    }
    None
}

fn item_type_of(doc: &XmlDoc, mods: u32, schema: &HashMap<String, ItemTypeSchema>) -> String {
    if let Some(t) = genre_type(doc, mods, schema) {
        return t;
    }
    for r in doc.children_named_ids(mods, "typeOfResource") {
        let lower = doc.text_of_id(r).to_ascii_lowercase();
        if let Some(m) = from_type_of_resource(&lower) {
            return m.to_owned();
        }
    }
    let related = doc.children_named_ids(mods, "relatedItem");
    for &h in &related {
        if doc.node_attr_str(h, "type") == Some("host") {
            if let Some(t) = genre_type(doc, h, schema) {
                return t;
            }
        }
    }
    for media in doc.descendants_named_ids(mods, "internetMediaType") {
        if doc.text_of_id(media).eq_ignore_ascii_case("text/html") {
            return "webpage".to_owned();
        }
    }
    let has_host = related.iter().any(|&h| doc.node_attr_str(h, "type") == Some("host"));
    if has_host {
        let continuing = doc.descendants_named_ids(mods, "issuance").into_iter().any(|i| {
            let t = doc.text_of_id(i);
            t.eq_ignore_ascii_case("continuing") || t.eq_ignore_ascii_case("serial")
        });
        return if continuing {
            "journalArticle".to_owned()
        } else {
            "bookSection".to_owned()
        };
    }
    "document".to_owned()
}

fn strip_nonalpha_brackets(s: &str) -> String {
    // .replace(/[[(][^A-Za-z]*[\])]/g, "")
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' || b[i] == b'(' {
            let mut j = i + 1;
            while j < b.len() && !b[j].is_ascii_alphabetic() && b[j] != b']' && b[j] != b')' {
                j += 1;
            }
            if j < b.len() && (b[j] == b']' || b[j] == b')') {
                i = j + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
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

fn creator_of(doc: &XmlDoc, name: u32, item_type: &str, fallback: &str, schema: &HashMap<String, ItemTypeSchema>) -> Option<CreatorEntry> {
    let name_parts = doc.children_named_ids(name, "namePart");
    let family = name_parts
        .iter()
        .copied()
        .find(|&p| doc.node_attr_str(p, "type") == Some("family"))
        .map(|id| doc.text_of_id(id))
        .unwrap_or_default();
    let given = name_parts
        .iter()
        .copied()
        .find(|&p| doc.node_attr_str(p, "type") == Some("given"))
        .map(|id| doc.text_of_id(id))
        .unwrap_or_default();

    let mut ct = fallback.to_owned();
    let mut is_split = false;
    let mut last_name = String::new();
    let mut first_name: Option<String> = None;
    let mut single_name = String::new();

    if !family.is_empty() {
        is_split = true;
        last_name = family;
        if !given.is_empty() {
            first_name = Some(given);
        }
    } else {
        let mut pieces: Vec<String> = Vec::new();
        for &p in &name_parts {
            if matches!(doc.node_attr_str(p, "type"), Some("date" | "termsOfAddress")) {
                continue;
            }
            let t = doc.text_of_id(p);
            if !t.is_empty() {
                pieces.push(t);
            }
        }
        let whole = pieces.join(" ");
        if whole.is_empty() {
            return None;
        }
        if doc.node_attr_str(name, "type") == Some("personal") {
            let cleaned = strip_nonalpha_brackets(&whole);
            if let Some(comma) = cleaned.find(',') {
                is_split = true;
                last_name = cleaned[..comma].trim().to_owned();
                let f = cleaned[comma + 1..].trim();
                if !f.is_empty() {
                    first_name = Some(f.to_owned());
                }
            } else {
                single_name = cleaned.trim().to_owned();
            }
        } else {
            single_name = collapse_ws(&whole);
        }
    }

    let roles = doc.children_named_ids(name, "role");
    for &role in &roles {
        for term in doc.children_named_ids(role, "roleTerm") {
            let tt = doc.node_attr_str(term, "type");
            if tt.is_none() || tt == Some("text") {
                let lower = doc.text_of_id(term).to_ascii_lowercase();
                let allowed_direct = schema
                    .get(item_type)
                    .map(|s| s.creator_types.iter().any(|(c, _)| c == &lower))
                    .unwrap_or(false);
                if allowed_direct {
                    ct = lower;
                } else if !lower.is_empty() {
                    ct = creator_type_for(schema, item_type, &lower, &[&ct]).to_owned();
                }
            }
        }
    }
    if ct == fallback {
        for &role in &roles {
            for term in doc.children_named_ids(role, "roleTerm") {
                if doc.node_attr_str(term, "type") != Some("code") {
                    continue;
                }
                let auth = doc.node_attr_str(term, "authority").unwrap_or("").to_ascii_lowercase();
                if !auth.contains("marc") {
                    continue;
                }
                let code = doc.text_of_id(term).to_ascii_lowercase();
                if code == "pbl" || code == "dst" {
                    continue;
                }
                if let Some(mapped) = marc_relator(&code) {
                    ct = creator_type_for(schema, item_type, mapped, &[&ct]).to_owned();
                }
            }
        }
    }
    if item_type == "bill" && doc.node_attr_str(name, "type") == Some("corporate") {
        ct = "contributor".to_owned();
    }

    if is_split {
        Some(CreatorEntry::Split {
            creator_type: ct,
            last_name,
            first_name,
        })
    } else {
        Some(CreatorEntry::Single {
            creator_type: ct,
            name: single_name,
        })
    }
}

fn creators_from(doc: &XmlDoc, ctx: u32, item_type: &str, fallback: &str, schema: &HashMap<String, ItemTypeSchema>) -> Vec<CreatorEntry> {
    let mut out = Vec::new();
    for name in doc.children_named_ids(ctx, "name") {
        let mut codes: Vec<String> = Vec::new();
        for role in doc.children_named_ids(name, "role") {
            for term in doc.children_named_ids(role, "roleTerm") {
                if doc.node_attr_str(term, "type") == Some("code") {
                    codes.push(doc.text_of_id(term).to_ascii_lowercase());
                }
            }
        }
        if !codes.is_empty() && codes.iter().all(|c| c == "pbl" || c == "dst") {
            continue;
        }
        if let Some(c) = creator_of(doc, name, item_type, fallback, schema) {
            out.push(c);
        }
    }
    out
}

fn strip_spaces_around_hyphens_remove(s: &str) -> String {
    // .replace(/\s*-\s*/g, "")
    let mut out = String::with_capacity(s.len());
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
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn match_isbn(s: &str) -> Option<&str> {
    // (?:\d{13}|[\dX]{10})/i
    let b = s.as_bytes();
    for i in 0..b.len() {
        if i + 13 <= b.len() && b[i..i + 13].iter().all(|c| c.is_ascii_digit()) {
            return Some(&s[i..i + 13]);
        }
        if i + 10 <= b.len() && b[i..i + 10].iter().all(|c| c.is_ascii_digit() || *c == b'X' || *c == b'x') {
            return Some(&s[i..i + 10]);
        }
    }
    None
}

fn match_issn_word(s: &str) -> Option<&str> {
    // \b\d{4}\s*-?\s*\d{4}\b
    let b = s.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for i in 0..b.len() {
        if i + 8 <= b.len() && (i == 0 || !is_word(b[i - 1])) && b[i..i + 4].iter().all(|c| c.is_ascii_digit()) {
            let mut p = i + 4;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < b.len() && b[p] == b'-' {
                p += 1;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
            }
            if p + 4 <= b.len()
                && b[p..p + 4].iter().all(|c| c.is_ascii_digit())
                && (p + 4 == b.len() || !is_word(b[p + 4]))
            {
                return Some(&s[i..p + 4]);
            }
        }
    }
    None
}

fn identifiers_from(doc: &XmlDoc, ctx: u32, data: &mut ItemFields, schema: &HashMap<String, ItemTypeSchema>) {
    let ids = doc.descendants_named_ids(ctx, "identifier");
    let mut isbns: Vec<String> = Vec::new();
    for &n in &ids {
        if doc.node_attr_str(n, "type") != Some("isbn") {
            continue;
        }
        let cleaned = strip_spaces_around_hyphens_remove(&doc.text_of_id(n));
        if let Some(m) = match_isbn(&cleaned) {
            isbns.push(m.to_owned());
        }
    }
    if !isbns.is_empty() {
        data.set_base(schema, "ISBN", &isbns.join(", "), false);
    }

    let mut issns: Vec<String> = Vec::new();
    for &n in &ids {
        if doc.node_attr_str(n, "type") != Some("issn") {
            continue;
        }
        let t = doc.text_of_id(n);
        if let Some(m) = match_issn_word(&t) {
            issns.push(m.to_owned());
        }
    }
    if !issns.is_empty() {
        data.set_base(schema, "ISSN", &issns.join(", "), false);
    }

    for &n in &ids {
        if doc.node_attr_str(n, "type") == Some("doi") {
            data.set_base(schema, "DOI", &doc.text_of_id(n), false);
        }
    }
}

fn apply_extent_text(text: &str, data: &mut ItemFields, schema: &HashMap<String, ItemTypeSchema>) {
    if text.is_empty() {
        return;
    }
    let lower = text.to_ascii_lowercase();
    let b = lower.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';

    // 1. \bp(?:ages?)?\.?\s+([a-z]?\d+(?:\s*-\s*[a-z]?\d+))/i
    for i in 0..b.len() {
        if b[i] == b'p' && (i == 0 || !is_word(b[i - 1])) {
            let mut p = i + 1;
            if b[p..].starts_with(b"ages") {
                p += 4;
            } else if b[p..].starts_with(b"age") {
                p += 3;
            }
            if p < b.len() && b[p] == b'.' {
                p += 1;
            }
            let ws = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws {
                let cap_start = p;
                if p < b.len() && b[p].is_ascii_alphabetic() {
                    p += 1;
                }
                let d1 = p;
                while p < b.len() && b[p].is_ascii_digit() {
                    p += 1;
                }
                if p > d1 {
                    while p < b.len() && b[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < b.len() && b[p] == b'-' {
                        p += 1;
                        while p < b.len() && b[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < b.len() && b[p].is_ascii_alphabetic() {
                            p += 1;
                        }
                        let d2 = p;
                        while p < b.len() && b[p].is_ascii_digit() {
                            p += 1;
                        }
                        if p > d2 {
                            let cap = &text[cap_start..p];
                            // .replace(/\s+/, "").replace("-", "–")
                            let mut cleaned = String::with_capacity(cap.len() + 2);
                            let mut removed_first_ws = false;
                            let mut ci = 0;
                            let cb = cap.as_bytes();
                            while ci < cb.len() {
                                if !removed_first_ws && cb[ci].is_ascii_whitespace() {
                                    while ci < cb.len() && cb[ci].is_ascii_whitespace() {
                                        ci += 1;
                                    }
                                    removed_first_ws = true;
                                } else {
                                    cleaned.push(cb[ci] as char);
                                    ci += 1;
                                }
                            }
                            let pages = cleaned.replacen('-', "\u{2013}", 1);
                            data.set_base(schema, "pages", &pages, false);
                            break;
                        }
                    }
                }
            }
        }
    }

    // 2. \bv(?:ol(?:ume)?)?\.?\s+(\d+)/i
    for i in 0..b.len() {
        if b[i] == b'v' && (i == 0 || !is_word(b[i - 1])) {
            let mut p = i + 1;
            if b[p..].starts_with(b"olume") {
                p += 5;
            } else if b[p..].starts_with(b"ol") {
                p += 2;
            }
            if p < b.len() && b[p] == b'.' {
                p += 1;
            }
            let ws = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws {
                let d = p;
                while p < b.len() && b[p].is_ascii_digit() {
                    p += 1;
                }
                if p > d {
                    data.set_first(schema, &["volume", "seriesNumber"], &text[d..p]);
                    break;
                }
            }
        }
    }

    // 3. \b(?:no?|iss(?:ue)?)\.?\s+(\d+)/i
    for i in 0..b.len() {
        if i == 0 || !is_word(b[i - 1]) {
            let mut p = i;
            let matched = if b[p..].starts_with(b"issue") {
                p += 5;
                true
            } else if b[p..].starts_with(b"iss") {
                p += 3;
                true
            } else if b[p..].starts_with(b"no") {
                p += 2;
                true
            } else if b[p] == b'n' {
                p += 1;
                true
            } else {
                false
            };
            if matched {
                if p < b.len() && b[p] == b'.' {
                    p += 1;
                }
                let ws = p;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p > ws {
                    let d = p;
                    while p < b.len() && b[p].is_ascii_digit() {
                        p += 1;
                    }
                    if p > d {
                        data.set_first(schema, &["issue", "number"], &text[d..p]);
                        break;
                    }
                }
            }
        }
    }

    // 4. (\d+)\s*p(?:ages?)?\b/i
    for i in 0..b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut p = i;
            while p < b.len() && b[p].is_ascii_digit() {
                p += 1;
            }
            let d_end = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < b.len() && b[p] == b'p' {
                let mut q = p + 1;
                if b[q..].starts_with(b"ages") {
                    q += 4;
                } else if b[q..].starts_with(b"age") {
                    q += 3;
                }
                if q == b.len() || !is_word(b[q]) {
                    data.set_base(schema, "numPages", &text[i..d_end], false);
                    break;
                }
            }
        }
    }

    // 5. (\d+)\s+(?:v(?:olumes?)?|scores?|sound|video)\b/i
    for i in 0..b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut p = i;
            while p < b.len() && b[p].is_ascii_digit() {
                p += 1;
            }
            let d_end = p;
            let ws = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws {
                let words = ["volumes", "volume", "scores", "score", "sound", "video", "v"];
                let ok = words.iter().any(|w| {
                    b[p..].starts_with(w.as_bytes()) && (p + w.len() == b.len() || !is_word(b[p + w.len()]))
                });
                if ok {
                    data.set_base(schema, "numberOfVolumes", &text[i..d_end], false);
                    break;
                }
            }
        }
    }
}

fn apply_part(doc: &XmlDoc, part: u32, data: &mut ItemFields, schema: &HashMap<String, ItemTypeSchema>) {
    for detail in doc.children_named_ids(part, "detail") {
        let dtype = doc.node_attr_str(detail, "type").unwrap_or("");
        let num = doc
            .children_named_ids(detail, "number")
            .first()
            .map(|&id| doc.text_of_id(id))
            .unwrap_or_default();
        let val = if !num.is_empty() { num } else { doc.text_of_id(detail) };
        if dtype == "volume" {
            data.set_first(schema, &["volume", "seriesNumber"], &val);
        } else if dtype == "issue" {
            data.set_first(schema, &["issue", "number"], &val);
        } else if dtype == "section" {
            data.set_base(schema, "section", &val, false);
        }
    }
    for extent in doc.children_named_ids(part, "extent") {
        let unit = doc.node_attr_str(extent, "unit").unwrap_or("");
        if unit == "pages" || unit == "page" {
            let start = doc
                .children_named_ids(extent, "start")
                .first()
                .map(|&id| doc.text_of_id(id))
                .unwrap_or_default();
            let end = doc
                .children_named_ids(extent, "end")
                .first()
                .map(|&id| doc.text_of_id(id))
                .unwrap_or_default();
            let list = doc
                .children_named_ids(extent, "list")
                .first()
                .map(|&id| doc.text_of_id(id))
                .unwrap_or_default();
            let pages = if !start.is_empty() || !end.is_empty() {
                if !start.is_empty() && !end.is_empty() {
                    format!("{}\u{2013}{}", start, end)
                } else {
                    format!("{}{}", start, end)
                }
            } else {
                replace_hyphen_runs_with_endash(&list)
            };
            data.set_base(schema, "pages", &pages, false);
        } else {
            apply_extent_text(&doc.text_of_id(extent), data, schema);
        }
    }
}

fn apply_origin(doc: &XmlDoc, origin: u32, data: &mut ItemFields, item_type: &str, schema: &HashMap<String, ItemTypeSchema>) {
    if let Some(&ed) = doc.children_named_ids(origin, "edition").first() {
        data.set_base(schema, "edition", &doc.text_of_id(ed), false);
    }
    if let Some(&place_el) = doc.children_named_ids(origin, "place").first() {
        if let Some(&pt) = doc
            .children_named_ids(place_el, "placeTerm")
            .iter()
            .find(|&&t| matches!(doc.node_attr_str(t, "type"), None | Some("text")))
        {
            data.set_base(schema, "place", &doc.text_of_id(pt), false);
        }
    }
    if let Some(&pub_el) = doc.children_named_ids(origin, "publisher").first() {
        data.set_base(schema, "publisher", &doc.text_of_id(pub_el), false);
    }
    if item_type == "webpage" && data.get_base(schema, "publicationTitle").is_empty() {
        if let Some(p) = data.get_str("publisher").map(|s| s.to_owned()) {
            data.set_base(schema, "publicationTitle", &p, false);
        }
    }
    let mut issued_first: Option<String> = None;
    for tag in ["copyrightDate", "dateIssued", "dateCreated", "date"] {
        for d in doc.children_named_ids(origin, tag) {
            let t = doc.text_of_id(d);
            if !t.is_empty() {
                issued_first = Some(t);
                break;
            }
        }
        if issued_first.is_some() {
            break;
        }
    }
    if let Some(iss) = issued_first {
        data.set_base(schema, "date", &normalize_date(&iss), false);
    }
    let captured = doc
        .children_named_ids(origin, "dateCaptured")
        .first()
        .map(|&id| doc.text_of_id(id))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            doc.children_named_ids(origin, "dateModified")
                .first()
                .map(|&id| doc.text_of_id(id))
                .filter(|s| !s.is_empty())
        });
    if let Some(cap) = captured {
        let prefix: String = cap.chars().take(10).collect();
        data.set_base(schema, "accessDate", &prefix, false);
    }
}

fn mods_to_item(
    doc: &XmlDoc,
    mods: u32,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>, Vec<AttachmentEntry>)> {
    let item_type = item_type_of(doc, mods, schema);
    let mut data = ItemFields::new(&item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();

    data.set_base(schema, "title", &title_from(doc, mods), false);
    let abbr = doc
        .children_named_ids(mods, "titleInfo")
        .into_iter()
        .find(|&t| doc.node_attr_str(t, "type") == Some("abbreviated"));
    data.set_base(schema, "shortTitle", &title_of(doc, abbr), false);

    let default_ct = creator_type_for(schema, &item_type, "author", &["contributor", "editor"]);
    let creators = creators_from(doc, mods, &item_type, default_ct, schema);
    data.push_creators(creators);

    if let Some(&ri) = doc.children_named_ids(mods, "recordInfo").first() {
        if let Some(&rcs) = doc.children_named_ids(ri, "recordContentSource").first() {
            data.set_base(schema, "libraryCatalog", &doc.text_of_id(rcs), false);
        }
    }
    if let Some(&ac) = doc.children_named_ids(mods, "accessCondition").first() {
        data.set_base(schema, "rights", &doc.text_of_id(ac), false);
    }

    let abs: Vec<String> = doc
        .descendants_named_ids(mods, "abstract")
        .into_iter()
        .map(|id| doc.text_of_id(id))
        .filter(|s| !s.is_empty())
        .collect();
    if !abs.is_empty() {
        data.set_base(schema, "abstractNote", &abs.join("\n\n"), false);
    }

    if let Some(&cl) = doc.children_named_ids(mods, "classification").first() {
        data.set_base(schema, "callNumber", &doc.text_of_id(cl), false);
    }

    let phys: Vec<String> = doc
        .descendants_named_ids(mods, "physicalLocation")
        .into_iter()
        .map(|id| doc.text_of_id(id))
        .filter(|s| !s.is_empty())
        .collect();
    if !phys.is_empty() {
        data.set_base(schema, "archiveLocation", &phys.join("; "), false);
    }

    if let Some(&ed) = doc.descendants_named_ids(mods, "edition").first() {
        data.set_base(schema, "edition", &doc.text_of_id(ed), false);
    }

    for host in doc.children_named_ids(mods, "relatedItem") {
        if doc.node_attr_str(host, "type") != Some("host") {
            continue;
        }
        data.set_base(schema, "publicationTitle", &title_from(doc, host), false);
        if let Some(ab) = doc
            .children_named_ids(host, "titleInfo")
            .into_iter()
            .find(|&t| doc.node_attr_str(t, "type") == Some("abbreviated"))
        {
            data.set_base(schema, "journalAbbreviation", &title_of(doc, Some(ab)), false);
        }
        data.push_creators(creators_from(doc, host, &item_type, "contributor", schema));
        identifiers_from(doc, host, &mut data, schema);
        for part in doc.children_named_ids(host, "part") {
            apply_part(doc, part, &mut data, schema);
        }
        for origin in doc.children_named_ids(host, "originInfo") {
            apply_origin(doc, origin, &mut data, &item_type, schema);
        }
    }
    if data.get_base(schema, "publicationTitle").is_empty() {
        if let Some(ja) = data.get_str("journalAbbreviation").map(|s| s.to_owned()) {
            data.set_base(schema, "publicationTitle", &ja, false);
        }
    }

    for series in doc.descendants_named_ids(mods, "relatedItem") {
        if doc.node_attr_str(series, "type") != Some("series") {
            continue;
        }
        if let Some(tid) = doc.first_path_id(series, &["titleInfo", "title"]) {
            let name = doc.text_of_id(tid);
            if !name.is_empty() {
                data.set_first(schema, &["series", "seriesTitle"], &name);
            }
        }
        if !data.has_nonempty_str("seriesText") {
            if let Some(sid) = doc.first_path_id(series, &["titleInfo", "subTitle"]) {
                data.set_base(schema, "seriesText", &doc.text_of_id(sid), false);
            }
        }
        if !data.has_nonempty_str("seriesNumber") {
            let sn = doc
                .first_path_id(series, &["part", "detail", "number"])
                .map(|id| doc.text_of_id(id))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    doc.first_path_id(series, &["titleInfo", "partNumber"])
                        .map(|id| doc.text_of_id(id))
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default();
            data.set_first(schema, &["seriesNumber"], &sn);
        }
        data.push_creators(creators_from(doc, series, &item_type, "seriesEditor", schema));
    }

    for part in doc.children_named_ids(mods, "part") {
        apply_part(doc, part, &mut data, schema);
    }
    for extent in doc.path_ids_slice(mods, &["physicalDescription", "extent"]) {
        apply_extent_text(&doc.text_of_id(extent), &mut data, schema);
    }
    identifiers_from(doc, mods, &mut data, schema);
    for origin in doc.children_named_ids(mods, "originInfo") {
        apply_origin(doc, origin, &mut data, &item_type, schema);
    }

    for url in doc.path_ids_slice(mods, &["location", "url"]) {
        let val = doc.text_of_id(url);
        if val.is_empty() {
            continue;
        }
        let access = doc.node_attr_str(url, "access");
        if access == Some("raw object") {
            let title = doc
                .node_attr_str(url, "displayLabel")
                .filter(|s| !s.is_empty())
                .unwrap_or("Attachment")
                .to_owned();
            attachments.push(AttachmentEntry {
                title: Some(title),
                path: None,
                url: Some(val),
                content_type: None,
            });
            continue;
        }
        if access == Some("preview") {
            continue;
        }
        let usage = doc.node_attr_str(url, "usage");
        if !data.has_nonempty_str("url") || matches!(usage, Some("primary" | "primary display")) {
            data.set_raw_str("url", val);
        }
        if !data.has_nonempty_str("accessDate") {
            if let Some(dla) = doc.node_attr_str(url, "dateLastAccessed") {
                if !dla.is_empty() {
                    data.set_base(schema, "accessDate", dla, false);
                }
            }
        }
    }

    for note in doc.children_named_ids(mods, "note") {
        let val = doc.text_of_id(note);
        if val.is_empty() {
            continue;
        }
        if let Some(nt) = doc.node_attr_str(note, "type").filter(|s| !s.is_empty()) {
            notes.push(text_to_note_html(&format!("{}: {}", nt, val)));
        } else {
            notes.push(text_to_note_html(&val));
        }
    }
    for toc in doc.children_named_ids(mods, "tableOfContents") {
        let val = doc.text_of_id(toc);
        if !val.is_empty() {
            notes.push(text_to_note_html(&format!("Table of Contents: {}", val)));
        }
    }

    let mut tags: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for topic in doc.path_ids_slice(mods, &["subject", "topic"]) {
        let t = doc.text_of_id(topic);
        if !t.is_empty() && seen.insert(t.clone()) {
            tags.push(t);
        }
    }
    if !tags.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    let mut codes: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for lang in doc.children_named_ids(mods, "language") {
        let terms = doc.children_named_ids(lang, "languageTerm");
        if terms.is_empty() {
            let own = doc.own_text_id(lang);
            let ot = own.trim();
            if !ot.is_empty() {
                codes.push(ot.to_owned());
            }
            continue;
        }
        for term in terms {
            let tt = doc.node_attr_str(term, "type");
            if tt == Some("text") {
                let t = doc.text_of_id(term);
                if !t.is_empty() {
                    names.push(t);
                }
            } else if tt == Some("code") || doc.node_attr_str(term, "authority").is_some() {
                let t = doc.text_of_id(term);
                if !t.is_empty() {
                    codes.push(t);
                }
            }
        }
    }
    let langs = if !codes.is_empty() { codes } else { names };
    if !langs.is_empty() {
        data.set_base(schema, "language", &langs.join("; "), false);
    }

    if !data.has_nonempty_str("title") {
        return None;
    }
    Some((data, notes, attachments))
}

pub fn parse_mods_json(xml: &str) -> String {
    let schema = get_schema();
    let stripped = xml.strip_prefix('\u{FEFF}').unwrap_or(&xml);
    let doc = parse_xml_str(stripped);

    let mut records: Vec<u32> = Vec::new();
    for &c in doc.node_children(0) {
        if doc.node_local_str(c) == "mods" {
            records.push(c);
        }
    }
    for &c in doc.node_children(0) {
        if doc.node_local_str(c) == "modsCollection" {
            records.extend(doc.children_named_ids(c, "mods"));
        }
    }
    if records.is_empty() {
        return "{\"items\":[],\"errors\":[\"no mods or modsCollection element\"]}".to_owned();
    }

    let mut out = String::with_capacity(xml.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, mods) in records.into_iter().enumerate() {
        if let Some((data, notes, attachments)) = mods_to_item(&doc, mods, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_full_json(&mut out, &data, &notes, &attachments, &[]);
        } else {
            errors.push(format!("record {} has no title", i + 1));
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
    fn extent_text_non_ascii_does_not_panic() {
        let schema: HashMap<String, ItemTypeSchema> = HashMap::new();
        for s in ["300 páginas", "医学 no. 3", "é", "vol é1 pp é"] {
            let mut data = ItemFields::new("book");
            apply_extent_text(s, &mut data, &schema);
        }
    }
}
