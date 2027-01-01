//! The PDF of a paper that was just saved, looked for without a person watching.
//!
//! Used for browser saves and for papers an assistant adds. It only takes what cannot be another
//! paper's PDF: nothing is searched by title, and a web page counts only for the PDF it names as
//! its own.

use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_connector::additems::api::download_pdf_bytes;
use zn_connector::additems::identifiers::find_arxiv_id;
use zn_connector::references::ids::item_doi;
use zn_connector::references::sources::NetOptions;

use crate::fulltext_finder::{PageLinks, Paper, download};
use crate::fulltext_sources::FullTextSettings;

/// For requests that set no limit of their own.
const REQUEST_LIMIT: Duration = Duration::from_secs(15);

const NOT_FOUND: &str = "No open-access PDF was found for this item";

#[derive(Debug, PartialEq, Eq)]
pub struct ItemPdf {
    pub url: String,
    pub bytes: Vec<u8>,
}

/// Downloads `link`, the PDF the saved page offered, or else an open-access copy from the sources
/// in `settings`. Gives up after `limit`.
///
/// The error says why `link` failed if there was one, and is `None` when the item has neither a
/// link nor a DOI, arXiv, PubMed or PMC number to search by.
pub fn download_item_pdf(
    http: &dyn HttpBackend,
    settings: &FullTextSettings,
    data: &Map<String, Value>,
    link: Option<&str>,
    limit: Duration,
) -> Result<ItemPdf, Option<String>> {
    let mut http = Until { http, end: Instant::now() + limit, tried: None };
    let mut link_error = None;
    if let Some(link) = link {
        match download_pdf_bytes(&http, &NetOptions::default(), link) {
            Ok((_, bytes)) => return Ok(ItemPdf { url: link.to_owned(), bytes }),
            Err(error) => link_error = Some(error),
        }
        http.tried = Some(link);
    }
    let doi = item_doi(data);
    let id_url = archive_page(data);
    if doi.is_none() && id_url.is_none() {
        return Err(link_error);
    }
    let url = data.get("url").and_then(Value::as_str);
    let paper = Paper {
        doi: doi.as_deref(),
        title: "",
        url,
        id_url: id_url.as_deref().or(url),
    };
    match download(&http, settings, PageLinks::OwnPdf, &paper) {
        (found, Some(bytes)) => Ok(ItemPdf { url: found.pdf_url.unwrap_or_default(), bytes }),
        _ => Err(Some(link_error.unwrap_or_else(|| NOT_FOUND.to_owned()))),
    }
}

/// The page of the paper at arXiv, PMC or PubMed, from its fields, the lines in Extra and its URL.
fn archive_page(data: &Map<String, Value>) -> Option<String> {
    let field = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or("");
    let (extra, url) = (field("extra"), field("url"));
    if let Some(id) = find_arxiv_id(&format!("{}\n{extra}\n{url}", field("archiveID"))) {
        return Some(format!("https://arxiv.org/abs/{id}"));
    }
    let lower = url.to_ascii_lowercase();
    let after = |part: &str| lower.split_once(part).and_then(|(_, rest)| leading_digits(rest));
    let pmc = extra_line(extra, "PMCID")
        .and_then(|id| leading_digits(id.to_ascii_lowercase().strip_prefix("pmc")?))
        .or_else(|| after("/articles/pmc"));
    if let Some(id) = pmc {
        return Some(format!("https://pmc.ncbi.nlm.nih.gov/articles/PMC{id}/"));
    }
    let pmid = extra_line(extra, "PMID")
        .and_then(leading_digits)
        .or_else(|| after("pubmed.ncbi.nlm.nih.gov/"))?;
    Some(format!("https://pubmed.ncbi.nlm.nih.gov/{pmid}/"))
}

fn leading_digits(text: &str) -> Option<String> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// Value of the first `Label: value` line of an Extra field.
fn extra_line<'a>(extra: &'a str, label: &str) -> Option<&'a str> {
    extra.lines().find_map(|line| {
        let (head, value) = line.split_once(':')?;
        head.trim().eq_ignore_ascii_case(label).then_some(value.trim())
    })
}

/// Refuses requests after `end`, and the address that was `tried` already.
struct Until<'a> {
    http: &'a dyn HttpBackend,
    end: Instant,
    tried: Option<&'a str>,
}

