use std::collections::{HashMap, HashSet};

use super::common::{
    CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, get_schema, normalize_date, write_json_str,
    write_parsed_item_json,
};

fn parse_nbib_tag_line(line: &str) -> Option<(&str, &str)> {
    // ^([A-Z][A-Z0-9]{1,3})\s*-\s?(.*)$
    let b = line.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_uppercase() {
        return None;
    }
    let mut p = 1;
    while p < b.len() && p < 4 && (b[p].is_ascii_uppercase() || b[p].is_ascii_digit()) {
        p += 1;
    }
    if p < 2 {
        return None;
    }
    let tag = &line[..p];
    while p < b.len() && b[p].is_ascii_whitespace() {
        p += 1;
    }
    if p >= b.len() || b[p] != b'-' {
        return None;
    }
    p += 1;
    if p < b.len() && b[p].is_ascii_whitespace() {
        p += 1;
    }
    Some((tag, line[p..].trim()))
}

fn is_continuation_line(line: &str) -> bool {
    // ^\s{4,}\S
    let mut ws = 0usize;
    for ch in line.chars() {
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            ws += 1;
        } else {
            return ws >= 4;
        }
    }
    false
}

fn strip_dp_range(dp: &str) -> &str {
    // .replace(/\s+\d{1,2}\s*-\s*\S+$/, "").replace(/\s*-\s*\S+$/, "")
    let mut s = dp;
    // Pass 1: \s+\d{1,2}\s*-\s*\S+$
    if let Some(dash) = s.rfind('-') {
        let after = &s[dash + 1..];
        let after_trimmed = after.trim_start();
        if !after_trimmed.is_empty() && !after_trimmed.chars().any(|c| c.is_whitespace()) {
            let before_dash = s[..dash].trim_end();
            // check trailing 1-2 digits preceded by whitespace
            let digits_start = before_dash.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            let digits = &before_dash[digits_start..];
            if (1..=2).contains(&digits.len()) && digits_start > 0 {
                let prefix = &before_dash[..digits_start];
                if prefix.ends_with(|c: char| c.is_whitespace()) {
                    s = prefix.trim_end();
                }
            }
        }
    }
    // Pass 2: \s*-\s*\S+$
    if let Some(dash) = s.rfind('-') {
        let after = &s[dash + 1..];
        let after_trimmed = after.trim_start();
        if !after_trimmed.is_empty() && !after_trimmed.chars().any(|c| c.is_whitespace()) {
            s = s[..dash].trim_end();
        }
    }
    s
}

fn strip_paren_suffix(s: &str) -> &str {
    // .replace(/\s*\(.*\)\s*$/, "")
    let trimmed = s.trim_end();
    if trimmed.ends_with(')') {
        if let Some(open) = trimmed.find('(') {
            return trimmed[..open].trim_end();
        }
    }
    s
}

