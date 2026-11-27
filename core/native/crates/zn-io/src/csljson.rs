use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use zn_base::schema::{get_schema as get_api_schema, item_type_schemas};

use super::common::{
    CreatorEntry, FieldVal, ItemFields, ItemTypeSchema, creator_type_for, get_schema, iso_date, month_num,
    normalize_date, strip_doi_prefix, text_to_note_html, write_json_str, write_parsed_item_json,
};
use super::export::{citation_keys, parse_export_items};

// ================================================================ CSL-JSON import

fn csl_to_zotero_type(csl_type: &str) -> &'static str {
    match csl_type {
        "article-journal" => "journalArticle",
        "article-magazine" => "magazineArticle",
        "article-newspaper" => "newspaperArticle",
        "article" => "preprint",
        "book" => "book",
        "chapter" => "bookSection",
        "paper-conference" => "conferencePaper",
        "thesis" => "thesis",
        "report" => "report",
        "webpage" => "webpage",
        "post-weblog" => "blogPost",
        "post" => "forumPost",
        "patent" => "patent",
        "software" => "computerProgram",
        "dataset" => "dataset",
        "manuscript" => "manuscript",
        "map" => "map",
        "graphic" => "artwork",
        "legal_case" => "case",
        "legislation" => "statute",
        "bill" => "bill",
        "hearing" => "hearing",
        "interview" => "interview",
        "personal_communication" => "letter",
        "song" => "audioRecording",
        "broadcast" => "tvBroadcast",
        "motion_picture" => "film",
        "speech" => "presentation",
        "standard" => "standard",
        "entry-encyclopedia" => "encyclopediaArticle",
        "entry-dictionary" => "dictionaryEntry",
        "entry" => "encyclopediaArticle",
        "pamphlet" => "document",
        "review" => "journalArticle",
        "review-book" => "journalArticle",
        "figure" => "artwork",
        "treaty" => "document",
        "musical_score" => "document",
        "document" => "document",
        _ => "document",
    }
}

fn is_js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        _ => true,
    }
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_to_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn nullish_or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(Value::Null) | None => b,
        some => some,
    }
}

fn replace_hyphen_runs(s: &str) -> String {
    if !s.contains('-') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut in_dash = false;
    for ch in s.chars() {
        if ch == '-' {
            if !in_dash {
                out.push('\u{2013}');
                in_dash = true;
            }
        } else {
            in_dash = false;
            out.push(ch);
        }
    }
    out
}

fn split_keywords_csl(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in s.split([';', ',', '\n']) {
        let t = part.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
        }
    }
    out
}

fn csl_names(
    schema: &HashMap<String, ItemTypeSchema>,
    v: Option<&Value>,
    ct: &str,
    item_type: &str,
    fb: &[&str],
) -> Vec<CreatorEntry> {
    let Some(Value::Array(arr)) = v else {
        return Vec::new();
    };
    let ctype = creator_type_for(schema, item_type, ct, fb);
    let mut out = Vec::new();
    for item in arr {
        let Some(n) = item.as_object() else {
            continue;
        };
        if is_js_truthy(n.get("literal")) {
            let lit = n.get("literal").map(js_to_string).unwrap_or_default();
            if !lit.is_empty() {
                out.push(CreatorEntry::Single {
                    creator_type: ctype.to_owned(),
                    name: lit,
                });
            }
        } else {
            let mut fam_parts = Vec::new();
            if is_js_truthy(n.get("non-dropping-particle")) {
                if let Some(v) = n.get("non-dropping-particle") {
                    fam_parts.push(js_to_string(v));
                }
            }
            if is_js_truthy(n.get("family")) {
                if let Some(v) = n.get("family") {
                    fam_parts.push(js_to_string(v));
                }
            }
            let family = fam_parts.join(" ").trim().to_owned();

            let mut giv_parts = Vec::new();
            if is_js_truthy(n.get("given")) {
                if let Some(v) = n.get("given") {
                    giv_parts.push(js_to_string(v));
                }
            }
            if is_js_truthy(n.get("dropping-particle")) {
                if let Some(v) = n.get("dropping-particle") {
                    giv_parts.push(js_to_string(v));
                }
            }
            let given = giv_parts.join(" ").trim().to_owned();

            if !family.is_empty() || !given.is_empty() {
                out.push(CreatorEntry::Split {
                    creator_type: ctype.to_owned(),
                    last_name: family,
                    first_name: Some(given),
                });
            }
        }
    }
    out
}

fn js_number(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Some(0)
            } else {
                t.parse::<i64>().ok().or_else(|| {
                    t.parse::<f64>()
                        .ok()
                        .filter(|f| f.is_finite())
                        .map(|f| f as i64)
                })
            }
        }
        Value::Null => Some(0),
        Value::Bool(true) => Some(1),
        Value::Bool(false) => Some(0),
        _ => None,
    }
}

fn csl_date(v: Option<&Value>) -> String {
    let Some(val) = v else {
        return String::new();
    };
    if !is_js_truthy(Some(val)) {
        return String::new();
    }
    if let Some(s) = val.as_str() {
        return normalize_date(s);
    }
    let Some(obj) = val.as_object() else {
        return String::new();
    };
    if let Some(Value::Array(dp)) = obj.get("date-parts") {
        if let Some(Value::Array(p)) = dp.first() {
            if !p.is_empty() {
                if let Some(y) = p.first().and_then(js_number) {
                    let m = p.get(1).and_then(js_number).and_then(|n| u32::try_from(n).ok());
                    let d = p.get(2).and_then(js_number).and_then(|n| u32::try_from(n).ok());
                    if let Ok(yu) = u32::try_from(y) {
                        return iso_date(yu, m, d);
                    } else {
                        // negative year fallback matching String(y).padStart(4, "0")
                        let ys = format!("{y:04}");
                        return match (m, d) {
                            (Some(mo), Some(day)) if mo > 0 && day > 0 => format!("{ys}-{mo:02}-{day:02}"),
                            (Some(mo), _) if mo > 0 => format!("{ys}-{mo:02}"),
                            _ => ys,
                        };
                    }
                }
            }
        }
    }
    let fallback = nullish_or(obj.get("raw"), obj.get("literal"))
        .map(js_to_string)
        .unwrap_or_default();
    normalize_date(&fallback)
}

