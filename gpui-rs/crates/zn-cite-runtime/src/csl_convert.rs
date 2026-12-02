//! Zotero Web API item JSON -> CSL-JSON conversion and BBT normalization helpers.

use serde_json::{Map, Value, json};

/// Map a Zotero `itemType` string to its CSL 1.0.2 `type`.
pub fn zotero_type_to_csl(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "graphic",
        "attachment" | "document" | "note" => "document",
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
        "email" | "instantMessage" | "letter" => "personal_communication",
        "encyclopediaArticle" => "entry-encyclopedia",
        "film" | "videoRecording" => "motion_picture",
        "forumPost" => "post",
        "hearing" => "hearing",
        "interview" => "interview",
        "journalArticle" => "article-journal",
        "magazineArticle" => "article-magazine",
        "manuscript" => "manuscript",
        "map" => "map",
        "newspaperArticle" => "article-newspaper",
        "patent" => "patent",
        "podcast" | "radioBroadcast" | "tvBroadcast" => "broadcast",
        "preprint" => "article",
        "presentation" => "speech",
        "report" => "report",
        "standard" => "standard",
        "statute" => "legislation",
        "thesis" => "thesis",
        "webpage" => "webpage",
        _ => "document",
    }
}

/// Map a Zotero `creatorType` to its CSL name variable.
fn creator_type_to_csl(item_type: &str, creator_type: &str) -> Option<&'static str> {
    let mapped = match creator_type {
        "author" | "artist" | "cartographer" | "inventor" | "performer" | "podcaster"
        | "presenter" | "programmer" | "sponsor" => "author",
        "editor" => "editor",
        "translator" => "translator",
        "contributor" => "contributor",
        "director" => "director",
        "composer" => "composer",
        "interviewer" => "interviewer",
        "interviewee" => "author",
        "recipient" => "recipient",
        "reviewedAuthor" => "reviewed-author",
        "seriesEditor" => "collection-editor",
        "bookAuthor" => "container-author",
        "scriptwriter" => "script-writer",
        "producer" => "producer",
        "guest" => "guest",
        "host" => "host",
        "illustrator" => "illustrator",
        "commenter" | "cosponsor" | "counsel" | "wordsBy" | "castMember" => "contributor",
        _ => {
            // Fall back to `author` for primary creator types of specific item types.
            return match (item_type, creator_type) {
                (_, "") => Some("author"),
                _ => None,
            };
        }
    };
    Some(mapped)
}

