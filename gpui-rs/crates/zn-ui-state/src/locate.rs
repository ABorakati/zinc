//! Locate: the web addresses an item can be looked up at, and the search engines the Locate
//! menu offers (`gpui-ui/src/locate/{engines,openurl,item,menu}.ts`).
//!
//! Everything here is plain text in and text out: no window, no database, no network. The app
//! keeps the person's engine list (see `backend::menus_extra`) and shows the entries this module
//! builds in the item pane and in the item right-click menu.
//!
//! Engines follow Zotero's `locate/engines.json` and OpenSearch descriptions. A web address
//! template holds `{z:title}` (an item field), `{rft:aulast}` (an OpenURL field) and
//! `{searchTerms}` (the title). A trailing `?` (`{z:year?}`) means "leave it out when the item
//! has no value"; without it, an item with no value gets no link at all.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const ZOTERO_NS: &str = "http://www.zotero.org/namespaces/openSearch#";
const OPENSEARCH_NS: &str = "http://a9.com/-/spec/opensearch/1.1/";
const CTX_NS: &str = "info:ofi/fmt:kev:mtx:ctx";
const OPENURL_ITEM_NS: [&str; 5] = [
    "info:ofi/fmt:kev:mtx:journal",
    "info:ofi/fmt:kev:mtx:book",
    "info:ofi/fmt:kev:mtx:patent",
    "info:ofi/fmt:kev:mtx:sch_svc",
    "info:ofi/fmt:kev:mtx:dissertation",
];
const OPENSEARCH_NAMESPACES: [&str; 4] = [
    "http://a9.com/-/spec/opensearch/1.1/",
    "http://a9.com/-/spec/opensearch/1.0/",
    "http://a9.com/-/spec/opensearchdescription/1.1/",
    "http://a9.com/-/spec/opensearchdescription/1.0/",
];

// ---------------------------------------------------------------- items

/// One creator of an item, as the OpenURL builder reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocateCreator {
    pub last_name: String,
    pub first_name: String,
    /// A single-field name ("Aristotle", "World Health Organization").
    pub name: String,
}

/// The item fields the Locate entries read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocateItem {
    pub item_type: String,
    pub title: String,
    pub doi: String,
    pub url: String,
    pub date: String,
    pub publication_title: String,
    pub journal_abbreviation: String,
    pub book_title: String,
    pub proceedings_title: String,
    pub container_title: String,
    pub volume: String,
    pub issue: String,
    pub pages: String,
    pub issn: String,
    pub isbn: String,
    pub pmid: String,
    pub pmcid: String,
    pub extra: String,
    pub creators: Vec<LocateCreator>,
}

fn data_text(data: &Map<String, Value>, field: &str) -> String {
    match data.get(field) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

impl LocateItem {
    /// Read the fields from an item's data (the Zotero item JSON).
    pub fn from_data(data: &Map<String, Value>) -> Self {
        let creators = data
            .get("creators")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_object)
                    .map(|c| LocateCreator {
                        last_name: data_text(c, "lastName"),
                        first_name: data_text(c, "firstName"),
                        name: data_text(c, "name"),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            item_type: data_text(data, "itemType"),
            title: data_text(data, "title"),
            doi: data_text(data, "DOI"),
            url: data_text(data, "url"),
            date: data_text(data, "date"),
            publication_title: data_text(data, "publicationTitle"),
            journal_abbreviation: data_text(data, "journalAbbreviation"),
            book_title: data_text(data, "bookTitle"),
            proceedings_title: data_text(data, "proceedingsTitle"),
            container_title: data_text(data, "containerTitle"),
            volume: data_text(data, "volume"),
            issue: data_text(data, "issue"),
            pages: data_text(data, "pages"),
            issn: data_text(data, "ISSN"),
            isbn: data_text(data, "ISBN"),
            pmid: {
                let v = data_text(data, "PMID");
                if v.is_empty() {
                    data_text(data, "pmid")
                } else {
                    v
                }
            },
            pmcid: {
                let v = data_text(data, "PMCID");
                if v.is_empty() {
                    data_text(data, "pmcid")
                } else {
                    v
                }
            },
            extra: data_text(data, "extra"),
            creators,
        }
    }

    /// The value of a Zotero item field by name (`{z:title}` in an engine template).
    fn field(&self, name: &str) -> Option<&str> {
        let v = match name {
            "itemType" => &self.item_type,
            "title" => &self.title,
            "DOI" => &self.doi,
            "url" => &self.url,
            "date" => &self.date,
            "publicationTitle" => &self.publication_title,
            "journalAbbreviation" => &self.journal_abbreviation,
            "bookTitle" => &self.book_title,
            "proceedingsTitle" => &self.proceedings_title,
            "containerTitle" => &self.container_title,
            "volume" => &self.volume,
            "issue" => &self.issue,
            "pages" => &self.pages,
            "ISSN" => &self.issn,
            "ISBN" => &self.isbn,
            "PMID" => &self.pmid,
            "PMCID" => &self.pmcid,
            "extra" => &self.extra,
            _ => return None,
        };
        (!v.is_empty()).then_some(v.as_str())
    }
}

// ---------------------------------------------------------------- OpenURL

/// `encodeURIComponent`: everything except letters, digits and `-_.!~*'()` is escaped.
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `encodeURI`: like [`encode_component`] but keeps the characters that structure an address.
fn encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'\''
                    | b'('
                    | b')'
                    | b';'
                    | b'/'
                    | b'?'
                    | b':'
                    | b'@'
                    | b'&'
                    | b'='
                    | b'+'
                    | b'$'
                    | b','
                    | b'#'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `URLSearchParams` text for one value: a space is `+`, letters, digits and `*-._` stay.
fn encode_form(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_book_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "book" | "bookSection" | "encyclopediaArticle" | "dictionaryEntry" | "thesis" | "report"
    )
}

fn genre_of(item_type: &str) -> &'static str {
    match item_type {
        "journalArticle" | "magazineArticle" | "newspaperArticle" => "article",
        "conferencePaper" => "conference",
        "preprint" => "preprint",
        "book" => "book",
        "bookSection" | "encyclopediaArticle" | "dictionaryEntry" => "bookitem",
        "thesis" => "dissertation",
        "report" => "report",
        _ => "document",
    }
}