pub(crate) fn csl_to_item(
    c: &Map<String, Value>,
    schema: &HashMap<String, ItemTypeSchema>,
) -> Option<(ItemFields, Vec<String>)> {
    let csl_type = c
        .get("type")
        .map(js_to_string)
        .unwrap_or_else(|| "undefined".to_owned());
    let mut item_type = csl_to_zotero_type(&csl_type);
    if item_type == "preprint" {
        let has_id = is_js_truthy(c.get("DOI")) || is_js_truthy(c.get("URL")) || is_js_truthy(c.get("number"));
        let combined = format!(
            "{} {} {}",
            c.get("publisher").filter(|v| !v.is_null()).map(js_to_string).unwrap_or_default(),
            c.get("source").filter(|v| !v.is_null()).map(js_to_string).unwrap_or_default(),
            c.get("genre").filter(|v| !v.is_null()).map(js_to_string).unwrap_or_default()
        )
        .to_ascii_lowercase();
        if !has_id && !combined.contains("arxiv") && !combined.contains("preprint") {
            item_type = "document";
        }
    }

    let mut data = ItemFields::new(item_type);
    let mut notes: Vec<String> = Vec::new();

    data.set_base(schema, "title", &val_str(c.get("title")), false);
    data.set_base(schema, "publicationTitle", &val_str(c.get("container-title")), false);
    data.set_base(schema, "journalAbbreviation", &val_str(c.get("container-title-short")), false);
    data.set_base(
        schema,
        "shortTitle",
        &val_str(nullish_or(c.get("title-short"), c.get("shortTitle"))),
        false,
    );
    data.set_first(schema, &["seriesTitle", "series"], &val_str(c.get("collection-title")));
    data.set_base(schema, "seriesNumber", &val_str(c.get("collection-number")), false);
    data.set_base(schema, "volume", &val_str(c.get("volume")), false);
    data.set_first(
        schema,
        &["issue", "reportNumber", "patentNumber", "number"],
        &val_str(nullish_or(c.get("issue"), c.get("number"))),
    );
    if c.contains_key("issue") && c.contains_key("number") {
        data.set_first(schema, &["number", "reportNumber", "patentNumber"], &val_str(c.get("number")));
    }
    data.set_base(schema, "pages", &replace_hyphen_runs(&val_str(c.get("page"))), false);
    data.set_base(schema, "numPages", &val_str(c.get("number-of-pages")), false);
    data.set_base(schema, "numberOfVolumes", &val_str(c.get("number-of-volumes")), false);
    data.set_base(schema, "edition", &val_str(c.get("edition")), false);
    data.set_base(schema, "publisher", &val_str(c.get("publisher")), false);
    data.set_base(
        schema,
        "place",
        &val_str(nullish_or(c.get("publisher-place"), c.get("event-place"))),
        false,
    );
    data.set_base(schema, "abstractNote", &val_str(c.get("abstract")), false);
    let doi_raw = val_str(c.get("DOI"));
    data.set_base(schema, "DOI", strip_doi_prefix(&doi_raw), false);
    data.set_base(schema, "url", &val_str(c.get("URL")), false);
    data.set_base(schema, "ISBN", &val_str(c.get("ISBN")), false);
    data.set_base(schema, "ISSN", &val_str(c.get("ISSN")), false);
    data.set_base(schema, "language", &val_str(c.get("language")), false);
    data.set_base(schema, "archive", &val_str(c.get("archive")), false);
    data.set_base(schema, "archiveLocation", &val_str(c.get("archive_location")), false);
    data.set_base(schema, "callNumber", &val_str(c.get("call-number")), false);
    data.set_base(schema, "libraryCatalog", &val_str(c.get("source")), false);
    data.set_base(
        schema,
        "conferenceName",
        &val_str(nullish_or(c.get("event"), c.get("event-title"))),
        false,
    );
    data.set_base(schema, "type", &val_str(c.get("genre")), false);
    data.set_base(schema, "medium", &val_str(c.get("medium")), false);

    let issued = csl_date(c.get("issued"));
    if !issued.is_empty() {
        data.set_base(schema, "date", &issued, false);
    }
    let accessed = csl_date(c.get("accessed"));
    if !accessed.is_empty() {
        data.set_base(schema, "accessDate", &accessed, false);
    }
    if is_js_truthy(c.get("PMID")) {
        let pmid = val_str(c.get("PMID"));
        if !data.set_base(schema, "PMID", &pmid, false) {
            data.append_extra(&format!("PMID: {pmid}"));
        }
    }
    if is_js_truthy(c.get("PMCID")) {
        let pmcid = val_str(c.get("PMCID"));
        if !data.set_base(schema, "PMCID", &pmcid, false) {
            data.append_extra(&format!("PMCID: {pmcid}"));
        }
    }
    let ck = val_str(c.get("citation-key"));
    if !ck.is_empty() && !data.set_base(schema, "citationKey", &ck, false) {
        data.append_extra(&format!("Citation Key: {ck}"));
    }
    if is_js_truthy(c.get("note")) {
        let note = val_str(c.get("note"));
        if !note.is_empty() {
            data.append_extra(&note);
        }
    }
    if item_type == "thesis" && !data.has_nonempty_str("thesisType") {
        data.set_base(schema, "type", "Thesis", false);
    }

    let mut creators = Vec::new();
    creators.extend(csl_names(schema, c.get("author"), "author", item_type, &[]));
    creators.extend(csl_names(schema, c.get("editor"), "editor", item_type, &["contributor"]));
    creators.extend(csl_names(
        schema,
        c.get("translator"),
        "translator",
        item_type,
        &["contributor"],
    ));
    creators.extend(csl_names(
        schema,
        c.get("container-author"),
        "bookAuthor",
        item_type,
        &["contributor"],
    ));
    creators.extend(csl_names(
        schema,
        c.get("collection-editor"),
        "seriesEditor",
        item_type,
        &["editor", "contributor"],
    ));
    creators.extend(csl_names(
        schema,
        c.get("director"),
        "director",
        item_type,
        &["contributor"],
    ));
    creators.extend(csl_names(
        schema,
        c.get("interviewer"),
        "interviewer",
        item_type,
        &["contributor"],
    ));
    creators.extend(csl_names(
        schema,
        c.get("reviewed-author"),
        "reviewedAuthor",
        item_type,
        &["contributor"],
    ));
    let has_creators = !creators.is_empty();
    data.push_creators(creators);

    let kw = nullish_or(c.get("keyword"), c.get("keywords"));
    if is_js_truthy(kw) {
        let tags: Vec<String> = match kw {
            Some(Value::Array(arr)) => arr.iter().map(js_to_string).filter(|s| !s.is_empty()).collect(),
            Some(other) => split_keywords_csl(&js_to_string(other)),
            None => Vec::new(),
        };
        data.entries.push(("tags".to_owned(), FieldVal::Tags(tags)));
    }

    if is_js_truthy(c.get("annote")) {
        notes.push(text_to_note_html(&val_str(c.get("annote"))));
    }

    if !data.has_nonempty_str("title") && !has_creators && issued.is_empty() {
        return None;
    }
    Some((data, notes))
}