fn is_valid_csl_type(ty: &str) -> bool {
    matches!(
        ty,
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

fn str_val(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first_str(obj: &Map<String, Value>, fields: &[&str]) -> Option<String> {
    for &field in fields {
        if let Some(mut s) = str_val(obj.get(field)) {
            if s.len() > 1 && s.starts_with('"') && s.ends_with('"') && s[1..s.len() - 1].find('"').is_none() {
                s = s[1..s.len() - 1].to_owned();
            }
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn first_isbn(raw: &str) -> String {
    // CSL-JSON carries a single ISBN; take the first whitespace/comma/semicolon token.
    raw.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .find(|tok| !tok.is_empty())
        .unwrap_or(raw)
        .to_owned()
}

fn month_number(s: &str) -> Option<i32> {
    let lower = s.trim_end_matches('.').to_ascii_lowercase();
    match lower.as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn strip_ordinal_suffix(tok: &str) -> &str {
    for suffix in ["st", "nd", "rd", "th", "ST", "ND", "RD", "TH"] {
        if let Some(rest) = tok.strip_suffix(suffix) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return rest;
            }
        }
    }
    tok
}

fn parse_single_date(raw: &str) -> Option<Vec<i32>> {
    let cleaned = raw.trim().replace(',', " ");
    let s = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return None;
    }

    // Zotero multipart "YYYY-MM-DD <original text>" or ISO timestamp "YYYY-MM-DDTHH:MM:SSZ"
    let iso_head = s
        .split(['T', ' '])
        .next()
        .unwrap_or(s.as_str());
    if let Some(parts) = parse_iso_date(iso_head) {
        if iso_head.len() == s.len()
            || s.as_bytes().get(iso_head.len()) == Some(&b'T')
            || (iso_head.len() == 10 && s.as_bytes().get(10) == Some(&b' '))
        {
            return Some(parts);
        }
    }

    // Slash or dot numeric: MM/DD/YYYY or DD/MM/YYYY
    let sep_tokens: Vec<&str> = s.split(['/', '.']).collect();
    if sep_tokens.len() == 3
        && sep_tokens.iter().all(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
    {
        if sep_tokens[2].len() == 4 {
            let a: i32 = sep_tokens[0].parse().ok()?;
            let b: i32 = sep_tokens[1].parse().ok()?;
            let y: i32 = sep_tokens[2].parse().ok()?;
            if a > 12 && (1..=12).contains(&b) && (1..=31).contains(&a) {
                return Some(vec![y, b, a]);
            }
            if (1..=12).contains(&a) && (1..=31).contains(&b) {
                return Some(vec![y, a, b]);
            }
        }
    }

    // Space-separated text dates: "May 4 2020", "4 May 2020", "May 2020"
    let words: Vec<&str> = s.split_whitespace().collect();
    match words.as_slice() {
        [m_tok, d_tok, y_tok] => {
            if let (Some(mo), Ok(day), Ok(yr)) = (
                month_number(m_tok),
                strip_ordinal_suffix(d_tok).parse::<i32>(),
                y_tok.parse::<i32>(),
            ) {
                if (1..=31).contains(&day) {
                    return Some(vec![yr, mo, day]);
                }
            }
            if let (Ok(day), Some(mo), Ok(yr)) = (
                strip_ordinal_suffix(m_tok).parse::<i32>(),
                month_number(d_tok),
                y_tok.parse::<i32>(),
            ) {
                if (1..=31).contains(&day) {
                    return Some(vec![yr, mo, day]);
                }
            }
        }
        [m_tok, y_tok] => {
            if let (Some(mo), Ok(yr)) = (month_number(m_tok), y_tok.parse::<i32>()) {
                return Some(vec![yr, mo]);
            }
        }
        _ => {}
    }

    None
}

fn parse_iso_date(s: &str) -> Option<Vec<i32>> {
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else {
        (false, s)
    };
    let parts: Vec<&str> = body.split(['-', '/', '.']).collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    if parts[0].is_empty() || parts[0].len() > 4 || !parts[0].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut year: i32 = parts[0].parse().ok()?;
    if neg {
        year = -year;
    }
    let mut out = vec![year];
    if let Some(m_str) = parts.get(1) {
        if m_str.is_empty() || m_str.len() > 2 || !m_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let m: i32 = m_str.parse().ok()?;
        if m == 0 {
            return Some(out);
        }
        if !(1..=12).contains(&m) {
            return None;
        }
        out.push(m);
        if let Some(d_str) = parts.get(2) {
            if d_str.is_empty() || d_str.len() > 2 || !d_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let d: i32 = d_str.parse().ok()?;
            if d == 0 {
                return Some(out);
            }
            if !(1..=31).contains(&d) {
                return None;
            }
            out.push(d);
        }
    }
    Some(out)
}

/// Convert a Zotero date string into a CSL-JSON date object (`{"date-parts": ...}`, `{"raw": ...}`, or `{"literal": ...}`).
pub fn to_csl_date(raw: &str) -> Option<Value> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(single) = parse_single_date(s) {
        return Some(json!({ "date-parts": [single] }));
    }

    // Range like "2019-2020", "2019/2020", "2019–2020", "May 3 - May 5, 2020"
    for sep in [" - ", " – ", " — ", "–", "—", "/"] {
        if let Some((left, right)) = s.split_once(sep) {
            if let (Some(a), Some(b)) = (parse_single_date(left), parse_single_date(right)) {
                return Some(json!({ "date-parts": [a, b] }));
            }
        }
    }
    // Tight hyphen year range "2019-2020"
    if let Some((left, right)) = s.split_once('-') {
        if left.trim().len() == 4
            && right.trim().len() == 4
            && left.trim().bytes().all(|b| b.is_ascii_digit())
            && right.trim().bytes().all(|b| b.is_ascii_digit())
        {
            if let (Ok(y1), Ok(y2)) = (left.trim().parse::<i32>(), right.trim().parse::<i32>()) {
                return Some(json!({ "date-parts": [[y1], [y2]] }));
            }
        }
    }

    // Contains a 4-digit year somewhere (e.g. "Spring 2020"): let citeproc/Hayagriva parse `raw`,
    // or fall back to extracting the year if needed.
    if has_four_digit_year(s) {
        return Some(json!({ "raw": s }));
    }

    Some(json!({ "literal": s }))
}

fn has_four_digit_year(s: &str) -> bool {
    let b = s.as_bytes();
    b.windows(4).any(|w| w.iter().all(|c| c.is_ascii_digit()))
}

fn zotero_creator_to_csl(creator: &Value) -> Option<Value> {
    let obj = creator.as_object()?;
    if let Some(name) = str_val(obj.get("name")) {
        return Some(json!({ "literal": name }));
    }
    if let Some(lit) = str_val(obj.get("literal")) {
        return Some(json!({ "literal": lit }));
    }
    let family = str_val(obj.get("lastName"))
        .or_else(|| str_val(obj.get("family")))
        .unwrap_or_default();
    let given = str_val(obj.get("firstName"))
        .or_else(|| str_val(obj.get("given")))
        .unwrap_or_default();
    if family.is_empty() && given.is_empty() {
        return None;
    }
    // Zotero marks a one-field (organisation) name with `fieldMode: 1` and keeps the whole name
    // in `lastName`. It must reach the citation engines as a literal, not as a surname.
    let single_field = match obj.get("fieldMode") {
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => s.trim() == "1",
        _ => false,
    };
    if single_field {
        let literal = if given.is_empty() { family } else { format!("{given} {family}") };
        return Some(json!({ "literal": literal }));
    }
    let mut out = serde_json::Map::new();
    out.insert("family".to_owned(), Value::String(family));
    out.insert("given".to_owned(), Value::String(given));
    // CSL-JSON creators can carry name particles and suffixes; keep them so both engines see them.
    for key in ["non-dropping-particle", "dropping-particle", "suffix", "comma-suffix", "static-ordering", "parse-names"] {
        if let Some(v) = obj.get(key).filter(|v| !v.is_null()) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod creator_tests {
    use super::zotero_creator_to_csl;
    use serde_json::json;

    #[test]
    fn single_field_creator_becomes_a_literal_name() {
        let c = json!({ "creatorType": "author", "lastName": "World Health Organization", "fieldMode": 1 });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "literal": "World Health Organization" })));
        let c = json!({ "creatorType": "author", "lastName": "WHO", "fieldMode": "1" });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "literal": "WHO" })));
        let c = json!({ "creatorType": "author", "name": "Cochrane" });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "literal": "Cochrane" })));
    }

    #[test]
    fn two_field_creator_keeps_names_and_particles() {
        let c = json!({ "creatorType": "author", "lastName": "Smith", "firstName": "Jane" });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "family": "Smith", "given": "Jane" })));
        let c = json!({ "family": "Beethoven", "given": "Ludwig", "dropping-particle": "van", "suffix": "Jr." });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "family": "Beethoven", "given": "Ludwig", "dropping-particle": "van", "suffix": "Jr." }))
        );
        let c = json!({ "lastName": "Smith", "fieldMode": 0 });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "family": "Smith", "given": "" })));
        assert_eq!(zotero_creator_to_csl(&json!({ "lastName": "" })), None);
    }
}

