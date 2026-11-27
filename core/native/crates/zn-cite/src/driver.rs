//! Hayagriva driver, bounded style/locale cache, and Zinc JSON entry points.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use hayagriva::citationberg::taxonomy::Locator;
use hayagriva::citationberg::{
    IndependentStyle, Locale, LocaleCode, LocaleFile, SecondFieldAlign, StyleClass,
};
use hayagriva::{
    BibliographyDriver, BibliographyRequest, CitationItem, CitationRequest, CitePurpose, Entry,
    LocatorPayload, SpecificLocator,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_base::error::{CoreError, CoreResult};

use crate::convert::{csl_json_to_entry, csl_json_to_entry_with_key};
use crate::render::{
    render_bib_body_html, render_bib_body_plain, render_bib_body_rtf, render_bib_entry_html,
    render_child_plain, render_citation_html, render_citation_plain, render_citation_rtf,
    CiteItemMod, RTF_HEADER,
};

// ---- Bounded LRU Cache for Parsed Styles & Locales --------------------------

const STYLE_CACHE_CAP: usize = 16;
const LOCALE_CACHE_CAP: usize = 32;

struct LruEntry<T> {
    hash: u64,
    xml: String,
    value: Arc<T>,
}

struct BoundedLru<T> {
    cap: usize,
    entries: Vec<LruEntry<T>>,
}

impl<T> BoundedLru<T> {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            entries: Vec::with_capacity(cap),
        }
    }

    fn get(&mut self, hash: u64, xml: &str) -> Option<Arc<T>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.hash == hash && e.xml == xml)?;
        let entry = self.entries.remove(pos);
        let arc = Arc::clone(&entry.value);
        self.entries.push(entry);
        Some(arc)
    }

    fn insert(&mut self, hash: u64, xml: String, value: Arc<T>) {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.hash == hash && e.xml == xml)
        {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.cap {
            self.entries.remove(0);
        }
        self.entries.push(LruEntry { hash, xml, value });
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

struct CiteCache {
    styles: BoundedLru<IndependentStyle>,
    locales: BoundedLru<Locale>,
}

fn cache() -> &'static Mutex<CiteCache> {
    static CACHE: OnceLock<Mutex<CiteCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(CiteCache {
            styles: BoundedLru::new(STYLE_CACHE_CAP),
            locales: BoundedLru::new(LOCALE_CACHE_CAP),
        })
    })
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Clear all cached parsed CSL styles and locales.
pub fn clear_cache() {
    if let Ok(mut guard) = cache().lock() {
        guard.styles.clear();
        guard.locales.clear();
    }
}

fn get_or_parse_style(xml: &str) -> CoreResult<Arc<IndependentStyle>> {
    let hash = fnv1a_64(xml.as_bytes());
    if let Ok(mut guard) = cache().lock() {
        if let Some(hit) = guard.styles.get(hash, xml) {
            return Ok(hit);
        }
    }

    let parsed = IndependentStyle::from_xml(xml)
        .map_err(|e| CoreError::InvalidInput(format!("failed to parse CSL style XML: {e}")))?;
    let arc = Arc::new(parsed);

    if let Ok(mut guard) = cache().lock() {
        guard.styles.insert(hash, xml.to_owned(), Arc::clone(&arc));
    }
    Ok(arc)
}

fn get_or_parse_locale(xml: &str) -> CoreResult<Arc<Locale>> {
    let hash = fnv1a_64(xml.as_bytes());
    if let Ok(mut guard) = cache().lock() {
        if let Some(hit) = guard.locales.get(hash, xml) {
            return Ok(hit);
        }
    }

    let parsed: Locale = LocaleFile::from_xml(xml)
        .map_err(|e| CoreError::InvalidInput(format!("failed to parse CSL locale XML: {e}")))?
        .into();
    let arc = Arc::new(parsed);

    if let Ok(mut guard) = cache().lock() {
        guard.locales.insert(hash, xml.to_owned(), Arc::clone(&arc));
    }
    Ok(arc)
}