/// Coarse JSON-string API for `parseCslJson` in `core/src/io/csljson.ts`.
pub fn parse_csl_json(text: &str) -> String {
    let stripped = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let parsed: Value = match serde_json::from_str(stripped) {
        Ok(v) => v,
        Err(e) => {
            let mut out = String::from("{\"items\":[],\"errors\":[");
            write_json_str(&mut out, &format!("invalid JSON: {e}"));
            out.push_str("]}");
            return out;
        }
    };

    let list: Vec<Value> = match parsed {
        Value::Array(arr) => arr,
        Value::Object(mut obj) => match obj.shift_remove("items") {
            Some(Value::Array(arr)) => arr,
            Some(v) => {
                obj.insert("items".to_owned(), v);
                vec![Value::Object(obj)]
            }
            None => vec![Value::Object(obj)],
        },
        _ => {
            return "{\"items\":[],\"errors\":[\"CSL-JSON must be an array of items\"]}".to_owned();
        }
    };

    let schema = get_schema();
    let mut out = String::with_capacity(text.len() / 2 + 128);
    out.push_str("{\"items\":[");
    let mut first_item = true;
    let mut errors: Vec<String> = Vec::new();

    for (i, entry) in list.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            errors.push(format!("entry {} is not an object", i + 1));
            continue;
        };
        if let Some((data, notes)) = csl_to_item(obj, schema) {
            if !first_item {
                out.push(',');
            }
            first_item = false;
            write_parsed_item_json(&mut out, &data, &notes);
        } else {
            errors.push(format!("entry {} has no title, author or date", i + 1));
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

// ================================================================ Zotero -> CSL (cite/csl.ts)

fn zotero_to_csl_type(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "graphic",
        "attachment" => "document",
        "audioRecording" => "song",
        "bill" => "bill",
        "blogPost" => "post-weblog",
        "book" => "book",
        "bookSection" => "chapter",
        "case" => "legal_case",
        "computerProgram" => "software",
        "conferencePaper" => "paper-conference",
        "dataset" => "dataset",
        "dictionaryEntry" => "entry-dictionary",
        "document" => "document",
        "email" => "personal_communication",
        "encyclopediaArticle" => "entry-encyclopedia",
        "film" => "motion_picture",
        "forumPost" => "post",
        "hearing" => "hearing",
        "instantMessage" => "personal_communication",
        "interview" => "interview",
        "journalArticle" => "article-journal",
        "letter" => "personal_communication",
        "magazineArticle" => "article-magazine",
        "manuscript" => "manuscript",
        "map" => "map",
        "newspaperArticle" => "article-newspaper",
        "note" => "document",
        "patent" => "patent",
        "podcast" => "broadcast",
        "preprint" => "article",
        "presentation" => "speech",
        "radioBroadcast" => "broadcast",
        "report" => "report",
        "standard" => "standard",
        "statute" => "legislation",
        "thesis" => "thesis",
        "tvBroadcast" => "broadcast",
        "videoRecording" => "motion_picture",
        "webpage" => "webpage",
        _ => "document",
    }
}

fn csl_name_var_from_schema(creator_type: &str) -> Option<&'static str> {
    match creator_type {
        "author" => Some("author"),
        "bookAuthor" => Some("container-author"),
        "chair" => Some("chair"),
        "castMember" => Some("performer"),
        "composer" => Some("composer"),
        "contributor" => Some("contributor"),
        "creator" => Some("author"),
        "director" => Some("director"),
        "editor" => Some("editor"),
        "executiveProducer" => Some("executive-producer"),
        "guest" => Some("guest"),
        "host" => Some("host"),
        "interviewer" => Some("interviewer"),
        "narrator" => Some("narrator"),
        "originalCreator" => Some("original-author"),
        "organizer" => Some("organizer"),
        "podcaster" => Some("host"),
        "producer" => Some("producer"),
        "recipient" => Some("recipient"),
        "reviewedAuthor" => Some("reviewed-author"),
        "seriesCreator" => Some("series-creator"),
        "seriesEditor" => Some("collection-editor"),
        "scriptwriter" => Some("script-writer"),
        "translator" => Some("translator"),
        _ => None,
    }
}

fn csl_name_variable(item_type: &str, creator_type: &str) -> Option<&'static str> {
    if let Some(v) = csl_name_var_from_schema(creator_type) {
        return Some(v);
    }
    let primary = item_type_schemas()
        .get(item_type)
        .and_then(|t| t.creator_types.iter().find(|(_, p)| *p).map(|(c, _)| c.as_str()));
    if primary == Some(creator_type) {
        Some("author")
    } else {
        None
    }
}

const TEXT_MAP: &[(&str, &[&str])] = &[
    ("title", &["title"]),
    (
        "container-title",
        &[
            "publicationTitle",
            "reporter",
            "code",
            "bookTitle",
            "proceedingsTitle",
            "encyclopediaTitle",
            "dictionaryTitle",
            "websiteTitle",
            "blogTitle",
            "forumTitle",
            "programTitle",
        ],
    ),
    ("collection-title", &["seriesTitle", "series"]),
    ("collection-number", &["seriesNumber"]),
    (
        "publisher",
        &[
            "publisher",
            "distributor",
            "institution",
            "university",
            "studio",
            "label",
            "company",
            "repository",
        ],
    ),
    ("publisher-place", &["place"]),
    ("authority", &["authority", "court", "legislativeBody", "issuingAuthority"]),
    ("page", &["pages"]),
    ("volume", &["volume", "codeNumber", "codeVolume", "reporterVolume"]),
    ("issue", &["issue", "priorityNumbers"]),
    ("number-of-volumes", &["numberOfVolumes"]),
    ("number-of-pages", &["numPages"]),
    ("edition", &["edition"]),
    ("version", &["versionNumber"]),
    ("section", &["section", "committee"]),
    (
        "genre",
        &[
            "type",
            "programmingLanguage",
            "reportType",
            "thesisType",
            "letterType",
            "manuscriptType",
            "mapType",
            "presentationType",
            "websiteType",
            "postType",
            "genre",
        ],
    ),
    ("medium", &["medium", "system", "interviewMedium", "artworkMedium", "audioFileType"]),
    ("archive", &["archive"]),
    ("archive_location", &["archiveLocation"]),
    ("event", &["meetingName", "conferenceName"]),
    ("event-title", &["conferenceName", "meetingName"]),
    ("original-publisher", &["originalPublisher"]),
    ("original-publisher-place", &["originalPlace"]),
    ("part-number", &["partNumber"]),
    ("part-title", &["partTitle"]),
    ("source", &["libraryCatalog"]),
    ("license", &["rights"]),
    ("citation-key", &["citationKey"]),
    ("PMID", &["PMID"]),
    ("PMCID", &["PMCID"]),
    ("abstract", &["abstractNote"]),
    ("URL", &["url"]),
    ("DOI", &["DOI"]),
    ("ISBN", &["ISBN"]),
    ("ISSN", &["ISSN"]),
    ("call-number", &["callNumber", "applicationNumber"]),
    ("note", &["extra"]),
    (
        "number",
        &[
            "number",
            "patentNumber",
            "reportNumber",
            "billNumber",
            "docketNumber",
            "documentNumber",
            "publicLawNumber",
            "episodeNumber",
            "archiveID",
            "identifier",
            "issueNumber",
        ],
    ),
    ("chapter-number", &["session"]),
    ("references", &["history", "references"]),
    ("title-short", &["shortTitle"]),
    ("container-title-short", &["journalAbbreviation"]),
    ("status", &["status", "legalStatus"]),
    ("language", &["language"]),
    ("dimensions", &["artworkSize", "runningTime"]),
    ("scale", &["scale"]),
    ("jurisdiction", &["jurisdiction"]),
];

