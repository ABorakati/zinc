//! Pure-Rust scholarly metadata extractors for web pages:
//! - Schema.org JSON-LD (`<script type="application/ld+json">`)
//! - COinS / OpenURL KEV (`<span class="Z3988" title="...">`)
//! - URL / link identifier extraction (DOI, arXiv, PMID, PMCID)
//! - Layered merging into Zotero item JSON (`HighWire/DC/OG > JSON-LD > COinS > URL`)
//!
//! Zero-JS and `wasm32`-compatible: used both by `extract_embedded_metadata_fallback`
//! and as a fast path for `Zotero.loadTranslator` delegation.

use serde_json::{Map, Value, json};

/// Extracts scholarly metadata from `<script type="application/ld+json">` blocks in `html`.
///
/// Handles single objects, top-level arrays, and `@graph` arrays, preferring the richest
/// scholarly/article/book/creative-work node over generic `WebSite`/`Organization`/`BreadcrumbList`
/// nodes.
pub fn extract_json_ld_metadata(url: &str, html: &str) -> Option<Value> {
    let blocks = extract_json_ld_blocks(html);
    if blocks.is_empty() {
        return None;
    }

    let mut candidates: Vec<&Map<String, Value>> = Vec::new();
    let parsed_blocks: Vec<Value> = blocks
        .into_iter()
        .filter_map(|raw| parse_json_ld_relaxed(&raw))
        .collect();

    for val in &parsed_blocks {
        collect_json_ld_objects(val, &mut candidates);
    }

    // Score candidates so ScholarlyArticle / Book / NewsArticle win over WebSite / BreadcrumbList.
    let best = candidates
        .into_iter()
        .filter_map(|obj| {
            let score = score_json_ld_object(obj);
            if score > 0 { Some((score, obj)) } else { None }
        })
        .max_by_key(|(score, _)| *score)?
        .1;

    json_ld_object_to_zotero_item(best, url)
}

/// Extracts scholarly metadata from the first COinS `<span class="Z3988" title="...">` in `html`.
pub fn extract_coins_metadata(url: &str, html: &str) -> Option<Value> {
    let kevs = extract_coins_titles(html);
    for kev in kevs {
        if let Some(mut item) = parse_context_object_kev(&kev) {
            if let Some(obj) = item.as_object_mut() {
                if !obj.contains_key("url") && !url.trim().is_empty() {
                    obj.insert("url".to_owned(), json!(url.trim()));
                }
            }
            return Some(item);
        }
    }
    None
}

