use std::collections::{HashMap, HashSet};

use serde_json::Value;

use zn_base::error::CoreResult;

use super::common::{
    AttachmentEntry, CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, attachment_from_raw, creator_type_for,
    get_schema, is_issn, normalize_date, parse_name, replace_hyphen_runs_with_endash, strip_doi_prefix,
    text_to_note_html, write_json_str, write_parsed_item_full_json,
};
use super::export::{
    ExportItemInput, creator_family_given, get_base_map, is_single_field_creator, parse_export_items, parse_year,
    val_to_str,
};

const CREATOR_COLUMNS: &[&str] = &[
    "Editor",
    "Series Editor",
    "Translator",
    "Contributor",
    "Attorney Agent",
    "Book Author",
    "Cast Member",
    "Commenter",
    "Composer",
    "Cosponsor",
    "Counsel",
    "Interviewer",
    "Producer",
    "Recipient",
    "Reviewed Author",
    "Scriptwriter",
    "Words By",
    "Guest",
];

pub const CSV_COLUMNS: &[&str] = &[
    "Key",
    "Item Type",
    "Publication Year",
    "Author",
    "Title",
    "Publication Title",
    "ISBN",
    "ISSN",
    "DOI",
    "Url",
    "Abstract Note",
    "Date",
    "Date Added",
    "Date Modified",
    "Access Date",
    "Pages",
    "Num Pages",
    "Issue",
    "Volume",
    "Number Of Volumes",
    "Journal Abbreviation",
    "Short Title",
    "Series",
    "Series Number",
    "Series Text",
    "Series Title",
    "Publisher",
    "Place",
    "Language",
    "Rights",
    "Type",
    "Archive",
    "Archive Location",
    "Library Catalog",
    "Call Number",
    "Extra",
    "Notes",
    "File Attachments",
    "Link Attachments",
    "Manual Tags",
    "Automatic Tags",
    // CREATOR_COLUMNS
    "Editor",
    "Series Editor",
    "Translator",
    "Contributor",
    "Attorney Agent",
    "Book Author",
    "Cast Member",
    "Commenter",
    "Composer",
    "Cosponsor",
    "Counsel",
    "Interviewer",
    "Producer",
    "Recipient",
    "Reviewed Author",
    "Scriptwriter",
    "Words By",
    "Guest",
    // LATE_FIELD_COLUMNS
    "Number",
    "Edition",
    "Running Time",
    "Scale",
    "Medium",
    "Artwork Size",
    "Filing Date",
    "Application Number",
    "Assignee",
    "Issuing Authority",
    "Country",
    "Meeting Name",
    "Conference Name",
    "Court",
    "References",
    "Reporter",
    "Legal Status",
    "Priority Numbers",
    "Programming Language",
    "Version",
    "System",
    "Code",
    "Code Number",
    "Section",
    "Session",
    "Committee",
    "History",
    "Legislative Body",
];

fn camel(col: &str) -> String {
    let mut parts = col.split(' ');
    let first = parts.next().unwrap_or("");
    let mut out = first.to_ascii_lowercase();
    for p in parts {
        out.push_str(p);
    }
    out
}

fn field_name_for_col(col: &str) -> String {
    match col {
        "ISBN" => "ISBN".to_owned(),
        "ISSN" => "ISSN".to_owned(),
        "DOI" => "DOI".to_owned(),
        "Url" => "url".to_owned(),
        _ => camel(col),
    }
}

fn esc_csv(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for ch in v.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn creators_of(creators: &[serde_json::Map<String, Value>], types: &[&str]) -> String {
    let mut parts = Vec::new();
    for c in creators {
        let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
        if types.contains(&ct) {
            if is_single_field_creator(c) {
                parts.push(c.get("name").and_then(Value::as_str).unwrap_or("").trim().to_owned());
            } else {
                parts.push(creator_family_given(c));
            }
        }
    }
    parts.join("; ")
}

/// Coarse JSON-string API for `exportCsv` in `core/src/io/csv.ts`.
pub fn export_csv(items_json: &str) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    Ok(export_csv_items(&items))
}