const DATE_MAP: &[(&str, &str)] = &[
    ("date", "issued"),
    ("dateDecided", "issued"),
    ("dateEnacted", "issued"),
    ("issueDate", "issued"),
    ("accessDate", "accessed"),
    ("filingDate", "submitted"),
    ("originalDate", "original-date"),
];

const EXTRA_TEXT_VARS: &[&str] = &[
    "abstract",
    "annote",
    "archive",
    "archive_location",
    "archive-place",
    "authority",
    "call-number",
    "chapter-number",
    "citation-key",
    "citation-label",
    "collection-number",
    "collection-title",
    "container-title",
    "container-title-short",
    "dimensions",
    "division",
    "DOI",
    "event",
    "event-title",
    "event-place",
    "genre",
    "ISBN",
    "ISSN",
    "issue",
    "jurisdiction",
    "keyword",
    "language",
    "license",
    "locator",
    "medium",
    "names",
    "number",
    "number-of-pages",
    "number-of-volumes",
    "original-publisher",
    "original-publisher-place",
    "original-title",
    "page",
    "page-first",
    "PMCID",
    "PMID",
    "publisher",
    "publisher-place",
    "references",
    "reviewed-genre",
    "reviewed-title",
    "scale",
    "section",
    "source",
    "status",
    "title",
    "title-short",
    "URL",
    "version",
    "volume",
    "volume-title",
    "year-suffix",
];

const EXTRA_DATE_VARS: &[&str] = &[
    "accessed",
    "available-date",
    "event-date",
    "issued",
    "original-date",
    "submitted",
];

const EXTRA_NAME_VARS: &[&str] = &[
    "author",
    "chair",
    "collection-editor",
    "compiler",
    "composer",
    "container-author",
    "contributor",
    "curator",
    "director",
    "editor",
    "editorial-director",
    "executive-producer",
    "guest",
    "host",
    "illustrator",
    "interviewer",
    "narrator",
    "organizer",
    "original-author",
    "performer",
    "producer",
    "recipient",
    "reviewed-author",
    "script-writer",
    "series-creator",
    "translator",
];

fn is_csl_type(v: &str) -> bool {
    matches!(
        v,
        "article"
            | "article-journal"
            | "article-magazine"
            | "article-newspaper"
            | "bill"
            | "book"
            | "broadcast"
            | "chapter"
            | "dataset"
            | "document"
            | "entry"
            | "entry-dictionary"
            | "entry-encyclopedia"
            | "figure"
            | "graphic"
            | "hearing"
            | "interview"
            | "legal_case"
            | "legislation"
            | "manuscript"
            | "map"
            | "motion_picture"
            | "musical_score"
            | "pamphlet"
            | "paper-conference"
            | "patent"
            | "personal_communication"
            | "post"
            | "post-weblog"
            | "report"
            | "review"
            | "review-book"
            | "software"
            | "song"
            | "speech"
            | "standard"
            | "thesis"
            | "treaty"
            | "webpage"
    )
}

#[derive(Clone, Copy)]
enum ExtraVarKind {
    Text,
    Date,
    Name,
    Type,
}

fn canon_var(k: &str) -> String {
    let trimmed = k.trim().to_ascii_lowercase();
    let mut out = String::with_capacity(trimmed.len());
    let mut in_sep = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() || ch == '_' || ch == '\u{FEFF}' {
            if !in_sep {
                out.push('-');
                in_sep = true;
            }
        } else {
            in_sep = false;
            out.push(ch);
        }
    }
    out
}

fn lookup_extra_var(key: &str) -> Option<(&'static str, ExtraVarKind)> {
    let aliased = match key {
        "original-container-title" => "original-title",
        "pmid" => "pmid",
        "pmcid" => "pmcid",
        "doi" => "doi",
        "isbn" => "isbn",
        "issn" => "issn",
        "url" => "url",
        _ => key,
    };
    if aliased == "type" {
        return Some(("type", ExtraVarKind::Type));
    }
    if aliased == "archive-location" {
        return Some(("archive_location", ExtraVarKind::Text));
    }
    for &v in EXTRA_TEXT_VARS {
        if canon_var(v) == aliased {
            return Some((v, ExtraVarKind::Text));
        }
    }
    for &v in EXTRA_DATE_VARS {
        if v == aliased {
            return Some((v, ExtraVarKind::Date));
        }
    }
    for &v in EXTRA_NAME_VARS {
        if v == aliased {
            return Some((v, ExtraVarKind::Name));
        }
    }
    None
}