/// "doi:10.1/x", "https://doi.org/10.1/x" and "10.1/x" all become "10.1/x".
pub fn normalize_doi(raw: &str) -> String {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
    ] {
        if lower.starts_with(prefix) {
            return s[prefix.len()..].trim().to_owned();
        }
    }
    if lower.starts_with("doi:") {
        return s[4..].trim().to_owned();
    }
    s.to_owned()
}

/// The first `Label: value` line of the Extra field.
fn extra_value(extra: &str, label: &str) -> Option<String> {
    for line in extra.lines() {
        let line = line.trim();
        if line.len() > label.len()
            && line.is_char_boundary(label.len())
            && line[..label.len()].eq_ignore_ascii_case(label)
            && line[label.len()..].starts_with(':')
        {
            let value = line[label.len() + 1..].trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// The DOI of the item: the field, else a `DOI:` line of Extra.
pub fn doi_of(item: &LocateItem) -> String {
    let direct = normalize_doi(&item.doi);
    if !direct.is_empty() {
        return direct;
    }
    extra_value(&item.extra, "DOI")
        .map(|d| normalize_doi(d.split_whitespace().next().unwrap_or("")))
        .unwrap_or_default()
}

/// Validate and normalize a PubMed ID to pure ASCII digits (e.g. `"PMID: 12345678"` -> `"12345678"`).
/// Rejects empty values, non-digit characters (preventing URL injection), and implausibly long strings.
pub fn normalize_pmid(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let stripped = if s.len() >= 5 && s.is_char_boundary(5) && s[..5].eq_ignore_ascii_case("pmid:") {
        s[5..].trim()
    } else {
        s
    };
    if !stripped.is_empty()
        && stripped.len() <= 20
        && stripped.bytes().all(|b| b.is_ascii_digit())
    {
        Some(stripped.to_owned())
    } else {
        None
    }
}

/// Validate and normalize a PubMed Central ID to `"PMC<digits>"`
/// (e.g. `"1234567"`, `"pmc1234567"`, or `"PMCID: PMC1234567"` -> `"PMC1234567"`).
/// Rejects empty values, non-digit characters (preventing URL injection), and implausibly long strings.
pub fn normalize_pmcid(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let s = if s.len() >= 6 && s.is_char_boundary(6) && s[..6].eq_ignore_ascii_case("pmcid:") {
        s[6..].trim()
    } else {
        s
    };
    let digits = if s.len() >= 3 && s.is_char_boundary(3) && s[..3].eq_ignore_ascii_case("pmc") {
        s[3..].trim()
    } else {
        s
    };
    if !digits.is_empty()
        && digits.len() <= 20
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        Some(format!("PMC{digits}"))
    } else {
        None
    }
}

/// Extract a validated PMID from an item JSON map (`PMID`/`pmid` field, else a `PMID:` line in `extra`).
pub fn extract_pmid_from_data(data: &Map<String, Value>) -> Option<String> {
    for field in ["PMID", "pmid"] {
        if let Some(norm) = normalize_pmid(&data_text(data, field)) {
            return Some(norm);
        }
    }
    let extra = data_text(data, "extra");
    extra_value(&extra, "PMID").and_then(|v| normalize_pmid(&v))
}

/// Extract a validated PMCID from an item JSON map (`PMCID`/`pmcid` field, else a `PMCID:` line in `extra`).
pub fn extract_pmcid_from_data(data: &Map<String, Value>) -> Option<String> {
    for field in ["PMCID", "pmcid"] {
        if let Some(norm) = normalize_pmcid(&data_text(data, field)) {
            return Some(norm);
        }
    }
    let extra = data_text(data, "extra");
    extra_value(&extra, "PMCID").and_then(|v| normalize_pmcid(&v))
}

/// Extract a validated PMID from an [`zn_db::db::items::ItemDetail`].
pub fn extract_pmid(detail: &zn_db::db::items::ItemDetail) -> Option<String> {
    extract_pmid_from_data(&detail.data)
}

/// Extract a validated PMCID from an [`zn_db::db::items::ItemDetail`].
pub fn extract_pmcid(detail: &zn_db::db::items::ItemDetail) -> Option<String> {
    extract_pmcid_from_data(&detail.data)
}

/// PMID from the field, else from a `PMID: 1234` line of Extra.
pub fn pmid_of(item: &LocateItem) -> String {
    normalize_pmid(&item.pmid)
        .or_else(|| extra_value(&item.extra, "PMID").and_then(|v| normalize_pmid(&v)))
        .unwrap_or_default()
}

/// PMCID from the field, else from a `PMCID: PMC1234` line of Extra.
pub fn pmcid_of(item: &LocateItem) -> String {
    normalize_pmcid(&item.pmcid)
        .or_else(|| extra_value(&item.extra, "PMCID").and_then(|v| normalize_pmcid(&v)))
        .unwrap_or_default()
}

/// PubMed article URL for the item, when it carries a valid PMID.
pub fn pubmed_url(item: &LocateItem) -> Option<String> {
    let pmid = pmid_of(item);
    (!pmid.is_empty()).then(|| format!("https://pubmed.ncbi.nlm.nih.gov/{pmid}/"))
}

/// PubMed Central article URL for the item, when it carries a valid PMCID.
pub fn pmc_url(item: &LocateItem) -> Option<String> {
    let pmcid = pmcid_of(item);
    (!pmcid.is_empty()).then(|| format!("https://pmc.ncbi.nlm.nih.gov/articles/{pmcid}/"))
}

/// "123-145", "123–145", "123--145" and "123 to 145" split; a single page stays as the start page.
pub fn page_range(pages: &str) -> (Option<String>, Option<String>) {
    let s = pages.trim();
    if s.is_empty() {
        return (None, None);
    }
    let is_dash = |c: char| matches!(c, '-' | '–' | '—');
    for (i, _) in s.char_indices().skip(1) {
        let left = &s[..i];
        if left.chars().any(char::is_whitespace) {
            break;
        }
        let rest = s[i..].trim_start();
        let spaced = rest.len() != s[i..].len();
        let after = if rest.starts_with(is_dash) {
            Some(rest.trim_start_matches(is_dash))
        } else if rest.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("to"))
            && (spaced || !left.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            && !rest[2..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            Some(&rest[2..])
        } else {
            None
        };
        if let Some(after) = after {
            let after = after.trim_start();
            if !after.is_empty() && !after.chars().any(char::is_whitespace) {
                return (Some(left.to_owned()), Some(after.to_owned()));
            }
        }
    }
    (Some(s.to_owned()), None)
}

/// True when the item has enough to ask a resolver about.
pub fn has_lookup_data(item: &LocateItem) -> bool {
    !item.title.trim().is_empty()
        || !normalize_doi(&item.doi).is_empty()
        || !item.issn.trim().is_empty()
        || !item.isbn.trim().is_empty()
        || !item.publication_title.trim().is_empty()
        || !item.book_title.trim().is_empty()
}

/// The OpenURL 1.0 (KEV) query for the item, without the resolver address.
pub fn open_url_params(item: &LocateItem) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: &str| {
        let v = v.trim();
        if !v.is_empty() {
            out.push((k.to_owned(), v.to_owned()));
        }
    };
    let journal = !is_book_type(&item.item_type);
    let first_nonempty = |values: [&str; 3]| -> String {
        values
            .iter()
            .map(|v| v.trim())
            .find(|v| !v.is_empty())
            .unwrap_or("")
            .to_owned()
    };
    let jtitle = first_nonempty([
        item.publication_title.as_str(),
        item.journal_abbreviation.as_str(),
        item.proceedings_title.as_str(),
    ]);

    put("url_ver", "Z39.88-2004");
    put("ctx_ver", "Z39.88-2004");
    put(
        "rft_val_fmt",
        if journal {
            "info:ofi/fmt:kev:mtx:journal"
        } else {
            "info:ofi/fmt:kev:mtx:book"
        },
    );
    put("rft.genre", genre_of(&item.item_type));

    if journal {
        put("rft.atitle", &item.title);
    } else if matches!(
        item.item_type.as_str(),
        "bookSection" | "encyclopediaArticle" | "dictionaryEntry"
    ) {
        put("rft.atitle", &item.title);
        put("rft.btitle", &item.book_title);
    } else {
        put("rft.btitle", &item.title);
    }

    if journal {
        let j = if jtitle.is_empty() {
            item.container_title.trim().to_owned()
        } else {
            jtitle
        };
        put("rft.jtitle", &j);
    }
    put("rft.volume", &item.volume);
    put("rft.issue", &item.issue);

    let (spage, epage) = page_range(&item.pages);
    put("rft.spage", spage.as_deref().unwrap_or(""));
    put("rft.epage", epage.as_deref().unwrap_or(""));

    put("rft.date", &item.date);
    put("rft.issn", &item.issn);
    put("rft.isbn", &item.isbn);

    let creator = item
        .creators
        .iter()
        .find(|c| !c.last_name.trim().is_empty() || !c.name.trim().is_empty())
        .or_else(|| item.creators.first());
    if let Some(c) = creator {
        let last = if c.last_name.trim().is_empty() {
            c.name.trim()
        } else {
            c.last_name.trim()
        };
        put("rft.aulast", last);
        put("rft.aufirst", &c.first_name);
    }

    let doi = doi_of(item);
    if !doi.is_empty() {
        out.push(("rft_id".to_owned(), format!("info:doi/{doi}")));
    }
    let pmid = pmid_of(item);
    if !pmid.is_empty() {
        out.push(("rft_id".to_owned(), format!("info:pmid/{pmid}")));
    }
    out
}

/// The complete resolver link, or `None` when no valid resolver or no lookup data is available.
pub fn build_open_url(item: &LocateItem, resolver: &str) -> Option<String> {
    let base = resolver.trim();
    let lower = base.to_ascii_lowercase();
    let http = lower.starts_with("http://") || lower.starts_with("https://");
    if !http || base.chars().any(char::is_whitespace) || !has_lookup_data(item) {
        return None;
    }
    let query = open_url_params(item)
        .iter()
        .map(|(k, v)| format!("{}={}", encode_form(k), encode_form(v)))
        .collect::<Vec<_>>()
        .join("&");
    let (head, fragment) = match base.find('#') {
        Some(pos) => (&base[..pos], &base[pos..]),
        None => (base, ""),
    };
    let sep = if head.contains('?') {
        if head.ends_with('?') || head.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    Some(format!("{head}{sep}{query}{fragment}"))
}

/// The item's web address (http and https only), else `https://doi.org/<DOI>`.
pub fn view_online_url(item: &LocateItem) -> Option<String> {
    let url = item.url.trim();
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(url.to_owned());
    }
    let doi = normalize_doi(&item.doi);
    (!doi.is_empty()).then(|| format!("https://doi.org/{}", encode_uri(&doi)))
}

/// A Google Scholar search for the item's title.
pub fn google_scholar_url(title: &str) -> Option<String> {
    let q = title.trim();
    (!q.is_empty()).then(|| {
        format!(
            "https://scholar.google.com/scholar?q={}",
            encode_component(q)
        )
    })
}

// ---------------------------------------------------------------- engines

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocateMethod {
    #[default]
    #[serde(rename = "GET")]
    Get,
    #[serde(rename = "POST")]
    Post,
}

/// One search engine of the Locate menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocateEngine {
    pub name: String,
    pub alias: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_source_uri: Option<String>,
    pub url_template: String,
    /// Extra query parameters; a value may be a `{ns:param}` reference.
    #[serde(default)]
    pub url_params: BTreeMap<String, String>,
    /// Namespace prefix to address, as declared by the engine.
    #[serde(default)]
    pub url_namespaces: BTreeMap<String, String>,
    #[serde(default)]
    pub method: LocateMethod,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
}