pub(crate) fn export_csv_items(items: &[ExportItemInput]) -> String {
    let mut rows: Vec<String> = Vec::with_capacity(items.len() + 1);
    rows.push(
        CSV_COLUMNS
            .iter()
            .map(|c| esc_csv(c))
            .collect::<Vec<_>>()
            .join(","),
    );

    for it in items {
        let d = &it.data;
        let creators: Vec<serde_json::Map<String, Value>> = d
            .get("creators")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|v| v.as_object().cloned()).collect())
            .unwrap_or_default();

        let has_author = creators
            .iter()
            .any(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"));
        let author_types: Vec<&str> = if has_author {
            vec!["author"]
        } else {
            creators
                .iter()
                .filter_map(|c| c.get("creatorType").and_then(Value::as_str))
                .filter(|ct| {
                    !matches!(
                        *ct,
                        "editor" | "seriesEditor" | "translator" | "bookAuthor" | "reviewedAuthor"
                    )
                })
                .collect()
        };

        let manual: Vec<&str> = it
            .tags
            .iter()
            .map(String::as_str)
            .filter(|t| !it.auto_tags.iter().any(|a| a == t))
            .collect();

        let mut cells: Vec<String> = Vec::with_capacity(CSV_COLUMNS.len());
        for &col in CSV_COLUMNS {
            let cell = match col {
                "Key" => val_to_str(d.get("key")),
                "Item Type" => val_to_str(d.get("itemType")),
                "Publication Year" => parse_year(d.get("date")).map(|y| y.to_string()).unwrap_or_default(),
                "Author" => creators_of(&creators, &author_types),
                "Title" => val_to_str(d.get("title")),
                "Notes" => it.notes.join("\n---\n"),
                "File Attachments" => it.files.join("; "),
                "Link Attachments" => it.links.join("; "),
                "Manual Tags" => manual.join("; "),
                "Automatic Tags" => it.auto_tags.join("; "),
                "Date Added" => val_to_str(d.get("dateAdded")),
                "Date Modified" => val_to_str(d.get("dateModified")),
                _ if CREATOR_COLUMNS.contains(&col) => {
                    let ct = camel(col);
                    creators_of(&creators, &[ct.as_str()])
                }
                _ => {
                    let field = field_name_for_col(col);
                    match d.get(&field) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => get_base_map(d, &field),
                    }
                }
            };
            cells.push(esc_csv(&cell));
        }
        rows.push(cells.join(","));
    }

    let mut out = rows.join("\r\n");
    out.push_str("\r\n");
    out
}

// ---------------------------------------------------------------------------------------------
// CSV Import
// ---------------------------------------------------------------------------------------------

fn parse_csv_rows(text: &str) -> Vec<Vec<String>> {
    let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = stripped.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    if !row.iter().all(|c| c.trim().is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !row.iter().all(|c| c.trim().is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => field.push(ch),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if !row.iter().all(|c| c.trim().is_empty()) {
            rows.push(row);
        }
    }
    rows
}

fn normalize_header(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out.trim_end().to_owned()
}

fn csv_item_type(raw: &str, schema: &HashMap<String, ItemTypeSchema>) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if schema.contains_key(t) && t != "attachment" && t != "note" && t != "annotation" {
        return Some(t.to_owned());
    }
    let norm = normalize_header(t);
    let mapped = match norm.as_str() {
        "journal article" | "journalarticle" | "article" | "electronic article" | "research article" => {
            "journalArticle"
        }
        "book" | "edited book" | "ebook" | "monograph" => "book",
        "book section" | "booksection" | "book chapter" | "chapter" => "bookSection",
        "conference paper" | "conferencepaper" | "conference proceedings" | "inproceedings" | "proceedings article" => {
            "conferencePaper"
        }
        "thesis" | "dissertation" | "phd thesis" | "masters thesis" => "thesis",
        "report" | "technical report" | "techreport" | "government document" => "report",
        "web page" | "webpage" | "website" | "online" => "webpage",
        "magazine article" | "magazinearticle" => "magazineArticle",
        "newspaper article" | "newspaperarticle" => "newspaperArticle",
        "patent" => "patent",
        "computer program" | "computerprogram" | "software" => "computerProgram",
        "manuscript" | "unpublished" | "unpublished work" => "manuscript",
        "dataset" | "data" => "dataset",
        "preprint" => "preprint",
        "blog post" | "blogpost" | "blog" => "blogPost",
        "film" | "movie" | "film or broadcast" => "film",
        "video recording" | "videorecording" | "video" => "videoRecording",
        "audio recording" | "audiorecording" | "podcast" => "audioRecording",
        "artwork" => "artwork",
        "map" => "map",
        "encyclopedia article" | "encyclopediaarticle" => "encyclopediaArticle",
        "dictionary entry" | "dictionaryentry" => "dictionaryEntry",
        "presentation" | "slides" => "presentation",
        "letter" => "letter",
        "email" => "email",
        "statute" => "statute",
        "case" => "case",
        "bill" => "bill",
        "hearing" => "hearing",
        "standard" => "standard",
        "document" | "generic" | "misc" | "other" => "document",
        _ => return None,
    };
    Some(mapped.to_owned())
}