fn load_locales(locales_map: &HashMap<String, String>) -> CoreResult<Vec<Locale>> {
    // Sort keys for deterministic ordering.
    let mut keys: Vec<&String> = locales_map.keys().collect();
    keys.sort();
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let xml = &locales_map[k];
        if xml.trim().is_empty() {
            continue;
        }
        let loc = get_or_parse_locale(xml)?;
        out.push((*loc).clone());
    }
    Ok(out)
}

fn parse_locale_code(lang: &str) -> Option<LocaleCode> {
    let t = lang.trim();
    if t.is_empty() {
        None
    } else {
        Some(LocaleCode(t.to_owned()))
    }
}

fn parse_locator_label(label: Option<&str>) -> Locator {
    let Some(raw) = label.map(str::trim).filter(|s| !s.is_empty()) else {
        return Locator::Page;
    };
    let lower = raw.to_ascii_lowercase();
    if let Ok(loc) = Locator::from_str(&lower) {
        return loc;
    }
    match lower.as_str() {
        "p" | "p." | "pp" | "pp." | "pages" => Locator::Page,
        "ch" | "ch." | "chap" | "chap." => Locator::Chapter,
        "sec" | "sec." | "sect" | "sect." => Locator::Section,
        "fig" | "fig." => Locator::Figure,
        "vol" | "vol." => Locator::Volume,
        "para" | "para." | "par" | "par." => Locator::Paragraph,
        "l" | "l." | "ll" | "ll." => Locator::Line,
        "v" | "v." | "vv" | "vv." => Locator::Verse,
        "f" | "f." | "fol" | "fol." => Locator::Folio,
        "iss" | "iss." | "no" | "no." => Locator::Issue,
        "n" | "n." => Locator::Note,
        "op" | "op." => Locator::Opus,
        "pt" | "pt." => Locator::Part,
        "sv" | "s.v." | "sub_verbo" => Locator::SubVerbo,
        "tbl" | "tbl." => Locator::Table,
        "bk" | "bk." => Locator::Book,
        "col" | "col." => Locator::Column,
        "app" | "app." => Locator::Appendix,
        "eq" | "eq." => Locator::Equation,
        "suppl" | "suppl." => Locator::Supplement,
        _ => Locator::Page,
    }
}

// ---- 1. hayagriva_format_json -----------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatRequest {
    pub style_xml: String,
    #[serde(default)]
    pub locales: HashMap<String, String>,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub items: Vec<Value>,
    pub mode: String,
    #[serde(default)]
    pub formats: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct FormatResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtf: Option<String>,
}