fn enabled_default() -> bool {
    true
}

/// Zotero's built-in engine set: Google Scholar.
pub fn default_engines() -> Vec<LocateEngine> {
    vec![LocateEngine {
        name: "Google Scholar".into(),
        alias: "Untitled".into(),
        description: Some("Google Scholar Search".into()),
        icon: None,
        icon_source_uri: Some("chrome://zotero/skin/logos/google-scholar.ico".into()),
        url_template: "https://scholar.google.com/scholar?as_q=&as_epq={z:title}&as_occt=title&as_sauthors={rft:aufirst?}+{rft:aulast?}&as_ylo={z:year?}&as_yhi={z:year?}&as_sdt=1.&as_sdtp=on&as_sdtf=&as_sdts=22&".into(),
        url_params: BTreeMap::new(),
        url_namespaces: BTreeMap::from([
            ("rft".to_owned(), "info:ofi/fmt:kev:mtx:journal".to_owned()),
            ("z".to_owned(), ZOTERO_NS.to_owned()),
            (String::new(), OPENSEARCH_NS.to_owned()),
        ]),
        method: LocateMethod::Get,
        enabled: true,
    }]
}

fn nonblank(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn string_map(v: Option<&Value>) -> BTreeMap<String, String> {
    // Zotero keeps named params on a JS array, which JSON drops: the stored value is usually `[]`.
    match v {
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, x)| x.as_str().map(|s| (k.clone(), s.to_owned())))
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// One entry of Zotero's `engines.json`, or `None` when it cannot be used.
pub fn parse_zotero_engine(raw: &Value) -> Option<LocateEngine> {
    let o = raw.as_object()?;
    let name = nonblank(o.get("_name"))?;
    let url_template = nonblank(o.get("_urlTemplate"))?;
    Some(LocateEngine {
        alias: nonblank(o.get("_alias")).unwrap_or_else(|| name.clone()),
        description: nonblank(o.get("_description")),
        icon: nonblank(o.get("_icon")),
        icon_source_uri: nonblank(o.get("_iconSourceURI")),
        url_template,
        url_params: string_map(o.get("_urlParams")),
        url_namespaces: string_map(o.get("_urlNamespaces")),
        method: match o.get("_method").and_then(Value::as_str) {
            Some(m) if m.eq_ignore_ascii_case("post") => LocateMethod::Post,
            _ => LocateMethod::Get,
        },
        enabled: o.get("_hidden").and_then(Value::as_bool) != Some(true),
        name,
    })
}

/// Zotero's `engines.json` text as engines (unusable entries are dropped).
pub fn parse_zotero_engines(text: &str) -> Result<Vec<LocateEngine>, String> {
    let text = text.trim_start_matches('\u{feff}');
    let value: Value =
        serde_json::from_str(text).map_err(|_| "That file is not a list of engines".to_owned())?;
    let list = value
        .as_array()
        .ok_or_else(|| "That file is not a list of engines".to_owned())?;
    Ok(list.iter().filter_map(parse_zotero_engine).collect())
}

fn decode_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail.find(';').filter(|&n| n <= 10) else {
            out.push('&');
            rest = &rest[amp + 1..];
            continue;
        };
        let entity = tail[1..semi].to_ascii_lowercase();
        let decoded = match entity.as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[amp + semi + 1..];
            }
            None if entity.starts_with('#') => rest = &rest[amp + semi + 1..],
            None => {
                out.push('&');
                rest = &rest[amp + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One start, end or empty-element tag of an XML document.
struct XmlTag {
    /// The name without its namespace prefix.
    local: String,
    /// The part before the colon of the name (empty when there is none).
    prefix: String,
    attrs: BTreeMap<String, String>,
    closing: bool,
    self_closing: bool,
    start: usize,
    end: usize,
}

fn parse_attrs(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && !(bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b':' | b'.' | b'-'))
        {
            i += 1;
        }
        if i == name_start {
            break;
        }
        let name = &text[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            continue;
        }
        let quote = bytes[i];
        let value_start = i + 1;
        let Some(len) = bytes[value_start..].iter().position(|&b| b == quote) else {
            break;
        };
        out.insert(
            name.to_owned(),
            decode_xml(&text[value_start..value_start + len]),
        );
        i = value_start + len + 1;
    }
    out
}