struct ParsedExtra {
    text: Vec<(String, String)>,
    dates: Vec<(String, String)>,
    csl_type: Option<String>,
    rest: String,
}

fn parse_extra_field(extra: &str) -> ParsedExtra {
    let mut text = Vec::new();
    let mut dates = Vec::new();
    let mut csl_type = None;
    let mut rest_lines = Vec::new();

    for line in extra.lines() {
        if let Some((raw_key, raw_val)) = line.split_once(':') {
            let val = raw_val.trim();
            if !val.is_empty() && raw_key.chars().all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '-' || c == '_') {
                let canon = raw_key
                    .trim()
                    .to_ascii_lowercase()
                    .split(|c: char| c.is_whitespace() || c == '_')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("-");
                match canon.as_str() {
                    "type" if is_valid_csl_type(val) => {
                        csl_type = Some(val.to_owned());
                        continue;
                    }
                    "doi" => {
                        text.push(("DOI".to_owned(), val.to_owned()));
                        continue;
                    }
                    "pmid" => {
                        text.push(("PMID".to_owned(), val.to_owned()));
                        continue;
                    }
                    "pmcid" => {
                        text.push(("PMCID".to_owned(), val.to_owned()));
                        continue;
                    }
                    "isbn" => {
                        text.push(("ISBN".to_owned(), first_isbn(val)));
                        continue;
                    }
                    "issn" => {
                        text.push(("ISSN".to_owned(), val.to_owned()));
                        continue;
                    }
                    "url" => {
                        text.push(("URL".to_owned(), val.to_owned()));
                        continue;
                    }
                    "citation-key" | "publisher" | "publisher-place" | "volume" | "issue"
                    | "page" | "edition" | "container-title" | "container-title-short"
                    | "title-short" | "language" | "status" | "version" | "event-title"
                    | "event-place" | "archive" | "call-number" | "genre" | "number" => {
                        text.push((canon, val.to_owned()));
                        continue;
                    }
                    "archive-location" => {
                        text.push(("archive_location".to_owned(), val.to_owned()));
                        continue;
                    }
                    "issued" | "original-date" | "accessed" | "submitted" | "available-date"
                    | "event-date" => {
                        dates.push((canon, val.to_owned()));
                        continue;
                    }
                    _ => {}
                }
            }
        }
        rest_lines.push(line);
    }

    ParsedExtra {
        text,
        dates,
        csl_type,
        rest: rest_lines.join("\n").trim().to_owned(),
    }
}

