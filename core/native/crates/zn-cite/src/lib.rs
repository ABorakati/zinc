//! Hayagriva-backed CSL 1.0.2 citation and bibliography processor for Zinc.

pub mod convert;
pub mod driver;
pub mod render;

pub use driver::{
    clear_cache as hayagriva_clear_cache, format_doc, format_items, hayagriva_format_doc_json,
    hayagriva_format_json, hayagriva_preview_json, preview_items,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;

    use serde_json::{json, Value};

    use super::*;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join("test")
            .join("cite")
            .join("fixtures")
    }

    fn read_fixture(name: &str) -> String {
        fs::read_to_string(fixtures_dir().join(name))
            .unwrap_or_else(|e| panic!("failed to read fixture {name}: {e}"))
    }

    fn en_locales() -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert("en-US".to_owned(), read_fixture("locales-en-US.xml"));
        m
    }

    fn sample_journal() -> Value {
        json!({
            "id": "JOURNAL1",
            "type": "article-journal",
            "title": "Enhanced recovery after surgery in liver transplantation",
            "author": [
                { "family": "Smith", "given": "Jane" },
                { "family": "Jones", "given": "Alan B" }
            ],
            "container-title": "New England Journal of Medicine",
            "container-title-short": "N Engl J Med",
            "volume": "382",
            "issue": "5",
            "page": "123-130",
            "issued": { "date-parts": [[2020, 3, 15]] },
            "DOI": "10.1000/xyz123"
        })
    }

    fn sample_book() -> Value {
        json!({
            "id": "BOOK0001",
            "type": "book",
            "title": "Principles of Surgery",
            "author": [{ "family": "Schwartz", "given": "Seymour" }],
            "publisher": "McGraw-Hill",
            "publisher-place": "New York",
            "issued": { "date-parts": [[2019]] },
            "edition": "11"
        })
    }

    #[test]
    fn vancouver_bibliography_and_citation() {
        let req = json!({
            "styleXml": read_fixture("vancouver.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal(), sample_book()],
            "mode": "bibliography",
            "formats": ["text", "html", "rtf"]
        });
        let out: Value = serde_json::from_str(&hayagriva_format_json(&req.to_string()).unwrap()).unwrap();
        let text = out["text"].as_str().unwrap();
        let html = out["html"].as_str().unwrap();
        let rtf = out["rtf"].as_str().unwrap();

        assert!(
            text.contains("1. Smith J, Jones AB. Enhanced recovery after surgery in liver transplantation. N Engl J Med. 2020 Mar 15;382(5):123–30. doi:10.1000/xyz123"),
            "unexpected vancouver journal text:\n{text}"
        );
        assert!(
            text.contains("2. Schwartz S. Principles of Surgery. 11th ed. New York: McGraw-Hill; 2019."),
            "unexpected vancouver book text:\n{text}"
        );
        assert!(html.contains("<div class=\"csl-bib-body\">"));
        assert!(html.contains("<div class=\"csl-entry\">"));
        assert!(html.contains("<div class=\"csl-left-margin\">1.</div>"));
        assert!(rtf.starts_with("{\\rtf1\\ansi"));
        assert!(rtf.ends_with('}'));

        let cite_req = json!({
            "styleXml": read_fixture("vancouver.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal(), sample_book()],
            "mode": "citation",
            "formats": ["text"]
        });
        let cite_out: Value =
            serde_json::from_str(&hayagriva_format_json(&cite_req.to_string()).unwrap()).unwrap();
        assert_eq!(cite_out["text"].as_str().unwrap(), "(1,2)");
    }

    #[test]
    fn apa_bibliography_citation_and_rtf() {
        let req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal()],
            "mode": "bibliography",
            "formats": ["text", "html", "rtf"]
        });
        let out: Value = serde_json::from_str(&hayagriva_format_json(&req.to_string()).unwrap()).unwrap();
        let text = out["text"].as_str().unwrap();
        let html = out["html"].as_str().unwrap();
        let rtf = out["rtf"].as_str().unwrap();

        assert!(
            text.contains("Smith, J., & Jones, A. B. (2020). Enhanced recovery after surgery in liver transplantation. New England Journal of Medicine, 382(5), 123–130."),
            "unexpected apa text:\n{text}"
        );
        assert!(text.contains("https://doi.org/10.1000/xyz123"), "missing DOI in APA:\n{text}");
        assert!(html.contains("<i>New England Journal of Medicine</i>"), "missing italic in APA HTML:\n{html}");
        assert!(rtf.starts_with("{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Times New Roman;}}\\f0\\fs24 "));
        assert!(rtf.contains("\\i New England Journal of Medicine\\i0 "), "missing italic in APA RTF:\n{rtf}");
        assert!(rtf.ends_with('}'));

        let cite_req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal(), sample_book()],
            "mode": "citation",
            "formats": ["text"]
        });
        let cite_out: Value =
            serde_json::from_str(&hayagriva_format_json(&cite_req.to_string()).unwrap()).unwrap();
        assert_eq!(
            cite_out["text"].as_str().unwrap(),
            "(Schwartz, 2019; Smith & Jones, 2020)"
        );
    }

    #[test]
    fn style_without_bibliography_returns_422() {
        let no_bib = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Cite Only</title><id>http://example.org/cite-only</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout prefix="(" suffix=")"><names variable="author"><name form="short"/></names></layout></citation>
</style>"#;
        let req = json!({
            "styleXml": no_bib,
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal()],
            "mode": "bibliography",
            "formats": ["text"]
        });
        let err = hayagriva_format_json(&req.to_string()).unwrap_err();
        match err {
            zn_base::error::CoreError::Http { status, message, .. } => {
                assert_eq!(status, 422);
                assert!(message.contains("bibliography"));
            }
            other => panic!("expected Http 422, got {other:?}"),
        }
    }

    #[test]
    fn preview_sequential_vancouver_and_note_style() {
        let req = json!({
            "styleXml": read_fixture("vancouver.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal(), sample_book()]
        });
        let out: Value =
            serde_json::from_str(&hayagriva_preview_json(&req.to_string()).unwrap()).unwrap();
        assert_eq!(out["note"], false);
        assert_eq!(out["citations"], json!(["(1)", "(2)"]));
        assert!(out["bibliography"].as_str().unwrap().contains("Smith J, Jones AB"));
        assert!(out["bibliography"].as_str().unwrap().contains("Schwartz S"));

        let note_style = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info><title>Mini Note</title><id>http://example.org/mini-note</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout delimiter="; " suffix=".">
      <choose>
        <if position="ibid"><text term="ibid"/></if>
        <else><names variable="author"><name/></names><text variable="title" prefix=", " font-style="italic"/></else>
      </choose>
    </layout>
  </citation>
</style>"#;
        let note_req = json!({
            "styleXml": note_style,
            "locales": en_locales(),
            "lang": "en-US",
            "items": [sample_journal(), sample_book()]
        });
        let note_out: Value =
            serde_json::from_str(&hayagriva_preview_json(&note_req.to_string()).unwrap()).unwrap();
        assert_eq!(note_out["note"], true);
        assert_eq!(note_out["citations"].as_array().unwrap().len(), 2);
        assert_eq!(note_out["bibliography"].as_str().unwrap(), "");
    }

    #[test]
    fn format_doc_locators_affixes_suppress_author_uncited_and_missing() {
        let req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "citations": [
                {
                    "citationID": "c1",
                    "noteIndex": 0,
                    "items": [
                        {
                            "id": "JOURNAL1",
                            "locator": "42",
                            "label": "page",
                            "prefix": "see ",
                            "suffix": " for details"
                        }
                    ]
                },
                {
                    "citationID": "c_missing",
                    "noteIndex": 0,
                    "items": [{ "id": "NONEXISTENT" }]
                },
                {
                    "citationID": "c_suppress",
                    "noteIndex": 0,
                    "items": [{ "id": "JOURNAL1", "suppress-author": true, "locator": "12", "label": "page" }]
                },
                {
                    "citationID": "c_author_only",
                    "noteIndex": 0,
                    "items": [{ "id": "JOURNAL1", "author-only": true }]
                }
            ],
            "items": {
                "JOURNAL1": sample_journal(),
                "BOOK0001": sample_book()
            },
            "uncited": ["BOOK0001"],
            "wantBibliography": true
        });

        let out: Value =
            serde_json::from_str(&hayagriva_format_doc_json(&req.to_string()).unwrap()).unwrap();

        let cites = out["citations"].as_object().unwrap();
        assert!(!cites.contains_key("c_missing"), "empty/missing citation should be skipped");
        let c1 = cites["c1"].as_str().unwrap();
        assert!(c1.contains("see ") && c1.contains("Smith") && c1.contains("42") && c1.contains(" for details"), "unexpected c1: {c1}");

        let c_sup = cites["c_suppress"].as_str().unwrap();
        assert!(!c_sup.contains("Smith"), "suppress-author should omit author: {c_sup}");
        assert!(c_sup.contains("2020") && c_sup.contains("12"), "suppress-author should keep year and locator: {c_sup}");

        let c_ao = cites["c_author_only"].as_str().unwrap();
        assert!(c_ao.contains("Smith") && !c_ao.contains("2020"), "author-only should omit year: {c_ao}");

        let bib = out["bibliography"].as_object().unwrap();
        let entries = bib["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "cited + uncited should both appear in bibliography");
        assert_eq!(bib["params"]["hangingindent"], true);
        assert_eq!(bib["params"]["second-field-align"], false);
    }

    #[test]
    fn format_doc_vancouver_second_field_align_and_unsorted() {
        let req = json!({
            "styleXml": read_fixture("vancouver.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "citations": [
                { "citationID": "c1", "noteIndex": 0, "items": [{ "id": "JOURNAL1" }] },
                { "citationID": "c2", "noteIndex": 0, "items": [{ "id": "BOOK0001" }] },
                {
                    "citationID": "c3",
                    "noteIndex": 0,
                    "unsorted": true,
                    "items": [{ "id": "BOOK0001" }, { "id": "JOURNAL1" }]
                }
            ],
            "items": {
                "JOURNAL1": sample_journal(),
                "BOOK0001": sample_book()
            },
            "uncited": [],
            "wantBibliography": true
        });
        let out: Value =
            serde_json::from_str(&hayagriva_format_doc_json(&req.to_string()).unwrap()).unwrap();
        assert_eq!(out["citations"]["c1"], "(1)");
        assert_eq!(out["citations"]["c2"], "(2)");
        assert_eq!(out["citations"]["c3"], "(2,1)");
        assert_eq!(out["bibliography"]["params"]["second-field-align"], "flush");
        assert_eq!(out["bibliography"]["params"]["maxoffset"], 2); // "1." / "2."
    }

    #[test]
    fn inline_html_and_entities_and_institutional_author() {
        let item = json!({
            "id": "HTML1",
            "type": "article-journal",
            "title": "Alpha &amp; omega: <i>Homo sapiens</i> & CO<sub>2</sub>",
            "author": [{ "literal": "World Health Organization" }],
            "container-title": "Journal of <i>Tests</i> &amp; Trials",
            "volume": "4",
            "page": "10-19",
            "issued": { "date-parts": [[2021]] }
        });
        let req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [item],
            "mode": "bibliography",
            "formats": ["html", "text", "rtf"]
        });
        let out: Value =
            serde_json::from_str(&hayagriva_format_json(&req.to_string()).unwrap()).unwrap();
        let html = out["html"].as_str().unwrap();
        let text = out["text"].as_str().unwrap();
        let rtf = out["rtf"].as_str().unwrap();

        assert!(text.contains("World Health Organization."), "inst author text: {text}");
        assert!(text.contains("Alpha & omega: Homo sapiens & CO2"), "plain text: {text}");
        assert!(html.contains("<i>Homo sapiens</i>"), "inline italic HTML: {html}");
        assert!(html.contains("CO<sub>2</sub>"), "inline sub HTML: {html}");
        assert!(html.contains("&amp;"), "escaped ampersand HTML: {html}");
        assert!(html.contains("<span style=\"font-style:normal;\">Tests</span>"), "flipped italic HTML: {html}");
        assert!(rtf.contains("\\i Homo sapiens\\i0 "), "inline italic RTF: {rtf}");
        assert!(rtf.contains("\\sub 2\\nosupersub "), "inline sub RTF: {rtf}");

        // Cache clear smoke test
        hayagriva_clear_cache();
    }

    #[test]
    fn disambiguation_chapters_conference_note_ibid_and_rtf_unicode() {
        // 1. Author-year disambiguation (2020a / 2020b) + non-ASCII RTF escaping
        let a1 = json!({
            "id": "D1",
            "type": "article-journal",
            "title": "Alpha study on Müller cells",
            "author": [{ "family": "Müller", "given": "Anna" }],
            "container-title": "Journal of Tests",
            "volume": "4",
            "page": "10-19",
            "issued": { "date-parts": [[2020]] }
        });
        let a2 = json!({
            "id": "D2",
            "type": "article-journal",
            "title": "Beta study",
            "author": [{ "family": "Müller", "given": "Anna" }],
            "container-title": "Journal of Tests",
            "volume": "5",
            "page": "20-29",
            "issued": { "date-parts": [[2020]] }
        });
        let req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [a1, a2],
            "mode": "citation",
            "formats": ["text", "html", "rtf"]
        });
        let out: Value =
            serde_json::from_str(&hayagriva_format_json(&req.to_string()).unwrap()).unwrap();
        let text = out["text"].as_str().unwrap();
        let rtf = out["rtf"].as_str().unwrap();
        assert!(text.contains("2020a") && text.contains("2020b"), "expected year-suffix disambiguation: {text}");
        assert!(rtf.contains("\\u252?"), "expected RTF unicode escape for ü (252): {rtf}");

        // 2. Book chapter & conference paper conversion
        let chapter = json!({
            "id": "CH1",
            "type": "chapter",
            "title": "Hepatic resection",
            "author": [{ "family": "Doe", "given": "John" }],
            "editor": [{ "family": "Blumgart", "given": "Leslie" }],
            "container-title": "Surgery of the Liver",
            "publisher": "Elsevier",
            "publisher-place": "Philadelphia",
            "page": "100-125",
            "issued": { "date-parts": [[2017]] }
        });
        let conf = json!({
            "id": "CONF1",
            "type": "paper-conference",
            "title": "Fast citation formatting",
            "author": [{ "family": "Lee", "given": "Grace" }],
            "container-title": "Proceedings of <span class=\"nocase\">DocEng</span>",
            "event-title": "ACM DocEng",
            "event-place": "Berlin",
            "page": "1-8",
            "issued": { "date-parts": [[2024]] }
        });
        let ch_req = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "items": [chapter, conf],
            "mode": "bibliography",
            "formats": ["text"]
        });
        let ch_out: Value =
            serde_json::from_str(&hayagriva_format_json(&ch_req.to_string()).unwrap()).unwrap();
        let ch_text = ch_out["text"].as_str().unwrap();
        assert!(
            ch_text.contains("Surgery of the Liver") && ch_text.contains("Blumgart") && ch_text.contains("Elsevier"),
            "unexpected chapter APA:\n{ch_text}"
        );
        assert!(
            ch_text.contains("Proceedings of DocEng") && ch_text.contains("Fast citation formatting"),
            "unexpected conference APA:\n{ch_text}"
        );

        // 3. Note style ibid / ibid-with-locator / subsequent + wantBibliography=false
        let note_style = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info><title>Mini Note</title><id>http://example.org/mini-note</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout delimiter="; " suffix=".">
      <choose>
        <if position="ibid-with-locator"><group><text term="ibid"/><text variable="locator" prefix=", p. "/></group></if>
        <else-if position="ibid"><text term="ibid"/></else-if>
        <else-if position="subsequent"><group><names variable="author"><name form="short"/></names><text value=", supra"/></group></else-if>
        <else><group><names variable="author"><name/></names><text variable="title" prefix=", " font-style="italic"/></group></else>
      </choose>
    </layout>
  </citation>
  <bibliography><layout><names variable="author"><name/></names></layout></bibliography>