/// Every element tag of the document, skipping comments, declarations and CDATA sections.
fn xml_tags(xml: &str) -> Vec<XmlTag> {
    let mut tags = Vec::new();
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find('<') {
        let start = pos + rel;
        let rest = &xml[start..];
        if rest.starts_with("<!--") {
            pos = rest.find("-->").map_or(xml.len(), |n| start + n + 3);
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            pos = rest.find("]]>").map_or(xml.len(), |n| start + n + 3);
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            pos = rest.find('>').map_or(xml.len(), |n| start + n + 1);
            continue;
        }
        // The end of the tag: the first `>` outside quotes.
        let mut quote: Option<u8> = None;
        let mut end = None;
        for (i, b) in rest.bytes().enumerate().skip(1) {
            match (quote, b) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(b),
                (None, b'>') => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let inner = &rest[1..end];
        let closing = inner.starts_with('/');
        let self_closing = inner.ends_with('/');
        let body = inner.trim_start_matches('/').trim_end_matches('/');
        let name_len = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
        let qname = &body[..name_len];
        let (prefix, local) = match qname.split_once(':') {
            Some((p, l)) => (p.to_owned(), l.to_owned()),
            None => (String::new(), qname.to_owned()),
        };
        tags.push(XmlTag {
            local,
            prefix,
            attrs: parse_attrs(&body[name_len..]),
            closing,
            self_closing,
            start,
            end: start + end + 1,
        });
        pos = start + end + 1;
    }
    tags
}

/// The text of the first `<tag>…</tag>`, trimmed; `None` when absent or empty.
fn text_of(xml: &str, tags: &[XmlTag], local: &str) -> Option<String> {
    let (i, open) = tags
        .iter()
        .enumerate()
        .find(|(_, t)| !t.closing && !t.self_closing && t.local.eq_ignore_ascii_case(local))?;
    let close = tags[i + 1..]
        .iter()
        .find(|t| t.closing && t.local.eq_ignore_ascii_case(local))?;
    Some(inner_text(&xml[open.end..close.start])).filter(|s| !s.is_empty())
}

fn inner_text(raw: &str) -> String {
    let trimmed = raw.trim();
    let text = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(trimmed);
    decode_xml(text).trim().to_owned()
}

/// An OpenSearch description document as an engine (Zotero's `LocateEngine.initWithXML`):
/// the names, the first `text/html` `Url` (rel `results` or none), its `Param` children and the
/// namespaces the document declares, and a 16x16 (or unsized) icon.
pub fn parse_open_search(xml: &str) -> Result<LocateEngine, String> {
    let tags = xml_tags(xml);
    let root = tags
        .iter()
        .find(|t| !t.closing)
        .ok_or_else(|| "That is not an XML document".to_owned())?;
    let ns_key = if root.prefix.is_empty() {
        "xmlns".to_owned()
    } else {
        format!("xmlns:{}", root.prefix)
    };
    match root.attrs.get(&ns_key) {
        Some(ns) if OPENSEARCH_NAMESPACES.contains(&ns.as_str()) => {}
        _ => return Err("That is not an OpenSearch description".to_owned()),
    }

    let short_name = text_of(xml, &tags, "ShortName");
    let name = text_of(xml, &tags, "LongName")
        .or_else(|| short_name.clone())
        .ok_or_else(|| "The OpenSearch description has no name".to_owned())?;

    let mut url_index = None;
    for (i, t) in tags.iter().enumerate() {
        if t.closing || !t.local.eq_ignore_ascii_case("Url") {
            continue;
        }
        if t.attrs.get("type").map(String::as_str) != Some("text/html") {
            continue;
        }
        if t.attrs.get("rel").is_some_and(|r| r != "results") {
            continue;
        }
        url_index = Some(i);
        break;
    }
    let url_index =
        url_index.ok_or_else(|| "No web search address found in the description".to_owned())?;
    let url_tag = &tags[url_index];
    let url_template = url_tag
        .attrs
        .get("template")
        .filter(|t| !t.is_empty())
        .cloned()
        .ok_or_else(|| "The search address has no template".to_owned())?;

    let mut url_namespaces = BTreeMap::new();
    for attrs in [&root.attrs, &url_tag.attrs] {
        for (k, v) in attrs {
            if k == "xmlns" {
                url_namespaces.insert(String::new(), v.clone());
            } else if let Some(prefix) = k.strip_prefix("xmlns:") {
                url_namespaces.insert(prefix.to_owned(), v.clone());
            }
        }
    }

    let mut url_params = BTreeMap::new();
    if !url_tag.self_closing {
        for t in &tags[url_index + 1..] {
            if t.closing && t.local.eq_ignore_ascii_case("Url") {
                break;
            }
            if !t.closing && t.local.eq_ignore_ascii_case("Param") {
                if let Some(param) = t.attrs.get("name") {
                    url_params.insert(
                        param.clone(),
                        t.attrs.get("value").cloned().unwrap_or_default(),
                    );
                }
            }
        }
    }

    let mut icon_source_uri = None;
    for (i, t) in tags.iter().enumerate() {
        if t.closing || t.self_closing || !t.local.eq_ignore_ascii_case("Image") {
            continue;
        }
        let unsized_icon = !t.attrs.contains_key("width") && !t.attrs.contains_key("height");
        let small = t.attrs.get("width").map(String::as_str) == Some("16")
            && t.attrs.get("height").map(String::as_str) == Some("16");
        if !(unsized_icon || small) {
            continue;
        }
        if let Some(close) = tags[i + 1..]
            .iter()
            .find(|c| c.closing && c.local.eq_ignore_ascii_case("Image"))
        {
            let text = inner_text(&xml[t.end..close.start]);
            if !text.is_empty() {
                icon_source_uri = Some(text);
            }
        }
    }

    Ok(LocateEngine {
        alias: short_name.unwrap_or_else(|| name.clone()),
        description: text_of(xml, &tags, "Description"),
        icon: None,
        icon_source_uri,
        url_template,
        url_params,
        url_namespaces,
        method: if url_tag
            .attrs
            .get("method")
            .is_some_and(|m| m.eq_ignore_ascii_case("post"))
        {
            LocateMethod::Post
        } else {
            LocateMethod::Get
        },
        enabled: true,
        name,
    })
}

// ---------------------------------------------------------------- expansion

struct Context {
    /// OpenURL key to its values, in order.
    map: BTreeMap<String, Vec<String>>,
    query: String,
}

fn context_of(item: &LocateItem) -> Context {
    let pairs = open_url_params(item);
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, v) in &pairs {
        map.entry(k.clone()).or_default().push(v.clone());
    }
    let query = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
        .collect::<Vec<_>>()
        .join("&");
    Context { map, query }
}