/// Parses an OpenURL 1.0 ContextObject KEV string (as found in COinS `<span class="Z3988" title="...">`)
/// into a Zotero item JSON object.
pub fn parse_context_object_kev(kev: &str) -> Option<Value> {
    let pairs = parse_query_pairs(kev);
    if pairs.is_empty() {
        return None;
    }

    let get_first = |keys: &[&str]| -> Option<String> {
        for &k in keys {
            if let Some((_, v)) = pairs
                .iter()
                .find(|(pk, pv)| pk.eq_ignore_ascii_case(k) && !pv.trim().is_empty())
            {
                return Some(collapse_ws(v));
            }
        }
        None
    };

    let get_all = |keys: &[&str]| -> Vec<String> {
        pairs
            .iter()
            .filter(|(pk, pv)| {
                !pv.trim().is_empty() && keys.iter().any(|k| pk.eq_ignore_ascii_case(k))
            })
            .map(|(_, pv)| collapse_ws(pv))
            .collect()
    };

    let fmt = get_first(&["rft_val_fmt"]).unwrap_or_default().to_ascii_lowercase();
    let genre = get_first(&["rft.genre"]).unwrap_or_default().to_ascii_lowercase();

    let item_type = if genre == "article" || genre == "journal" || fmt.contains("fmt:kev:mtx:journal") {
        if genre == "proceeding" || genre == "conference" {
            "conferencePaper"
        } else if genre == "preprint" {
            "preprint"
        } else {
            "journalArticle"
        }
    } else if genre == "bookitem" || genre == "chapter" {
        "bookSection"
    } else if genre == "book" || fmt.contains("fmt:kev:mtx:book") {
        "book"
    } else if genre == "proceeding" || genre == "conference" {
        "conferencePaper"
    } else if genre == "report" {
        "report"
    } else if genre == "dissertation" || fmt.contains("fmt:kev:mtx:dissertation") {
        "thesis"
    } else if fmt.contains("fmt:kev:mtx:patent") {
        "patent"
    } else if get_first(&["rft.jtitle", "rft.stitle"]).is_some() {
        "journalArticle"
    } else if get_first(&["rft.btitle"]).is_some() {
        "book"
    } else {
        "journalArticle"
    };

    let title = if item_type == "book" {
        get_first(&["rft.btitle", "rft.title", "rft.atitle"])
    } else {
        get_first(&["rft.atitle", "rft.title", "rft.btitle"])
    };

    let has_any_bib_signal = title.is_some()
        || get_first(&[
            "rft.jtitle",
            "rft.stitle",
            "rft.btitle",
            "rft.aulast",
            "rft.au",
            "rft.aucorp",
            "rft.volume",
            "rft.spage",
            "rft.pages",
            "rft.issn",
            "rft.isbn",
            "rft_id",
        ])
        .is_some();
    if !has_any_bib_signal {
        return None;
    }

    let mut item = Map::new();
    item.insert("itemType".to_owned(), json!(item_type));
    if let Some(t) = title {
        item.insert("title".to_owned(), json!(t));
    }

    // Creators: prefer explicit aulast/aufirst/auinit for first author, plus all `rft.au`.
    let mut creators = Vec::new();
    let aulast = get_first(&["rft.aulast"]);
    let aufirst = get_first(&["rft.aufirst", "rft.auinit", "rft.auinit1"]);
    if let Some(last) = aulast {
        creators.push(json!({
            "creatorType": "author",
            "firstName": aufirst.unwrap_or_default(),
            "lastName": last,
        }));
    }
    for au in get_all(&["rft.au", "rft.creator"]) {
        let parsed = parse_person_name(&au, "author");
        let parsed_last = parsed
            .get("lastName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let parsed_first = parsed
            .get("firstName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        // Avoid duplicating the first author only when both family and given names match
        // (or one omits given name while sharing the exact same lastName).
        let dup = !parsed_last.is_empty()
            && creators.iter().any(|existing| {
                let ex_last = existing
                    .get("lastName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let ex_first = existing
                    .get("firstName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                ex_last == parsed_last
                    && (ex_first == parsed_first
                        || ex_first.is_empty()
                        || parsed_first.is_empty())
            });
        if !dup {
            creators.push(parsed);
        }
    }
    if creators.is_empty() {
        if let Some(corp) = get_first(&["rft.aucorp"]) {
            creators.push(json!({ "creatorType": "author", "name": corp }));
        }
    }
    item.insert("creators".to_owned(), Value::Array(creators));

    if item_type == "bookSection" {
        if let Some(bt) = get_first(&["rft.btitle"]) {
            item.insert("bookTitle".to_owned(), json!(bt));
        }
    } else if item_type == "conferencePaper" {
        if let Some(pt) = get_first(&["rft.jtitle", "rft.btitle"]) {
            item.insert("proceedingsTitle".to_owned(), json!(pt));
        }
    } else if item_type != "book" {
        if let Some(jt) = get_first(&["rft.jtitle", "rft.stitle"]) {
            item.insert("publicationTitle".to_owned(), json!(jt));
        }
    }
    if let Some(st) = get_first(&["rft.stitle"]) {
        if item_type == "journalArticle" && item.get("publicationTitle").and_then(Value::as_str) != Some(st.as_str()) {
            item.insert("journalAbbreviation".to_owned(), json!(st));
        }
    }

    if let Some(date) = get_first(&["rft.date"]) {
        item.insert("date".to_owned(), json!(date));
    }
    if let Some(vol) = get_first(&["rft.volume"]) {
        item.insert("volume".to_owned(), json!(vol));
    }
    if let Some(issue) = get_first(&["rft.issue"]) {
        item.insert("issue".to_owned(), json!(issue));
    }
    if let Some(pages) = get_first(&["rft.pages"]) {
        item.insert("pages".to_owned(), json!(pages));
    } else if let Some(sp) = get_first(&["rft.spage"]) {
        let pages = match get_first(&["rft.epage"]) {
            Some(ep) if ep != sp => format!("{sp}-{ep}"),
            _ => sp,
        };
        item.insert("pages".to_owned(), json!(pages));
    }
    if let Some(issn) = get_first(&["rft.issn", "rft.eissn"]) {
        item.insert("ISSN".to_owned(), json!(issn));
    }
    if let Some(isbn) = get_first(&["rft.isbn"]) {
        item.insert("ISBN".to_owned(), json!(isbn));
    }
    if let Some(pub_name) = get_first(&["rft.pub"]) {
        item.insert("publisher".to_owned(), json!(pub_name));
    }
    if let Some(place) = get_first(&["rft.place"]) {
        item.insert("place".to_owned(), json!(place));
    }
    if let Some(edition) = get_first(&["rft.edition"]) {
        item.insert("edition".to_owned(), json!(edition));
    }
    if let Some(series) = get_first(&["rft.series"]) {
        item.insert("series".to_owned(), json!(series));
    }
    if let Some(inst) = get_first(&["rft.inst"]) {
        if item_type == "thesis" {
            item.insert("university".to_owned(), json!(inst));
        } else if !item.contains_key("publisher") {
            item.insert("institution".to_owned(), json!(inst));
        }
    }

    // Identifiers in `rft_id` (`info:doi/...`, `info:pmid/...`, `info:arxiv/...`, `https://...`).
    let mut extra_lines = Vec::new();
    for rid in get_all(&["rft_id"]) {
        let lower = rid.to_ascii_lowercase();
        if let Some(rest) = strip_prefix_ci(&rid, "info:doi/") {
            item.entry("DOI".to_owned()).or_insert_with(|| json!(clean_doi(rest)));
        } else if let Some(rest) = strip_prefix_ci(&rid, "info:pmid/") {
            extra_lines.push(format!("PMID: {}", rest.trim()));
        } else if let Some(rest) = strip_prefix_ci(&rid, "info:arxiv/") {
            extra_lines.push(format!("arXiv:{}", rest.trim()));
        } else if lower.contains("doi.org/10.") {
            if let Some(pos) = lower.find("doi.org/") {
                let d = clean_doi(&rid[pos + 8..]);
                if !d.is_empty() {
                    item.entry("DOI".to_owned()).or_insert_with(|| json!(d));
                }
            }
        } else if lower.starts_with("http://") || lower.starts_with("https://") {
            item.entry("url".to_owned()).or_insert_with(|| json!(rid));
        }
    }
    if !extra_lines.is_empty() {
        item.insert("extra".to_owned(), json!(extra_lines.join("\n")));
    }

    item.insert("tags".to_owned(), Value::Array(Vec::new()));
    item.insert("attachments".to_owned(), Value::Array(Vec::new()));
    item.insert("notes".to_owned(), Value::Array(Vec::new()));
    item.insert("seeAlso".to_owned(), Value::Array(Vec::new()));

    Some(Value::Object(item))
}

/// Extracts scholarly identifiers embedded directly in a page URL (DOI, arXiv, PubMed, PMC).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrlIdentifiers {
    pub doi: Option<String>,
    pub arxiv_id: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
}

pub fn extract_url_identifiers(url: &str) -> UrlIdentifiers {
    let mut out = UrlIdentifiers::default();
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return out;
    }
    let lower = trimmed.to_ascii_lowercase();

    // DOI from doi.org / dx.doi.org / /doi/10.xxxx/...
    for marker in ["doi.org/", "/doi/abs/", "/doi/full/", "/doi/pdf/", "/doi/"] {
        if let Some(pos) = lower.find(marker) {
            let after = &trimmed[pos + marker.len()..];
            if after.starts_with("10.") {
                let end = after
                    .find(|c: char| c == '?' || c == '#' || c.is_whitespace())
                    .unwrap_or(after.len());
                let candidate = clean_doi(&after[..end]);
                if candidate.starts_with("10.") && candidate.contains('/') {
                    out.doi = Some(candidate);
                    break;
                }
            }
        }
    }

    // arXiv ID: arxiv.org/(abs|pdf|html)/2301.01234v2 or hep-th/9901001
    if lower.contains("arxiv.org/") {
        for seg in ["/abs/", "/pdf/", "/html/"] {
            if let Some(pos) = lower.find(seg) {
                let after = &trimmed[pos + seg.len()..];
                let end = after
                    .find(|c: char| c == '?' || c == '#' || c.is_whitespace())
                    .unwrap_or(after.len());
                let raw_id = after[..end].trim_end_matches(".pdf").trim_end_matches('/');
                if !raw_id.is_empty() {
                    out.arxiv_id = Some(raw_id.to_owned());
                    break;
                }
            }
        }
    }

    // PubMed PMID: pubmed.ncbi.nlm.nih.gov/12345678/
    if let Some(pos) = lower.find("pubmed.ncbi.nlm.nih.gov/") {
        let after = &trimmed[pos + "pubmed.ncbi.nlm.nih.gov/".len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 5 {
            out.pmid = Some(digits);
        }
    }

    // PubMed Central PMCID: pmc.ncbi.nlm.nih.gov/articles/PMC1234567/ or /pmc/articles/PMC1234567/
    if let Some(pos) = lower.find("/articles/pmc") {
        let after = &trimmed[pos + "/articles/".len()..];
        let digits: String = after[3..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            out.pmcid = Some(format!("PMC{digits}"));
        }
    }

    out
}

/// Merges non-empty fields from `secondary` into `primary` without overwriting existing
/// higher-confidence values, upgrading generic `"webpage"` `itemType` when `secondary`
/// detected a more specific scholarly type.
pub fn merge_item_metadata(primary: &mut Value, secondary: Value) {
    let (Some(dst), Some(src)) = (primary.as_object_mut(), secondary.as_object()) else {
        return;
    };

    // Upgrade generic webpage type if secondary identified a scholarly/specific type.
    let dst_type = dst.get("itemType").and_then(Value::as_str).unwrap_or("");
    let src_type = src.get("itemType").and_then(Value::as_str).unwrap_or("");
    if (dst_type.is_empty() || dst_type == "webpage")
        && !src_type.is_empty()
        && src_type != "webpage"
    {
        dst.insert("itemType".to_owned(), json!(src_type));
    }

    for (k, v) in src {
        if k == "itemType" {
            continue;
        }
        match v {
            Value::String(s) if !s.trim().is_empty() => {
                let missing_or_empty = dst
                    .get(k)
                    .and_then(Value::as_str)
                    .map(|cur| cur.trim().is_empty())
                    .unwrap_or(true);
                if missing_or_empty {
                    dst.insert(k.clone(), Value::String(s.clone()));
                } else if k == "extra" {
                    // Append unique extra lines (e.g. PMID / arXiv / PMCID).
                    let cur = dst.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
                    let mut merged = cur.clone();
                    for line in s.lines() {
                        let lt = line.trim();
                        if !lt.is_empty() && !cur.lines().any(|c| c.trim().eq_ignore_ascii_case(lt)) {
                            if !merged.is_empty() {
                                merged.push('\n');
                            }
                            merged.push_str(lt);
                        }
                    }
                    dst.insert(k.clone(), Value::String(merged));
                }
            }
            Value::Array(arr) if !arr.is_empty() => {
                let dst_empty = dst
                    .get(k)
                    .and_then(Value::as_array)
                    .map(|a| a.is_empty())
                    .unwrap_or(true);
                if dst_empty {
                    dst.insert(k.clone(), Value::Array(arr.clone()));
                }
            }
            _ => {}
        }
    }
}

/// Applies URL-derived identifiers (DOI, arXiv, PMID, PMCID) into an existing Zotero item object
/// without overwriting already-populated values.
pub fn apply_url_identifiers(item: &mut Value, url: &str) {
    let ids = extract_url_identifiers(url);
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    if let Some(doi) = ids.doi {
        let has_doi = obj
            .get("DOI")
            .and_then(Value::as_str)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_doi {
            obj.insert("DOI".to_owned(), json!(doi));
        }
    }
    let mut extras = Vec::new();
    if let Some(arxiv) = ids.arxiv_id {
        extras.push(format!("arXiv:{arxiv}"));
    }
    if let Some(pmid) = ids.pmid {
        extras.push(format!("PMID: {pmid}"));
    }
    if let Some(pmcid) = ids.pmcid {
        extras.push(format!("PMCID: {pmcid}"));
    }
    if !extras.is_empty() {
        let cur = obj
            .get("extra")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let mut merged = cur.clone();
        for line in extras {
            if !cur.lines().any(|c| c.trim().eq_ignore_ascii_case(&line)) {
                if !merged.is_empty() {
                    merged.push('\n');
                }
                merged.push_str(&line);
            }
        }
        obj.insert("extra".to_owned(), json!(merged));
    }
}

// ============================================================================
// Internal JSON-LD Helpers
// ============================================================================

fn extract_json_ld_blocks(html: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find("<script") {
        let start = pos + rel;
        let after_tag = start + 7;
        let Some(open_end_rel) = lower[after_tag..].find('>') else {
            break;
        };
        let attrs = &lower[after_tag..after_tag + open_end_rel];
        let body_start = after_tag + open_end_rel + 1;
        let Some(close_rel) = lower[body_start..].find("</script") else {
            break;
        };
        let body = html[body_start..body_start + close_rel].trim();
        pos = body_start + close_rel + 8;

        if attrs.contains("application/ld+json") && !body.is_empty() {
            blocks.push(body.to_owned());
        }
    }
    blocks
}

fn parse_json_ld_relaxed(raw: &str) -> Option<Value> {
    let cleaned = raw
        .trim()
        .trim_start_matches("<!--")
        .trim_end_matches("-->")
        .trim();
    if let Ok(v) = serde_json::from_str::<Value>(cleaned) {
        return Some(v);
    }
    // Some publisher pages emit literal control characters inside JSON-LD strings.
    let sanitized: String = cleaned
        .chars()
        .map(|c| if c.is_control() && c != '\n' && c != '\r' && c != '\t' { ' ' } else { c })
        .collect();
    serde_json::from_str::<Value>(&sanitized).ok()
}

fn collect_json_ld_objects<'a>(val: &'a Value, out: &mut Vec<&'a Map<String, Value>>) {
    match val {
        Value::Object(map) => {
            if let Some(graph) = map.get("@graph") {
                collect_json_ld_objects(graph, out);
            }
            if map.contains_key("@type") {
                out.push(map);
            }
            if let Some(main_entity) = map.get("mainEntity") {
                collect_json_ld_objects(main_entity, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_json_ld_objects(item, out);
            }
        }
        _ => {}
    }
}

fn json_ld_types(obj: &Map<String, Value>) -> Vec<String> {
    match obj.get("@type") {
        Some(Value::String(s)) => vec![strip_schema_prefix(s)],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(strip_schema_prefix)
            .collect(),
        _ => Vec::new(),
    }
}

fn strip_schema_prefix(s: &str) -> String {
    let trimmed = s.trim();
    if let Some(pos) = trimmed.rfind('/') {
        trimmed[pos + 1..].to_owned()
    } else if let Some(pos) = trimmed.rfind(':') {
        trimmed[pos + 1..].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn score_json_ld_object(obj: &Map<String, Value>) -> i32 {
    let types = json_ld_types(obj);
    let mut base = 0;
    for t in &types {
        base = base.max(match t.as_str() {
            "ScholarlyArticle" | "MedicalScholarlyArticle" | "TechArticle" => 100,
            "Book" | "Chapter" | "Thesis" | "Report" | "Dataset" | "Preprint" => 95,
            "Article" | "NewsArticle" | "ReportageNewsArticle" | "AnalysisNewsArticle" => 80,
            "BlogPosting" | "SocialMediaPosting" | "SoftwareSourceCode" | "Legislation" => 75,
            "CreativeWork" => 50,
            "WebPage" | "ItemPage" => 25,
            _ => 0,
        });
    }
    if base == 0 {
        return 0;
    }
    let has_title = json_ld_str(obj, "headline").is_some() || json_ld_str(obj, "name").is_some();
    if !has_title {
        return 0;
    }
    let mut bonus = 0;
    if obj.contains_key("author") {
        bonus += 15;
    }
    if obj.contains_key("datePublished") {
        bonus += 10;
    }
    if obj.contains_key("identifier") || obj.contains_key("sameAs") {
        bonus += 10;
    }
    if obj.contains_key("isPartOf") {
        bonus += 5;
    }
    base + bonus
}

fn map_json_ld_type(types: &[String]) -> &'static str {
    for t in types {
        match t.as_str() {
            "ScholarlyArticle" | "MedicalScholarlyArticle" | "TechArticle" => return "journalArticle",
            "Preprint" => return "preprint",
            "Book" => return "book",
            "Chapter" => return "bookSection",
            "Thesis" => return "thesis",
            "Report" => return "report",
            "Dataset" => return "dataset",
            "SoftwareSourceCode" => return "computerProgram",
            "NewsArticle" | "ReportageNewsArticle" | "AnalysisNewsArticle" => return "newspaperArticle",
            "BlogPosting" => return "blogPost",
            "Article" => return "magazineArticle",
            _ => {}
        }
    }
    "webpage"
}

fn json_ld_object_to_zotero_item(obj: &Map<String, Value>, url: &str) -> Option<Value> {
    let types = json_ld_types(obj);
    let item_type = map_json_ld_type(&types);
    let title = json_ld_str(obj, "headline").or_else(|| json_ld_str(obj, "name"))?;

    let mut item = Map::new();
    item.insert("itemType".to_owned(), json!(item_type));
    item.insert("title".to_owned(), json!(title));

    // Authors and editors.
    let mut creators = Vec::new();
    if let Some(authors) = obj.get("author").or_else(|| obj.get("creator")) {
        collect_json_ld_creators(authors, "author", &mut creators);
    }
    if let Some(editors) = obj.get("editor") {
        collect_json_ld_creators(editors, "editor", &mut creators);
    }
    item.insert("creators".to_owned(), Value::Array(creators));

    if let Some(date) = json_ld_str(obj, "datePublished").or_else(|| json_ld_str(obj, "dateCreated")) {
        item.insert("date".to_owned(), json!(date));
    }

    // Container / publication / volume / issue via `isPartOf`.
    let mut pub_title: Option<String> = None;
    let mut volume = json_ld_str(obj, "volumeNumber");
    let mut issue = json_ld_str(obj, "issueNumber");
    let mut issn = json_ld_str(obj, "issn");
    let mut isbn = json_ld_str(obj, "isbn");

    if let Some(part_of) = obj.get("isPartOf") {
        extract_is_part_of(part_of, &mut pub_title, &mut volume, &mut issue, &mut issn, &mut isbn);
    }
    if let Some(pt) = pub_title {
        match item_type {
            "bookSection" => {
                item.insert("bookTitle".to_owned(), json!(pt));
            }
            "webpage" => {
                item.insert("websiteTitle".to_owned(), json!(pt));
            }
            "blogPost" => {
                item.insert("blogTitle".to_owned(), json!(pt));
            }
            _ => {
                item.insert("publicationTitle".to_owned(), json!(pt));
            }
        }
    }
    if let Some(v) = volume {
        item.insert("volume".to_owned(), json!(v));
    }
    if let Some(i) = issue {
        item.insert("issue".to_owned(), json!(i));
    }

    // Pages.
    if let Some(p) = json_ld_str(obj, "pagination") {
        item.insert("pages".to_owned(), json!(p));
    } else if let Some(sp) = json_ld_str(obj, "pageStart") {
        let pages = match json_ld_str(obj, "pageEnd") {
            Some(ep) if ep != sp => format!("{sp}-{ep}"),
            _ => sp,
        };
        item.insert("pages".to_owned(), json!(pages));
    }

    // Publisher.
    if let Some(pub_val) = obj.get("publisher") {
        if let Some(name) = extract_entity_name(pub_val) {
            if item_type == "newspaperArticle" && !item.contains_key("publicationTitle") {
                item.insert("publicationTitle".to_owned(), json!(name));
            } else {
                item.insert("publisher".to_owned(), json!(name));
            }
        }
    }

    // Identifiers: DOI, ISSN, ISBN.
    let mut doi: Option<String> = None;
    for field in ["identifier", "sameAs", "@id", "url"] {
        if let Some(v) = obj.get(field) {
            extract_json_ld_identifiers(v, &mut doi, &mut isbn, &mut issn);
        }
    }
    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        item.insert("DOI".to_owned(), json!(d));
    }
    if let Some(s) = issn.filter(|s| !s.is_empty()) {
        item.insert("ISSN".to_owned(), json!(s));
    }
    if let Some(b) = isbn.filter(|s| !s.is_empty()) {
        item.insert("ISBN".to_owned(), json!(b));
    }

    if let Some(abs) = json_ld_str(obj, "abstract").or_else(|| json_ld_str(obj, "description")) {
        item.insert("abstractNote".to_owned(), json!(abs));
    }
    if let Some(lang) = json_ld_str(obj, "inLanguage") {
        item.insert("language".to_owned(), json!(lang));
    }

    let resolved_url = json_ld_str(obj, "url")
        .or_else(|| {
            obj.get("mainEntityOfPage")
                .and_then(|m| m.as_str().map(str::to_owned).or_else(|| m.get("@id").and_then(Value::as_str).map(str::to_owned)))
        })
        .or_else(|| if url.trim().is_empty() { None } else { Some(url.trim().to_owned()) });
    if let Some(u) = resolved_url {
        item.insert("url".to_owned(), json!(u));
    }

    // Keywords -> tags.
    let mut tags = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(kw) = obj.get("keywords") {
        let mut raw_list = Vec::new();
        match kw {
            Value::String(s) => {
                for part in s.split([',', ';']) {
                    raw_list.push(part.trim().to_owned());
                }
            }
            Value::Array(arr) => {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        raw_list.push(s.trim().to_owned());
                    }
                }
            }
            _ => {}
        }
        for t in raw_list {
            if !t.is_empty() && seen.insert(t.to_ascii_lowercase()) {
                tags.push(json!({ "tag": t }));
            }
        }
    }
    item.insert("tags".to_owned(), Value::Array(tags));

    // Encoding / PDF attachment.
    let mut attachments = Vec::new();
    if let Some(enc) = obj.get("encoding") {
        let list: Vec<&Value> = match enc {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        };
        for entry in list {
            if let Some(m) = entry.as_object() {
                let fmt = json_ld_str(m, "encodingFormat").unwrap_or_default().to_ascii_lowercase();
                if fmt.contains("pdf") {
                    if let Some(cu) = json_ld_str(m, "contentUrl").or_else(|| json_ld_str(m, "url")) {
                        attachments.push(json!({
                            "title": "Full Text PDF",
                            "url": cu,
                            "mimeType": "application/pdf",
                        }));
                    }
                }
            }
        }
    }
    item.insert("attachments".to_owned(), Value::Array(attachments));
    item.insert("notes".to_owned(), Value::Array(Vec::new()));
    item.insert("seeAlso".to_owned(), Value::Array(Vec::new()));

    Some(Value::Object(item))
}

fn json_ld_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    match obj.get(key)? {
        Value::String(s) => {
            let c = collapse_ws(s);
            if c.is_empty() { None } else { Some(c) }
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Object(m) => m.get("@value").and_then(Value::as_str).map(collapse_ws).filter(|s| !s.is_empty()),
        Value::Array(arr) => arr.iter().find_map(|v| match v {
            Value::String(s) => {
                let c = collapse_ws(s);
                if c.is_empty() { None } else { Some(c) }
            }
            _ => None,
        }),
        _ => None,
    }
}

fn extract_entity_name(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let c = collapse_ws(s);
            if c.is_empty() { None } else { Some(c) }
        }
        Value::Object(m) => json_ld_str(m, "name").or_else(|| json_ld_str(m, "legalName")),
        Value::Array(arr) => arr.iter().find_map(extract_entity_name),
        _ => None,
    }
}