fn split_csv_creators(raw: &str) -> Vec<&str> {
    if raw.contains(';') || raw.contains('\n') {
        raw.split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else if raw.contains(" and ") {
        raw.split(" and ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        let t = raw.trim();
        if t.is_empty() { Vec::new() } else { vec![t] }
    }
}

fn csv_creator_col_type(norm_header: &str) -> Option<&'static str> {
    match norm_header {
        "author" | "authors" | "author(s)" | "creator" | "creators" => Some("author"),
        "editor" | "editors" => Some("editor"),
        "series editor" | "series editors" => Some("seriesEditor"),
        "translator" | "translators" => Some("translator"),
        "contributor" | "contributors" => Some("contributor"),
        "book author" | "book authors" => Some("bookAuthor"),
        "attorney agent" => Some("attorneyAgent"),
        "cast member" => Some("castMember"),
        "commenter" => Some("commenter"),
        "composer" => Some("composer"),
        "cosponsor" => Some("cosponsor"),
        "counsel" => Some("counsel"),
        "interviewer" => Some("interviewer"),
        "producer" => Some("producer"),
        "recipient" => Some("recipient"),
        "reviewed author" => Some("reviewedAuthor"),
        "scriptwriter" => Some("scriptwriter"),
        "words by" => Some("wordsBy"),
        "guest" => Some("guest"),
        _ => None,
    }
}

fn csv_extra_field_for_header(norm_header: &str) -> Option<&'static str> {
    match norm_header {
        "running time" => Some("runningTime"),
        "scale" => Some("scale"),
        "medium" => Some("medium"),
        "artwork size" => Some("artworkSize"),
        "filing date" => Some("filingDate"),
        "application number" => Some("applicationNumber"),
        "assignee" => Some("assignee"),
        "issuing authority" => Some("issuingAuthority"),
        "country" => Some("country"),
        "meeting name" => Some("meetingName"),
        "conference name" => Some("conferenceName"),
        "court" => Some("court"),
        "references" => Some("references"),
        "reporter" => Some("reporter"),
        "legal status" => Some("legalStatus"),
        "priority numbers" => Some("priorityNumbers"),
        "programming language" => Some("programmingLanguage"),
        "version" => Some("version"),
        "system" => Some("system"),
        "code" => Some("code"),
        "code number" => Some("codeNumber"),
        "section" => Some("section"),
        "session" => Some("session"),
        "committee" => Some("committee"),
        "history" => Some("history"),
        "legislative body" => Some("legislativeBody"),
        "number of volumes" => Some("numberOfVolumes"),
        "series text" => Some("seriesText"),
        "rights" => Some("rights"),
        "archive" => Some("archive"),
        "archive location" => Some("archiveLocation"),
        "library catalog" => Some("libraryCatalog"),
        "call number" => Some("callNumber"),
        _ => None,
    }
}

struct CsvParsedItem {
    data: ItemFields,
    notes: Vec<String>,
    attachments: Vec<AttachmentEntry>,
    collections: Vec<Vec<String>>,
}

