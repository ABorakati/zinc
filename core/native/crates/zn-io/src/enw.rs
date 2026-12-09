use std::collections::{HashMap, HashSet};

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, attachment_from_raw, creator_type_for,
    get_schema, is_issn, is_web_url, normalize_date, parse_name, replace_hyphen_runs_with_endash, strip_doi_prefix,
    text_to_note_html, write_json_str, write_parsed_item_full_json,
};

fn enw_type_map(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "journal article" | "electronic article" | "article" => "journalArticle",
        "book" | "edited book" | "electronic book" => "book",
        "book section" | "book chapter" | "chapter" => "bookSection",
        "conference proceedings" | "conference paper" | "conference" => "conferencePaper",
        "thesis" | "dissertation" => "thesis",
        "report" | "government document" => "report",
        "web page" | "webpage" | "electronic source" => "webpage",
        "magazine article" => "magazineArticle",
        "newspaper article" => "newspaperArticle",
        "patent" => "patent",
        "computer program" | "software" => "computerProgram",
        "manuscript" | "unpublished work" => "manuscript",
        "dataset" | "aggregated database" | "online database" => "dataset",
        "blog" | "blog post" => "blogPost",
        "film or broadcast" | "motion picture" | "film" => "film",
        "artwork" | "figure" => "artwork",
        "map" => "map",
        "audiovisual material" | "online multimedia" | "video" => "videoRecording",
        "music" | "sound recording" => "audioRecording",
        "encyclopedia" => "encyclopediaArticle",
        "dictionary" => "dictionaryEntry",
        "statute" => "statute",
        "case" => "case",
        "bill" => "bill",
        "hearing" => "hearing",
        "standard" => "standard",
        "personal communication" => "letter",
        "preprint" => "preprint",
        _ => "document",
    }
}

struct EnwRecord {
    lines: Vec<(char, String)>,
}

fn parse_enw_tag_line(line: &str) -> Option<(char, &str)> {
    let b = line.as_bytes();
    if b.len() < 2 || b[0] != b'%' {
        return None;
    }
    let tag = b[1];
    if !tag.is_ascii_graphic() || tag == b'%' {
        return None;
    }
    if b.len() == 2 {
        return Some((tag as char, ""));
    }
    if b[2] == b' ' || b[2] == b'\t' {
        return Some((tag as char, line[3..].trim()));
    }
    None
}