fn collect_json_ld_creators(val: &Value, creator_type: &str, out: &mut Vec<Value>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_json_ld_creators(item, creator_type, out);
            }
        }
        Value::String(s) => {
            let c = collapse_ws(s);
            if !c.is_empty() {
                out.push(parse_person_name(&c, creator_type));
            }
        }
        Value::Object(m) => {
            let types = json_ld_types(m);
            let is_org = types.iter().any(|t| t == "Organization" || t == "Corporation");
            if is_org {
                if let Some(name) = json_ld_str(m, "name") {
                    out.push(json!({ "creatorType": creator_type, "name": name }));
                }
                return;
            }
            let given = json_ld_str(m, "givenName");
            let family = json_ld_str(m, "familyName");
            if let Some(last) = family {
                out.push(json!({
                    "creatorType": creator_type,
                    "firstName": given.unwrap_or_default(),
                    "lastName": last,
                }));
            } else if let Some(name) = json_ld_str(m, "name") {
                out.push(parse_person_name(&name, creator_type));
            }
        }
        _ => {}
    }
}

fn extract_is_part_of(
    val: &Value,
    pub_title: &mut Option<String>,
    volume: &mut Option<String>,
    issue: &mut Option<String>,
    issn: &mut Option<String>,
    isbn: &mut Option<String>,
) {
    match val {
        Value::Array(arr) => {
            for v in arr {
                extract_is_part_of(v, pub_title, volume, issue, issn, isbn);
            }
        }
        Value::Object(m) => {
            if volume.is_none() {
                *volume = json_ld_str(m, "volumeNumber");
            }
            if issue.is_none() {
                *issue = json_ld_str(m, "issueNumber");
            }
            if issn.is_none() {
                *issn = json_ld_str(m, "issn");
            }
            if isbn.is_none() {
                *isbn = json_ld_str(m, "isbn");
            }
            let types = json_ld_types(m);
            let is_container = types.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "Periodical" | "Journal" | "Book" | "Newspaper" | "Magazine" | "WebSite" | "Blog"
                )
            });
            if is_container || !m.contains_key("isPartOf") {
                if pub_title.is_none() {
                    *pub_title = json_ld_str(m, "name");
                }
            }
            if let Some(parent) = m.get("isPartOf") {
                extract_is_part_of(parent, pub_title, volume, issue, issn, isbn);
            }
        }
        _ => {}
    }
}