fn present(v: Option<&Vec<String>>) -> Option<Vec<String>> {
    v.filter(|v| !v.is_empty()).cloned()
}

/// The values of `{prefix:param}` for the item, or `None` when the item has none.
fn lookup_param(
    item: &LocateItem,
    ctx: &Context,
    engine: &LocateEngine,
    prefix: Option<&str>,
    param: &str,
) -> Option<Vec<String>> {
    let title = item.title.as_str();
    let Some(prefix) = prefix else {
        return (param == "searchTerms" && !title.is_empty()).then(|| vec![title.to_owned()]);
    };
    let ns = engine.url_namespaces.get(prefix)?.as_str();
    if OPENURL_ITEM_NS.contains(&ns) {
        if param == "title" {
            return (!title.is_empty()).then(|| vec![title.to_owned()]);
        }
        return present(ctx.map.get(&format!("rft.{param}")));
    }
    if ns == CTX_NS {
        let key = match param {
            "version" => "ctx_ver",
            "identifier" => "rfr_id",
            "format" => "rft_val_fmt",
            _ => return None,
        };
        return present(ctx.map.get(key));
    }
    if ns == ZOTERO_NS {
        if param == "openURL" {
            return (!ctx.query.is_empty()).then(|| vec![ctx.query.clone()]);
        }
        if param == "year" {
            let date = ctx.map.get("rft.date").and_then(|d| d.first())?;
            return Some(vec![date.chars().take(4).collect()]);
        }
        return item.field(param).map(|v| vec![v.to_owned()]);
    }
    None
}

/// Split `ns:param?` (the inside of a placeholder) into prefix, parameter and "optional".
fn parse_placeholder(inner: &str) -> Option<(Option<&str>, &str, bool)> {
    let (prefix, rest) = match inner.split_once(':') {
        Some((p, r)) if !p.is_empty() => (Some(p), r),
        Some(_) => return None,
        None => (None, inner),
    };
    if rest.contains(':') {
        return None;
    }
    let (param, optional) = match rest.strip_suffix('?') {
        Some(p) => (p, true),
        None => (rest, false),
    };
    if param.is_empty() || param.contains('?') {
        return None;
    }
    Some((prefix, param, optional))
}

/// The web address (and form body for POST engines) of an engine for an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub url: String,
    pub post_data: Option<String>,
}