/// Convert a Zotero Web API item JSON (or already-CSL-JSON / `{key, data}` wrapper) into CSL-JSON
/// for citing.
///
/// Covers `creators` (`author`/`editor`/etc.), `issued.date-parts`, `title`, `container-title`,
/// `volume`, `issue`, `page`, `DOI`, `URL`, `publisher`, `ISSN`, `ISBN`, `type` mapping, and
/// CSL variable overrides embedded in `extra`. Like Zotero's citation processor (with its default
/// "Include URLs of paper articles in references" off), a journal, magazine or newspaper article
/// that has pages loses `URL` and `accessed`, so styles do not print "[Internet] … Available from".
pub fn zotero_item_to_csl_json(item: &Value) -> Value {
    zotero_item_to_csl_json_with(item, false)
}

/// Like [`zotero_item_to_csl_json`], with Zotero's preference "Include URLs of paper articles in
/// references" (`export.citePaperJournalArticleURL`) as `include_paper_urls`. When `true`, `URL` and
/// `accessed` stay on paper articles that have pages.
pub fn zotero_item_to_csl_json_with(item: &Value, include_paper_urls: bool) -> Value {
    let Some(root) = item.as_object() else {
        return json!({ "id": "item-0", "type": "document" });
    };

    // Already CSL-JSON (a word processor's embedded `itemData`): give it to the engine as it is,
    // the way Zotero does, so variables this conversion does not know are kept.
    if !root.contains_key("itemType")
        && !root.contains_key("creators")
        && !root.contains_key("data")
        && str_val(root.get("type")).is_some_and(|t| is_valid_csl_type(&t))
    {
        let mut out = root.clone();
        let id = match root.get("id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => str_val(root.get("key")).unwrap_or_else(|| "item-0".to_owned()),
        };
        out.insert("id".to_owned(), Value::String(id));
        return Value::Object(out);
    }

    // Support both flat Zotero `data` objects and `{ key, data: { ... } }` envelopes.
    let (obj, envelope_key) = match root.get("data").and_then(Value::as_object) {
        Some(data_obj) if !root.contains_key("itemType") && !root.contains_key("type") => {
            (data_obj, str_val(root.get("key")).or_else(|| str_val(root.get("id"))))
        }
        _ => (root, None),
    };

    let extra = str_val(obj.get("extra"))
        .map(|s| parse_extra_field(&s))
        .unwrap_or(ParsedExtra {
            text: Vec::new(),
            dates: Vec::new(),
            csl_type: None,
            rest: String::new(),
        });

    let id = str_val(obj.get("key"))
        .or_else(|| str_val(obj.get("id")))
        .or(envelope_key)
        .unwrap_or_else(|| "item-0".to_owned());

    let item_type = str_val(obj.get("itemType")).unwrap_or_default();
    let csl_type = if let Some(ref et) = extra.csl_type {
        et.clone()
    } else if !item_type.is_empty() {
        zotero_type_to_csl(&item_type).to_owned()
    } else if let Some(existing_type) = str_val(obj.get("type")) {
        if is_valid_csl_type(&existing_type) {
            existing_type
        } else {
            zotero_type_to_csl(&existing_type).to_owned()
        }
    } else {
        "document".to_owned()
    };

    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(id));
    out.insert("type".to_owned(), Value::String(csl_type));

    // Standard CSL text fields mapped from Zotero fields (with CSL-JSON passthrough fallback).
    const TEXT_MAPPINGS: &[(&str, &[&str])] = &[
        ("title", &["title", "caseName", "nameOfAct", "subject"]),
        ("title-short", &["shortTitle", "title-short"]),
        (
            "container-title",
            &[
                "publicationTitle",
                "container-title",
                "bookTitle",
                "proceedingsTitle",
                "encyclopediaTitle",
                "dictionaryTitle",
                "websiteTitle",
                "blogTitle",
                "forumTitle",
                "programTitle",
                "reporter",
                "code",
            ],
        ),
        (
            "container-title-short",
            &["journalAbbreviation", "container-title-short"],
        ),
        ("collection-title", &["seriesTitle", "series", "collection-title"]),
        ("collection-number", &["seriesNumber", "collection-number"]),
        ("volume", &["volume", "codeNumber", "codeVolume", "reporterVolume"]),
        ("issue", &["issue", "priorityNumbers"]),
        ("page", &["pages", "page", "firstPage", "codePages"]),
        ("number-of-volumes", &["numberOfVolumes", "number-of-volumes"]),
        ("number-of-pages", &["numPages", "number-of-pages"]),
        ("edition", &["edition"]),
        ("version", &["versionNumber", "version"]),
        ("section", &["section", "committee"]),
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
        ("publisher-place", &["place", "publisher-place"]),
        ("authority", &["authority", "court", "legislativeBody", "issuingAuthority"]),
        ("event-title", &["conferenceName", "meetingName", "event-title"]),
        ("event-place", &["eventPlace", "event-place"]),
        ("DOI", &["DOI", "doi"]),
        ("URL", &["url", "URL"]),
        ("ISSN", &["ISSN", "issn"]),
        ("ISBN", &["ISBN", "isbn"]),
        ("PMID", &["PMID", "pmid"]),
        ("PMCID", &["PMCID", "pmcid"]),
        ("abstract", &["abstractNote", "abstract"]),
        ("language", &["language"]),
        ("citation-key", &["citationKey", "citation-key"]),
        ("call-number", &["callNumber", "applicationNumber", "call-number"]),
        ("archive", &["archive"]),
        ("archive_location", &["archiveLocation", "archive_location"]),
        ("source", &["libraryCatalog", "source"]),
        ("license", &["rights", "license"]),
        ("status", &["status", "legalStatus"]),
        (
            "genre",
            &[
                "reportType",
                "thesisType",
                "letterType",
                "manuscriptType",
                "mapType",
                "presentationType",
                "websiteType",
                "postType",
                "programmingLanguage",
                "genre",
            ],
        ),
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
    ];

    for &(csl_var, zotero_fields) in TEXT_MAPPINGS {
        if let Some(mut v) = first_str(obj, zotero_fields) {
            if csl_var == "ISBN" {
                v = first_isbn(&v);
            }
            out.insert(csl_var.to_owned(), Value::String(v));
        }
    }

    if !extra.rest.is_empty() {
        out.insert("note".to_owned(), Value::String(extra.rest));
    } else if let Some(note) = str_val(obj.get("note")) {
        if item_type != "note" {
            out.insert("note".to_owned(), Value::String(note));
        }
    }

    // Event-place handling for conference papers & presentations.
    if matches!(item_type.as_str(), "audioRecording" | "presentation" | "videoRecording") {
        if let Some(place) = out.remove("publisher-place") {
            out.entry("event-place".to_owned()).or_insert(place);
        }
    } else if item_type == "conferencePaper" {
        if let Some(place) = out.get("publisher-place").cloned() {
            out.entry("event-place".to_owned()).or_insert(place);
        }
    }

    // Creators -> CSL name arrays.
    let mut mapped_any_creator = false;
    if item_type != "note" && item_type != "attachment" {
        if let Some(creators) = obj.get("creators").and_then(Value::as_array) {
            for creator in creators {
                let creator_type = creator
                    .get("creatorType")
                    .and_then(Value::as_str)
                    .unwrap_or("author");
                let Some(csl_var) = creator_type_to_csl(&item_type, creator_type) else {
                    continue;
                };
                let Some(name_val) = zotero_creator_to_csl(creator) else {
                    continue;
                };
                mapped_any_creator = true;
                out.entry(csl_var.to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .expect("name variable must be array")
                    .push(name_val);
            }
        }
    }

    // Preserve already-CSL name arrays if input was CSL-JSON without `creators`.
    if !mapped_any_creator {
        for csl_name_var in [
            "author",
            "editor",
            "translator",
            "contributor",
            "container-author",
            "collection-editor",
            "director",
            "composer",
            "interviewer",
            "recipient",
            "reviewed-author",
        ] {
            if let Some(arr) = obj.get(csl_name_var).and_then(Value::as_array) {
                let normalized: Vec<Value> = arr.iter().filter_map(zotero_creator_to_csl).collect();
                if !normalized.is_empty() {
                    out.insert(csl_name_var.to_owned(), Value::Array(normalized));
                }
            }
        }
    }

    // Dates -> CSL date objects (`issued`, `accessed`, `submitted`, `original-date`).
    const DATE_MAPPINGS: &[(&str, &[&str])] = &[
        ("issued", &["date", "dateDecided", "dateEnacted", "issueDate"]),
        ("accessed", &["accessDate"]),
        ("submitted", &["filingDate"]),
        ("original-date", &["originalDate"]),
    ];

    for &(csl_date_var, zotero_fields) in DATE_MAPPINGS {
        if let Some(raw_date) = first_str(obj, zotero_fields) {
            if let Some(parsed) = to_csl_date(&raw_date) {
                out.insert(csl_date_var.to_owned(), parsed);
            }
        } else if let Some(existing_date) = obj.get(csl_date_var) {
            if existing_date.is_object() {
                out.insert(csl_date_var.to_owned(), existing_date.clone());
            } else if let Some(s) = str_val(Some(existing_date)) {
                if let Some(parsed) = to_csl_date(&s) {
                    out.insert(csl_date_var.to_owned(), parsed);
                }
            }
        }
    }

    // Apply Extra overrides (without clobbering an existing title).
    for (k, v) in extra.text {
        if k == "title" && out.contains_key("title") {
            continue;
        }
        out.insert(k, Value::String(v));
    }
    for (k, v) in extra.dates {
        if let Some(parsed) = to_csl_date(&v) {
            out.insert(k, parsed);
        }
    }
    if !include_paper_urls
        && matches!(
            item_type.as_str(),
            "journalArticle" | "magazineArticle" | "newspaperArticle"
        )
        && first_str(obj, &["pages"]).is_some()
    {
        out.remove("URL");
        out.remove("accessed");
    }

    Value::Object(out)
}

