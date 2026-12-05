use std::collections::{HashMap, HashSet};

use super::common::{
    CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, creator_type_for, get_schema, has_field, month_num,
    normalize_date, parse_name, parse_u32_digits, strip_doi_prefix, text_to_note_html, write_json_str,
    write_parsed_item_json,
};
use super::latex::from_latex;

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
            let ch = s[pos..].chars().next().unwrap();
            if is_ws(ch) {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    pos
}

fn read_braced<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let start = *pos + 1;
    let mut i = *pos;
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
                *pos = i + 1;
                return Ok(&s[start..i]);
            }
        }
        i += 1;
    }
    *pos = b.len();
    Err("unbalanced braces".to_owned())
}

fn read_quoted<'a>(s: &'a str, pos: &mut usize) -> Result<&'a str, String> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let start = *pos + 1;
    let mut i = *pos + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == b'{' {
            depth += 1;
        } else if b[i] == b'}' {
            depth -= 1;
        } else if b[i] == b'"' && depth == 0 {
            *pos = i + 1;
            return Ok(&s[start..i]);
        }
        i += 1;
    }
    *pos = b.len();
    Err("unterminated string".to_owned())
}

fn read_value(s: &str, pos: &mut usize, end: u8, macros: &HashMap<String, String>) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = String::new();
    loop {
        *pos = skip_ws(s, *pos);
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
                    let ch = s[p..].chars().next().unwrap();
                    if is_ws(ch) {
                        break;
                    }
                    p += ch.len_utf8();
                }
            }
            if p == start {
                let ch = s[*pos..].chars().next().unwrap();
                return Err(format!("unexpected \"{}\"", ch));
            }
            let tok = &s[start..p];
            *pos = p;
            if let Some(m) = macros.get(&tok.to_ascii_lowercase()) {
                out.push_str(m);
            } else {
                out.push_str(tok);
            }
        }
        *pos = skip_ws(s, *pos);
        if *pos < b.len() && b[*pos] == b'#' {
            *pos += 1;
            continue;
        }
        if *pos < b.len() && (b[*pos] == b',' || b[*pos] == end) {
            return Ok(out);
        }
        let got = if *pos < b.len() {
            s[*pos..].chars().next().unwrap().to_string()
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

fn parse_bib_records(text: &str) -> (Vec<BibRecord>, Vec<String>) {
    let mut records: Vec<BibRecord> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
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
        let Some(rel_at) = b[i..].iter().position(|&c| c == b'@') else {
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
                    let _ = read_braced(text, &mut i)?;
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

            i = skip_ws(text, i);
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
                    let ch = text[i..].chars().next().unwrap();
                    if is_ws(ch) {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            let key = text[k_start..i].to_owned();
            i = skip_ws(text, i);
            if i < n && b[i] == b',' {
                i += 1;
            }
            let mut fields: HashMap<String, String> = HashMap::new();
            loop {
                i = skip_ws(text, i);
                while i < n && b[i] == b',' {
                    i += 1;
                    i = skip_ws(text, i);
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
                        let ch = text[i..].chars().next().unwrap();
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
                i = skip_ws(text, i);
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

    (records, errors)
}

fn split_and(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let ch = s[i..].chars().next().unwrap();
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

fn bib_record_to_item(r: &BibRecord, schema: &HashMap<String, ItemTypeSchema>) -> Option<(ItemFields, Vec<String>)> {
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

    let doi_cleaned = clean(f.get("doi"));
    let doi = strip_doi_prefix(&doi_cleaned);
    if !data.set_base(schema, "DOI", doi, false) && !doi.is_empty() {
        data.append_extra(&format!("DOI: {}", doi));
    }

    let url_text = |v: Option<&String>| -> String {
        match v {
            Some(s) => from_latex(&s.replace('~', "\\textasciitilde{}")),
            None => String::new(),
        }
    };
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
    Some((data, notes))
}

pub fn parse_bibtex_json(text: &str) -> String {
    let schema = get_schema();
    let (records, mut errors) = parse_bib_records(&text);

    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;

    for r in &records {
        if let Some((data, notes)) = bib_record_to_item(r, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_json(&mut out, &data, &notes);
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
}

#[cfg(test)]
#[path = "bibtex_parity_tests.rs"]
mod parity_tests;