fn enw_record_to_item(
    r: &EnwRecord,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>, Vec<AttachmentEntry>)> {
    let first = |tag: char| -> &str {
        r.lines
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };

    let raw_type = first('0');
    let item_type = if !raw_type.is_empty() {
        enw_type_map(raw_type)
    } else if !first('J').is_empty() {
        "journalArticle"
    } else if !first('B').is_empty() {
        "bookSection"
    } else {
        "document"
    };

    let mut data = ItemFields::new(item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();
    let mut seen_att: HashSet<String> = HashSet::new();
    let mut creators: Vec<CreatorEntry> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    let mut tag_seen: HashSet<String> = HashSet::new();

    data.set_base(schema, "title", first('T'), false);

    let journal = first('J');
    let secondary = first('B');
    if matches!(item_type, "journalArticle" | "magazineArticle" | "newspaperArticle") {
        let pub_title = if !journal.is_empty() { journal } else { secondary };
        data.set_base(schema, "publicationTitle", pub_title, false);
    } else {
        let pub_title = if !secondary.is_empty() { secondary } else { journal };
        if !data.set_base(schema, "publicationTitle", pub_title, false) && !pub_title.is_empty() {
            data.set_first(schema, &["series", "seriesTitle"], pub_title);
        }
    }
    if !journal.is_empty() && !secondary.is_empty() && journal != secondary {
        data.set_base(schema, "journalAbbreviation", journal, false);
    }
    data.set_first(schema, &["seriesTitle", "series"], first('S'));
    data.set_base(schema, "volume", first('V'), false);
    data.set_first(
        schema,
        &["issue", "reportNumber", "patentNumber", "seriesNumber", "number"],
        first('N'),
    );

    let pages_raw = first('P');
    if !pages_raw.is_empty() {
        let pages = replace_hyphen_runs_with_endash(pages_raw);
        if !data.set_base(schema, "pages", &pages, false) {
            data.set_base(schema, "numPages", &pages, false);
        }
    }

    data.set_base(schema, "publisher", first('I'), false);
    data.set_base(schema, "place", first('C'), false);
    data.set_base(schema, "edition", first('7'), false);
    data.set_base(schema, "type", first('9'), false);
    data.set_base(schema, "language", first('G'), false);
    data.set_base(schema, "callNumber", first('L'), false);
    data.set_base(schema, "archiveLocation", first('M'), false);
    data.set_base(schema, "abstractNote", first('X'), false);

    let label = first('F');
    if !label.is_empty() {
        data.set_base(schema, "citationKey", label, false);
    }

    let doi_raw = first('R');
    let doi = strip_doi_prefix(doi_raw);
    if !doi.is_empty() && !data.set_base(schema, "DOI", doi, false) {
        data.append_extra(&format!("DOI: {}", doi));
    }

    // Date: combine %D (year) and %8 (date/month-day) when both are present.
    let d_year = first('D');
    let d_full = first('8');
    let date = if d_year.len() == 4 && d_year.bytes().all(|b| b.is_ascii_digit()) && !d_full.is_empty() {
        let combined = if d_full.contains(d_year) {
            normalize_date(d_full)
        } else {
            normalize_date(&format!("{} {}", d_year, d_full))
        };
        if combined.starts_with(d_year) && combined.len() >= 7 {
            combined
        } else {
            d_year.to_owned()
        }
    } else if !d_year.is_empty() {
        normalize_date(d_year)
    } else if !d_full.is_empty() {
        normalize_date(d_full)
    } else {
        String::new()
    };
    if !date.is_empty() {
        data.set_base(schema, "date", &date, false);
    }

    let mut primary_url: Option<String> = None;
    for (tag, val) in &r.lines {
        if val.is_empty() {
            continue;
        }
        match *tag {
            'A' => {
                let ct = creator_type_for(schema, item_type, "author", &[]);
                if let Some(c) = parse_name(val, ct) {
                    creators.push(c);
                }
            }
            'E' => {
                let ct = creator_type_for(schema, item_type, "editor", &["contributor"]);
                if let Some(c) = parse_name(val, ct) {
                    creators.push(c);
                }
            }
            'Y' => {
                let ct = creator_type_for(schema, item_type, "seriesEditor", &["editor", "contributor"]);
                if let Some(c) = parse_name(val, ct) {
                    creators.push(c);
                }
            }
            '?' => {
                let ct = creator_type_for(schema, item_type, "translator", &["contributor"]);
                if let Some(c) = parse_name(val, ct) {
                    creators.push(c);
                }
            }
            '@' => {
                for line in val.split('\n') {
                    let sn = line.trim();
                    if sn.is_empty() {
                        continue;
                    }
                    if is_issn(sn) {
                        data.set_base(schema, "ISSN", sn, false);
                    } else {
                        data.set_base(schema, "ISBN", sn, false);
                    }
                }
            }
            'U' => {
                for line in val.split('\n') {
                    let u = line.trim();
                    if u.is_empty() {
                        continue;
                    }
                    if is_web_url(u) {
                        if primary_url.is_none() {
                            data.set_base(schema, "url", u, false);
                            primary_url = Some(u.to_owned());
                        } else if primary_url.as_deref() != Some(u)
                            && seen_att.insert(u.to_owned())
                            && let Some(att) = attachment_from_raw(u, None, None)
                        {
                            attachments.push(att);
                        }
                    } else if seen_att.insert(u.to_owned())
                        && let Some(att) = attachment_from_raw(u, None, None)
                    {
                        attachments.push(att);
                    }
                }
            }
            '>' => {
                for line in val.split('\n') {
                    let p = line.trim();
                    if !p.is_empty()
                        && seen_att.insert(p.to_owned())
                        && let Some(att) = attachment_from_raw(p, None, None)
                    {
                        attachments.push(att);
                    }
                }
            }
            'K' => {
                for part in val.split(['\n', ';', ',']) {
                    let kw = part.trim();
                    if !kw.is_empty() && tag_seen.insert(kw.to_owned()) {
                        tags.push(kw.to_owned());
                    }
                }
            }
            'Z' | 'O' => {
                notes.push(text_to_note_html(val));
            }
            _ => {}
        }
    }

    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }
    if !tags.is_empty() {
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    if !data.has_nonempty_str("title") && !has_creators && date.is_empty() {
        return None;
    }
    Some((data, notes, attachments))
}

pub fn parse_enw_json(text: &str) -> String {
    let schema = get_schema();
    let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    let mut recs: Vec<EnwRecord> = Vec::new();
    let mut cur: Option<EnwRecord> = None;

    for raw_line in stripped.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            if let Some(r) = cur.take()
                && !r.lines.is_empty()
            {
                recs.push(r);
            }
            continue;
        }
        if let Some((tag, val)) = parse_enw_tag_line(line) {
            if tag == '0'
                && let Some(r) = cur.take()
                && !r.lines.is_empty()
            {
                recs.push(r);
            }
            let rec = cur.get_or_insert_with(|| EnwRecord { lines: Vec::new() });
            rec.lines.push((tag, val.to_owned()));
        } else if let Some(rec) = cur.as_mut()
            && let Some((last_tag, last_val)) = rec.lines.last_mut()
        {
            let cont = line.trim();
            if !cont.is_empty() {
                if !last_val.is_empty() {
                    let joiner = if matches!(*last_tag, 'X' | 'Z' | 'O' | 'K' | '>' | 'U') {
                        '\n'
                    } else {
                        ' '
                    };
                    last_val.push(joiner);
                }
                last_val.push_str(cont);
            }
        }
    }
    if let Some(r) = cur
        && !r.lines.is_empty()
    {
        recs.push(r);
    }

    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, rec) in recs.iter().enumerate() {
        if let Some((data, notes, attachments)) = enw_record_to_item(rec, schema) {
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
