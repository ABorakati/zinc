use std::collections::{HashMap, HashSet};

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, attachment_from_raw, creator_type_for,
    get_schema, guess_attachment_mime, is_issn, is_valid_doi_start, is_web_url, normalize_date,
    replace_hyphen_runs_with_endash, strip_doi_prefix, text_to_note_html, write_json_str,
    write_parsed_item_full_json,
};
use super::xml::{XmlDoc, parse_xml_str};

fn lookup_type(name: &str) -> Option<&'static str> {
    match name {
        "journal article" | "electronic article" => Some("journalArticle"),
        "book" | "edited book" => Some("book"),
        "book section" => Some("bookSection"),
        "conference proceedings" | "conference paper" => Some("conferencePaper"),
        "thesis" => Some("thesis"),
        "report" => Some("report"),
        "web page" => Some("webpage"),
        "magazine article" => Some("magazineArticle"),
        "newspaper article" => Some("newspaperArticle"),
        "patent" => Some("patent"),
        "computer program" => Some("computerProgram"),
        "generic" | "online database" => Some("document"),
        "manuscript" | "unpublished work" => Some("manuscript"),
        "dataset" => Some("dataset"),
        "blog" => Some("blogPost"),
        "film or broadcast" => Some("film"),
        "artwork" => Some("artwork"),
        "map" => Some("map"),
        "online multimedia" => Some("videoRecording"),
        _ => None,
    }
}

fn lookup_type_number(num: &str) -> Option<&'static str> {
    match num {
        "17" => Some("journalArticle"),
        "6" | "28" => Some("book"),
        "5" => Some("bookSection"),
        "10" | "47" => Some("conferencePaper"),
        "32" => Some("thesis"),
        "27" => Some("report"),
        "12" => Some("webpage"),
        "19" => Some("magazineArticle"),
        "23" => Some("newspaperArticle"),
        "25" => Some("patent"),
        "9" => Some("computerProgram"),
        "13" => Some("document"),
        "36" => Some("manuscript"),
        "59" => Some("dataset"),
        "56" => Some("blogPost"),
        "21" => Some("film"),
        "2" => Some("artwork"),
        _ => None,
    }
}

fn strip_first_4digit_word(s: &str) -> String {
    let b = s.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for i in 0..b.len() {
        if i + 4 <= b.len()
            && b[i..i + 4].iter().all(|c| c.is_ascii_digit())
            && (i == 0 || !is_word(b[i - 1]))
            && (i + 4 == b.len() || !is_word(b[i + 4]))
        {
            let mut out = String::with_capacity(s.len() - 4);
            out.push_str(&s[..i]);
            out.push_str(&s[i + 4..]);
            return out;
        }
    }
    s.to_owned()
}

