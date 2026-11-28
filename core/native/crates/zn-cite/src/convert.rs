//! CSL-JSON -> `hayagriva::Entry` conversion.

use std::str::FromStr;

use hayagriva::citationberg::taxonomy::Season;
use hayagriva::types::{
    ChunkKind, ChunkedString, Date, Duration, EntryType, FormatString, MaybeTyped, Numeric,
    PageRanges, Person, PersonRole, PersonsWithRoles, Publisher, QualifiedUrl,
};
use hayagriva::Entry;
use serde_json::Value;

// Private-use Unicode sentinel characters used to carry inline CSL-JSON HTML formatting
// (`<i>`, `<b>`, `<sup>`, `<sub>`, small-caps) safely through Hayagriva's `ChunkedString`
// pipeline without interfering with Hayagriva's `CaseFolder` or `ElemChild::Markup`.
pub(crate) const MARK_ITALIC_OPEN: char = '\u{E010}';
pub(crate) const MARK_ITALIC_CLOSE: char = '\u{E011}';
pub(crate) const MARK_BOLD_OPEN: char = '\u{E012}';
pub(crate) const MARK_BOLD_CLOSE: char = '\u{E013}';
pub(crate) const MARK_SUP_OPEN: char = '\u{E014}';
pub(crate) const MARK_SUP_CLOSE: char = '\u{E015}';
pub(crate) const MARK_SUB_OPEN: char = '\u{E016}';
pub(crate) const MARK_SUB_CLOSE: char = '\u{E017}';
pub(crate) const MARK_SC_OPEN: char = '\u{E018}';
pub(crate) const MARK_SC_CLOSE: char = '\u{E019}';

pub(crate) fn is_inline_marker(c: char) -> bool {
    ('\u{E010}'..='\u{E019}').contains(&c)
}