pub fn format_items(req: FormatRequest) -> CoreResult<FormatResponse> {
    let style = get_or_parse_style(&req.style_xml)?;
    let locale_files = load_locales(&req.locales)?;
    let locale_code = parse_locale_code(&req.lang);

    let entries: Vec<Entry> = req
        .items
        .iter()
        .enumerate()
        .map(|(i, v)| csl_json_to_entry(v, &format!("item_{i}")))
        .collect();

    let mut resp = FormatResponse::default();

    match req.mode.as_str() {
        "bibliography" => {
            if style.bibliography.is_none() {
                return Err(CoreError::http(
                    422,
                    "this style does not define a bibliography",
                ));
            }

            if entries.is_empty() {
                for fmt in &req.formats {
                    match fmt.as_str() {
                        "html" => resp.html = Some("<div class=\"csl-bib-body\">\n</div>".into()),
                        "text" => resp.text = Some(String::new()),
                        "rtf" => resp.rtf = Some(format!("{RTF_HEADER}}}")),
                        other => {
                            return Err(CoreError::InvalidInput(format!(
                                "unsupported format: {other}"
                            )));
                        }
                    }
                }
                return Ok(resp);
            }

            let mut driver = BibliographyDriver::new();
            // Feed each item as its own hidden citation request so unsorted numeric styles
            // preserve input order while sorted/author-date styles sort & disambiguate properly.
            for entry in &entries {
                driver.citation(CitationRequest::new(
                    vec![CitationItem::new(entry, None, None, true, None)],
                    &style,
                    locale_code.clone(),
                    &locale_files,
                    None,
                ));
            }

            let rendered = driver.finish(BibliographyRequest::new(
                &style,
                locale_code,
                &locale_files,
            ));

            let bib = rendered.bibliography.ok_or_else(|| {
                CoreError::http(422, "this style does not define a bibliography")
            })?;

            for fmt in &req.formats {
                match fmt.as_str() {
                    "html" => resp.html = Some(render_bib_body_html(&bib.items)),
                    "text" => resp.text = Some(render_bib_body_plain(&bib.items)),
                    "rtf" => resp.rtf = Some(render_bib_body_rtf(&bib.items)),
                    other => {
                        return Err(CoreError::InvalidInput(format!(
                            "unsupported format: {other}"
                        )));
                    }
                }
            }
        }
        "citation" => {
            if entries.is_empty() {
                for fmt in &req.formats {
                    match fmt.as_str() {
                        "html" => resp.html = Some(String::new()),
                        "text" => resp.text = Some(String::new()),
                        "rtf" => resp.rtf = Some(String::new()),
                        other => {
                            return Err(CoreError::InvalidInput(format!(
                                "unsupported format: {other}"
                            )));
                        }
                    }
                }
                return Ok(resp);
            }

            let mut driver = BibliographyDriver::new();
            let note_number = if style.settings.class == StyleClass::Note {
                Some(1)
            } else {
                None
            };
            let cite_items: Vec<CitationItem<'_, Entry>> =
                entries.iter().map(CitationItem::with_entry).collect();
            driver.citation(CitationRequest::new(
                cite_items,
                &style,
                locale_code.clone(),
                &locale_files,
                note_number,
            ));

            let rendered = driver.finish(BibliographyRequest::new(
                &style,
                locale_code,
                &locale_files,
            ));

            let cite = &rendered.citations[0].citation;
            for fmt in &req.formats {
                match fmt.as_str() {
                    "html" => resp.html = Some(render_citation_html(cite, &[])),
                    "text" => resp.text = Some(render_citation_plain(cite, &[])),
                    "rtf" => resp.rtf = Some(render_citation_rtf(cite, &[])),
                    other => {
                        return Err(CoreError::InvalidInput(format!(
                            "unsupported format: {other}"
                        )));
                    }
                }
            }
        }
        other => {
            return Err(CoreError::InvalidInput(format!("unsupported mode: {other}")));
        }
    }

    Ok(resp)
}

pub fn hayagriva_format_json(req_json: &str) -> CoreResult<String> {
    let req: FormatRequest = serde_json::from_str(req_json)
        .map_err(|e| CoreError::InvalidInput(format!("invalid format request JSON: {e}")))?;
    let resp = format_items(req)?;
    Ok(serde_json::to_string(&resp)?)
}

// ---- 2. hayagriva_preview_json ----------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRequest {
    pub style_xml: String,
    #[serde(default)]
    pub locales: HashMap<String, String>,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub items: Vec<Value>,
}

#[derive(Debug, Serialize)]
pub struct PreviewResponse {
    pub note: bool,
    pub citations: Vec<String>,
    pub bibliography: String,
}

pub fn preview_items(req: PreviewRequest) -> CoreResult<PreviewResponse> {
    let style = get_or_parse_style(&req.style_xml)?;
    let locale_files = load_locales(&req.locales)?;
    let locale_code = parse_locale_code(&req.lang);
    let is_note = style.settings.class == StyleClass::Note;

    let mut entry_pool: HashMap<String, Entry> = HashMap::with_capacity(req.items.len());
    let mut seq_keys: Vec<String> = Vec::with_capacity(req.items.len());
    for (i, v) in req.items.iter().enumerate() {
        let entry = csl_json_to_entry(v, &format!("item_{i}"));
        let key = entry.key().to_owned();
        entry_pool.entry(key.clone()).or_insert(entry);
        seq_keys.push(key);
    }

    if seq_keys.is_empty() {
        return Ok(PreviewResponse {
            note: is_note,
            citations: Vec::new(),
            bibliography: String::new(),
        });
    }

    let mut driver = BibliographyDriver::new();
    for (i, key) in seq_keys.iter().enumerate() {
        let entry = &entry_pool[key];
        let note_number = if is_note { Some(i + 1) } else { None };
        driver.citation(CitationRequest::new(
            vec![CitationItem::with_entry(entry)],
            &style,
            locale_code.clone(),
            &locale_files,
            note_number,
        ));
    }

    let rendered = driver.finish(BibliographyRequest::new(
        &style,
        locale_code,
        &locale_files,
    ));

    let citations: Vec<String> = rendered
        .citations
        .iter()
        .map(|c| render_citation_html(&c.citation, &[]))
        .collect();

    let bibliography = match rendered.bibliography {
        Some(ref bib) if !bib.items.is_empty() => render_bib_body_html(&bib.items),
        _ => String::new(),
    };

    Ok(PreviewResponse {
        note: is_note,
        citations,
        bibliography,
    })
}