fn nbib_to_item(rec: &[(String, String)], schema: &HashMap<String, ItemTypeSchema>) -> Option<ItemFields> {
    let one = |tag: &str| -> &str {
        rec.iter()
            .find(|(k, _)| k == tag)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };

    let mut data = ItemFields::new("journalArticle");
    let ti = one("TI");
    let title = ti.strip_suffix('.').unwrap_or(ti);
    data.set_base(schema, "title", if !title.is_empty() { title } else { one("BTI") }, false);
    data.set_base(schema, "abstractNote", one("AB"), false);
    data.set_base(schema, "publicationTitle", one("JT"), false);
    data.set_base(schema, "journalAbbreviation", one("TA"), false);
    data.set_base(schema, "volume", one("VI"), false);
    data.set_base(schema, "issue", one("IP"), false);
    let pg = one("PG").replace('-', "\u{2013}");
    data.set_base(schema, "pages", &pg, false);
    data.set_base(schema, "ISSN", strip_paren_suffix(one("IS")), false);
    data.set_base(schema, "language", one("LA"), false);
    data.set_base(schema, "place", one("PL"), false);

    let date = normalize_date(strip_dp_range(one("DP")));
    if !date.is_empty() {
        data.set_base(schema, "date", &date, false);
    }

    let mut doi = "";
    for tag in ["LID", "AID"] {
        for (k, v) in rec {
            if k != tag {
                continue;
            }
            // ^(\S+)\s*\[doi\]/i
            let vt = v.trim_start();
            let mut it = vt.split_whitespace();
            if let Some(tok) = it.next() {
                let rest = vt[tok.len()..].trim_start();
                let rb = rest.as_bytes();
                if rb.len() >= 5 && rb[..5].eq_ignore_ascii_case(b"[doi]") {
                    doi = tok;
                    break;
                }
            }
        }
        if !doi.is_empty() {
            break;
        }
    }
    data.set_base(schema, "DOI", doi, false);

    let pmid = one("PMID");
    if !pmid.is_empty() && !data.set_base(schema, "PMID", pmid, false) {
        data.append_extra(&format!("PMID: {}", pmid));
    }
    let pmc = one("PMC");
    if !pmc.is_empty() && !data.set_base(schema, "PMCID", pmc, false) {
        data.append_extra(&format!("PMCID: {}", pmc));
    }
    if !pmid.is_empty() && !data.has_nonempty_str("url") {
        data.set_base(schema, "url", &format!("https://pubmed.ncbi.nlm.nih.gov/{}/", pmid), false);
    }

    let mut creators: Vec<CreatorEntry> = Vec::new();
    let push_person = |creators: &mut Vec<CreatorEntry>, ct: &str, last: &str, first: &str| {
        let l = last.trim();
        let f = first.trim();
        if l.is_empty() && f.is_empty() {
            return;
        }
        if !l.is_empty() {
            creators.push(CreatorEntry::Split {
                creator_type: ct.to_owned(),
                last_name: l.to_owned(),
                first_name: Some(f.to_owned()),
            });
        } else {
            creators.push(CreatorEntry::Split {
                creator_type: ct.to_owned(),
                last_name: f.to_owned(),
                first_name: Some(String::new()),
            });
        }
    };

    let has_full = rec.iter().any(|(k, v)| k == "FAU" && !v.trim().is_empty());
    if has_full {
        for (k, v) in rec {
            if k != "FAU" {
                continue;
            }
            if let Some(comma) = v.find(',') {
                push_person(&mut creators, "author", &v[..comma], v[comma + 1..].trim_start());
            } else {
                push_person(&mut creators, "author", v, "");
            }
        }
    } else {
        for (k, v) in rec {
            if k != "AU" {
                continue;
            }
            let t = v.trim();
            if let Some(sp) = t.rfind(|c: char| c.is_whitespace()) {
                push_person(&mut creators, "author", &t[..sp], t[sp..].trim_start());
            } else {
                push_person(&mut creators, "author", v, "");
            }
        }
    }
    for (k, v) in rec {
        if k != "FED" {
            continue;
        }
        if let Some(comma) = v.find(',') {
            push_person(&mut creators, "editor", &v[..comma], v[comma + 1..].trim_start());
        } else {
            push_person(&mut creators, "editor", v, "");
        }
    }
    if !creators.is_empty() {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }

    let mut tags: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for tag_key in ["MH", "OT", "KW"] {
        for (k, v) in rec {
            if k != tag_key {
                continue;
            }
            let t = v.strip_prefix('*').unwrap_or(v).trim();
            if !t.is_empty() && seen.insert(t.to_owned()) {
                tags.push(t.to_owned());
            }
        }
    }
    if !tags.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    if !data.has_nonempty_str("title") {
        return None;
    }
    Some(data)
}

pub fn parse_nbib_json(text: &str) -> String {
    let schema = get_schema();
    let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let mut records: Vec<Vec<(String, String)>> = Vec::new();
    let mut has_last = false;

    for raw_line in stripped.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((tag, val)) = parse_nbib_tag_line(line) {
            if tag == "PMID" || records.is_empty() {
                records.push(Vec::new());
            }
            records.last_mut().unwrap().push((tag.to_owned(), val.to_owned()));
            has_last = true;
        } else if has_last && is_continuation_line(line) {
            if let Some(rec) = records.last_mut() {
                if let Some(last) = rec.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(line.trim());
                }
            }
        } else if line.trim().is_empty() {
            has_last = false;
        }
    }

    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, rec) in records.iter().enumerate() {
        if let Some(data) = nbib_to_item(rec, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_json(&mut out, &data, &[]);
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