/// Convert a CSL-JSON item (`serde_json::Value`) into a `hayagriva::Entry`.
///
/// `key_override` is used as the entry's key when provided; otherwise `val["id"]` is used
/// (falling back to `fallback_key`).
pub fn csl_json_to_entry(val: &Value, fallback_key: &str) -> Entry {
    let key = value_to_string(val.get("id"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_key.to_owned());
    csl_json_to_entry_with_key(val, &key)
}

/// Convert a CSL-JSON item into a `hayagriva::Entry` forcing its key to `key`.
pub fn csl_json_to_entry_with_key(val: &Value, key: &str) -> Entry {
    let csl_type = str_field(val, "type").unwrap_or("document");
    let has_container_data = has_any_field(
        val,
        &["container-title", "container-title-short", "container-author"],
    );

    let (entry_type, container_type) = map_csl_type(csl_type, has_container_data);

    let mut entry = Entry::new(key, entry_type);

    // Title & short title
    let title_long = str_field(val, "title");
    let title_short = str_field(val, "title-short");
    if let Some(fs) = build_format_string(title_long, title_short) {
        entry.set_title(fs);
    }

    // Authors & editors
    if let Some(authors) = parse_person_list(val.get("author")) {
        entry.set_authors(authors);
    }
    if let Some(editors) = parse_person_list(val.get("editor")) {
        entry.set_editors(editors);
    }

    // Affiliated persons on the entry itself
    let mut affiliated: Vec<PersonsWithRoles> = Vec::new();
    push_affiliated(val, "translator", PersonRole::Translator, &mut affiliated);
    push_affiliated(val, "composer", PersonRole::Composer, &mut affiliated);
    push_affiliated(val, "compiler", PersonRole::Compiler, &mut affiliated);
    push_affiliated(val, "contributor", PersonRole::Collaborator, &mut affiliated);
    push_affiliated(val, "illustrator", PersonRole::Illustrator, &mut affiliated);
    push_affiliated(val, "narrator", PersonRole::Narrator, &mut affiliated);
    push_affiliated(val, "organizer", PersonRole::Organizer, &mut affiliated);
    push_affiliated(val, "performer", PersonRole::CastMember, &mut affiliated);
    push_affiliated(val, "producer", PersonRole::Producer, &mut affiliated);
    push_affiliated(
        val,
        "executive-producer",
        PersonRole::ExecutiveProducer,
        &mut affiliated,
    );
    push_affiliated(val, "script-writer", PersonRole::Writer, &mut affiliated);
    push_affiliated(val, "series-creator", PersonRole::Founder, &mut affiliated);
    if !affiliated.is_empty() {
        entry.set_affiliated(affiliated);
    }

    // Dates
    if let Some(date) = val.get("issued").and_then(parse_csl_date) {
        entry.set_date(date);
    }
    let accessed_date = val.get("accessed").and_then(parse_csl_date);

    // URL (carries accessed date as `visit_date` in Hayagriva)
    if let Some(url_str) = str_field(val, "URL") {
        if let Some(mut qurl) = parse_qualified_url(url_str) {
            qurl.visit_date = accessed_date;
            entry.set_url(qurl);
        }
    }

    // Publisher & publisher-place
    // Note: in Hayagriva's taxonomy, `Legislation` vs `Bill` is distinguished by `publisher.is_some()`.
    let pub_name = str_field(val, "publisher").map(html_to_format_string);
    let pub_place = str_field(val, "publisher-place").map(html_to_format_string);
    if (pub_name.is_some() || pub_place.is_some()) && csl_type != "bill" {
        entry.set_publisher(Publisher::new(pub_name, pub_place));
    }

    // Authority -> organization
    if let Some(auth) = str_field(val, "authority") {
        entry.set_organization(html_to_format_string(auth));
    }

    // Identifiers (Hayagriva reads doi, isbn, issn, pmid, pmcid directly on self)
    if let Some(doi) = str_field(val, "DOI") {
        entry.set_doi(doi.to_owned());
    }
    if let Some(isbn) = str_field(val, "ISBN") {
        entry.set_isbn(isbn.to_owned());
    }
    if let Some(issn) = str_field(val, "ISSN") {
        entry.set_issn(issn.to_owned());
    }
    if let Some(pmid) = str_field(val, "PMID") {
        entry.set_pmid(pmid.to_owned());
    }
    if let Some(pmcid) = str_field(val, "PMCID") {
        entry.set_pmcid(pmcid.to_owned());
    }

    // Number (`serial`) and Version (`version`)
    if let Some(num) = value_to_string(val.get("number")).filter(|s| !s.is_empty()) {
        entry.set_keyed_serial_number("serial", num);
    }
    if let Some(ver) = value_to_string(val.get("version")).filter(|s| !s.is_empty()) {
        entry.set_keyed_serial_number("version", ver);
    }
    if let Some(printing) = value_to_string(val.get("printing-number")).filter(|s| !s.is_empty()) {
        entry.set_keyed_serial_number("printing", printing);
    }

    // Pages & totals
    if let Some(page_str) = value_to_string(val.get("page")).filter(|s| !s.is_empty()) {
        entry.set_page_range(parse_page_ranges(&page_str));
    }
    if let Some(nop) = value_to_string(val.get("number-of-pages")).filter(|s| !s.is_empty()) {
        if let Ok(n) = Numeric::from_str(&nop) {
            entry.set_page_total(n);
        }
    }
    if let Some(nov) = value_to_string(val.get("number-of-volumes")).filter(|s| !s.is_empty()) {
        if let Ok(n) = Numeric::from_str(&nov) {
            entry.set_volume_total(n);
        }
    }

    // Chapter number
    if let Some(ch) = value_to_string(val.get("chapter-number")).filter(|s| !s.is_empty()) {
        entry.set_chapter(parse_maybe_numeric(&ch));
    }

    // Runtime / dimensions
    if let Some(dim) = str_field(val, "dimensions") {
        let rt = Duration::from_str(dim)
            .map(MaybeTyped::Typed)
            .unwrap_or_else(|_| MaybeTyped::String(dim.to_owned()));
        entry.set_runtime(rt);
    }

    // Metadata strings
    if let Some(abs) = str_field(val, "abstract") {
        entry.set_abstract_(html_to_format_string(abs));
    }
    if let Some(note) = str_field(val, "note").or_else(|| str_field(val, "annote")) {
        entry.set_note(html_to_format_string(note));
    }
    if let Some(genre) = str_field(val, "genre") {
        entry.set_genre(html_to_format_string(genre));
    }
    if let Some(archive) = str_field(val, "archive") {
        entry.set_archive(html_to_format_string(archive));
    }
    if let Some(archive_loc) = str_field(val, "archive_location")
        .or_else(|| str_field(val, "archive-location"))
    {
        entry.set_archive_location(html_to_format_string(archive_loc));
    }
    if let Some(call_num) = str_field(val, "call-number") {
        entry.set_call_number(html_to_format_string(call_num));
    }

    // Language (inferred as unic_langid::LanguageIdentifier via serde_json)
    if let Some(lang_str) = str_field(val, "language") {
        let norm = normalize_lang_tag(lang_str);
        if let Ok(lang_id) = serde_json::from_value(Value::String(norm)) {
            entry.set_language(lang_id);
        }
    }

    // Volume, issue, edition
    let vol_val = value_to_string(val.get("volume")).filter(|s| !s.is_empty());
    let issue_val = value_to_string(val.get("issue")).filter(|s| !s.is_empty());
    let edition_val = value_to_string(val.get("edition")).filter(|s| !s.is_empty());

    // Build parent hierarchy
    let mut parents: Vec<Entry> = Vec::new();

    // Collection (series) parent
    let collection_entry = build_collection_parent(val, key);

    if let Some(ctype) = container_type {
        let mut container = Entry::new(key, ctype);

        let ct_long = str_field(val, "container-title");
        let ct_short = str_field(val, "container-title-short");
        if let Some(fs) = build_format_string(ct_long, ct_short) {
            container.set_title(fs);
        }

        if let Some(cauthors) = parse_person_list(val.get("container-author")) {
            container.set_authors(cauthors);
        }

        if let Some(ref v) = vol_val {
            container.set_volume(parse_maybe_numeric(v));
        }
        if let Some(ref iss) = issue_val {
            container.set_issue(parse_maybe_numeric(iss));
        }
        if let Some(ref ed) = edition_val {
            container.set_edition(parse_maybe_numeric(ed));
        }

        // For Proceedings, chair maps to Director on Proceedings/Conference
        if ctype == EntryType::Proceedings {
            if let Some(chairs) = parse_person_list(val.get("chair")) {
                container.set_affiliated(vec![PersonsWithRoles::new(chairs, PersonRole::Director)]);
            }
        }

        // For Audio/Video containers, director maps to Director on Audio/Video parent
        if matches!(ctype, EntryType::Video | EntryType::Audio) {
            let mut c_aff = Vec::new();
            push_affiliated(val, "director", PersonRole::Director, &mut c_aff);
            if !c_aff.is_empty() {
                container.set_affiliated(c_aff);
            }
        }

        // Attach collection under container so `entry.get_collection()` resolves through it
        if let Some(coll) = collection_entry {
            container.set_parents(vec![coll]);
        }

        parents.push(container);
    } else {
        // No container: volume, issue, edition go directly on self
        if let Some(ref v) = vol_val {
            entry.set_volume(parse_maybe_numeric(v));
        }
        if let Some(ref iss) = issue_val {
            entry.set_issue(parse_maybe_numeric(iss));
        }
        if let Some(ref ed) = edition_val {
            entry.set_edition(parse_maybe_numeric(ed));
        }

        if let Some(coll) = collection_entry {
            parents.push(coll);
        }
    }

    // Event / Conference parent (for event-title, event, event-place, event-date, chair)
    let event_title = str_field(val, "event-title").or_else(|| str_field(val, "event"));
    let event_place = str_field(val, "event-place");
    let event_date = val.get("event-date").and_then(parse_csl_date);
    let chairs = if container_type != Some(EntryType::Proceedings) {
        parse_person_list(val.get("chair"))
    } else {
        None
    };
    if event_title.is_some() || event_place.is_some() || event_date.is_some() || chairs.is_some() {
        let mut conf = Entry::new(key, EntryType::Conference);
        if let Some(et) = event_title {
            conf.set_title(html_to_format_string(et));
        }
        if let Some(ep) = event_place {
            conf.set_location(html_to_format_string(ep));
        }
        if let Some(ed) = event_date {
            conf.set_date(ed);
        }
        if let Some(ch) = chairs {
            conf.set_affiliated(vec![PersonsWithRoles::new(ch, PersonRole::Director)]);
        }
        parents.push(conf);
    }

    // Curator -> Exhibition parent
    if let Some(curators) = parse_person_list(val.get("curator")) {
        let mut exh = Entry::new(key, EntryType::Exhibition);
        exh.set_affiliated(vec![PersonsWithRoles::new(
            curators,
            PersonRole::Organizer,
        )]);
        parents.push(exh);
    }

    // Director on motion_picture / song (note: Hayagriva checks `self.parents().is_empty()` for
    // MotionPicture/Song, so only attach a Video/Audio parent if it wasn't an unparented film/song,
    // OR attach director to self's affiliated list as best effort).
    if let Some(directors) = parse_person_list(val.get("director")) {
        if !matches!(container_type, Some(EntryType::Video | EntryType::Audio))
            && !matches!(entry_type, EntryType::Video | EntryType::Audio)
        {
            let mut media = Entry::new(key, EntryType::Video);
            media.set_affiliated(vec![PersonsWithRoles::new(
                directors,
                PersonRole::Director,
            )]);
            parents.push(media);
        }
    }

    // Source -> Repository parent (only when it won't interfere with Video/Audio parentless check)
    if let Some(src) = str_field(val, "source") {
        if !matches!(entry_type, EntryType::Video | EntryType::Audio) {
            let mut repo = Entry::new(key, EntryType::Repository);
            repo.set_title(html_to_format_string(src));
            parents.push(repo);
        }
    }

    // Original work parent (`original-title`, `original-date`, `original-publisher`, etc.)
    let orig_title = str_field(val, "original-title");
    let orig_pub = str_field(val, "original-publisher").map(html_to_format_string);
    let orig_place = str_field(val, "original-publisher-place").map(html_to_format_string);
    let orig_date = val.get("original-date").and_then(parse_csl_date);
    let orig_authors = parse_person_list(val.get("original-author"));
    if orig_title.is_some()
        || orig_pub.is_some()
        || orig_place.is_some()
        || orig_date.is_some()
        || orig_authors.is_some()
    {
        if !matches!(entry_type, EntryType::Video | EntryType::Audio) {
            let mut orig = Entry::new(key, EntryType::Original);
            if let Some(t) = orig_title {
                orig.set_title(html_to_format_string(t));
            }
            if orig_pub.is_some() || orig_place.is_some() {
                orig.set_publisher(Publisher::new(orig_pub, orig_place));
            }
            if let Some(d) = orig_date {
                orig.set_date(d);
            }
            if let Some(a) = orig_authors {
                orig.set_authors(a);
            }
            parents.push(orig);
        }
    }

    if !parents.is_empty() {
        entry.set_parents(parents);
    }

    entry
}

fn map_csl_type(csl_type: &str, has_container: bool) -> (EntryType, Option<EntryType>) {
    match csl_type {
        // Journal & magazine articles -> Article > Periodical (always need Periodical parent)
        "article-journal" | "article-magazine" => (EntryType::Article, Some(EntryType::Periodical)),
        // Newspaper article -> Article > Newspaper
        "article-newspaper" => (EntryType::Article, Some(EntryType::Newspaper)),
        // Conference paper -> Article > Proceedings
        "paper-conference" => (EntryType::Article, Some(EntryType::Proceedings)),
        // Preprint / generic article
        "article" => {
            if has_container {
                (EntryType::Article, Some(EntryType::Periodical))
            } else {
                (EntryType::Article, None)
            }
        }
        // Book & edited collection
        "book" | "classic" => (EntryType::Book, None),
        "collection" => (EntryType::Anthology, None),
        "periodical" => (EntryType::Periodical, None),
        // Chapter -> Chapter > Book (always need Book parent for Kind::Chapter)
        "chapter" => (EntryType::Chapter, Some(EntryType::Book)),
        // Encyclopedia / dictionary entry -> Anthos > Reference (matches Kind::EntryEncyclopedia AND get_container)
        "entry-encyclopedia" | "entry-dictionary" => {
            (EntryType::Anthos, Some(EntryType::Reference))
        }
        "entry" => {
            if has_container {
                (EntryType::Anthos, Some(EntryType::Reference))
            } else {
                (EntryType::Entry, None)
            }
        }
        // Reports, theses, manuscripts
        "report" => (
            EntryType::Report,
            if has_container {
                Some(EntryType::Book)
            } else {
                None
            },
        ),
        "thesis" => (EntryType::Thesis, None),
        "manuscript" => (EntryType::Manuscript, None),
        // Web & blog & posts
        "webpage" => (
            EntryType::Web,
            if has_container {
                Some(EntryType::Web)
            } else {
                None
            },
        ),
        "post-weblog" => (EntryType::Article, Some(EntryType::Blog)),
        "post" => (
            EntryType::Post,
            if has_container {
                Some(EntryType::Web)
            } else {
                None
            },
        ),
        // Legal & patent
        "legislation" | "bill" => (EntryType::Legislation, None),
        "legal_case" => (
            EntryType::Case,
            if has_container {
                Some(EntryType::Book)
            } else {
                None
            },
        ),
        "patent" => (EntryType::Patent, None),
        // Software -> Repository (matches Kind::Software and resolves Version)
        "software" => (EntryType::Repository, None),
        // Audio / Video / Broadcast
        "motion_picture" => (
            EntryType::Video,
            if has_container {
                Some(EntryType::Video)
            } else {
                None
            },
        ),
        "song" => (
            EntryType::Audio,
            if has_container {
                Some(EntryType::Audio)
            } else {
                None
            },
        ),
        "broadcast" => (EntryType::Video, Some(EntryType::Video)),
        // Visual & events
        "figure" => (EntryType::Artwork, Some(EntryType::Article)),
        "graphic" | "map" => (EntryType::Artwork, None),
        "event" => (EntryType::Exhibition, None),
        "performance" => (EntryType::Performance, None),
        // Misc / fallback types (`dataset`, `speech`, `personal_communication`, `document`, etc.)
        _ => (
            EntryType::Misc,
            if has_container {
                Some(EntryType::Book)
            } else {
                None
            },
        ),
    }
}

fn build_collection_parent(val: &Value, key: &str) -> Option<Entry> {
    let title = str_field(val, "collection-title");
    let number = value_to_string(val.get("collection-number")).filter(|s| !s.is_empty());
    let editors = parse_person_list(val.get("collection-editor"));

    if title.is_none() && number.is_none() && editors.is_none() {
        return None;
    }

    let mut coll = Entry::new(key, EntryType::Anthology);
    if let Some(t) = title {
        coll.set_title(html_to_format_string(t));
    }
    if let Some(n) = number {
        coll.set_volume(parse_maybe_numeric(&n));
    }
    if let Some(eds) = editors {
        coll.set_editors(eds);
    }
    Some(coll)
}

fn push_affiliated(
    val: &Value,
    field: &str,
    role: PersonRole,
    out: &mut Vec<PersonsWithRoles>,
) {
    if let Some(names) = parse_person_list(val.get(field)) {
        out.push(PersonsWithRoles::new(names, role));
    }
}

fn str_field<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn has_any_field(val: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| match val.get(*k) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Number(_)) => true,
        _ => false,
    })
}