/// Normalize an item JSON (Zotero Web API, `{key, data}` envelope, or CSL-JSON) into the shape
/// expected by `zn_bbt::formula::generate`.
pub(crate) fn normalize_item_for_bbt(item: &Value) -> Value {
    let Some(root) = item.as_object() else {
        return json!({});
    };

    let mut obj = match root.get("data").and_then(Value::as_object) {
        Some(data_obj) if !root.contains_key("itemType") && !root.contains_key("title") => {
            let mut m = data_obj.clone();
            if !m.contains_key("key") {
                if let Some(k) = root.get("key").or_else(|| root.get("id")) {
                    m.insert("key".to_owned(), k.clone());
                }
            }
            m
        }
        _ => root.clone(),
    };

    if !obj.contains_key("key") {
        if let Some(id) = obj.get("id").cloned() {
            obj.insert("key".to_owned(), id);
        }
    }

    // If CSL-JSON `author`/`editor` were provided without Zotero `creators`, synthesize `creators`.
    if !obj.contains_key("creators") {
        let mut creators = Vec::new();
        for (csl_key, creator_type) in [("author", "author"), ("editor", "editor")] {
            if let Some(arr) = obj.get(csl_key).and_then(Value::as_array) {
                for person in arr {
                    if let Some(p) = person.as_object() {
                        if let Some(lit) = str_val(p.get("literal")) {
                            creators.push(json!({
                                "creatorType": creator_type,
                                "name": lit,
                            }));
                        } else {
                            let family = str_val(p.get("family")).unwrap_or_default();
                            let given = str_val(p.get("given")).unwrap_or_default();
                            if !family.is_empty() || !given.is_empty() {
                                creators.push(json!({
                                    "creatorType": creator_type,
                                    "firstName": given,
                                    "lastName": family,
                                }));
                            }
                        }
                    }
                }
            }
        }
        if !creators.is_empty() {
            obj.insert("creators".to_owned(), Value::Array(creators));
        }
    }

    // If CSL-JSON `issued` was provided without Zotero `date`, synthesize `date`.
    if !obj.contains_key("date") {
        if let Some(issued) = obj.get("issued").and_then(Value::as_object) {
            if let Some(first_part) = issued
                .get("date-parts")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_array)
            {
                let nums: Vec<i64> = first_part.iter().filter_map(Value::as_i64).collect();
                let formatted = match nums.as_slice() {
                    [y] => Some(format!("{y:04}")),
                    [y, m] => Some(format!("{y:04}-{m:02}")),
                    [y, m, d, ..] => Some(format!("{y:04}-{m:02}-{d:02}")),
                    _ => None,
                };
                if let Some(date_str) = formatted {
                    obj.insert("date".to_owned(), Value::String(date_str));
                }
            } else if let Some(raw) = str_val(issued.get("raw")).or_else(|| str_val(issued.get("literal"))) {
                obj.insert("date".to_owned(), Value::String(raw));
            }
        }
    }

    // Map `container-title` -> `publicationTitle` if missing.
    if !obj.contains_key("publicationTitle") {
        if let Some(ct) = obj.get("container-title").cloned() {
            obj.insert("publicationTitle".to_owned(), ct);
        }
    }
    if !obj.contains_key("pages") {
        if let Some(p) = obj.get("page").cloned() {
            obj.insert("pages".to_owned(), p);
        }
    }

    Value::Object(obj)
}