/// Zotero's `getItemSubmission`: `None` when a required `{param}` has no value for the item.
pub fn engine_submission(engine: &LocateEngine, item: &LocateItem) -> Option<Submission> {
    let ctx = context_of(item);
    let template = engine.url_template.as_str();
    let mut url = String::with_capacity(template.len() + 64);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|n| open + n) else {
            break;
        };
        let inner = &rest[open + 1..close];
        match parse_placeholder(inner) {
            Some((prefix, param, optional)) => {
                url.push_str(&rest[..open]);
                match lookup_param(item, &ctx, engine, prefix, param) {
                    Some(values) => url.push_str(&encode_component(&values[0])),
                    None if optional => {}
                    None => return None,
                }
                rest = &rest[close + 1..];
            }
            None => {
                url.push_str(&rest[..open + 1]);
                rest = &rest[open + 1..];
            }
        }
    }
    url.push_str(rest);

    let mut extra: Vec<String> = Vec::new();
    for (name, value) in &engine.url_params {
        let reference = value
            .strip_prefix('{')
            .and_then(|v| v.strip_suffix('}'))
            .and_then(parse_placeholder);
        match reference {
            None => extra.push(format!(
                "{}={}",
                encode_component(name),
                encode_component(value)
            )),
            Some((prefix, param, optional)) => {
                match lookup_param(item, &ctx, engine, prefix, param) {
                    Some(values) => {
                        for v in values {
                            extra.push(format!(
                                "{}={}",
                                encode_component(name),
                                encode_component(&v)
                            ));
                        }
                    }
                    None if optional => {}
                    None => return None,
                }
            }
        }
    }
    let mut post_data = None;
    if !extra.is_empty() {
        if engine.method == LocateMethod::Post {
            post_data = Some(extra.join("&"));
        } else {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&extra.join("&"));
        }
    }
    Some(Submission { url, post_data })
}

/// The address to open for a GET engine; `None` for POST engines or an item the engine cannot use.
pub fn engine_url(engine: &LocateEngine, item: &LocateItem) -> Option<String> {
    if engine.method == LocateMethod::Post {
        return None;
    }
    let submission = engine_submission(engine, item)?;
    let lower = submission.url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    // A value in the host part can leave something that is not an address ("%3A.example").
    let after_scheme = submission.url.split_once("://")?.1;
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if host.is_empty() || host.contains('%') || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some(submission.url)
}

// ---------------------------------------------------------------- the menu

/// What choosing an entry of the Locate menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocateTarget {
    /// Open this address in the web browser.
    Url(String),
    /// Show this attachment's file in the file manager.
    ShowFile(String),
}

/// One row of the Locate menu. A row that does not apply to the item has no target and is
/// drawn greyed out, as in Zotero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocateEntry {
    pub label: String,
    pub icon: &'static str,
    pub target: Option<LocateTarget>,
    /// A short note shown beside the label.
    pub hint: Option<String>,
}

/// Zotero's Locate menu: View Online, Library Lookup, Search Google Scholar, Show File, then
/// the person's enabled engines after a divider (`separator_before`).
pub fn locate_entries(
    item: &LocateItem,
    file_key: Option<&str>,
    resolver: &str,
    engines: &[LocateEngine],
) -> (Vec<LocateEntry>, usize) {
    let enabled: Vec<&LocateEngine> = engines.iter().filter(|e| e.enabled).collect();
    // Zotero's default engine is Google Scholar: while it is on it stands in for the built-in row.
    let scholar_engine = enabled
        .iter()
        .any(|e| e.name.eq_ignore_ascii_case("google scholar"));
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    let mut out = vec![
        LocateEntry {
            label: tr(MsgId::LocateViewOnline).to_string(),
            icon: "globe",
            target: view_online_url(item).map(LocateTarget::Url),
            hint: None,
        },
        LocateEntry {
            label: tr(MsgId::LocateLibraryLookup).to_string(),
            icon: "library",
            target: build_open_url(item, resolver).map(LocateTarget::Url),
            hint: resolver
                .trim()
                .is_empty()
                .then(|| zn_i18n::t(zn_i18n::MsgId::StateLocateSetInSettings).to_string()),
        },
    ];
    if !scholar_engine {
        out.push(LocateEntry {
            label: tr(MsgId::LocateGoogleScholar).to_string(),
            icon: "graduation-cap",
            target: google_scholar_url(&item.title).map(LocateTarget::Url),
            hint: None,
        });
    }
    if !enabled
        .iter()
        .any(|e| e.name.eq_ignore_ascii_case("view on pubmed"))
        && let Some(url) = pubmed_url(item)
    {
        out.push(LocateEntry {
            label: tr(MsgId::LocatePubMed).to_string(),
            icon: "globe",
            target: Some(LocateTarget::Url(url)),
            hint: None,
        });
    }
    if !enabled
        .iter()
        .any(|e| e.name.eq_ignore_ascii_case("view on pubmed central"))
        && let Some(url) = pmc_url(item)
    {
        out.push(LocateEntry {
            label: tr(MsgId::LocatePubMedCentral).to_string(),
            icon: "globe",
            target: Some(LocateTarget::Url(url)),
            hint: None,
        });
    }
    out.push(LocateEntry {
        label: tr(MsgId::ItemMenuShowFile).to_string(),
        icon: "folder-open",
        target: file_key.map(|k| LocateTarget::ShowFile(k.to_owned())),
        hint: None,
    });
    let separator_before = out.len();
    for engine in enabled {
        out.push(LocateEntry {
            label: engine.name.clone(),
            icon: "search",
            target: engine_url(engine, item).map(LocateTarget::Url),
            hint: None,
        });
    }
    (out, separator_before)
}

// ---------------------------------------------------------------- the list

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Add an engine, or replace the one with the same name (any capitals) in its place.
pub fn upsert_engine(list: &mut Vec<LocateEngine>, engine: LocateEngine) {
    match list.iter().position(|e| same_name(&e.name, &engine.name)) {
        Some(i) => list[i] = engine,
        None => list.push(engine),
    }
}

/// Move the engine at `index` by `delta` places (clamped to the list).
pub fn move_engine(list: &mut Vec<LocateEngine>, index: usize, delta: isize) {
    if index >= list.len() {
        return;
    }
    let to = (index as isize + delta).clamp(0, list.len() as isize - 1) as usize;
    if to != index {
        let engine = list.remove(index);
        list.insert(to, engine);
    }
}