pub fn hayagriva_preview_json(req_json: &str) -> CoreResult<String> {
    let req: PreviewRequest = serde_json::from_str(req_json)
        .map_err(|e| CoreError::InvalidInput(format!("invalid preview request JSON: {e}")))?;
    let resp = preview_items(req)?;
    Ok(serde_json::to_string(&resp)?)
}

// ---- 3. hayagriva_format_doc_json -------------------------------------------

#[derive(Debug, Deserialize)]
pub struct DocCitationItemInput {
    pub id: String,
    #[serde(default)]
    pub locator: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default, rename = "suppress-author")]
    pub suppress_author: bool,
    #[serde(default, rename = "author-only")]
    pub author_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocCitationInput {
    #[serde(rename = "citationID")]
    pub citation_id: String,
    #[serde(default)]
    pub note_index: usize,
    #[serde(default)]
    pub unsorted: bool,
    #[serde(default)]
    pub items: Vec<DocCitationItemInput>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatDocRequest {
    pub style_xml: String,
    #[serde(default)]
    pub locales: HashMap<String, String>,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub citations: Vec<DocCitationInput>,
    #[serde(default)]
    pub items: HashMap<String, Value>,
    #[serde(default)]
    pub uncited: Vec<String>,
    #[serde(default = "default_true")]
    pub want_bibliography: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct DocBibEntryOut {
    pub ids: Vec<String>,
    pub html: String,
}

#[derive(Debug, Serialize)]
pub struct DocBibParamsOut {
    pub hangingindent: bool,
    #[serde(rename = "second-field-align")]
    pub second_field_align: Value,
    pub linespacing: i16,
    pub entryspacing: i16,
    pub maxoffset: usize,
}

#[derive(Debug, Serialize)]
pub struct DocBibliographyOut {
    pub entries: Vec<DocBibEntryOut>,
    pub params: DocBibParamsOut,
}

#[derive(Debug, Serialize)]
pub struct FormatDocResponse {
    pub citations: BTreeMap<String, String>,
    pub bibliography: Option<DocBibliographyOut>,
}

pub fn format_doc(req: FormatDocRequest) -> CoreResult<FormatDocResponse> {
    let style = get_or_parse_style(&req.style_xml)?;
    let locale_files = load_locales(&req.locales)?;
    let locale_code = parse_locale_code(&req.lang);
    let is_note = style.settings.class == StyleClass::Note;

    // Convert all supplied items once, keyed by their exact CSL id from the map.
    let entries: HashMap<String, Entry> = req
        .items
        .iter()
        .map(|(id, v)| (id.clone(), csl_json_to_entry_with_key(v, id)))
        .collect();

    // If any citation requests `unsorted: true` and the style sorts citations, keep a
    // clone of the style with `citation.sort = None` for those requests.
    let need_unsorted = style.citation.sort.is_some()
        && req.citations.iter().any(|c| c.unsorted);
    let unsorted_style = if need_unsorted {
        let mut s = (*style).clone();
        s.citation.sort = None;
        Some(s)
    } else {
        None
    };

    let mut driver = BibliographyDriver::new();
    let mut sent: Vec<(&str, Vec<CiteItemMod<'_>>)> = Vec::new();
    let mut cited_ids: HashSet<&str> = HashSet::new();

    for c in &req.citations {
        let mut c_items: Vec<CitationItem<'_, Entry>> = Vec::new();
        let mut mods: Vec<CiteItemMod<'_>> = Vec::new();

        for ci in &c.items {
            let Some(entry) = entries.get(&ci.id) else {
                continue;
            };
            cited_ids.insert(ci.id.as_str());

            let locator = ci
                .locator
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|loc_str| {
                    let kind = parse_locator_label(ci.label.as_deref());
                    SpecificLocator(kind, LocatorPayload::Str(loc_str))
                });

            let purpose = if ci.author_only {
                Some(CitePurpose::Author)
            } else {
                None
            };

            c_items.push(CitationItem::new(entry, locator, None, false, purpose));
            mods.push(CiteItemMod {
                prefix: ci.prefix.as_deref(),
                suffix: ci.suffix.as_deref(),
                suppress_author: ci.suppress_author && !ci.author_only,
            });
        }

        if c_items.is_empty() {
            continue;
        }

        let note_number = if is_note && c.note_index > 0 {
            Some(c.note_index)
        } else {
            None
        };

        let cite_style: &IndependentStyle = if c.unsorted {
            unsorted_style.as_ref().unwrap_or(&style)
        } else {
            &style
        };

        driver.citation(CitationRequest::new(
            c_items,
            cite_style,
            locale_code.clone(),
            &locale_files,
            note_number,
        ));
        sent.push((c.citation_id.as_str(), mods));
    }

    // Add uncited items after all real citations so they never affect ibid/note numbering,
    // while still appearing in the bibliography.
    if req.want_bibliography && style.bibliography.is_some() {
        let mut seen_uncited: HashSet<&str> = HashSet::new();
        for id in &req.uncited {
            if cited_ids.contains(id.as_str()) || !seen_uncited.insert(id.as_str()) {
                continue;
            }
            if let Some(entry) = entries.get(id) {
                driver.citation(CitationRequest::new(
                    vec![CitationItem::new(entry, None, None, true, None)],
                    &style,
                    locale_code.clone(),
                    &locale_files,
                    None,
                ));
            }
        }
    }

    let rendered = driver.finish(BibliographyRequest::new(
        &style,
        locale_code,
        &locale_files,
    ));

    let mut citations_out: BTreeMap<String, String> = BTreeMap::new();
    for ((cid, mods), rc) in sent.iter().zip(rendered.citations.iter()) {
        citations_out.insert((*cid).to_owned(), render_citation_html(&rc.citation, mods));
    }

    let bibliography = if req.want_bibliography {
        match rendered.bibliography {
            Some(ref bib) if !bib.items.is_empty() => {
                let bib_entries: Vec<DocBibEntryOut> = bib
                    .items
                    .iter()
                    .map(|item| DocBibEntryOut {
                        ids: vec![item.key.clone()],
                        html: render_bib_entry_html(item),
                    })
                    .collect();

                let maxoffset = if bib.second_field_align.is_some() {
                    bib.items
                        .iter()
                        .filter_map(|item| item.first_field.as_ref())
                        .map(|ff| render_child_plain(ff).chars().count())
                        .max()
                        .unwrap_or(0)
                } else {
                    0
                };

                let sfa_val = match bib.second_field_align {
                    Some(SecondFieldAlign::Flush) => Value::String("flush".to_owned()),
                    Some(SecondFieldAlign::Margin) => Value::String("margin".to_owned()),
                    None => Value::Bool(false),
                };

                Some(DocBibliographyOut {
                    entries: bib_entries,
                    params: DocBibParamsOut {
                        hangingindent: bib.hanging_indent,
                        second_field_align: sfa_val,
                        linespacing: bib.line_spacing.get(),
                        entryspacing: bib.entry_spacing,
                        maxoffset,
                    },
                })
            }
            _ => None,
        }
    } else {
        None
    };

    Ok(FormatDocResponse {
        citations: citations_out,
        bibliography,
    })
}

pub fn hayagriva_format_doc_json(req_json: &str) -> CoreResult<String> {
    let req: FormatDocRequest = serde_json::from_str(req_json)
        .map_err(|e| CoreError::InvalidInput(format!("invalid format_doc request JSON: {e}")))?;
    let resp = format_doc(req)?;
    Ok(serde_json::to_string(&resp)?)
}