</style>"#;
        let doc_req = json!({
            "styleXml": note_style,
            "locales": en_locales(),
            "lang": "en-US",
            "citations": [
                { "citationID": "n1", "noteIndex": 1, "items": [{ "id": "JOURNAL1" }] },
                { "citationID": "n2", "noteIndex": 2, "items": [{ "id": "JOURNAL1" }] },
                { "citationID": "n3", "noteIndex": 3, "items": [{ "id": "JOURNAL1", "locator": "55", "label": "page" }] },
                { "citationID": "n4", "noteIndex": 4, "items": [{ "id": "BOOK0001" }] },
                { "citationID": "n5", "noteIndex": 5, "items": [{ "id": "JOURNAL1" }] }
            ],
            "items": {
                "JOURNAL1": sample_journal(),
                "BOOK0001": sample_book()
            },
            "uncited": [],
            "wantBibliography": false
        });
        let doc_out: Value =
            serde_json::from_str(&hayagriva_format_doc_json(&doc_req.to_string()).unwrap()).unwrap();
        assert_eq!(doc_out["citations"]["n2"], "ibid.");
        assert_eq!(doc_out["citations"]["n3"], "ibid., p. 55.");
        assert!(doc_out["citations"]["n5"].as_str().unwrap().contains("supra"));
        assert!(doc_out["bibliography"].is_null());

        // 4. Empty doc -> null bibliography
        let empty_doc = json!({
            "styleXml": read_fixture("apa.csl"),
            "locales": en_locales(),
            "lang": "en-US",
            "citations": [],
            "items": {},
            "uncited": [],
            "wantBibliography": true
        });
        let empty_out: Value =
            serde_json::from_str(&hayagriva_format_doc_json(&empty_doc.to_string()).unwrap()).unwrap();
        assert!(empty_out["citations"].as_object().unwrap().is_empty());
        assert!(empty_out["bibliography"].is_null());
    }
}
