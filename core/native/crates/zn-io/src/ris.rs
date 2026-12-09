use std::collections::HashMap;

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, attachment_from_raw, creator_type_for,
    get_schema, is_issn, normalize_date, parse_name, parse_u32_digits, replace_hyphen_runs_with_endash,
    strip_doi_prefix, text_to_note_html, write_json_str, write_parsed_item_full_json,
};

fn ty_to_type(ty: &str) -> &'static str {
    match ty {
        "JOUR" | "JFULL" | "EJOUR" | "ABST" | "INPR" => "journalArticle",
        "BOOK" | "EBOOK" | "EDBOOK" | "SER" => "book",
        "CHAP" | "ECHAP" => "bookSection",
        "CONF" | "CPAPER" => "conferencePaper",
        "THES" => "thesis",
        "RPRT" | "GOVDOC" => "report",
        "ELEC" | "WEB" => "webpage",
        "BLOG" => "blogPost",
        "MGZN" => "magazineArticle",
        "NEWS" => "newspaperArticle",
        "UNPB" | "MANSCPT" => "manuscript",
        "PAT" => "patent",
        "COMP" => "computerProgram",
        "DATA" | "DBASE" => "dataset",
        "ENCYC" => "encyclopediaArticle",
        "DICT" => "dictionaryEntry",
        "SLIDE" => "presentation",
        "MAP" | "CARTO" => "map",
        "MPCT" => "film",
        "VIDEO" | "ADVS" => "videoRecording",
        "SOUND" | "MUSIC" => "audioRecording",
        "ART" | "FIGURE" => "artwork",
        "ICOMM" => "email",
        "PCOMM" => "letter",
        "STAT" => "statute",
        "BILL" | "UNBILL" => "bill",
        "CASE" => "case",
        "HEAR" => "hearing",
        "PPRINT" => "preprint",
        "STAND" => "standard",
        _ => "document",
    }
}

struct RisRecord {
    ty: String,
    lines: Vec<(String, String)>,
}

fn parse_ris_tag_line(line: &str) -> Option<(&str, &str)> {
    // ^([A-Z][A-Z0-9])\s{1,2}-(?: ?([^\n]*))?$
    let b = line.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_uppercase() || !(b[1].is_ascii_uppercase() || b[1].is_ascii_digit()) {
        return None;
    }
    let tag = &line[..2];
    let mut p = 2;
    let mut ws = 0;
    while p < b.len() && ws < 2 && b[p].is_ascii_whitespace() {
        p += 1;
        ws += 1;
    }
    if ws == 0 || p >= b.len() || b[p] != b'-' {
        return None;
    }
    p += 1;
    if p < b.len() && b[p] == b' ' {
        p += 1;
    }
    Some((tag, line[p..].trim()))
}

#[derive(Clone, Copy)]
struct RisDate {
    y: u32,
    m: Option<u32>,
    d: Option<u32>,
}

fn ris_date(s: &str) -> Option<RisDate> {
    let t = s.trim();
    let b = t.as_bytes();
    // ^(\d{4})(?:\/(\d{0,2}))?(?:\/(\d{0,2}))?
    if b.len() >= 4 && b[0..4].iter().all(|c| c.is_ascii_digit()) {
        let y: u32 = t[0..4].parse().ok()?;
        let mut p = 4;
        let mut m: Option<u32> = None;
        let mut d: Option<u32> = None;
        if p < b.len() && b[p] == b'/' {
            p += 1;
            let ms = p;
            while p < b.len() && b[p].is_ascii_digit() && p - ms < 2 {
                p += 1;
            }
            if p > ms {
                let mv = parse_u32_digits(&t[ms..p])?;
                if mv > 0 {
                    m = Some(mv);
                }
            }
            if p < b.len() && b[p] == b'/' {
                p += 1;
                let ds = p;
                while p < b.len() && b[p].is_ascii_digit() && p - ds < 2 {
                    p += 1;
                }
                if p > ds {
                    let dv = parse_u32_digits(&t[ds..p])?;
                    if dv > 0 {
                        d = Some(dv);
                    }
                }
            }
        }
        return Some(RisDate { y, m, d });
    }
    let n = normalize_date(s);
    let nb = n.as_bytes();
    if nb.len() >= 4 && nb[0..4].iter().all(|c| c.is_ascii_digit()) {
        let y: u32 = n[0..4].parse().ok()?;
        if nb.len() == 4 {
            return Some(RisDate { y, m: None, d: None });
        }
        if nb.len() == 7 && nb[4] == b'-' && nb[5..7].iter().all(|c| c.is_ascii_digit()) {
            let mv: u32 = n[5..7].parse().ok()?;
            return Some(RisDate {
                y,
                m: if mv > 0 { Some(mv) } else { None },
                d: None,
            });
        }
        if nb.len() == 10
            && nb[4] == b'-'
            && nb[7] == b'-'
            && nb[5..7].iter().all(|c| c.is_ascii_digit())
            && nb[8..10].iter().all(|c| c.is_ascii_digit())
        {
            let mv: u32 = n[5..7].parse().ok()?;
            let dv: u32 = n[8..10].parse().ok()?;
            return Some(RisDate {
                y,
                m: if mv > 0 { Some(mv) } else { None },
                d: if dv > 0 { Some(dv) } else { None },
            });
        }
    }
    None
}