fn extract_json_ld_identifiers(
    val: &Value,
    doi: &mut Option<String>,
    isbn: &mut Option<String>,
    issn: &mut Option<String>,
) {
    match val {
        Value::Array(arr) => {
            for v in arr {
                extract_json_ld_identifiers(v, doi, isbn, issn);
            }
        }
        Value::String(s) => classify_identifier_string(s, doi, isbn, issn),
        Value::Object(m) => {
            let prop_id = json_ld_str(m, "propertyID")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let value = json_ld_str(m, "value").or_else(|| json_ld_str(m, "name"));
            if let Some(v) = value {
                if prop_id == "doi" && doi.is_none() {
                    *doi = Some(clean_doi(&v));
                } else if prop_id == "isbn" && isbn.is_none() {
                    *isbn = Some(v);
                } else if prop_id == "issn" && issn.is_none() {
                    *issn = Some(v);
                } else {
                    classify_identifier_string(&v, doi, isbn, issn);
                }
            }
        }
        _ => {}
    }
}

fn classify_identifier_string(
    raw: &str,
    doi: &mut Option<String>,
    isbn: &mut Option<String>,
    issn: &mut Option<String>,
) {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if doi.is_none()
        && (lower.starts_with("doi:")
            || lower.starts_with("10.")
            || lower.contains("doi.org/10."))
    {
        let cleaned = clean_doi(trimmed);
        if cleaned.starts_with("10.") && cleaned.contains('/') {
            *doi = Some(cleaned);
        }
    } else if isbn.is_none() && lower.starts_with("isbn") {
        let cleaned = trimmed
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .to_owned();
        if !cleaned.is_empty() {
            *isbn = Some(cleaned);
        }
    } else if issn.is_none() && lower.starts_with("issn") {
        let cleaned = trimmed
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .to_owned();
        if !cleaned.is_empty() {
            *issn = Some(cleaned);
        }
    }
}