/// Merge engines imported from Zotero: a same-named engine is replaced in place, new ones are
/// added at the end. Returns `(added, replaced)`.
pub fn merge_engines(list: &mut Vec<LocateEngine>, imported: Vec<LocateEngine>) -> (usize, usize) {
    let (mut added, mut replaced) = (0, 0);
    for engine in imported {
        if list.iter().any(|e| same_name(&e.name, &engine.name)) {
            replaced += 1;
        } else {
            added += 1;
        }
        upsert_engine(list, engine);
    }
    (added, replaced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn article() -> LocateItem {
        LocateItem::from_data(
            json!({
                "itemType": "journalArticle",
                "title": "Liver Transplant & Outcomes",
                "DOI": "https://doi.org/10.1056/NEJMoa2400123",
                "url": "",
                "date": "2024-03-05",
                "publicationTitle": "NEJM",
                "volume": "12",
                "pages": "1201 to 1215",
                "extra": "PMID: 123456\nother",
                "creators": [{"creatorType": "author", "firstName": "Ann", "lastName": "Smith"}]
            })
            .as_object()
            .unwrap(),
        )
    }

    #[test]
    fn page_ranges_split_on_dashes_and_to() {
        assert_eq!(
            page_range("123-145"),
            (Some("123".into()), Some("145".into()))
        );
        assert_eq!(
            page_range("123–145"),
            (Some("123".into()), Some("145".into()))
        );
        assert_eq!(
            page_range("123--145"),
            (Some("123".into()), Some("145".into()))
        );
        assert_eq!(
            page_range("123 to 145"),
            (Some("123".into()), Some("145".into()))
        );
        assert_eq!(page_range("e1001744"), (Some("e1001744".into()), None));
        assert_eq!(page_range("12 abc 13"), (Some("12 abc 13".into()), None));
        assert_eq!(page_range(""), (None, None));
    }

    #[test]
    fn open_url_carries_first_name_pmid_and_page_range() {
        let item = article();
        let url = build_open_url(&item, "https://lib.example/openurl?sid=z#top").unwrap();
        assert!(url.starts_with("https://lib.example/openurl?sid=z&url_ver=Z39.88-2004"));
        assert!(url.contains("rft.aufirst=Ann"));
        assert!(url.contains("rft.aulast=Smith"));
        assert!(url.contains("rft.spage=1201&rft.epage=1215"));
        assert!(url.contains("rft_id=info%3Adoi%2F10.1056%2FNEJMoa2400123"));
        assert!(url.contains("rft_id=info%3Apmid%2F123456"));
        assert!(url.contains("rft.atitle=Liver+Transplant+%26+Outcomes"));
        assert!(url.ends_with("#top"));
        assert!(build_open_url(&item, "").is_none());
        assert!(build_open_url(&item, "ftp://x").is_none());
        assert!(build_open_url(&LocateItem::default(), "https://lib.example/").is_none());
    }

    #[test]
    fn default_google_scholar_engine_fills_title_year_and_author() {
        let item = article();
        let engines = default_engines();
        let url = engine_url(&engines[0], &item).unwrap();
        assert!(url.starts_with(
            "https://scholar.google.com/scholar?as_q=&as_epq=Liver%20Transplant%20%26%20Outcomes&"
        ));
        assert!(url.contains("as_sauthors=Ann+Smith"));
        assert!(url.contains("as_ylo=2024&as_yhi=2024"));
        // Without a title the required {z:title} has no value: no link at all.
        let mut untitled = item.clone();
        untitled.title.clear();
        assert!(engine_url(&engines[0], &untitled).is_none());
        // Optional parts left out give empty text, not a failure.
        let mut bare = item;
        bare.creators.clear();
        bare.date.clear();
        let url = engine_url(&engines[0], &bare).unwrap();
        assert!(url.contains("as_sauthors=+&as_ylo=&as_yhi=&"));
    }

    #[test]
    fn search_terms_and_url_params_expand() {
        let engine = LocateEngine {
            name: "Example".into(),
            alias: "Example".into(),
            description: None,
            icon: None,
            icon_source_uri: None,
            url_template: "https://example.org/find?q={searchTerms}".into(),
            url_params: BTreeMap::from([
                ("doi".to_owned(), "{z:DOI?}".to_owned()),
                ("src".to_owned(), "zinc".to_owned()),
            ]),
            url_namespaces: BTreeMap::from([("z".to_owned(), ZOTERO_NS.to_owned())]),
            method: LocateMethod::Get,
            enabled: true,
        };
        let url = engine_url(&engine, &article()).unwrap();
        assert!(url.starts_with("https://example.org/find?q=Liver%20Transplant%20%26%20Outcomes&"));
        assert!(url.contains("src=zinc"));
        let post = LocateEngine {
            method: LocateMethod::Post,
            ..engine
        };
        assert!(
            engine_url(&post, &article()).is_none(),
            "POST engines cannot be opened from a link"
        );
    }

    #[test]
    fn zotero_engines_json_imports_usable_entries() {
        let text = r#"[
            {"_name":"WorldCat","_alias":"wc","_urlTemplate":"https://worldcat.org/search?q={rft:title}","_hidden":true,
             "_urlNamespaces":{"rft":"info:ofi/fmt:kev:mtx:book"},"_urlParams":[]},
            {"_name":"","_urlTemplate":"x"},
            {"_name":"NoTemplate"}
        ]"#;
        let engines = parse_zotero_engines(text).unwrap();
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0].name, "WorldCat");
        assert!(!engines[0].enabled, "_hidden turns an engine off");
        assert!(engines[0].url_params.is_empty());
        assert!(parse_zotero_engines("{}").is_err());
        assert!(parse_zotero_engines("not json").is_err());
    }

    #[test]
    fn open_search_description_becomes_an_engine() {
        let xml = r#"<?xml version="1.0"?>
<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/" xmlns:z="http://www.zotero.org/namespaces/openSearch#">
  <ShortName>Example</ShortName>
  <LongName>Example Library Search</LongName>
  <Description>Search the catalogue &amp; more</Description>
  <Image height="16" width="16" type="image/x-icon">https://example.org/favicon.ico</Image>
  <Url type="application/rss+xml" template="https://example.org/rss?q={searchTerms}"/>
  <Url type="text/html" template="https://example.org/s?q={z:title}">
    <Param name="mode" value="advanced"/>
  </Url>
</OpenSearchDescription>"#;
        let engine = parse_open_search(xml).unwrap();
        assert_eq!(engine.name, "Example Library Search");
        assert_eq!(engine.alias, "Example");
        assert_eq!(
            engine.description.as_deref(),
            Some("Search the catalogue & more")
        );
        assert_eq!(engine.url_template, "https://example.org/s?q={z:title}");
        assert_eq!(
            engine.url_params.get("mode").map(String::as_str),
            Some("advanced")
        );
        assert_eq!(
            engine.icon_source_uri.as_deref(),
            Some("https://example.org/favicon.ico")
        );
        assert_eq!(
            engine.url_namespaces.get("z").map(String::as_str),
            Some(ZOTERO_NS)
        );
        assert!(parse_open_search("<html><body/></html>").is_err());
        assert!(parse_open_search("plain text").is_err());
    }

    #[test]
    fn menu_entries_follow_the_old_rules() {
        let item = article();
        let engines = default_engines();
        let (entries, separator) = locate_entries(&item, Some("ATT1"), "", &engines);
        let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
        // Google Scholar the engine stands in for the built-in row, so the row is not repeated.
        // `article()` has a PMID in Extra, so "View on PubMed" appears alongside the built-in rows.
        assert_eq!(
            labels,
            [
                "View Online",
                "Library Lookup",
                "View on PubMed",
                "Show File",
                "Google Scholar"
            ]
        );
        assert_eq!(separator, 4);
        assert!(
            entries[1].target.is_none(),
            "no resolver: Library Lookup is greyed out"
        );
        assert_eq!(
            entries[2].target,
            Some(LocateTarget::Url(
                "https://pubmed.ncbi.nlm.nih.gov/123456/".into()
            ))
        );
        assert_eq!(
            entries[3].target,
            Some(LocateTarget::ShowFile("ATT1".into()))
        );

        let (entries, separator) = locate_entries(&item, None, "https://lib.example/", &[]);
        let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "View Online",
                "Library Lookup",
                "Search Google Scholar",
                "View on PubMed",
                "Show File"
            ]
        );
        assert_eq!(separator, entries.len());
        assert!(
            entries[4].target.is_none(),
            "no file: Show File is greyed out"
        );
        assert_eq!(
            entries[0].target,
            Some(LocateTarget::Url(
                "https://doi.org/10.1056/NEJMoa2400123".into()
            ))
        );
    }

    #[test]
    fn pmid_and_pmcid_extraction_normalization_and_urls() {
        // Direct uppercase and lowercase fields.
        let d_upper = json!({ "PMID": "34567890", "PMCID": "PMC7654321" });
        let map_upper = d_upper.as_object().unwrap();
        assert_eq!(extract_pmid_from_data(map_upper).as_deref(), Some("34567890"));
        assert_eq!(
            extract_pmcid_from_data(map_upper).as_deref(),
            Some("PMC7654321")
        );

        let d_lower = json!({ "pmid": "pmid: 12345", "pmcid": "987654" });
        let map_lower = d_lower.as_object().unwrap();
        assert_eq!(extract_pmid_from_data(map_lower).as_deref(), Some("12345"));
        assert_eq!(
            extract_pmcid_from_data(map_lower).as_deref(),
            Some("PMC987654")
        );

        // Multiline Extra field (case-insensitive labels and optional PMC prefix).
        let detail = zn_db::db::items::ItemDetail {
            data: json!({
                "itemType": "journalArticle",
                "title": "Extra IDs",
                "extra": "Citation Key: foo2024\npmid: 42424242\npmcid: pmc1122334\nother: value"
            })
            .as_object()
            .unwrap()
            .clone(),
            children: Vec::new(),
            collections: Vec::new(),
            tags: Vec::new(),
            related: None,
        };
        assert_eq!(extract_pmid(&detail).as_deref(), Some("42424242"));
        assert_eq!(extract_pmcid(&detail).as_deref(), Some("PMC1122334"));

        let item = LocateItem::from_data(&detail.data);
        assert_eq!(
            pubmed_url(&item).as_deref(),
            Some("https://pubmed.ncbi.nlm.nih.gov/42424242/")
        );
        assert_eq!(
            pmc_url(&item).as_deref(),
            Some("https://pmc.ncbi.nlm.nih.gov/articles/PMC1122334/")
        );
        let (entries, _) = locate_entries(&item, None, "", &default_engines());
        let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
        assert!(labels.contains(&"View on PubMed"));
        assert!(labels.contains(&"View on PubMed Central"));

        // Invalid / URL-injection values are strictly rejected.
        for bad_pmid in [
            "",
            "   ",
            "abc",
            "12345/evil",
            "12345?x=1",
            "12345#frag",
            "12345 67890",
            "123456789012345678901",
        ] {
            assert_eq!(normalize_pmid(bad_pmid), None, "expected reject for {bad_pmid:?}");
        }
        for bad_pmcid in [
            "",
            "PMC",
            "PMCabc",
            "PMC1234/../../evil",
            "PMC1234?x=1",
            "PMC1234 567",
            "PMC123456789012345678901",
        ] {
            assert_eq!(normalize_pmcid(bad_pmcid), None, "expected reject for {bad_pmcid:?}");
        }

        // Invalid direct field falls back to valid Extra entry.
        let fallback = json!({
            "PMID": "not-valid/evil",
            "PMCID": "PMCbad",
            "extra": "PMID: 999888\nPMCID: PMCID: 777666"
        });
        let fb_map = fallback.as_object().unwrap();
        assert_eq!(extract_pmid_from_data(fb_map).as_deref(), Some("999888"));
        assert_eq!(
            extract_pmcid_from_data(fb_map).as_deref(),
            Some("PMC777666")
        );
    }

    #[test]
    fn list_operations_keep_positions() {
        let mut list = default_engines();
        let mut second = list[0].clone();
        second.name = "Second".into();
        upsert_engine(&mut list, second.clone());
        let mut renamed = second.clone();
        renamed.name = "SECOND".into();
        renamed.url_template = "https://other.example/{searchTerms}".into();
        upsert_engine(&mut list, renamed);
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].url_template, "https://other.example/{searchTerms}");
        move_engine(&mut list, 1, -5);
        assert_eq!(list[0].name, "SECOND");
        move_engine(&mut list, 0, 5);
        assert_eq!(list[1].name, "SECOND");
        let (added, replaced) = merge_engines(&mut list, vec![second, default_engines().remove(0)]);
        assert_eq!((added, replaced), (0, 2));
    }
}