fn value_to_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_owned())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_maybe_numeric(s: &str) -> MaybeTyped<Numeric> {
    match Numeric::from_str(s.trim()) {
        Ok(n) => MaybeTyped::Typed(n),
        Err(_) => MaybeTyped::String(s.trim().to_owned()),
    }
}

fn parse_page_ranges(s: &str) -> MaybeTyped<PageRanges> {
    let trimmed = s.trim();
    // Normalize LaTeX `--` and em-dash `—` to hyphen/en-dash for Hayagriva's parser.
    let normalized = trimmed.replace("--", "-").replace('—', "–");
    match PageRanges::from_str(&normalized) {
        Ok(r) => MaybeTyped::Typed(r),
        Err(_) => MaybeTyped::String(trimmed.to_owned()),
    }
}

fn parse_qualified_url(raw: &str) -> Option<QualifiedUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if crate::render::is_safe_link_scheme(trimmed) {
        if let Ok(q) = QualifiedUrl::from_str(trimmed) {
            return Some(q);
        }
    }
    // Scheme-less input (`example.org/x`) gets https; any other explicit scheme
    // (`javascript:`, `data:`, `file:` ...) is rejected.
    let has_other_scheme = trimmed
        .split(['/', '?', '#'])
        .next()
        .is_some_and(|h| h.contains(':') && !h.contains('.') || h.contains("://"))
        || trimmed.contains("://");
    if !has_other_scheme {
        let with_scheme = format!("https://{trimmed}");
        if let Ok(q) = QualifiedUrl::from_str(&with_scheme) {
            return Some(q);
        }
    }
    None
}