impl HttpBackend for Until<'_> {
    fn send(&self, mut request: HttpRequest) -> CoreResult<HttpResponse> {
        let left = self.end.saturating_duration_since(Instant::now()).as_millis() as u64;
        if left == 0 {
            return Err(CoreError::Io("the search for a PDF took too long".to_owned()));
        }
        if self.tried == Some(request.url.as_str()) {
            return Err(CoreError::Io("already tried".to_owned()));
        }
        let limit = request.timeout_ms.unwrap_or(REQUEST_LIMIT.as_millis() as u64);
        request.timeout_ms = Some(limit.min(left));
        self.http.send(request)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::fulltext_finder::download_open_access_pdf_with;

    const MINUTE: Duration = Duration::from_secs(60);

    /// Answers with the page or PDF at an address, and 404 elsewhere.
    struct Site {
        pages: &'static [(&'static str, &'static str)],
        asked: RefCell<Vec<String>>,
    }

    fn site(pages: &'static [(&'static str, &'static str)]) -> Site {
        Site { pages, asked: RefCell::default() }
    }

    impl HttpBackend for Site {
        fn send(&self, request: HttpRequest) -> CoreResult<HttpResponse> {
            let page = self.pages.iter().find(|(url, _)| request.url.starts_with(url));
            self.asked.borrow_mut().push(request.url);
            Ok(HttpResponse {
                status: if page.is_some() { 200 } else { 404 },
                headers: BTreeMap::new(),
                body: page.map_or("", |(_, body)| body).as_bytes().to_vec(),
            })
        }
    }

    fn find(site: &Site, data: Value, link: Option<&str>) -> Result<String, Option<String>> {
        let settings = FullTextSettings::default();
        download_item_pdf(site, &settings, data.as_object().unwrap(), link, MINUTE)
            .map(|pdf| pdf.url)
    }

    #[test]
    fn a_page_counts_only_for_the_pdf_it_names_as_its_own() {
        let paper = json!({ "DOI": "10.1234/a", "url": "https://journal.example/a" });
        let linked = site(&[
            ("https://journal.example/a", r#"<a href="/other.pdf">Download PDF</a>"#),
            ("https://journal.example/other.pdf", "%PDF-other"),
        ]);
        let by_hand = download_open_access_pdf_with(
            &linked, &FullTextSettings::default(), Some("10.1234/a"), "", paper["url"].as_str(),
        );
        assert_eq!(by_hand.1.as_deref(), Some(b"%PDF-other".as_slice()));
        assert_eq!(find(&linked, paper.clone(), None), Err(Some(NOT_FOUND.to_owned())));

        let named = site(&[
            ("https://journal.example/own.pdf", "%PDF-own"),
            ("https://journal.example/other.pdf", "%PDF-other"),
            (
                "https://journal.example/a",
                r#"<meta name="citation_pdf_url" content="/own.pdf"><a href="/other.pdf">Download PDF</a>"#,
            ),
        ]);
        assert_eq!(find(&named, paper, None).unwrap(), "https://journal.example/own.pdf");
    }

    #[test]
    fn the_link_of_the_saved_page_comes_first_and_its_error_is_told() {
        let paper = json!({ "DOI": "10.1234/a", "url": "https://journal.example/a" });
        let link = "https://journal.example/own.pdf";
        let open = site(&[("https://journal.example/own.pdf", "%PDF-own")]);
        assert_eq!(find(&open, paper.clone(), Some(link)).unwrap(), link);
        assert_eq!(open.asked.borrow().len(), 1);

        let paywall = site(&[
            ("https://journal.example/own.pdf", "<html>Buy</html>"),
            ("https://journal.example/a", r#"<meta name="citation_pdf_url" content="/own.pdf">"#),
        ]);
        let error = find(&paywall, paper.clone(), Some(link)).unwrap_err().unwrap();
        assert!(error.contains("did not return a PDF"), "{error}");
        let tries = paywall.asked.borrow().iter().filter(|url| *url == link).count();
        assert_eq!(tries, 1, "asked twice for a link that failed");

        let copy = site(&[
            ("https://journal.example/own.pdf", "<html>Buy</html>"),
            ("https://api.openalex.org/works/", r#"{"best_oa_location":{"pdf_url":"https://repo.example/a.pdf"}}"#),
            ("https://repo.example/a.pdf", "%PDF-copy"),
        ]);
        assert_eq!(find(&copy, paper, Some(link)).unwrap(), "https://repo.example/a.pdf");
    }

    #[test]
    fn papers_without_a_doi_are_found_by_their_archive_number_and_never_by_title() {
        let arxiv = site(&[("https://arxiv.org/pdf/2301.00001", "%PDF-a")]);
        let found = find(&arxiv, json!({ "title": "T", "extra": "arXiv: 2301.00001 [cs.CL]" }), None);
        assert_eq!(found.unwrap(), "https://arxiv.org/pdf/2301.00001");

        let pubmed = site(&[
            (
                "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query=EXT_ID%3A31452104",
                r#"{"resultList":{"result":[{"pmid":"31452104","pmcid":"PMC7","isOpenAccess":"N","inEPMC":"Y","hasPDF":"Y"}]}}"#,
            ),
            ("https://europepmc.org/articles/PMC7?pdf=render", "%PDF-b"),
        ]);
        let page = json!({ "title": "T", "url": "https://pubmed.ncbi.nlm.nih.gov/31452104/" });
        assert_eq!(find(&pubmed, page, None).unwrap(), "https://europepmc.org/articles/PMC7?pdf=render");

        let nothing = site(&[]);
        let web_page = json!({ "title": "Editorial", "url": "https://example.org/editorial" });
        assert_eq!(find(&nothing, web_page, None), Err(None));
        assert!(nothing.asked.borrow().is_empty());
    }

    #[test]
    fn archive_numbers_are_read_from_extra_and_urls() {
        let page = |data: Value| archive_page(data.as_object().unwrap());
        let pmc = Some("https://pmc.ncbi.nlm.nih.gov/articles/PMC555/".to_owned());
        assert_eq!(page(json!({ "extra": "PMID: 314\npmcid: pmc555" })), pmc);
        assert_eq!(page(json!({ "url": "https://www.ncbi.nlm.nih.gov/pmc/articles/PMC555/" })), pmc);
        assert_eq!(
            page(json!({ "extra": "PMID: 314" })).as_deref(),
            Some("https://pubmed.ncbi.nlm.nih.gov/314/")
        );
        assert_eq!(page(json!({ "url": "https://example.com/a", "extra": "PMID: none" })), None);
    }

    #[test]
    fn nothing_is_asked_after_the_time_limit() {
        let site = site(&[("https://journal.example/own.pdf", "%PDF-own")]);
        let paper = json!({ "DOI": "10.1234/a" });
        let result = download_item_pdf(
            &site, &FullTextSettings::default(), paper.as_object().unwrap(),
            Some("https://journal.example/own.pdf"), Duration::ZERO,
        );
        assert!(result.is_err());
        assert!(site.asked.borrow().is_empty());
    }
}