fn parse_signed_digits(s: &str) -> Option<i32> {
    if s.is_empty() {
        return None;
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_1_2_digits(s: &str) -> Option<i32> {
    if (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn parse_single_date(s: &str) -> Option<Vec<i32>> {
    // s.trim().replace(/,/g, " ").replace(/\s+/g, " ")
    let mut t = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.trim().chars() {
        if ch == ',' || ch.is_whitespace() || ch == '\u{FEFF}' {
            if !t.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                t.push(' ');
                in_ws = false;
            }
            t.push(ch);
        }
    }
    if t.is_empty() {
        return None;
    }

    // 1. ^(-?\d{1,4})(?:[-/.](\d{1,2})(?:[-/.](\d{1,2}))?)?$
    {
        let parts: Vec<&str> = if let Some(rest) = t.strip_prefix('-') {
            let mut v: Vec<&str> = rest.split(['-', '/', '.']).collect();
            if !v.is_empty() {
                // Handle negative year separately
                let y_len = v[0].len() + 1;
                v[0] = &t[..y_len];
            }
            v
        } else {
            t.split(['-', '/', '.']).collect()
        };
        if (1..=3).contains(&parts.len()) {
            if let Some(y) = parse_signed_digits(parts[0]) {
                let mut out = vec![y];
                let mut ok = true;
                if let Some(m_s) = parts.get(1) {
                    if let Some(m) = parse_1_2_digits(m_s).filter(|&m| (1..=12).contains(&m)) {
                        out.push(m);
                    } else {
                        ok = false;
                    }
                }
                if ok {
                    if let Some(d_s) = parts.get(2) {
                        if let Some(d) = parse_1_2_digits(d_s).filter(|&d| (1..=31).contains(&d)) {
                            out.push(d);
                        } else {
                            ok = false;
                        }
                    }
                }
                if ok {
                    return Some(out);
                }
            }
        }
    }

    // 2. ^(\d{4})-(\d{2})-(\d{2}) <space>
    {
        let b = t.as_bytes();
        if b.len() >= 11
            && b[0..4].iter().all(|c| c.is_ascii_digit())
            && b[4] == b'-'
            && b[5..7].iter().all(|c| c.is_ascii_digit())
            && b[7] == b'-'
            && b[8..10].iter().all(|c| c.is_ascii_digit())
            && b[10] == b' '
        {
            let y: i32 = t[0..4].parse().unwrap();
            let mo: i32 = t[5..7].parse().unwrap();
            let d: i32 = t[8..10].parse().unwrap();
            let mut out = vec![y];
            if mo != 0 {
                out.push(mo);
                if d != 0 {
                    out.push(d);
                }
            }
            return Some(out);
        }
    }

    let tokens: Vec<&str> = t.split(' ').collect();
    // 3. ^([A-Za-z]{3,9})\.? (\d{1,2})(?:st|nd|rd|th)? (-?\d{1,4})$
    if tokens.len() == 3 {
        let m_tok = tokens[0].strip_suffix('.').unwrap_or(tokens[0]);
        if (3..=9).contains(&m_tok.len()) && m_tok.bytes().all(|b| b.is_ascii_alphabetic()) {
            if let Some(mo) = month_num(m_tok) {
                let d_tok = strip_ordinal_suffix(tokens[1]);
                if let (Some(day), Some(y)) = (parse_1_2_digits(d_tok), parse_signed_digits(tokens[2])) {
                    return Some(vec![y, mo as i32, day]);
                }
            }
        }
        // 4. ^(\d{1,2})(?:st|nd|rd|th)? ([A-Za-z]{3,9})\.? (-?\d{1,4})$
        let d_tok = strip_ordinal_suffix(tokens[0]);
        let m_tok2 = tokens[1].strip_suffix('.').unwrap_or(tokens[1]);
        if (3..=9).contains(&m_tok2.len()) && m_tok2.bytes().all(|b| b.is_ascii_alphabetic()) {
            if let Some(mo) = month_num(m_tok2) {
                if let (Some(day), Some(y)) = (parse_1_2_digits(d_tok), parse_signed_digits(tokens[2])) {
                    return Some(vec![y, mo as i32, day]);
                }
            }
        }
    }

    // 5. ^([A-Za-z]{3,9})\.? (-?\d{1,4})$
    if tokens.len() == 2 {
        let m_tok = tokens[0].strip_suffix('.').unwrap_or(tokens[0]);
        if (3..=9).contains(&m_tok.len()) && m_tok.bytes().all(|b| b.is_ascii_alphabetic()) {
            if let Some(mo) = month_num(m_tok) {
                if let Some(y) = parse_signed_digits(tokens[1]) {
                    return Some(vec![y, mo as i32]);
                }
            }
        }
    }

    // 6. ^(\d{1,2})[/.-](\d{1,2})[/.-](\d{4})$
    {
        let parts: Vec<&str> = t.split(['/', '.', '-']).collect();
        if parts.len() == 3
            && parts[2].len() == 4
            && parts[2].bytes().all(|b| b.is_ascii_digit())
        {
            if let (Some(a), Some(b), Ok(y)) = (
                parse_1_2_digits(parts[0]),
                parse_1_2_digits(parts[1]),
                parts[2].parse::<i32>(),
            ) {
                if a > 12 && b <= 12 {
                    return Some(vec![y, b, a]);
                }
                if a <= 12 && b <= 31 {
                    return Some(vec![y, a, b]);
                }
            }
        }
    }

    None
}

fn strip_ordinal_suffix(s: &str) -> &str {
    for sfx in ["st", "nd", "rd", "th"] {
        if let Some(prefix) = s.strip_suffix(sfx) {
            return prefix;
        }
    }
    s
}

fn split_range_once(s: &str) -> Option<(&str, &str)> {
    // Matches `/\s+[-–—]\s+|(?<=\d)[–—](?=\d)/`
    let mut parts = Vec::new();
    let mut last = 0;
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        // Check `(?<=\d)[–—](?=\d)`
        if (ch == '\u{2013}' || ch == '\u{2014}')
            && i > 0
            && chars[i - 1].1.is_ascii_digit()
            && i + 1 < chars.len()
            && chars[i + 1].1.is_ascii_digit()
        {
            parts.push(&s[last..byte_idx]);
            last = byte_idx + ch.len_utf8();
            i += 1;
            continue;
        }
        // Check `\s+[-–—]\s+`
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            let ws1_start = byte_idx;
            let mut j = i + 1;
            while j < chars.len() && (chars[j].1.is_whitespace() || chars[j].1 == '\u{FEFF}') {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j].1, '-' | '\u{2013}' | '\u{2014}') {
                let mut k = j + 1;
                let ws2_start = k;
                while k < chars.len() && (chars[k].1.is_whitespace() || chars[k].1 == '\u{FEFF}') {
                    k += 1;
                }
                if k > ws2_start {
                    parts.push(&s[last..ws1_start]);
                    last = if k < chars.len() { chars[k].0 } else { s.len() };
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    parts.push(&s[last..]);
    if parts.len() == 2 {
        Some((parts[0], parts[1]))
    } else {
        None
    }
}

fn has_four_digits(s: &str) -> bool {
    let mut run = 0usize;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            run += 1;
            if run >= 4 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Exact port of `toCslDate` in `core/src/cite/csl.ts`.
pub(crate) fn to_csl_date(raw: &str) -> Option<Value> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(single) = parse_single_date(s) {
        let mut obj = Map::new();
        obj.insert(
            "date-parts".to_owned(),
            Value::Array(vec![Value::Array(single.into_iter().map(Value::from).collect())]),
        );
        return Some(Value::Object(obj));
    }
    if let Some((left, right)) = split_range_once(s) {
        if let (Some(a), Some(b)) = (parse_single_date(left), parse_single_date(right)) {
            let mut obj = Map::new();
            obj.insert(
                "date-parts".to_owned(),
                Value::Array(vec![
                    Value::Array(a.into_iter().map(Value::from).collect()),
                    Value::Array(b.into_iter().map(Value::from).collect()),
                ]),
            );
            return Some(Value::Object(obj));
        }
    }
    // Year range: /^(\d{4})\s*[-/–—]\s*(\d{4})$/
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 9
        && chars[0..4].iter().all(|c| c.is_ascii_digit())
        && chars[chars.len() - 4..].iter().all(|c| c.is_ascii_digit())
    {
        let mid = &chars[4..chars.len() - 4];
        let trimmed_mid: Vec<char> = mid
            .iter()
            .copied()
            .filter(|c| !c.is_whitespace() && *c != '\u{FEFF}')
            .collect();
        if trimmed_mid.len() == 1 && matches!(trimmed_mid[0], '-' | '/' | '\u{2013}' | '\u{2014}') {
            let y1: i32 = chars[0..4].iter().collect::<String>().parse().unwrap();
            let y2: i32 = chars[chars.len() - 4..].iter().collect::<String>().parse().unwrap();
            let mut obj = Map::new();
            obj.insert(
                "date-parts".to_owned(),
                Value::Array(vec![
                    Value::Array(vec![Value::from(y1)]),
                    Value::Array(vec![Value::from(y2)]),
                ]),
            );
            return Some(Value::Object(obj));
        }
    }

    let mut obj = Map::new();
    if has_four_digits(s) {
        obj.insert("raw".to_owned(), Value::String(s.to_owned()));
    } else {
        obj.insert("literal".to_owned(), Value::String(s.to_owned()));
    }
    Some(Value::Object(obj))
}

pub(crate) fn to_csl_date_parts(raw: &str) -> Option<Vec<i32>> {
    let val = to_csl_date(raw)?;
    let arr = val.get("date-parts")?.as_array()?.first()?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for n in arr {
        out.push(n.as_i64()? as i32);
    }
    Some(out)
}

fn to_csl_access_date(v: &str) -> Option<Value> {
    // /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(Z)?$/
    let b = v.as_bytes();
    if b.len() >= 16
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit())
        && (b[10] == b'T' || b[10] == b' ')
        && b[11..13].iter().all(|c| c.is_ascii_digit())
        && b[13] == b':'
        && b[14..16].iter().all(|c| c.is_ascii_digit())
    {
        let mut p = 16;
        let mut valid = true;
        if p < b.len() && b[p] == b':' {
            if p + 2 < b.len() && b[p + 1].is_ascii_digit() && b[p + 2].is_ascii_digit() {
                p += 3;
            } else {
                valid = false;
            }
        }
        if valid && p < b.len() && b[p] == b'.' {
            p += 1;
            let ds = p;
            while p < b.len() && b[p].is_ascii_digit() {
                p += 1;
            }
            if p == ds {
                valid = false;
            }
        }
        if valid && p < b.len() && b[p] == b'Z' {
            p += 1;
        }
        if valid && p == b.len() {
            let y: i32 = v[0..4].parse().unwrap();
            let m: i32 = v[5..7].parse().unwrap();
            let d: i32 = v[8..10].parse().unwrap();
            let hh: i32 = v[11..13].parse().unwrap();
            let mm: i32 = v[14..16].parse().unwrap();
            if (1..=12).contains(&m) && (1..=31).contains(&d) && hh < 24 && mm < 60 {
                let mut obj = Map::new();
                obj.insert(
                    "date-parts".to_owned(),
                    Value::Array(vec![Value::Array(vec![
                        Value::from(y),
                        Value::from(m),
                        Value::from(d),
                    ])]),
                );
                return Some(Value::Object(obj));
            }
        }
    }
    to_csl_date(v)
}

fn to_csl_name(c: &Map<String, Value>) -> Option<Value> {
    if let Some(name) = c.get("name").and_then(Value::as_str) {
        if !name.is_empty() {
            let mut obj = Map::new();
            obj.insert("literal".to_owned(), Value::String(name.to_owned()));
            return Some(Value::Object(obj));
        }
    }
    let family = c.get("lastName").and_then(Value::as_str).unwrap_or("").trim();
    let given = c.get("firstName").and_then(Value::as_str).unwrap_or("").trim();
    if family.is_empty() && given.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    obj.insert("family".to_owned(), Value::String(family.to_owned()));
    obj.insert("given".to_owned(), Value::String(given.to_owned()));
    Some(Value::Object(obj))
}

fn parse_extra_name(v: &str) -> Option<Value> {
    let mut parts = v.split("||").map(|s| s.trim());
    let a = parts.next()?;
    if a.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    match parts.next() {
        None => {
            obj.insert("literal".to_owned(), Value::String(a.to_owned()));
        }
        Some(b) => {
            obj.insert("family".to_owned(), Value::String(a.to_owned()));
            obj.insert("given".to_owned(), Value::String(b.to_owned()));
        }
    }
    Some(Value::Object(obj))
}

struct ParsedExtra {
    text: Vec<(String, String)>,
    dates: Vec<(String, String)>,
    names: Vec<(String, Vec<Value>)>,
    csl_type: Option<String>,
    rest: String,
}

fn parse_extra(extra: &str) -> ParsedExtra {
    let mut text: Vec<(String, String)> = Vec::new();
    let mut dates: Vec<(String, String)> = Vec::new();
    let mut names: Vec<(String, Vec<Value>)> = Vec::new();
    let mut csl_type: Option<String> = None;
    let mut rest: Vec<&str> = Vec::new();

    if extra.is_empty() {
        return ParsedExtra {
            text,
            dates,
            names,
            csl_type,
            rest: String::new(),
        };
    }

    for raw_line in extra.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        let mut matched_var = false;

        if let Some(first_ch) = trimmed.chars().next() {
            if first_ch.is_ascii_alphabetic() {
                if let Some(colon) = trimmed.find(':') {
                    let key_raw = &trimmed[..colon];
                    let val = trimmed[colon + 1..].trim();
                    if !val.is_empty()
                        && key_raw
                            .chars()
                            .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '_' || c == '-')
                    {
                        let canon = canon_var(key_raw);
                        if let Some((var_name, kind)) = lookup_extra_var(&canon) {
                            matched_var = true;
                            match kind {
                                ExtraVarKind::Text => {
                                    if !text.iter().any(|(k, _)| k == var_name) {
                                        text.push((var_name.to_owned(), val.to_owned()));
                                    }
                                }
                                ExtraVarKind::Date => {
                                    if !dates.iter().any(|(k, _)| k == var_name) {
                                        dates.push((var_name.to_owned(), val.to_owned()));
                                    }
                                }
                                ExtraVarKind::Name => {
                                    if let Some(n) = parse_extra_name(val) {
                                        if let Some((_, list)) = names.iter_mut().find(|(k, _)| k == var_name) {
                                            list.push(n);
                                        } else {
                                            names.push((var_name.to_owned(), vec![n]));
                                        }
                                    }
                                }
                                ExtraVarKind::Type => {
                                    if is_csl_type(val) {
                                        csl_type = Some(val.to_owned());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !matched_var {
            rest.push(line);
        }
    }

    ParsedExtra {
        text,
        dates,
        names,
        csl_type,
        rest: rest.join("\n").trim().to_owned(),
    }
}

fn match_isbn_first(s: &str) -> Option<&str> {
    fn try_from(s: &str, mut p: usize) -> Option<usize> {
        let b = s.as_bytes();
        for _ in 0..9 {
            if p >= b.len() || !b[p].is_ascii_digit() {
                return None;
            }
            p += 1;
            if p < b.len() && b[p] == b'-' {
                p += 1;
            }
        }
        if p >= b.len() || !(b[p].is_ascii_digit() || b[p] == b'x' || b[p] == b'X') {
            return None;
        }
        p += 1;
        if p < b.len() && b[p] == b'-' {
            return None;
        }
        if p < b.len() && (b[p].is_ascii_alphanumeric() || b[p] == b'_') {
            return None;
        }
        Some(p)
    }

    let b = s.as_bytes();
    if b.len() >= 3 && b[0] == b'9' && b[1] == b'7' && (b[2] == b'8' || b[2] == b'9') {
        let p = if b.len() > 3 && b[3] == b'-' { 4 } else { 3 };
        if let Some(end) = try_from(s, p) {
            return Some(&s[..end]);
        }
    }
    try_from(s, 0).map(|end| &s[..end])
}

fn note_to_title(raw: &str) -> String {
    let orig = raw;
    let mut text = raw.trim().to_owned();

    // text.replace(/(<\/(h\d|p|div)+>)/g, "$1\n")
    {
        let mut out = String::with_capacity(text.len() + 8);
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'<' && i + 2 < bytes.len() && bytes[i + 1] == b'/' {
                let mut p = i + 2;
                let mut matched = false;
                loop {
                    if p + 1 < bytes.len() && bytes[p] == b'h' && bytes[p + 1].is_ascii_digit() {
                        p += 2;
                        matched = true;
                    } else if p < bytes.len() && bytes[p] == b'p' {
                        p += 1;
                        matched = true;
                    } else if p + 2 < bytes.len() && &bytes[p..p + 3] == b"div" {
                        p += 3;
                        matched = true;
                    } else {
                        break;
                    }
                }
                if matched && p < bytes.len() && bytes[p] == b'>' {
                    out.push_str(&text[i..p + 1]);
                    out.push('\n');
                    i = p + 1;
                    continue;
                }
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        text = out;
    }

    // text.replace(/<br\s*\/?>/g, " ")
    {
        let mut out = String::with_capacity(text.len());
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if text[i..].starts_with("<br") {
                let mut p = i + 3;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < bytes.len() && bytes[p] == b'/' {
                    p += 1;
                }
                if p < bytes.len() && bytes[p] == b'>' {
                    out.push(' ');
                    i = p + 1;
                    continue;
                }
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        text = out;
    }

    // unescapeHtml: strip <[^>]*>, decode entities
    let mut stripped = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
            }
        } else if ch == '<' {
            in_tag = true;
        } else {
            stripped.push(ch);
        }
    }
    let decoded = decode_entities_note(&stripped);

    // if (/^<[^>\n]+[^/]>\n/.test(orig)) text = text.trim();
    let trimmed = if starts_with_open_tag_nl(orig) {
        decoded.trim().to_owned()
    } else {
        decoded
    };

    let mut t: String = trimmed.chars().take(120).collect();
    if let Some(nl) = t.find('\n') {
        t.truncate(nl);
    }
    t
}

fn starts_with_open_tag_nl(s: &str) -> bool {
    let mut chars = s.chars();
    if chars.next() != Some('<') {
        return false;
    }
    let mut prev = '<';
    let mut count = 0usize;
    for ch in chars {
        if ch == '\n' {
            return false;
        }
        if ch == '>' {
            return count >= 2 && prev != '/';
        }
        prev = ch;
        count += 1;
    }
    false
}

fn decode_entities_note(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_semi) = bytes[i + 1..].iter().position(|&b| b == b';') {
                let ent = &s[i + 1..i + 1 + rel_semi];
                if let Some(ch) = decode_one_entity(ent) {
                    out.push(ch);
                    i = i + 1 + rel_semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_one_entity(ent: &str) -> Option<char> {
    if let Some(rest) = ent.strip_prefix('#') {
        let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            rest.parse::<u32>().ok()?
        };
        return char::from_u32(code);
    }
    if !ent.is_empty() && ent.bytes().all(|b| b.is_ascii_alphabetic()) {
        return match ent.to_ascii_lowercase().as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => None,
        };
    }
    None
}

fn with_base_fields(data: &Map<String, Value>, item_type: &str) -> Map<String, Value> {
    let mut view = data.clone();
    if let Some(schema_type) = get_api_schema().item_types.iter().find(|t| t.item_type == item_type) {
        for f in &schema_type.fields {
            if let Some(base) = &f.base_field {
                let base_empty = val_str(view.get(base)).trim().is_empty();
                let field_val = val_str(data.get(&f.field));
                if base_empty && !field_val.trim().is_empty() {
                    if let Some(v) = data.get(&f.field) {
                        view.insert(base.clone(), v.clone());
                    }
                }
            }
        }
    }
    view
}

/// Exact port of `itemToCsl` in `core/src/cite/csl.ts`.
pub(crate) fn item_to_csl(data: &Map<String, Value>) -> Map<String, Value> {
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    let extra = parse_extra(&val_str(data.get("extra")));
    let mut out = Map::new();
    out.insert(
        "id".to_owned(),
        data.get("key").cloned().unwrap_or_else(|| Value::String(String::new())),
    );
    out.insert(
        "type".to_owned(),
        Value::String(
            extra
                .csl_type
                .unwrap_or_else(|| zotero_to_csl_type(item_type).to_owned()),
        ),
    );

    let view = with_base_fields(data, item_type);
    for &(csl_var, fields) in TEXT_MAP {
        for &f in fields {
            let raw = val_str(view.get(f));
            let mut v = raw.trim();
            if !v.is_empty() {
                if f == "ISBN" {
                    if let Some(m) = match_isbn_first(v) {
                        v = m;
                    }
                }
                if v.len() > 1 && v.starts_with('"') {
                    if let Some(idx) = v[1..].find('"') {
                        if 1 + idx == v.len() - 1 {
                            v = &v[1..v.len() - 1];
                        }
                    }
                }
                out.insert(csl_var.to_owned(), Value::String(v.to_owned()));
                break;
            }
        }
    }

    if !extra.rest.is_empty() {
        out.insert("note".to_owned(), Value::String(extra.rest));
    } else {
        out.shift_remove("note");
    }

    if item_type != "conferencePaper" && item_type != "presentation" {
        out.shift_remove("event-title");
    }

    let place = val_str(data.get("place")).trim().to_owned();
    let event_place = val_str(data.get("eventPlace")).trim().to_owned();
    if matches!(item_type, "audioRecording" | "presentation" | "videoRecording") {
        out.shift_remove("publisher-place");
        if !place.is_empty() {
            out.insert("event-place".to_owned(), Value::String(place));
        }
    } else if !event_place.is_empty() {
        out.insert("event-place".to_owned(), Value::String(event_place));
    } else if item_type == "conferencePaper" && !place.is_empty() {
        out.insert("event-place".to_owned(), Value::String(place));
    }

    if item_type != "note" && item_type != "attachment" {
        if let Some(Value::Array(creators)) = data.get("creators") {
            for c_val in creators {
                let Some(c) = c_val.as_object() else {
                    continue;
                };
                let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
                let Some(csl_var) = csl_name_variable(item_type, ct) else {
                    continue;
                };
                let Some(n) = to_csl_name(c) else {
                    continue;
                };
                if let Some(Value::Array(arr)) = out.get_mut(csl_var) {
                    arr.push(n);
                } else {
                    out.insert(csl_var.to_owned(), Value::Array(vec![n]));
                }
            }
        }
    }

    for &(field, csl_var) in DATE_MAP {
        if out.contains_key(csl_var) {
            continue;
        }
        let v = val_str(view.get(field));
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        let d = if field == "accessDate" {
            to_csl_access_date(v)
        } else {
            to_csl_date(v)
        };
        if let Some(val) = d {
            out.insert(csl_var.to_owned(), val);
        }
    }

    for (k, v) in extra.text {
        if k == "note" {
            continue;
        }
        if k == "title" && is_js_truthy(out.get("title")) {
            continue;
        }
        out.insert(k, Value::String(v));
    }
    for (k, v) in extra.dates {
        if let Some(d) = to_csl_date(&v) {
            out.insert(k, d);
        }
    }
    for (k, v) in extra.names {
        out.insert(k, Value::Array(v));
    }

    if out.contains_key("archive-place") && !is_js_truthy(out.get("archive_location")) {
        out.shift_remove("archive-place");
    }

    if item_type == "note" {
        let note_str = val_str(data.get("note"));
        if !note_str.is_empty() {
            out.insert("title".to_owned(), Value::String(note_to_title(&note_str)));
        }
    }

    out
}

/// Coarse JSON-string API for `exportCslJson` in `core/src/io/csljson.ts`.
pub fn export_csl_json(items_json: &str) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    Ok(export_csl_json_items(&items))
}

pub(crate) fn export_csl_json_items(items: &[super::export::ExportItemInput]) -> String {
    let data_refs: Vec<&Map<String, Value>> = items.iter().map(|i| &i.data).collect();
    let keys = citation_keys(&data_refs);
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let mut csl = item_to_csl(&it.data);
        let key = keys[i].clone();
        csl.insert("id".to_owned(), Value::String(key.clone()));
        csl.insert("citation-key".to_owned(), Value::String(key));
        if !it.tags.is_empty() {
            csl.insert("keyword".to_owned(), Value::String(it.tags.join(", ")));
        }
        if !it.notes.is_empty() {
            csl.insert("annote".to_owned(), Value::String(it.notes.join("\n\n")));
        }
        out.push(Value::Object(csl));
    }
    let mut s = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "[]".to_owned());
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csl_json_with_particles_ranges_and_keywords() {
        let input = r#"[
          {
            "id": "x1",
            "type": "article-journal",
            "title": "T1",
            "author": [{"family": "Berg", "non-dropping-particle": "van der", "given": "Jan"}, {"literal": "Consortium"}],
            "issued": {"date-parts": [[2020, 3, 4]]},
            "container-title": "Nature",
            "page": "10-20",
            "DOI": "10.1/abc",
            "keyword": "a, b"
          },
          {
            "id": "x2",
            "type": "book",
            "title": "T2",
            "author": [{"family": "Doe", "given": "Jane"}],
            "issued": {"date-parts": [[2001]]},
            "publisher": "P"
          }
        ]"#;
        let out: Value = serde_json::from_str(&parse_csl_json(input)).unwrap();
        assert_eq!(out["errors"], serde_json::json!([]));
        let items = out["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let d0 = &items[0]["data"];
        assert_eq!(d0["itemType"], "journalArticle");
        assert_eq!(d0["date"], "2020-03-04");
        assert_eq!(d0["pages"], "10\u{2013}20");
        assert_eq!(d0["publicationTitle"], "Nature");
        assert_eq!(d0["DOI"], "10.1/abc");
        assert_eq!(d0["creators"][0]["lastName"], "van der Berg");
        assert_eq!(d0["creators"][0]["firstName"], "Jan");
        assert_eq!(d0["creators"][1]["name"], "Consortium");
        assert_eq!(d0["tags"], serde_json::json!([{"tag": "a"}, {"tag": "b"}]));
    }

    #[test]
    fn parses_object_wrapper_single_object_and_errors() {
        let wrapped = r#"{"items":[{"type":"book","title":"Wrapped","issued":{"date-parts":[[2021]]}}]}"#;
        let res1: Value = serde_json::from_str(&parse_csl_json(wrapped)).unwrap();
        assert_eq!(res1["items"].as_array().unwrap().len(), 1);

        let single = "\u{FEFF}{\"type\":\"thesis\",\"title\":\"My Thesis\"}";
        let res2: Value = serde_json::from_str(&parse_csl_json(single)).unwrap();
        assert_eq!(res2["items"][0]["data"]["thesisType"], "Thesis");

        let bad_json: Value = serde_json::from_str(&parse_csl_json("{oops")).unwrap();
        assert!(bad_json["errors"][0].as_str().unwrap().starts_with("invalid JSON:"));

        let not_arr: Value = serde_json::from_str(&parse_csl_json("42")).unwrap();
        assert_eq!(not_arr["errors"][0], "CSL-JSON must be an array of items");
    }

    #[test]
    fn exports_csl_json_with_zotero_type_mapping() {
        let items = serde_json::json!([{
            "data": {
                "key": "BOOKSEC1",
                "itemType": "bookSection",
                "title": "The spleen",
                "creators": [
                    {"creatorType": "author", "firstName": "Ann", "lastName": "Lee"},
                    {"creatorType": "editor", "firstName": "Bo", "lastName": "Kim"}
                ],
                "bookTitle": "Textbook of Surgery",
                "publisher": "Elsevier",
                "place": "London",
                "date": "2020-05",
                "pages": "45\u{2013}67"
            },
            "tags": ["anatomy"],
            "notes": ["A child note"]
        }]);
        let exported = export_csl_json(&items.to_string()).unwrap();
        assert!(exported.ends_with('\n'));
        let arr: Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(arr[0]["type"], "chapter");
        assert_eq!(arr[0]["title"], "The spleen");
        assert_eq!(arr[0]["container-title"], "Textbook of Surgery");
        assert_eq!(arr[0]["publisher"], "Elsevier");
        assert_eq!(arr[0]["editor"][0]["family"], "Kim");
        assert_eq!(arr[0]["editor"][0]["given"], "Bo");
        assert_eq!(arr[0]["issued"], serde_json::json!({"date-parts": [[2020, 5]]}));
        assert_eq!(arr[0]["id"], "lee2020spleen");
        assert_eq!(arr[0]["citation-key"], "lee2020spleen");
        assert_eq!(arr[0]["keyword"], "anatomy");
        assert_eq!(arr[0]["annote"], "A child note");
    }

    #[test]
    fn extra_variables_and_isbn_first_and_note_to_title() {
        let items = serde_json::json!([{
            "data": {
                "key": "N1",
                "itemType": "book",
                "title": "Real Title",
                "ISBN": "978-0-19-800000-0 0198000001",
                "extra": "Original Date: 1999\nPMID: 12345\nEditor: Doe || Jane\nMy plain note"
            },
            "tags": [],
            "notes": []
        }, {
            "data": {
                "key": "N2",
                "itemType": "note",
                "note": "<p>First line</p><p>Second</p>"
            },
            "tags": [],
            "notes": []
        }]);
        let exported = export_csl_json(&items.to_string()).unwrap();
        let arr: Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(arr[0]["ISBN"], "978-0-19-800000-0");
        assert_eq!(arr[0]["original-date"], serde_json::json!({"date-parts": [[1999]]}));
        assert_eq!(arr[0]["PMID"], "12345");
        assert_eq!(arr[0]["editor"], serde_json::json!([{"family": "Doe", "given": "Jane"}]));
        assert_eq!(arr[0]["note"], "My plain note");
        assert_eq!(arr[1]["title"], "First line");
    }
}