fn ris_iso(d: RisDate) -> String {
    match (d.m, d.d) {
        (Some(m), Some(day)) if m > 0 && day > 0 => format!("{}-{:02}-{:02}", d.y, m, day),
        (Some(m), _) if m > 0 => format!("{}-{:02}", d.y, m),
        _ => format!("{}", d.y),
    }
}

fn find_embedded_doi(s: &str) -> Option<String> {
    // \b(10\.\d{4,9}\/\S+)
    let b = s.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for i in 0..b.len() {
        if i + 8 <= b.len()
            && &b[i..i + 3] == b"10."
            && (i == 0 || !is_word(b[i - 1]))
        {
            let mut p = i + 3;
            while p < b.len() && b[p].is_ascii_digit() {
                p += 1;
            }
            let dlen = p - (i + 3);
            if (4..=9).contains(&dlen) && p < b.len() && b[p] == b'/' {
                let mut end = p + 1;
                while end < b.len() && !b[end].is_ascii_whitespace() {
                    end += 1;
                }
                if end > p + 1 {
                    let raw = &s[i..end];
                    return Some(raw.trim_end_matches(|c| matches!(c, '.' | ',' | ';')).to_owned());
                }
            }
        }
    }
    None
}

fn ris_record_to_item(
    r: &RisRecord,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>, Vec<AttachmentEntry>)> {
    let item_type = ty_to_type(&r.ty);
    let mut data = ItemFields::new(item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();
    let mut creators: Vec<CreatorEntry> = Vec::new();
    let mut tags: Vec<String> = Vec::new();

    let first = |wanted: &[&str]| -> &str {
        r.lines
            .iter()
            .find(|(t, _)| wanted.contains(&t.as_str()))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };

    let mut title = first(&["TI", "T1", "CT"]);
    let mut secondary = first(&["T2", "JO", "JF", "J1", "BT"]);
    let bt = first(&["BT"]);
    if !bt.is_empty() && title.is_empty() && matches!(item_type, "book" | "thesis" | "report") {
        title = bt;
        secondary = first(&["T2", "JO", "JF"]);
    }
    data.set_base(schema, "title", title, false);
    if !data.set_base(schema, "publicationTitle", secondary, false) && !secondary.is_empty() {
        data.set_first(schema, &["series", "seriesTitle"], secondary);
    }
    let jabbr = first(&["J2", "JA", "J1"]);
    if !jabbr.is_empty() && jabbr != secondary {
        data.set_base(schema, "journalAbbreviation", jabbr, false);
    }
    data.set_first(schema, &["seriesTitle", "series"], first(&["T3"]));
    if item_type == "conferencePaper" {
        data.set_base(schema, "conferenceName", first(&["C3"]), false);
    }

    for (tag, val) in &r.lines {
        if val.is_empty() {
            continue;
        }
        let add_creator = |creators: &mut Vec<CreatorEntry>, wanted: &str, fb: &[&str]| {
            let parts: Vec<&str> = val.split(',').map(|x| x.trim()).collect();
            let ct = creator_type_for(schema, item_type, wanted, fb);
            let normalized = if parts.len() >= 3 && !parts[1].is_empty() {
                format!("{}, {}", parts[0], parts[1])
            } else {
                val.clone()
            };
            if let Some(c) = parse_name(&normalized, ct) {
                creators.push(c);
            }
        };
        match tag.as_str() {
            "AU" | "A1" => add_creator(&mut creators, "author", &[]),
            "A2" | "ED" => add_creator(&mut creators, "editor", &["contributor"]),
            "A3" => add_creator(&mut creators, "seriesEditor", &["editor", "contributor"]),
            "A4" | "TA" => add_creator(&mut creators, "translator", &["contributor"]),
            "KW" => {
                for k in val.split('\n') {
                    let kt = k.trim();
                    if !kt.is_empty() {
                        tags.push(kt.to_owned());
                    }
                }
            }
            "N1" => notes.push(text_to_note_html(val)),
            "L1" => {
                for line in val.split('\n') {
                    if let Some(att) = attachment_from_raw(line, None, None) {
                        attachments.push(att);
                    }
                }
            }
            _ => {}
        }
    }

    data.set_base(schema, "abstractNote", first(&["AB", "N2"]), false);
    data.set_base(schema, "volume", first(&["VL"]), false);
    data.set_first(
        schema,
        &["issue", "reportNumber", "patentNumber", "seriesNumber"],
        first(&["IS"]),
    );

    let sp = first(&["SP"]);
    let ep = first(&["EP"]);
    if !sp.is_empty() || !ep.is_empty() {
        let sp_txt = replace_hyphen_runs_with_endash(sp);
        let pages = if !ep.is_empty() && !sp.is_empty() && !sp.contains('-') && !sp.contains('\u{2013}') {
            format!("{}\u{2013}{}", sp, ep)
        } else if !sp_txt.is_empty() {
            sp_txt
        } else {
            ep.to_owned()
        };
        if !data.set_base(schema, "pages", &pages, false) {
            data.set_base(schema, "numPages", &pages, false);
        }
    }

    data.set_base(schema, "publisher", first(&["PB"]), false);
    data.set_base(schema, "place", first(&["CY", "PP"]), false);
    data.set_base(schema, "language", first(&["LA"]), false);
    data.set_base(schema, "edition", first(&["ET"]), false);
    data.set_base(schema, "url", first(&["UR", "L2"]), false);

    let doi = strip_doi_prefix(first(&["DO"]));
    if !doi.is_empty() {
        data.set_base(schema, "DOI", doi, false);
    } else if item_type != "report" {
        if let Some(emb) = find_embedded_doi(first(&["UR", "L3", "M3"])) {
            data.set_base(schema, "DOI", &emb, false);
        }
    }

    let is_serial_ty = matches!(r.ty.as_str(), "JOUR" | "MGZN" | "NEWS" | "EJOUR");
    for (tag, sn) in &r.lines {
        if tag != "SN" {
            continue;
        }
        let compact: String = sn.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let cb = compact.as_bytes();
        let compact_issn = cb.len() == 8
            && cb[..7].iter().all(|c| c.is_ascii_digit())
            && (cb[7].is_ascii_digit() || cb[7] == b'X' || cb[7] == b'x');
        let is_sn_issn = compact_issn && is_issn(sn.trim());
        let compact_isbn = (cb.len() == 10 || cb.len() == 13) && cb.iter().all(|c| c.is_ascii_digit());
        if is_sn_issn || (is_serial_ty && !compact_isbn) {
            data.set_base(schema, "ISSN", sn, false);
        } else {
            data.set_base(schema, "ISBN", sn, false);
        }
    }

    let m3 = first(&["M3"]);
    if !m3.is_empty() {
        data.set_base(schema, "type", m3, false);
    }
    let m1 = first(&["M1"]);
    if !m1.is_empty() {
        data.set_first(schema, &["reportNumber", "patentNumber", "number", "seriesNumber", "issue"], m1);
    }
    let m2 = first(&["M2"]);
    if !m2.is_empty() {
        data.append_extra(m2);
    }
    data.set_base(schema, "shortTitle", first(&["ST"]), false);
    data.set_base(schema, "callNumber", first(&["CN"]), false);
    data.set_base(schema, "libraryCatalog", first(&["DB"]), false);
    if let Some(acc) = ris_date(first(&["Y2"])) {
        data.set_base(schema, "accessDate", &ris_iso(acc), false);
    }

    let py = ris_date(first(&["PY"]));
    let da = ris_date(first(&["DA"]));
    let y1 = ris_date(first(&["Y1"]));
    let date = match (da, py) {
        (Some(d), None) => Some(d),
        (Some(d), Some(p)) if d.y == p.y => Some(d),
        _ => py.or(da).or(y1),
    };
    if let Some(d) = date {
        data.set_base(schema, "date", &ris_iso(d), false);
    } else {
        let raw_date = first(&["PY", "DA", "Y1"]);
        if !raw_date.is_empty() {
            data.set_base(schema, "date", raw_date, false);
        }
    }

    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }
    if !tags.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    if !data.has_nonempty_str("title") && !has_creators && date.is_none() {
        return None;
    }
    Some((data, notes, attachments))
}