fn normalize_lang_tag(raw: &str) -> String {
    let cleaned = raw.trim().replace('_', "-");
    // Handle common full language names users enter in Zotero.
    match cleaned.to_ascii_lowercase().as_str() {
        "english" => "en-US".to_owned(),
        "german" | "deutsch" => "de-DE".to_owned(),
        "french" | "français" | "francais" => "fr-FR".to_owned(),
        "spanish" | "español" | "espanol" => "es-ES".to_owned(),
        "italian" | "italiano" => "it-IT".to_owned(),
        "portuguese" | "português" => "pt-PT".to_owned(),
        "dutch" | "nederlands" => "nl-NL".to_owned(),
        "chinese" => "zh-CN".to_owned(),
        "japanese" => "ja-JP".to_owned(),
        "korean" => "ko-KR".to_owned(),
        "russian" => "ru-RU".to_owned(),
        _ => cleaned,
    }
}

// ---- Persons ----------------------------------------------------------------

fn parse_person_list(val: Option<&Value>) -> Option<Vec<Person>> {
    let arr = val?.as_array()?;
    let people: Vec<Person> = arr.iter().filter_map(parse_csl_person).collect();
    if people.is_empty() {
        None
    } else {
        Some(people)
    }
}

pub fn parse_csl_person(val: &Value) -> Option<Person> {
    let obj = val.as_object()?;

    // Institutional / literal author
    if let Some(lit) = obj
        .get("literal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(Person {
            name: decode_html_entities(lit),
            given_name: None,
            prefix: None,
            suffix: None,
            alias: None,
        });
    }

    let family = obj
        .get("family")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(decode_html_entities);
    let given = obj
        .get("given")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(decode_html_entities);
    let ndp = obj
        .get("non-dropping-particle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(decode_html_entities);
    let dp = obj
        .get("dropping-particle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(decode_html_entities);
    let suffix = obj
        .get("suffix")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(decode_html_entities);

    match (family, given) {
        (None, None) => None,
        (None, Some(g)) => Some(Person {
            name: g,
            given_name: None,
            prefix: dp,
            suffix,
            alias: None,
        }),
        (Some(fam), None) => {
            let name = match ndp {
                Some(p) => format!("{p} {fam}"),
                None => fam,
            };
            Some(Person {
                name,
                given_name: None,
                prefix: dp,
                suffix,
                alias: None,
            })
        }
        (Some(fam), Some(giv)) => {
            if ndp.is_none() && dp.is_none() {
                // Delegate to Hayagriva's particle splitting (e.g. "van Gogh") when particles
                // aren't explicitly separated.
                if let Ok(mut p) = Person::from_strings(vec![fam.as_str(), giv.as_str()]) {
                    p.suffix = suffix;
                    return Some(p);
                }
            }
            let name = match ndp {
                Some(p) => format!("{p} {fam}"),
                None => fam,
            };
            Some(Person {
                name,
                given_name: Some(giv),
                prefix: dp,
                suffix,
                alias: None,
            })
        }
    }
}

// ---- Dates ------------------------------------------------------------------

pub fn parse_csl_date(val: &Value) -> Option<Date> {
    let obj = val.as_object()?;

    let approximate = match obj.get("circa") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => {
            let t = s.trim();
            !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
        }
        _ => false,
    };

    let explicit_season = obj.get("season").and_then(parse_season_value);

    // 1. Standard CSL `date-parts: [[year, month?, day?], ...]`
    if let Some(parts_outer) = obj.get("date-parts").and_then(Value::as_array) {
        if let Some(first) = parts_outer.first().and_then(Value::as_array) {
            if let Some(raw_year) = first.first().and_then(json_to_i32) {
                // In CSL-JSON, year -1 is 1 BCE; in Hayagriva, year 0 is 1 BCE.
                let year = if raw_year < 0 { raw_year + 1 } else { raw_year };
                let mut month: Option<u8> = None;
                let mut day: Option<u8> = None;
                let mut season = explicit_season;

                if let Some(m) = first.get(1).and_then(json_to_i32) {
                    if (1..=12).contains(&m) {
                        month = Some((m - 1) as u8);
                        if let Some(d) = first.get(2).and_then(json_to_i32) {
                            if (1..=31).contains(&d) {
                                day = Some((d - 1) as u8);
                            }
                        }
                    } else if (21..=24).contains(&m) && season.is_none() {
                        // EDTF seasons 21..=24 -> CSL seasons 1..=4
                        season = Season::try_from_csl_number((m - 20) as u8).ok();
                    }
                }

                return Some(Date {
                    year,
                    month,
                    day,
                    approximate,
                    season,
                });
            }
        }
    }

    // 2. `raw` or `literal` fallback
    let raw_str = obj
        .get("raw")
        .or_else(|| obj.get("literal"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    parse_date_string(raw_str, approximate, explicit_season)
}

fn json_to_i32(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n.as_i64().and_then(|x| i32::try_from(x).ok()),
        Value::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn parse_season_value(v: &Value) -> Option<Season> {
    match v {
        Value::Number(n) => {
            let num = u8::try_from(n.as_u64()?).ok()?;
            if (1..=4).contains(&num) {
                Season::try_from_csl_number(num).ok()
            } else if (21..=24).contains(&num) {
                Season::try_from_csl_number(num - 20).ok()
            } else {
                None
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if let Ok(num) = t.parse::<u8>() {
                if (1..=4).contains(&num) {
                    return Season::try_from_csl_number(num).ok();
                } else if (21..=24).contains(&num) {
                    return Season::try_from_csl_number(num - 20).ok();
                }
            }
            match t.to_ascii_lowercase().as_str() {
                "spring" => Some(Season::Spring),
                "summer" => Some(Season::Summer),
                "autumn" | "fall" => Some(Season::Autumn),
                "winter" => Some(Season::Winter),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parse an ISO-like date, rejecting strings whose leading number is not a 4-digit year
/// (so a stray `3` or `12` fragment is never read as the year 3 / 12).
fn date_from_iso(s: &str) -> Option<Date> {
    let body = s.strip_prefix('-').unwrap_or(s);
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if digits != 4 {
        return None;
    }
    Date::from_str(s).ok()
}

fn parse_date_string(raw: &str, approximate: bool, explicit_season: Option<Season>) -> Option<Date> {
    // Direct ISO parsing via Hayagriva (`YYYY-MM-DD`, `YYYY-MM`, `YYYY`)
    if let Some(mut d) = date_from_iso(raw) {
        d.approximate |= approximate;
        if d.season.is_none() {
            d.season = explicit_season;
        }
        return Some(d);
    }

    // Handle range like "2019-2020" or "2019/2020" -> take start date
    for sep in ['–', '—', '/'] {
        if let Some((a, _)) = raw.split_once(sep) {
            if let Some(mut d) = date_from_iso(a.trim()) {
                d.approximate |= approximate;
                if d.season.is_none() {
                    d.season = explicit_season;
                }
                return Some(d);
            }
        }
    }

    // Extract season + 4-digit year (e.g. "Spring 2020")
    let lower = raw.to_ascii_lowercase();
    let season = explicit_season.or_else(|| {
        if lower.contains("spring") {
            Some(Season::Spring)
        } else if lower.contains("summer") {
            Some(Season::Summer)
        } else if lower.contains("autumn") || lower.contains("fall") {
            Some(Season::Autumn)
        } else if lower.contains("winter") {
            Some(Season::Winter)
        } else {
            None
        }
    });

    // Extract month name if present
    let month = parse_month_in_text(&lower);

    // Find a 4-digit year
    let year = find_4digit_year(raw)?;

    Some(Date {
        year,
        month,
        day: None,
        approximate,
        season: if month.is_some() { None } else { season },
    })
}

fn parse_month_in_text(lower: &str) -> Option<u8> {
    const MONTHS: [(&str, u8); 12] = [
        ("jan", 0),
        ("feb", 1),
        ("mar", 2),
        ("apr", 3),
        ("may", 4),
        ("jun", 5),
        ("jul", 6),
        ("aug", 7),
        ("sep", 8),
        ("oct", 9),
        ("nov", 10),
        ("dec", 11),
    ];
    for word in lower.split(|c: char| !c.is_ascii_alphabetic()) {
        if word.len() >= 3 {
            let prefix = &word[..3];
            for (m, idx) in MONTHS {
                if prefix == m {
                    return Some(idx);
                }
            }
        }
    }
    None
}

fn find_4digit_year(s: &str) -> Option<i32> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].iter().all(u8::is_ascii_digit) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if prev_ok && next_ok {
                if let Ok(y) = s[i..i + 4].parse::<i32>() {
                    return Some(y);
                }
            }
        }
        i += 1;
    }
    None
}

// ---- Inline HTML -> FormatString / ChunkedString ----------------------------

fn build_format_string(long: Option<&str>, short: Option<&str>) -> Option<FormatString> {
    match (long, short) {
        (Some(l), Some(s)) => Some(FormatString {
            value: html_to_chunked_string(l),
            short: Some(Box::new(html_to_chunked_string(s))),
        }),
        (Some(l), None) => Some(FormatString {
            value: html_to_chunked_string(l),
            short: None,
        }),
        (None, Some(s)) => {
            let cs = html_to_chunked_string(s);
            Some(FormatString {
                value: cs.clone(),
                short: Some(Box::new(cs)),
            })
        }
        (None, None) => None,
    }
}

pub fn html_to_format_string(s: &str) -> FormatString {
    FormatString {
        value: html_to_chunked_string(s),
        short: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InlineTag {
    Italic,
    Bold,
    Sup,
    Sub,
    SmallCaps,
    NoCase,
    Other,
}

impl InlineTag {
    fn open_marker(self) -> Option<char> {
        match self {
            Self::Italic => Some(MARK_ITALIC_OPEN),
            Self::Bold => Some(MARK_BOLD_OPEN),
            Self::Sup => Some(MARK_SUP_OPEN),
            Self::Sub => Some(MARK_SUB_OPEN),
            Self::SmallCaps => Some(MARK_SC_OPEN),
            Self::NoCase | Self::Other => None,
        }
    }

    fn close_marker(self) -> Option<char> {
        match self {
            Self::Italic => Some(MARK_ITALIC_CLOSE),
            Self::Bold => Some(MARK_BOLD_CLOSE),
            Self::Sup => Some(MARK_SUP_CLOSE),
            Self::Sub => Some(MARK_SUB_CLOSE),
            Self::SmallCaps => Some(MARK_SC_CLOSE),
            Self::NoCase | Self::Other => None,
        }
    }

    fn is_verbatim(self) -> bool {
        matches!(
            self,
            Self::NoCase | Self::Italic | Self::Bold | Self::Sup | Self::Sub | Self::SmallCaps
        )
    }
}

/// Parse CSL-JSON inline HTML (e.g. `<i>`, `<em>`, `<b>`, `<strong>`, `<sup>`, `<sub>`,
/// `<span style="font-variant:small-caps">`, `<span class="nocase">`) and HTML entities
/// into a `ChunkedString` without interpreting `{`, `}`, `$`, `\` as Hayagriva control chars.
pub fn html_to_chunked_string(input: &str) -> ChunkedString {
    // Strip our private-use sentinel characters so user text cannot forge formatting.
    let cleaned: String;
    let input = if input.chars().any(is_inline_marker) {
        cleaned = input.chars().filter(|c| !is_inline_marker(*c)).collect();
        cleaned.as_str()
    } else {
        input
    };

    // Fast path: no HTML tags or entities
    if !input.contains('<') && !input.contains('&') {
        let mut cs = ChunkedString::new();
        cs.push_str(input, ChunkKind::Normal);
        return cs;
    }

    let mut cs = ChunkedString::new();
    let mut stack: Vec<(String, InlineTag)> = Vec::new();
    let mut verbatim_depth: usize = 0;
    let mut rest = input;

    let kind = |verbatim_depth: usize| -> ChunkKind {
        if verbatim_depth > 0 {
            ChunkKind::Verbatim
        } else {
            ChunkKind::Normal
        }
    };

    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                let text = decode_html_entities(&rest[..lt]);
                if !text.is_empty() {
                    cs.push_str(&text, kind(verbatim_depth));
                }
            }
            rest = &rest[lt..];

            let bytes = rest.as_bytes();
            let looks_like_tag = bytes.len() >= 2
                && (bytes[1].is_ascii_alphabetic() || bytes[1] == b'/');
            if looks_like_tag {
                if let Some(gt) = rest.find('>') {
                    if let Some((closing, name, attrs, self_closing)) =
                        parse_known_tag(&rest[1..gt])
                    {
                        rest = &rest[gt + 1..];
                        if closing {
                            if let Some(pos) = stack.iter().rposition(|(n, _)| *n == name) {
                                // Close everything above `pos` too, keeping markers balanced.
                                while stack.len() > pos {
                                    let (_, tag) = stack.pop().expect("len > pos");
                                    if tag.is_verbatim() {
                                        verbatim_depth -= 1;
                                    }
                                    if let Some(m) = tag.close_marker() {
                                        cs.push_char(m, kind(verbatim_depth));
                                    }
                                }
                            }
                        } else if !self_closing && stack.len() < MAX_TAG_DEPTH {
                            let tag = classify_open_tag(&name, attrs);
                            if let Some(m) = tag.open_marker() {
                                cs.push_char(m, kind(verbatim_depth));
                            }
                            if tag.is_verbatim() {
                                verbatim_depth += 1;
                            }
                            stack.push((name, tag));
                        }
                        continue;
                    }
                }
            }

            // Not a recognised tag: treat the literal `<` as text.
            cs.push_char('<', kind(verbatim_depth));
            rest = &rest[1..];
        } else {
            let text = decode_html_entities(rest);
            if !text.is_empty() {
                cs.push_str(&text, kind(verbatim_depth));
            }
            break;
        }
    }

    // Close any unclosed inline tags cleanly.
    while let Some((_, tag)) = stack.pop() {
        if let Some(m) = tag.close_marker() {
            cs.push_char(m, ChunkKind::Normal);
        }
    }

    cs
}

/// Maximum nesting of inline tags honoured; deeper tags are dropped (their text is kept).
const MAX_TAG_DEPTH: usize = 64;

/// A recognised inline tag: `(is_closing, lowercase name, attributes, self_closing)`.
fn parse_known_tag(tag_raw: &str) -> Option<(bool, String, &str, bool)> {
    let trimmed = tag_raw.trim();
    let (closing, body) = match trimmed.strip_prefix('/') {
        Some(b) => (true, b.trim()),
        None => (false, trimmed),
    };
    let self_closing = !closing && body.ends_with('/');
    let body = body.trim_end_matches('/').trim();
    let (name_raw, attrs) = match body.find(char::is_whitespace) {
        Some(idx) => (&body[..idx], body[idx..].trim()),
        None => (body, ""),
    };
    let name = name_raw.to_ascii_lowercase();
    match name.as_str() {
        // Plain formatting tags carry no attributes (`A<b and C>d` is text, not a tag).
        "i" | "b" | "em" | "strong" | "sup" | "sub" | "sc" if attrs.is_empty() => {
            Some((closing, name, attrs, self_closing))
        }
        "span" if closing && attrs.is_empty() => Some((true, name, attrs, false)),
        "span" if !closing && (attrs.is_empty() || attrs.contains('=')) => {
            Some((false, name, attrs, self_closing))
        }
        _ => None,
    }
}

fn classify_open_tag(name: &str, attrs: &str) -> InlineTag {
    match name {
        "i" | "em" => InlineTag::Italic,
        "b" | "strong" => InlineTag::Bold,
        "sup" => InlineTag::Sup,
        "sub" => InlineTag::Sub,
        "sc" => InlineTag::SmallCaps,
        "span" => {
            let lower = attrs.to_ascii_lowercase();
            if lower.contains("small-caps") {
                InlineTag::SmallCaps
            } else if lower.contains("nocase") {
                InlineTag::NoCase
            } else if lower.contains("font-style") && lower.contains("italic") {
                InlineTag::Italic
            } else if lower.contains("font-weight") && lower.contains("bold") {
                InlineTag::Bold
            } else {
                InlineTag::Other
            }
        }
        _ => InlineTag::Other,
    }
}

/// Decode standard HTML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&nbsp;`,
/// `&ndash;`, `&mdash;`, `&#NNN;`, `&#xHHH;`).
pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }

    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(semi) = rest[1..].find(';') {
            let semi = semi + 1;
            if semi <= 12 {
                let ent = &rest[1..semi];
                if let Some(decoded) = decode_single_entity(ent) {
                    out.push_str(&decoded);
                    rest = &rest[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(ent: &str) -> Option<String> {
    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
        let cp = u32::from_str_radix(hex, 16).ok()?;
        let ch = char::from_u32(cp).filter(|c| !is_inline_marker(*c))?;
        return Some(ch.to_string());
    }
    if let Some(dec) = ent.strip_prefix('#') {
        let cp = dec.parse::<u32>().ok()?;
        let ch = char::from_u32(cp).filter(|c| !is_inline_marker(*c))?;
        return Some(ch.to_string());
    }
    match ent.to_ascii_lowercase().as_str() {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some("\u{00A0}".to_owned()),
        "ndash" => Some("\u{2013}".to_owned()),
        "mdash" => Some("\u{2014}".to_owned()),
        "lsquo" => Some("\u{2018}".to_owned()),
        "rsquo" => Some("\u{2019}".to_owned()),
        "ldquo" => Some("\u{201C}".to_owned()),
        "rdquo" => Some("\u{201D}".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod review_fix_tests {
    use super::*;
    use serde_json::json;

    fn text_of(cs: &ChunkedString) -> String {
        cs.0.iter().map(|c| c.value.as_str()).collect()
    }

    #[test]
    fn unknown_tags_survive_as_text() {
        assert_eq!(text_of(&html_to_chunked_string("A<b and C>d")), "A<b and C>d");
        assert_eq!(text_of(&html_to_chunked_string("x <foo>y</foo>")), "x <foo>y</foo>");
    }

    #[test]
    fn known_tags_become_markers() {
        let t = text_of(&html_to_chunked_string("a <i>b</i>"));
        assert_eq!(t, format!("a {MARK_ITALIC_OPEN}b{MARK_ITALIC_CLOSE}"));
    }

    #[test]
    fn sentinel_chars_are_stripped_and_entities_rejected() {
        let t = text_of(&html_to_chunked_string("a\u{E010}b &#xE011; &#57360;c"));
        assert!(!t.chars().any(is_inline_marker), "{t:?}");
        assert_eq!(decode_single_entity("#xE010"), None);
        assert_eq!(decode_single_entity("#57361"), None);
    }

    #[test]
    fn deep_nesting_is_capped_without_panic() {
        let s = "<i>".repeat(10_000) + "x" + &"</i>".repeat(10_000);
        let t = text_of(&html_to_chunked_string(&s));
        assert!(t.contains('x'));
    }

    #[test]
    fn season_out_of_range_is_none() {
        assert!(parse_season_value(&json!(257)).is_none());
        assert!(parse_season_value(&json!(2)).is_some());
    }

    #[test]
    fn short_fragments_are_not_years() {
        assert!(parse_date_string("3/4/2020", false, None).map(|d| d.year) != Some(3));
        assert!(date_from_iso("12").is_none());
        assert_eq!(date_from_iso("2019").map(|d| d.year), Some(2019));
    }

    #[test]
    fn unsafe_urls_rejected() {
        assert!(parse_qualified_url("javascript:alert(1)").is_none());
        assert!(parse_qualified_url("https://example.org/a").is_some());
    }
}