fn csv_row_to_item(
    headers: &[String],
    row: &[String],
    has_explicit_item_type_col: bool,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<CsvParsedItem> {
    let get = |names: &[&str]| -> &str {
        for wanted in names {
            for (i, h) in headers.iter().enumerate() {
                if h == wanted
                    && let Some(v) = row.get(i).map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    return v;
                }
            }
        }
        ""
    };

    let explicit_type = get(&["item type", "reference type", "publication type"]);
    let fallback_type = if !has_explicit_item_type_col {
        get(&["type"])
    } else {
        ""
    };
    let pub_title = get(&[
        "publication title",
        "journal",
        "journal name",
        "journal title",
        "source",
        "source title",
        "book title",
        "proceedings title",
        "container title",
    ]);
    let issn = get(&["issn"]);
    let isbn = get(&["isbn"]);

    let item_type = csv_item_type(explicit_type, schema)
        .or_else(|| csv_item_type(fallback_type, schema))
        .unwrap_or_else(|| {
            if !pub_title.is_empty() || !issn.is_empty() {
                "journalArticle".to_owned()
            } else if !isbn.is_empty() {
                "book".to_owned()
            } else {
                "document".to_owned()
            }
        });

    let mut data = ItemFields::new(&item_type);
    let mut notes: Vec<String> = Vec::new();
    let mut attachments: Vec<AttachmentEntry> = Vec::new();
    let mut seen_att: HashSet<String> = HashSet::new();
    let mut collections: Vec<Vec<String>> = Vec::new();
    let mut creators: Vec<CreatorEntry> = Vec::new();
    let mut typed_tags: Vec<(String, Option<u32>)> = Vec::new();
    let mut tag_seen: HashSet<String> = HashSet::new();
    let mut has_auto_tag = false;

    let title = get(&["title", "article title", "document title", "primary title"]);
    data.set_base(schema, "title", title, false);
    if !pub_title.is_empty() && !data.set_base(schema, "publicationTitle", pub_title, false) {
        data.set_first(schema, &["series", "seriesTitle"], pub_title);
    }
    data.set_base(
        schema,
        "journalAbbreviation",
        get(&["journal abbreviation", "journal abbr", "abbreviated journal"]),
        false,
    );
    data.set_base(schema, "shortTitle", get(&["short title"]), false);
    data.set_base(schema, "volume", get(&["volume", "vol"]), false);
    data.set_first(
        schema,
        &["issue", "number", "reportNumber", "patentNumber", "seriesNumber"],
        get(&["issue", "number", "no"]),
    );

    let pages_raw = get(&["pages", "page", "page range"]);
    let start_page = get(&["start page", "first page"]);
    let end_page = get(&["end page", "last page"]);
    let pages = if !pages_raw.is_empty() {
        replace_hyphen_runs_with_endash(pages_raw)
    } else if !start_page.is_empty() && !end_page.is_empty() {
        format!("{}\u{2013}{}", start_page, end_page)
    } else if !start_page.is_empty() {
        start_page.to_owned()
    } else {
        String::new()
    };
    if !pages.is_empty() && !data.set_base(schema, "pages", &pages, false) {
        data.set_base(schema, "numPages", &pages, false);
    }
    data.set_base(schema, "numPages", get(&["num pages", "number of pages"]), false);

    data.set_base(schema, "publisher", get(&["publisher"]), false);
    data.set_base(schema, "place", get(&["place", "location", "city"]), false);
    data.set_base(schema, "edition", get(&["edition"]), false);
    data.set_first(schema, &["seriesTitle", "series"], get(&["series title", "series"]));
    data.set_base(schema, "seriesNumber", get(&["series number"]), false);
    data.set_base(schema, "language", get(&["language"]), false);
    data.set_base(
        schema,
        "abstractNote",
        get(&["abstract note", "abstract"]),
        false,
    );
    data.set_base(schema, "url", get(&["url", "link", "web link"]), false);
    data.set_base(schema, "accessDate", &normalize_date(get(&["access date"])), false);

    if !isbn.is_empty() {
        if is_issn(isbn) && issn.is_empty() {
            data.set_base(schema, "ISSN", isbn, false);
        } else {
            data.set_base(schema, "ISBN", isbn, false);
        }
    }
    if !issn.is_empty() {
        data.set_base(schema, "ISSN", issn, false);
    }

    let doi_raw = get(&["doi"]);
    let doi = strip_doi_prefix(doi_raw);
    if !doi.is_empty() && !data.set_base(schema, "DOI", doi, false) {
        data.append_extra(&format!("DOI: {}", doi));
    }

    let pmid = get(&["pmid", "pubmed id"]);
    if !pmid.is_empty() && !data.set_base(schema, "PMID", pmid, false) {
        data.append_extra(&format!("PMID: {}", pmid));
    }
    let pmcid = get(&["pmcid"]);
    if !pmcid.is_empty() && !data.set_base(schema, "PMCID", pmcid, false) {
        data.append_extra(&format!("PMCID: {}", pmcid));
    }
    let citekey = get(&["citation key", "citekey"]);
    if !citekey.is_empty() && !data.set_base(schema, "citationKey", citekey, false) {
        data.append_extra(&format!("Citation Key: {}", citekey));
    }

    if has_explicit_item_type_col {
        let subtype = get(&["type"]);
        if !subtype.is_empty() {
            data.set_first(schema, &["type"], subtype);
        }
    }

    let raw_date = get(&["date", "publication date", "date published"]);
    let raw_year = get(&["publication year", "year"]);
    let date = if !raw_date.is_empty() {
        normalize_date(raw_date)
    } else if !raw_year.is_empty() {
        normalize_date(raw_year)
    } else {
        String::new()
    };
    if !date.is_empty() {
        data.set_base(schema, "date", &date, false);
    }

    for (i, h) in headers.iter().enumerate() {
        let Some(val) = row.get(i).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(wanted) = csv_creator_col_type(h) {
            let fb: &[&str] = if wanted == "author" { &[] } else { &["contributor"] };
            let ct = creator_type_for(schema, &item_type, wanted, fb);
            for piece in split_csv_creators(val) {
                if let Some(c) = parse_name(piece, ct) {
                    creators.push(c);
                }
            }
            continue;
        }
        if let Some(field) = csv_extra_field_for_header(h) {
            data.set_base(schema, field, val, false);
            continue;
        }
        match h.as_str() {
            "extra" => {
                for line in val.split('\n') {
                    let lt = line.trim();
                    if !lt.is_empty() {
                        data.append_extra(lt);
                    }
                }
            }
            "notes" | "note" => {
                for chunk in val.split("\n---\n") {
                    let ct = chunk.trim();
                    if !ct.is_empty() {
                        notes.push(text_to_note_html(ct));
                    }
                }
            }
            "manual tags" | "tags" | "keywords" | "author keywords" => {
                let use_comma = h != "manual tags" && !val.contains(';') && !val.contains('\n');
                let parts: Vec<&str> = if use_comma {
                    val.split(',').collect()
                } else {
                    val.split([';', '\n']).collect()
                };
                for p in parts {
                    let t = p.trim();
                    if !t.is_empty() && tag_seen.insert(t.to_owned()) {
                        typed_tags.push((t.to_owned(), None));
                    }
                }
            }
            "automatic tags" => {
                for p in val.split([';', '\n']) {
                    let t = p.trim();
                    if !t.is_empty() && tag_seen.insert(t.to_owned()) {
                        has_auto_tag = true;
                        typed_tags.push((t.to_owned(), Some(1)));
                    }
                }
            }
            "file attachments" | "attachments" | "pdf" | "file" | "files" | "link attachments" => {
                for p in val.split([';', '\n']) {
                    let loc = p.trim();
                    if !loc.is_empty()
                        && seen_att.insert(loc.to_owned())
                        && let Some(att) = attachment_from_raw(loc, None, None)
                    {
                        attachments.push(att);
                    }
                }
            }
            "collections" | "collection" | "folders" | "folder" | "groups" | "group" | "lists" => {
                let parts: Vec<&str> = if val.contains(';') || val.contains('\n') {
                    val.split([';', '\n']).collect()
                } else {
                    val.split(',').collect()
                };
                for p in parts {
                    let name = p.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let path: Vec<String> = if name.contains('/') {
                        name.split('/')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    } else if name.contains(" > ") {
                        name.split('>')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    } else {
                        vec![name.to_owned()]
                    };
                    if !path.is_empty() && !collections.contains(&path) {
                        collections.push(path);
                    }
                }
            }
            _ => {}
        }
    }

    let has_creators = !creators.is_empty();
    if has_creators {
        data.entries.push(("creators".to_owned(), FieldVal::Creators(creators)));
    }
    if !typed_tags.is_empty() {
        if has_auto_tag {
            data.entries.push(("tags".to_owned(), FieldVal::TypedTags(typed_tags)));
        } else {
            data.entries.push((
                "tags".to_owned(),
                FieldVal::Tags(typed_tags.into_iter().map(|(t, _)| t).collect()),
            ));
        }
    }

    if !data.has_nonempty_str("title") && !has_creators && date.is_empty() {
        return None;
    }
    Some(CsvParsedItem {
        data,
        notes,
        attachments,
        collections,
    })
}