pub fn parse_ris_json(text: &str) -> String {
    let schema = get_schema();
    let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let mut recs: Vec<RisRecord> = Vec::new();
    let mut in_rec = false;
    let mut has_last = false;

    for raw_line in stripped.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((tag, val)) = parse_ris_tag_line(line) {
            if tag == "TY" {
                recs.push(RisRecord {
                    ty: val.to_ascii_uppercase(),
                    lines: Vec::new(),
                });
                in_rec = true;
                has_last = false;
            } else if tag == "ER" {
                in_rec = false;
                has_last = false;
            } else if in_rec {
                recs.last_mut().unwrap().lines.push((tag.to_owned(), val.to_owned()));
                has_last = true;
            }
        } else if in_rec && has_last {
            let t = line.trim();
            if !t.is_empty() {
                if let Some(last) = recs.last_mut().and_then(|r| r.lines.last_mut()) {
                    if !last.1.is_empty() {
                        last.1.push('\n');
                    }
                    last.1.push_str(t);
                }
            }
        }
    }

    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, rec) in recs.iter().enumerate() {
        if let Some((data, notes, attachments)) = ris_record_to_item(rec, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_full_json(&mut out, &data, &notes, &attachments, &[]);
        } else {
            errors.push(format!("record {} has no title, author or date", i + 1));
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