fn record_to_item(
    doc: &XmlDoc,
    rec: u32,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>, Vec<AttachmentEntry>)> {
    let rt = doc.first_path_id(rec, &["ref-type"]);
    let rt_text = rt.map(|id| doc.text_of_id(id)).unwrap_or_default();
    let type_name = rt
        .and_then(|id| doc.node_attr_str(id, "name"))
        .unwrap_or(&rt_text)
        .to_ascii_lowercase();
    let item_type = lookup_type(&type_name)
        .or_else(|| lookup_type_number(&rt_text))
        .unwrap_or("journalArticle");

    let mut data = ItemFields::new(item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();
    let one = |path: &[&str]| -> String {
        doc.first_path_id(rec, path)
            .map(|id| doc.text_of_id(id))
            .unwrap_or_default()
    };

    data.set_base(schema, "title", &one(&["titles", "title"]), false);
    let secondary = one(&["titles", "secondary-title"]);
    let periodical = one(&["periodical", "full-title"]);
    let pub_val = if !periodical.is_empty() { &periodical } else { &secondary };
    if !data.set_base(schema, "publicationTitle", pub_val, false) && !secondary.is_empty() {
        data.set_first(schema, &["series", "seriesTitle"], &secondary);
    }
    if !periodical.is_empty() && !secondary.is_empty() && item_type == "bookSection" {
        data.set_base(schema, "publicationTitle", &secondary, true);
    }
    data.set_base(schema, "journalAbbreviation", &one(&["periodical", "abbr-1"]), false);
    data.set_base(schema, "shortTitle", &one(&["titles", "short-title"]), false);
    data.set_first(schema, &["seriesTitle", "series"], &one(&["titles", "tertiary-title"]));
    let pages = replace_hyphen_runs_with_endash(&one(&["pages"]));
    data.set_base(schema, "pages", &pages, false);
    data.set_base(schema, "volume", &one(&["volume"]), false);
    data.set_first(
        schema,
        &["issue", "reportNumber", "patentNumber", "seriesNumber"],
        &one(&["number"]),
    );
    data.set_base(schema, "edition", &one(&["edition"]), false);
    data.set_base(schema, "publisher", &one(&["publisher"]), false);
    data.set_base(schema, "place", &one(&["pub-location"]), false);
    data.set_base(schema, "abstractNote", &one(&["abstract"]), false);
    data.set_base(schema, "language", &one(&["language"]), false);
    data.set_base(schema, "callNumber", &one(&["call-num"]), false);
    data.set_base(schema, "archiveLocation", &one(&["accession-num"]), false);

    let doi_raw = one(&["electronic-resource-num"]);
    let doi = strip_doi_prefix(&doi_raw);
    if is_valid_doi_start(doi) {
        data.set_base(schema, "DOI", doi, false);
    } else if !doi_raw.is_empty() {
        data.append_extra(&doi_raw);
    }

    for sn in doc.path_ids_slice(rec, &["isbn"]) {
        let v = doc.text_of_id(sn);
        if is_issn(&v) {
            data.set_base(schema, "ISSN", &v, false);
        } else {
            data.set_base(schema, "ISBN", &v, false);
        }
    }

    let mut seen_att: HashSet<String> = HashSet::new();
    let mut push_att = |raw: &str, fallback_mime: Option<&str>| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen_att.insert(trimmed.to_owned()) {
            return;
        }
        let mime = guess_attachment_mime(trimmed).or_else(|| fallback_mime.map(str::to_owned));
        if let Some(att) = attachment_from_raw(trimmed, None, mime) {
            attachments.push(att);
        }
    };

    let mut primary_url: Option<String> = None;
    for path in [
        &["urls", "related-urls", "url"][..],
        &["urls", "web-urls", "url"][..],
    ] {
        for u_id in doc.path_ids_slice(rec, path) {
            let v = doc.text_of_id(u_id);
            let trimmed = v.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_web_url(trimmed) {
                if primary_url.is_none() {
                    data.set_base(schema, "url", trimmed, false);
                    primary_url = Some(trimmed.to_owned());
                } else if primary_url.as_deref() != Some(trimmed) {
                    push_att(trimmed, None);
                }
            } else {
                push_att(trimmed, None);
            }
        }
    }
    for u_id in doc.path_ids_slice(rec, &["urls", "pdf-urls", "url"]) {
        let v = doc.text_of_id(u_id);
        push_att(&v, Some("application/pdf"));
    }
    for path in [
        &["urls", "text-urls", "url"][..],
        &["urls", "image-urls", "url"][..],
    ] {
        for u_id in doc.path_ids_slice(rec, path) {
            let v = doc.text_of_id(u_id);
            push_att(&v, None);
        }
    }

    let work_type = one(&["work-type"]);
    if item_type == "thesis" {
        let wt = if work_type.is_empty() { "Thesis" } else { &work_type };
        data.set_base(schema, "type", wt, false);
    } else {
        data.set_base(schema, "type", &work_type, false);
    }

    let year = one(&["dates", "year"]);
    let pub_date = one(&["dates", "pub-dates", "date"]);
    let date = if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) {
        let stripped = strip_first_4digit_word(&pub_date);
        let combined = format!("{} {}", year, stripped.trim());
        let full = normalize_date(combined.trim());
        let fb = full.as_bytes();
        if fb.len() >= 7
            && fb[0..4].iter().all(|c| c.is_ascii_digit())
            && fb[4] == b'-'
            && fb[5..7].iter().all(|c| c.is_ascii_digit())
        {
            full
        } else {
            year.clone()
        }
    } else {
        let src = if !pub_date.is_empty() { &pub_date } else { &year };
        normalize_date(src)
    };
    if !date.is_empty() {
        data.set_base(schema, "date", &date, false);
    }

    let mut creators: Vec<CreatorEntry> = Vec::new();
    let creator_groups: [(&[&str], &str, &[&str]); 4] = [
        (&["contributors", "authors", "author"], "author", &[]),
        (&["contributors", "secondary-authors", "author"], "editor", &["contributor"]),
        (&["contributors", "tertiary-authors", "author"], "seriesEditor", &["editor", "contributor"]),
        (&["contributors", "translated-authors", "author"], "translator", &["contributor"]),
    ];
    for &(p, wanted, fb) in &creator_groups {
        for a in doc.path_ids_slice(rec, p) {
            let v = doc.text_of_id(a);
            if v.is_empty() {
                continue;
            }
            let ct = creator_type_for(schema, item_type, wanted, fb).to_owned();
            if let Some(comma) = v.find(',') {
                let last_name = v[..comma].trim().to_owned();
                let first_name = v[comma + 1..].trim().to_owned();
                creators.push(CreatorEntry::Split {
                    creator_type: ct,
                    last_name,
                    first_name: Some(first_name),
                });
            } else {
                creators.push(CreatorEntry::Single {
                    creator_type: ct,
                    name: v,
                });
            }
        }
    }
    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }

    let mut kws: Vec<String> = Vec::new();
    let mut kw_seen: HashSet<String> = HashSet::new();
    for k_id in doc.path_ids_slice(rec, &["keywords", "keyword"]) {
        let k = doc.text_of_id(k_id);
        if k.is_empty() {
            continue;
        }
        if k.contains(';') {
            for part in k.split(|c| matches!(c, ';' | ',' | '\n')) {
                let trimmed = part.trim();
                if !trimmed.is_empty() && kw_seen.insert(trimmed.to_owned()) {
                    kws.push(trimmed.to_owned());
                }
            }
        } else if kw_seen.insert(k.clone()) {
            kws.push(k);
        }
    }
    if !kws.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::Tags(kws)));
    }

    let note = one(&["notes"]);
    if !note.is_empty() {
        notes.push(text_to_note_html(&note));
    }
    let research = one(&["research-notes"]);
    if !research.is_empty() {
        notes.push(text_to_note_html(&research));
    }

    if !data.has_nonempty_str("title") && !has_creators && date.is_empty() {
        return None;
    }
    Some((data, notes, attachments))
}

pub fn parse_endnote_xml_json(xml: &str) -> String {
    let schema = get_schema();
    let stripped = xml.strip_prefix('\u{FEFF}').unwrap_or(&xml);
    let doc = parse_xml_str(stripped);

    let mut recs: Vec<u32> = Vec::new();
    let mut stack: Vec<(u32, usize)> = vec![(0, 0)];
    while let Some((cur, idx)) = stack.last_mut() {
        let kids = doc.node_children(*cur);
        if *idx >= kids.len() {
            stack.pop();
            continue;
        }
        let cid = kids[*idx];
        *idx += 1;
        if doc.node_name_str(cid) == "record" {
            recs.push(cid);
        } else {
            stack.push((cid, 0));
        }
    }

    let mut out = String::with_capacity(xml.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, rec) in recs.into_iter().enumerate() {
        if let Some((data, notes, attachments)) = record_to_item(&doc, rec, schema) {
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