/// Parse Zotero / ReadCube / EndNote / standard bibliographic CSV into the shared `zn-io` JSON envelope.
pub fn parse_csv_json(text: &str) -> String {
    let schema = get_schema();
    let rows = parse_csv_rows(text);
    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");

    if rows.len() < 2 {
        out.push_str("],\"errors\":[]}");
        return out;
    }

    let headers: Vec<String> = rows[0].iter().map(|h| normalize_header(h)).collect();
    let has_explicit_item_type_col = headers
        .iter()
        .any(|h| matches!(h.as_str(), "item type" | "reference type" | "publication type"));

    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, row) in rows[1..].iter().enumerate() {
        if let Some(item) = csv_row_to_item(&headers, row, has_explicit_item_type_col, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_full_json(
                &mut out,
                &item.data,
                &item.notes,
                &item.attachments,
                &item.collections,
            );
        } else {
            errors.push(format!("row {} has no title, author or date", i + 2));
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
mod tests {
    use super::*;

    #[test]
    fn csv_has_zotero_columns_and_rows() {
        let items = serde_json::json!([{
            "data": {
                "key": "KEY12345",
                "itemType": "journalArticle",
                "title": "Outcomes after \"liver\" transplantation",
                "creators": [
                    {"creatorType": "author", "firstName": "Jane", "lastName": "Smith"},
                    {"creatorType": "author", "firstName": "José", "lastName": "Müller-García"}
                ],
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "volume": "383",
                "issue": "9",
                "pages": "100\u{2013}110",
                "date": "2023-11-02",
                "DOI": "10.1016/s0140-6736(23)00001-1",
                "url": "https://example.org/a",
                "abstractNote": "We studied 100% of patients.",
                "ISSN": "0140-6736",
                "language": "en"
            },
            "tags": ["liver", "transplant"],
            "autoTags": ["liver"],
            "notes": ["Hello note"]
        }]);
        let csv = export_csv(&items.to_string()).unwrap();
        let mut lines = csv.trim_end_matches("\r\n").split("\r\n");
        let head = lines.next().unwrap();
        let row = lines.next().unwrap();
        assert!(head.starts_with(
            "\"Key\",\"Item Type\",\"Publication Year\",\"Author\",\"Title\",\"Publication Title\",\"ISBN\",\"ISSN\",\"DOI\",\"Url\",\"Abstract Note\",\"Date\""
        ));
        assert!(row.contains("\"journalArticle\",\"2023\",\"Smith, Jane; Müller-García, José\""));
        assert!(row.contains("\"Outcomes after \"\"liver\"\" transplantation\""));
        assert!(row.contains("\"100\u{2013}110\""));
        assert!(row.contains("\"Hello note\""));
        assert!(row.contains("\"transplant\",\"liver\""));
    }

    #[test]
    fn csv_base_field_resolution_for_book_section() {
        let items = serde_json::json!([{
            "data": {
                "key": "BS1",
                "itemType": "bookSection",
                "title": "The spleen",
                "bookTitle": "Textbook of Surgery",
                "creators": [
                    {"creatorType": "author", "firstName": "Ann", "lastName": "Lee"},
                    {"creatorType": "editor", "firstName": "Bo", "lastName": "Kim"}
                ]
            },
            "tags": [],
            "notes": []
        }]);
        let csv = export_csv(&items.to_string()).unwrap();
        let row = csv.trim_end_matches("\r\n").split("\r\n").nth(1).unwrap();
        assert!(row.contains("\"Textbook of Surgery\""));
        assert!(row.contains("\"Kim, Bo\""));
    }
}