// ============================================================================
// Internal COinS / String Helpers
// ============================================================================

fn extract_coins_titles(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find("<span") {
        let start = pos + rel;
        let after = start + 5;
        let Some(end_rel) = lower[after..].find('>') else {
            break;
        };
        let attrs_raw = &html[after..after + end_rel];
        pos = after + end_rel + 1;

        let class_val = extract_attr_value(attrs_raw, "class").unwrap_or_default();
        if class_val
            .split_whitespace()
            .any(|cls| cls.eq_ignore_ascii_case("z3988"))
        {
            if let Some(title) = extract_attr_value(attrs_raw, "title") {
                let decoded = decode_basic_html_entities(&title);
                if !decoded.trim().is_empty() {
                    out.push(decoded);
                }
            }
        }
    }
    out
}

fn extract_attr_value(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let k_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let key = &attrs[k_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let v = &attrs[v_start..i];
                if i < len {
                    i += 1;
                }
                v
            } else {
                let v_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[v_start..i]
            }
        } else {
            ""
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(val.to_owned());
        }
    }
    None
}

fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|part| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (k, v) = trimmed.split_once('=').unwrap_or((trimmed, ""));
            Some((percent_decode_plus(k), percent_decode_plus(v)))
        })
        .collect()
}

fn percent_decode_plus(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_basic_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn parse_person_name(raw: &str, creator_type: &str) -> Value {
    let clean = collapse_ws(raw);
    if let Some((last, first)) = clean.split_once(',') {
        json!({
            "creatorType": creator_type,
            "firstName": first.trim(),
            "lastName": last.trim(),
        })
    } else if let Some((first, last)) = clean.rsplit_once(' ') {
        json!({
            "creatorType": creator_type,
            "firstName": first.trim(),
            "lastName": last.trim(),
        })
    } else {
        json!({
            "creatorType": creator_type,
            "name": clean,
        })
    }
}

fn clean_doi(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let s = if let Some(pos) = lower.find("doi.org/") {
        &trimmed[pos + 8..]
    } else if let Some(rest) = strip_prefix_ci(trimmed, "doi:") {
        rest.trim()
    } else {
        trimmed
    };
    s.trim_end_matches(['.', ',', ';', ')', ']']).to_owned()
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_scholarly_json_ld_with_graph_and_container() {
        let html = r#"
        <html><head>
        <script type="application/ld+json">
        {
          "@context": "https://schema.org",
          "@graph": [
            { "@type": "WebSite", "name": "Publisher Portal" },
            {
              "@type": "ScholarlyArticle",
              "headline": "Deep Rust Translation Engines",
              "author": [
                { "@type": "Person", "givenName": "Ada", "familyName": "Lovelace" },
                { "@type": "Person", "name": "Alan Turing" }
              ],
              "datePublished": "2025-04-15",
              "isPartOf": {
                "@type": "PublicationIssue",
                "issueNumber": "3",
                "isPartOf": {
                  "@type": "PublicationVolume",
                  "volumeNumber": "42",
                  "isPartOf": {
                    "@type": "Periodical",
                    "name": "Journal of Systems Research",
                    "issn": "1234-5678"
                  }
                }
              },
              "pageStart": "101",
              "pageEnd": "124",
              "identifier": { "@type": "PropertyValue", "propertyID": "doi", "value": "10.1000/rust.2025" },
              "keywords": ["Rust", "QuickJS", "Zotero"],
              "encoding": { "@type": "MediaObject", "encodingFormat": "application/pdf", "contentUrl": "https://example.org/paper.pdf" }
            }
          ]
        }
        </script>
        </head><body></body></html>
        "#;

        let item = extract_json_ld_metadata("https://example.org/article", html)
            .expect("should parse JSON-LD");
        assert_eq!(item["itemType"], "journalArticle");
        assert_eq!(item["title"], "Deep Rust Translation Engines");
        assert_eq!(item["publicationTitle"], "Journal of Systems Research");
        assert_eq!(item["volume"], "42");
        assert_eq!(item["issue"], "3");
        assert_eq!(item["pages"], "101-124");
        assert_eq!(item["DOI"], "10.1000/rust.2025");
        assert_eq!(item["ISSN"], "1234-5678");
        assert_eq!(item["creators"].as_array().unwrap().len(), 2);
        assert_eq!(item["creators"][0]["lastName"], "Lovelace");
        assert_eq!(item["creators"][1]["lastName"], "Turing");
        assert_eq!(item["attachments"][0]["url"], "https://example.org/paper.pdf");
    }

    #[test]
    fn extracts_coins_openurl_kev() {
        let html = r#"
        <html><body>
        <span class="Z3988" title="ctx_ver=Z39.88-2004&amp;rft_val_fmt=info%3Aofi%2Ffmt%3Akev%3Amtx%3Ajournal&amp;rft.genre=article&amp;rft.atitle=OpenURL+Metadata+Parsing&amp;rft.jtitle=Digital+Libraries+Quarterly&amp;rft.aulast=Curie&amp;rft.aufirst=Marie&amp;rft.au=Pierre+Curie&amp;rft.date=2024&amp;rft.volume=12&amp;rft.issue=4&amp;rft.spage=55&amp;rft.epage=70&amp;rft_id=info%3Adoi%2F10.1000%2Fcoins.42&amp;rft_id=info%3Apmid%2F39123456"></span>
        </body></html>
        "#;

        let item = extract_coins_metadata("https://example.org/coins", html)
            .expect("should parse COinS");
        assert_eq!(item["itemType"], "journalArticle");
        assert_eq!(item["title"], "OpenURL Metadata Parsing");
        assert_eq!(item["publicationTitle"], "Digital Libraries Quarterly");
        assert_eq!(item["volume"], "12");
        assert_eq!(item["issue"], "4");
        assert_eq!(item["pages"], "55-70");
        assert_eq!(item["DOI"], "10.1000/coins.42");
        assert_eq!(item["extra"], "PMID: 39123456");
        assert_eq!(item["creators"].as_array().unwrap().len(), 2);
        assert_eq!(item["creators"][0]["lastName"], "Curie");
        assert_eq!(item["creators"][0]["firstName"], "Marie");
    }

    #[test]
    fn extracts_url_identifiers_doi_arxiv_pubmed_pmc() {
        let arxiv = extract_url_identifiers("https://arxiv.org/abs/2401.12345v2");
        assert_eq!(arxiv.arxiv_id.as_deref(), Some("2401.12345v2"));

        let pubmed = extract_url_identifiers("https://pubmed.ncbi.nlm.nih.gov/38123456/");
        assert_eq!(pubmed.pmid.as_deref(), Some("38123456"));

        let pmc = extract_url_identifiers("https://pmc.ncbi.nlm.nih.gov/articles/PMC9876543/");
        assert_eq!(pmcid(&pmc), Some("PMC9876543"));

        let doi = extract_url_identifiers("https://doi.org/10.1038/s41586-024-00001-x?ref=abc");
        assert_eq!(doi.doi.as_deref(), Some("10.1038/s41586-024-00001-x"));
    }

    fn pmcid(u: &UrlIdentifiers) -> Option<&str> {
        u.pmcid.as_deref()
    }
}
