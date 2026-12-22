//! Integration & Parity Suite for:
//! 1. Word COM & Office.js Difficult Document Citation Scenarios (CSL clusters, disambiguation,
//!    Unicode/RTL/corporate authors, legacy OOXML field payloads, footnotes/endnotes & style
//!    round-tripping, and 150+ reference large-manuscript stress tests)
//! 2. Live Word COM & Office.js Dual-Port (`23119` + `23120`) Loopback HTTP Contract
//! 3. Web / Browser Connector E2E against Live `AppState` + `zn-services` in Headless GPUI
//! 4. WASM Desktop-Shared Core Parity Verification (`zn-notes`, `zn-cite`, `zn-pdf-annot`, `hayro`)
//!
//! 100% offline, zero new crates.io dependencies, never touches `data/library.sqlite` or launches Word.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui::TestAppContext;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{render_into, RenderCache, RenderSettings};
use serde_json::{json, Map, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_cite::{
    hayagriva_clear_cache, hayagriva_format_doc_json, hayagriva_format_json, hayagriva_preview_json,
};
use zn_cite_runtime::{zotero_item_to_csl_json, CiteRuntime};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_notes::{
    batch_html_to_markdown_json, html_to_markdown, markdown_to_html, note_plain_text_and_title,
};
use zn_pdf_annot::{read_pdf_annotations_json, write_pdf_annotations_json};
use zn_services::{ServicesManager, DEFAULT_API_PORT, DEFAULT_CONNECTOR_PORT};
use zn_sync::websync::zip::{write_zip, ZipWriteEntry};
use zn_ui_state::ActiveTab;
use zn_ui_tests::{
    find_repo_demo_pdf, seed_keys, EnvIsolationGuard, TempLibraryFixture, ZnTestHarness,
};
use zn_ui_webview::percent_encode_query_value;

// =================================================================================================
// Shared helpers (fixtures, HTTP agent, Zotero Word field & prefs helpers, synthetic PDF)
// =================================================================================================

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("gpui-rs dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn read_cite_fixture(name: &str) -> String {
    let path = repo_root()
        .join("gpui-rs")
        .join("crates")
        .join("zn-cite-runtime")
        .join("tests")
        .join("fixtures")
        .join(name);
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read CSL fixture {}: {e}", path.display()))
}

fn en_us_locales() -> HashMap<String, String> {
    let mut map = HashMap::new();
    map.insert("en-US".to_owned(), read_cite_fixture("locales-en-US.xml"));
    map
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
}

/// Full Chicago-like note CSL style exercising `position="first"`, `position="ibid-with-locator"`,
/// `position="ibid"`, `position="subsequent"`, locators, prefixes/suffixes, and `suppress-author`.
const CHICAGO_NOTE_TEST_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info>
    <title>Chicago Note Test Style</title>
    <id>http://www.zotero.org/styles/chicago-note-test</id>
    <category citation-format="note"/>
    <updated>2026-01-01T00:00:00+00:00</updated>
  </info>
  <citation disambiguate-add-year-suffix="true">
    <layout delimiter="; " suffix=".">
      <choose>
        <if position="ibid-with-locator">
          <group delimiter=", ">
            <text term="ibid"/>
            <group delimiter=" ">
              <label variable="locator" form="short"/>
              <text variable="locator"/>
            </group>
          </group>
        </if>
        <else-if position="ibid">
          <text term="ibid"/>
        </else-if>
        <else-if position="subsequent">
          <group delimiter=", ">
            <names variable="author"><name form="short" and="text"/></names>
            <text variable="title" form="short" font-style="italic"/>
            <group delimiter=" ">
              <label variable="locator" form="short"/>
              <text variable="locator"/>
            </group>
          </group>
        </else-if>
        <else>
          <group delimiter=", ">
            <names variable="author"><name and="text"/></names>
            <text variable="title" font-style="italic"/>
            <text variable="container-title"/>
            <date variable="issued"><date-part name="year"/></date>
            <group delimiter=" ">
              <label variable="locator" form="short"/>
              <text variable="locator"/>
            </group>
          </group>
        </else>
      </choose>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key variable="author"/>
      <key variable="issued"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <names variable="author"><name name-as-sort-order="first" and="text"/></names>
        <text variable="title" font-style="italic"/>
        <text variable="container-title"/>
        <date variable="issued"><date-part name="year"/></date>
      </group>
    </layout>
  </bibliography>
</style>"#;

/// Parse a legacy Zotero Word field code (`ADDIN ZOTERO_ITEM CSL_CITATION {...}` or
/// `ADDIN ZOTERO_BIBL {...} CSL_BIBLIOGRAPHY`), normalizing trailing `\* MERGEFORMAT`.
fn parse_zotero_word_field_code(raw: &str) -> Option<(&'static str, Value)> {
    let trimmed = raw.trim();
    let without_merge = trimmed
        .strip_suffix(r"\* MERGEFORMAT")
        .map(str::trim)
        .unwrap_or(trimmed);

    if let Some(rest) = without_merge.strip_prefix("ADDIN") {
        let rest = rest.trim_start();
        if let Some(after_item) = rest.strip_prefix("ZOTERO_ITEM") {
            let payload = after_item
                .trim_start()
                .strip_prefix("CSL_CITATION")
                .map(str::trim)
                .unwrap_or_else(|| after_item.trim());
            let val: Value = serde_json::from_str(payload).ok()?;
            if val.is_object() && val.get("citationItems").and_then(Value::as_array).is_some() {
                return Some(("item", val));
            }
            return None;
        }
        if let Some(after_bibl) = rest.strip_prefix("ZOTERO_BIBL") {
            let payload = after_bibl
                .trim()
                .strip_suffix("CSL_BIBLIOGRAPHY")
                .map(str::trim)
                .unwrap_or_else(|| after_bibl.trim());
            let json_str = if payload.is_empty() { "{}" } else { payload };
            let val: Value = serde_json::from_str(json_str).ok()?;
            if val.is_object() {
                return Some(("bibl", val));
            }
            return None;
        }
    }
    None
}

/// Split raw Zotero `ZOTERO_PREF` XML into `<= 250`-char custom document property chunks
/// (`ZOTERO_PREF_1`, `ZOTERO_PREF_2`, ...) matching `word/officejs/src/host.ts`.
fn chunk_zotero_prefs(xml: &str) -> Vec<(String, String)> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut idx = 1usize;
    for ch in xml.chars() {
        if current.chars().count() >= 250 {
            chunks.push((format!("ZOTERO_PREF_{idx}"), std::mem::take(&mut current)));
            idx += 1;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        chunks.push((format!("ZOTERO_PREF_{idx}"), current));
    }
    chunks
}

/// Minimal valid synthetic PDF (classic xref) with a vector rectangle drawn on page 0 so
/// both `zn-pdf-annot` round-trip and `hayro` rasterization exercise real page content.
fn build_minimal_vector_pdf() -> Vec<u8> {
    let content_stream = b"q\n0.15 0.35 0.65 rg\n72 680 468 48 re f\n0.85 0.20 0.20 RG\n4 w\n72 600 m 540 600 l S\nQ\n";
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let o1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    let o2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>\nendobj\n");

    let o3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << >> >>\nendobj\n",
    );

    let o4 = pdf.len();
    pdf.extend_from_slice(
        format!("4 0 obj\n<< /Length {} >>\nstream\n", content_stream.len()).as_bytes(),
    );
    pdf.extend_from_slice(content_stream);
    pdf.extend_from_slice(b"endstream\nendobj\n");

    let xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n0 5\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \n{o4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

/// RAII guard for `ZN_OFFLINE` inside `EnvIsolationGuard`.
struct OfflineEnvGuard {
    prev: Option<String>,
}

impl OfflineEnvGuard {
    fn set_offline() -> Self {
        let prev = std::env::var("ZN_OFFLINE").ok();
        // SAFETY: Always invoked while `EnvIsolationGuard` holds `GPUI_TEST_LOCK`.
        unsafe {
            std::env::set_var("ZN_OFFLINE", "1");
        }
        Self { prev }
    }
}

impl Drop for OfflineEnvGuard {
    fn drop(&mut self) {
        // SAFETY: Invoked before `EnvIsolationGuard` releases `GPUI_TEST_LOCK`.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var("ZN_OFFLINE", v),
                None => std::env::remove_var("ZN_OFFLINE"),
            }
        }
    }
}

/// Build a corpus of `n` distinct scholarly items in Zotero JSON shape for large-manuscript tests.
fn build_synthetic_manuscript_items(n: usize) -> Vec<Value> {
    let surnames = [
        "Patel",
        "Müller",
        "Łukasz",
        "Østergaard",
        "Al-Mansour",
        "Kowalski",
        "Takahashi",
        "Haddad",
        "Lindqvist",
        "Chatterjee",
        "Okafor",
        "García",
        "Vance",
        "McElreath",
        "Scandurra",
        "Sobo",
    ];
    let givens = [
        "David", "Anna", "Piotr", "Søren", "Layla", "Clara", "Kenji", "Omar", "Hannah", "Priya",
        "Chidi", "Elena", "Marcus", "Richard", "Antonio", "Nathan",
    ];
    let journals = [
        "The Lancet Digital Health",
        "New England Journal of Medicine",
        "Nature Medicine",
        "BMJ",
        "Annals of Surgery",
        "Journal of Hepatology",
        "Transplantation",
        "JAMA Surgery",
    ];

    (1..=n)
        .map(|i| {
            let key = format!("MS{:06}", i);
            let year = 2010 + (i % 17);
            let surname = surnames[i % surnames.len()];
            let given = givens[(i * 3) % givens.len()];
            let journal = journals[i % journals.len()];
            if i % 15 == 0 {
                json!({
                    "key": key,
                    "itemType": "report",
                    "title": format!("Global clinical consensus guidelines number {i:03}"),
                    "creators": [{ "creatorType": "author", "name": "World Health Organization" }],
                    "publisher": "WHO Press",
                    "date": format!("{year}-05-01"),
                    "DOI": format!("10.5555/who.consensus.{i:04}")
                })
            } else {
                json!({
                    "key": key,
                    "itemType": "journalArticle",
                    "title": format!("Prospective cohort analysis {i:03} of perioperative recovery"),
                    "creators": [
                        { "creatorType": "author", "firstName": given, "lastName": surname }
                    ],
                    "publicationTitle": journal,
                    "volume": format!("{}", 10 + (i % 90)),
                    "issue": format!("{}", 1 + (i % 12)),
                    "pages": format!("{}-{}", 100 + i, 112 + i),
                    "date": format!("{year}-{:02}-{:02}", 1 + (i % 12), 1 + (i % 28)),
                    "DOI": format!("10.5555/zinc.ms.{i:04}")
                })
            }
        })
        .collect()
}

// =================================================================================================
// Test 1A — Difficult Word Document Citation Scenarios
// (clusters, prefix/suffix/locators/suppress-author, disambiguation, Unicode/RTL/corporate,
//  legacy OOXML fields, URI reconciliation, style switching & numeric renumbering)
// =================================================================================================

#[test]
fn test_1a_word_difficult_citations_disambiguation_unicode_and_legacy_fields() {
    let runtime = CiteRuntime::new();
    let apa_xml = read_cite_fixture("apa.csl");
    let vancouver_xml = read_cite_fixture("vancouver.csl");
    let locales = en_us_locales();

    // 1. Same-author + same-year items (2024a / 2024b) + Unicode/RTL/corporate items
    let item_muller_a = json!({
        "key": "MULL24A1",
        "itemType": "journalArticle",
        "title": "Alpha calibration in multi-centre radiology workflows",
        "creators": [{ "creatorType": "author", "firstName": "Anna", "lastName": "Müller" }],
        "publicationTitle": "European Radiology",
        "volume": "34",
        "pages": "101-112",
        "date": "2024-02-10",
        "DOI": "10.5555/muller.2024.a"
    });
    let item_muller_b = json!({
        "key": "MULL24B2",
        "itemType": "journalArticle",
        "title": "Beta validation of hepatic segmentation models",
        "creators": [{ "creatorType": "author", "firstName": "Anna", "lastName": "Müller" }],
        "publicationTitle": "European Radiology",
        "volume": "34",
        "pages": "410-422",
        "date": "2024-08-19",
        "DOI": "10.5555/muller.2024.b"
    });
    let item_euro_who = json!({
        "key": "EURO25C3",
        "itemType": "journalArticle",
        "title": "Cross-border surgical audit with Łukasz and Østergaard cohorts",
        "creators": [
            { "creatorType": "author", "firstName": "Piotr", "lastName": "Łukasz" },
            { "creatorType": "author", "firstName": "Søren", "lastName": "Østergaard" }
        ],
        "publicationTitle": "Scandinavian Journal of Surgery",
        "volume": "114",
        "pages": "12-20",
        "date": "2025-01-15"
    });
    let item_who = json!({
        "key": "WHOG24D4",
        "itemType": "report",
        "title": "Global Guidelines for Surgical Safety",
        "creators": [{ "creatorType": "author", "name": "World Health Organization" }],
        "publisher": "WHO Press",
        "date": "2024"
    });
    let item_arabic = json!({
        "key": "ARAB25E5",
        "itemType": "journalArticle",
        "title": "الذكاء الاصطناعي في الطب",
        "creators": [{ "creatorType": "author", "firstName": "ليلى", "lastName": "المنصور" }],
        "publicationTitle": "المجلة العربية للطب",
        "date": "2025-04-01",
        "language": "ar"
    });
    let item_hebrew = json!({
        "key": "HEBR24F6",
        "itemType": "book",
        "title": "מחקר קליני",
        "creators": [{ "creatorType": "author", "firstName": "נועה", "lastName": "לוי" }],
        "publisher": "הוצאת האוניברסיטה",
        "date": "2024-11-01",
        "language": "he"
    });

    // Convert all items to CSL-JSON and verify corporate/Unicode/RTL fidelity
    let csl_muller_a = zotero_item_to_csl_json(&item_muller_a);
    let csl_muller_b = zotero_item_to_csl_json(&item_muller_b);
    let csl_euro = zotero_item_to_csl_json(&item_euro_who);
    let csl_who = zotero_item_to_csl_json(&item_who);
    let csl_arabic = zotero_item_to_csl_json(&item_arabic);
    let csl_hebrew = zotero_item_to_csl_json(&item_hebrew);

    assert_eq!(csl_who["author"][0]["literal"], "World Health Organization");
    assert_eq!(csl_euro["author"][0]["family"], "Łukasz");
    assert_eq!(csl_euro["author"][1]["family"], "Østergaard");
    assert_eq!(csl_arabic["title"], "الذكاء الاصطناعي في الطب");
    assert_eq!(csl_hebrew["title"], "מחקר קליני");

    // 2. Multi-item citation clusters with prefix, suffix, locators (page/chapter/section), and suppress-author
    let doc_req = json!({
        "styleXml": apa_xml,
        "locales": locales,
        "lang": "en-US",
        "citations": [
            {
                "citationID": "cl_multi_affix",
                "noteIndex": 0,
                "items": [
                    {
                        "id": "MULL24A1",
                        "prefix": "see e.g. ",
                        "locator": "42-45",
                        "label": "page",
                        "suffix": ", especially Fig. 2"
                    },
                    {
                        "id": "MULL24B2",
                        "locator": "3",
                        "label": "chapter"
                    }
                ]
            },
            {
                "citationID": "cl_suppress",
                "noteIndex": 0,
                "items": [
                    {
                        "id": "MULL24A1",
                        "suppress-author": true,
                        "locator": "4.2",
                        "label": "section"
                    }
                ]
            },
            {
                "citationID": "cl_unicode_rtl",
                "noteIndex": 0,
                "items": [
                    { "id": "EURO25C3" },
                    { "id": "WHOG24D4" },
                    { "id": "ARAB25E5" },
                    { "id": "HEBR24F6" }
                ]
            }
        ],
        "items": {
            "MULL24A1": csl_muller_a,
            "MULL24B2": csl_muller_b,
            "EURO25C3": csl_euro,
            "WHOG24D4": csl_who,
            "ARAB25E5": csl_arabic,
            "HEBR24F6": csl_hebrew
        },
        "uncited": [],
        "wantBibliography": true
    });
    let doc_out: Value =
        serde_json::from_str(&hayagriva_format_doc_json(&doc_req.to_string()).expect("format_doc"))
            .expect("valid json");

    let c_multi = doc_out["citations"]["cl_multi_affix"]
        .as_str()
        .expect("multi cluster");
    assert!(
        c_multi.contains("see e.g. ")
            && c_multi.contains("Müller")
            && c_multi.contains("2024a")
            && c_multi.contains("2024b")
            && c_multi.contains("42")
            && c_multi.contains(", especially Fig. 2")
            && c_multi.contains("3"),
        "expected prefix, suffix, page & chapter locators, and 2024a/2024b disambiguation: {c_multi}"
    );

    let c_sup = doc_out["citations"]["cl_suppress"]
        .as_str()
        .expect("suppress-author cluster");
    assert!(
        !c_sup.contains("Müller") && c_sup.contains("2024a") && c_sup.contains("4.2"),
        "suppress-author must omit author while keeping disambiguated year and section locator: {c_sup}"
    );

    let c_uni = doc_out["citations"]["cl_unicode_rtl"]
        .as_str()
        .expect("unicode/rtl cluster");
    assert!(
        c_uni.contains("Łukasz")
            && c_uni.contains("Østergaard")
            && c_uni.contains("World Health Organization")
            && c_uni.contains("المنصور")
            && c_uni.contains("לוי"),
        "expected Unicode, RTL, and corporate authors preserved verbatim: {c_uni}"
    );

    let bib_entries = doc_out["bibliography"]["entries"]
        .as_array()
        .expect("bibliography entries");
    assert_eq!(
        bib_entries.len(),
        6,
        "all 6 cited items must be in bibliography"
    );
    let bib_joined: String = bib_entries
        .iter()
        .filter_map(|e| e["html"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bib_joined.contains("الذكاء الاصطناعي في الطب"));
    assert!(bib_joined.contains("מחקר קליני"));
    assert!(bib_joined.contains("World Health Organization"));
    assert!(bib_joined.contains("Łukasz") && bib_joined.contains("Østergaard"));

    // 3. Same-author + same-year disambiguation across APA, Vancouver, and Chicago note styles via CiteRuntime
    let disambig_items = vec![
        item_muller_a.clone(),
        item_muller_b.clone(),
        item_who.clone(),
    ];
    let disambig_clusters = vec![
        vec!["MULL24A1".to_owned()],
        vec!["MULL24B2".to_owned()],
        vec!["WHOG24D4".to_owned()],
    ];
    for engine in [CiteRuntimeEngine::Hayagriva, CiteRuntimeEngine::CiteprocJs] {
        let (apa_cites, apa_bib) = runtime
            .format_document(
                engine,
                "apa",
                &disambig_items,
                &disambig_clusters,
                CiteOutputFormat::Text,
            )
            .expect("APA disambiguation");
        assert!(
            apa_cites[0].contains("2024a") && apa_cites[1].contains("2024b"),
            "engine={engine:?} expected 2024a/2024b in APA, got {apa_cites:?}"
        );
        assert!(apa_cites[2].contains("World Health Organization"));
        assert!(apa_bib.contains("2024a") && apa_bib.contains("2024b"));

        let (van_cites, van_bib) = runtime
            .format_document(
                engine,
                "vancouver",
                &disambig_items,
                &disambig_clusters,
                CiteOutputFormat::Text,
            )
            .expect("Vancouver formatting");
        assert!(
            van_cites[0].contains('1') && van_cites[1].contains('2') && van_cites[2].contains('3')
        );
        assert!(van_bib.contains("Müller") && van_bib.contains("World Health Organization"));

        let (chi_cites, chi_bib) = runtime
            .format_document(
                engine,
                "chicago-note-bibliography",
                &disambig_items,
                &disambig_clusters,
                CiteOutputFormat::Text,
            )
            .expect("Chicago note formatting");
        assert_eq!(chi_cites.len(), 3);
        assert!(
            chi_cites[0].contains("Müller") && chi_cites[2].contains("World Health Organization")
        );
        // the official Chicago style title-cases titles ("Alpha Calibration")
        let chi_bib_lower = chi_bib.to_lowercase();
        assert!(
            chi_bib_lower.contains("alpha calibration")
                && chi_bib_lower.contains("beta validation"),
            "both entries in the Chicago bibliography: {chi_bib}"
        );
    }

    // 4. Legacy Zotero Word field payload parsing (`ADDIN ZOTERO_ITEM CSL_CITATION`, `ADDIN ZOTERO_BIBL`,
    //    `\* MERGEFORMAT`, `ZOTERO_PREF_n` chunking) + missing/orphan reconciliation via `POST /api/items/by-uri`
    let legacy_field_with_merge = format!(
        r#" ADDIN ZOTERO_ITEM CSL_CITATION {} \* MERGEFORMAT "#,
        json!({
            "citationID": "aBcD1234",
            "properties": {
                "formattedCitation": "(1,2)",
                "plainCitation": "(1,2)",
                "noteIndex": 0
            },
            "citationItems": [
                {
                    "id": 101,
                    "uris": ["http://zotero.org/users/5106252/items/OLDMERGE"],
                    "prefix": "see e.g. ",
                    "locator": "12-14",
                    "label": "page",
                    "itemData": { "id": 101, "type": "article-journal", "title": "Merged old study" }
                },
                {
                    "id": 202,
                    "uris": ["http://zotero.org/users/5106252/items/ORPHAN99"],
                    "itemData": { "id": 202, "type": "article-journal", "title": "Orphan embedded-only study" }
                }
            ]
        })
    );
    let (kind, parsed_item) =
        parse_zotero_word_field_code(&legacy_field_with_merge).expect("parse legacy Zotero field");
    assert_eq!(kind, "item");
    assert_eq!(parsed_item["citationID"], "aBcD1234");
    assert_eq!(parsed_item["citationItems"].as_array().unwrap().len(), 2);

    let (bibl_kind, parsed_bibl) = parse_zotero_word_field_code(
        r#"ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY"#,
    )
    .expect("parse ZOTERO_BIBL");
    assert_eq!(bibl_kind, "bibl");
    assert!(parsed_bibl["uncited"].is_array());
    assert!(parse_zotero_word_field_code("ADDIN OTHER_ADDIN {}").is_none());

    // Verify ZOTERO_PREF_n 250-char chunking round-trip (matches Office.js custom properties)
    let long_prefs_xml = format!(
        r#"<data data-version="3" zotero-version="7.0.11"><session id="s99"/><style id="http://www.zotero.org/styles/vancouver" locale="en-US" hasBibliography="1" bibliographyStyleHasBeenSet="1"/><prefs><pref name="fieldType" value="Field"/><pref name="noteType" value="0"/><pref name="customNote" value="{}"/></prefs></data>"#,
        "x".repeat(420)
    );
    let pref_chunks = chunk_zotero_prefs(&long_prefs_xml);
    assert_eq!(pref_chunks.len(), 3);
    assert!(pref_chunks.iter().all(|(_, v)| v.chars().count() <= 250));
    let reassembled: String = pref_chunks.into_iter().map(|(_, v)| v).collect();
    assert_eq!(reassembled, long_prefs_xml);

    // Reconcile embedded URIs against a live temp SQLite library via POST /api/items/by-uri
    let fixture = TempLibraryFixture::seeded("t1-by-uri").expect("seed fixture");
    {
        let db = fixture.open_db().expect("open temp db");
        db.execute(
            "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', 'LOCAL999')",
            &[],
        )
        .expect("set library_key");
        db.execute(
            "INSERT OR REPLACE INTO sync_state(name, value) VALUES('web_user_id', '5106252')",
            &[],
        )
        .expect("set web_user_id");
        let merged_item = json!({
            "itemType": "journalArticle",
            "title": "Reconciled canonical item after merge",
            "creators": [{ "creatorType": "author", "firstName": "Anna", "lastName": "Müller" }],
            "date": "2024",
            "relations": {
                "dc:replaces": "http://zotero.org/users/local/LOCAL999/items/OLDMERGE"
            }
        });
        create_item(
            &db,
            merged_item.as_object().unwrap(),
            Some(1),
            CreateItemOptions {
                key: Some("CANON001".to_owned()),
                now_iso: None,
            },
        )
        .expect("create canonical item");
    }

    let mut mgr = ServicesManager::new();
    let (_, api_port) = mgr
        .start_dual(0, 0, Some(fixture.db_path_str().unwrap().to_owned()))
        .expect("start dual server");
    let api_base = format!("http://127.0.0.1:{api_port}");
    let auth = format!("Bearer {}", mgr.access_token());
    let uris_from_field: Vec<String> = parsed_item["citationItems"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|ci| ci["uris"][0].as_str().map(str::to_owned))
        .collect();

    let by_uri_body = http_agent()
        .post(&format!("{api_base}/api/items/by-uri"))
        .header("Content-Type", "application/json")
        .header("Authorization", &auth)
        .send(json!({ "uris": uris_from_field }).to_string())
        .expect("POST /api/items/by-uri")
        .into_body()
        .read_to_string()
        .expect("read by-uri");
    let by_uri: Value = serde_json::from_str(&by_uri_body).expect("by-uri json");
    assert_eq!(
        by_uri["http://zotero.org/users/5106252/items/OLDMERGE"], "CANON001",
        "merged legacy URI must reconcile to CANON001"
    );
    assert!(
        by_uri
            .get("http://zotero.org/users/5106252/items/ORPHAN99")
            .is_none(),
        "orphan URI must be omitted so Word falls back to embedded itemData"
    );
    mgr.stop_connector();

    // 5. Inserting a citation earlier in a document renumbers Vancouver `(1)/(2)/(3)` and IEEE `[1]/[2]/[3]`
    let renum_items = vec![item_muller_a, item_muller_b, item_who];
    let before_clusters = vec![vec!["MULL24A1".to_owned()], vec!["MULL24B2".to_owned()]];
    let after_insert_clusters = vec![
        vec!["WHOG24D4".to_owned()], // newly inserted at start of document!
        vec!["MULL24A1".to_owned()],
        vec!["MULL24B2".to_owned()],
    ];

    let (van_before, _) = runtime
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "vancouver",
            &renum_items,
            &before_clusters,
            CiteOutputFormat::Text,
        )
        .expect("vancouver before");
    assert_eq!(van_before, vec!["(1)", "(2)"]);

    let (van_after, van_bib_after) = runtime
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "vancouver",
            &renum_items,
            &after_insert_clusters,
            CiteOutputFormat::Text,
        )
        .expect("vancouver after");
    assert_eq!(van_after, vec!["(1)", "(2)", "(3)"]);
    let van_lines: Vec<&str> = van_bib_after.lines().collect();
    assert_eq!(van_lines.len(), 3);
    assert!(
        van_lines[0].contains("World Health Organization")
            && van_lines[1].contains("Alpha calibration"),
        "Vancouver bibliography must reorder to match new first-appearance order: {van_bib_after}"
    );

    let (ieee_after, ieee_bib_after) = runtime
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "ieee",
            &renum_items,
            &after_insert_clusters,
            CiteOutputFormat::Text,
        )
        .expect("ieee after");
    assert_eq!(ieee_after, vec!["[1]", "[2]", "[3]"]);
    assert!(ieee_bib_after.contains("World Health Organization"));

    // Verify Vancouver style XML also directly runs via zn-cite::format_doc
    let v_req = json!({
        "styleXml": vancouver_xml,
        "locales": locales,
        "lang": "en-US",
        "citations": [
            { "citationID": "v1", "noteIndex": 0, "items": [{ "id": "WHOG24D4" }] },
            { "citationID": "v2", "noteIndex": 0, "items": [{ "id": "MULL24A1" }] },
            { "citationID": "v3", "noteIndex": 0, "items": [{ "id": "MULL24B2" }] }
        ],
        "items": {
            "WHOG24D4": csl_who,
            "MULL24A1": csl_muller_a,
            "MULL24B2": csl_muller_b
        },
        "uncited": [],
        "wantBibliography": true
    });
    let v_out: Value =
        serde_json::from_str(&hayagriva_format_doc_json(&v_req.to_string()).unwrap()).unwrap();
    assert_eq!(v_out["citations"]["v1"], "(1)");
    assert_eq!(v_out["citations"]["v2"], "(2)");
    assert_eq!(v_out["citations"]["v3"], "(3)");
}

// =================================================================================================
// Test 1B — Footnote & Endnote Citation Workflows + In-Text <-> Note Style Round-Tripping
// =================================================================================================

#[test]
fn test_1b_word_footnote_endnote_workflows_and_style_roundtrip() {
    let apa_xml = read_cite_fixture("apa.csl");
    let vancouver_xml = read_cite_fixture("vancouver.csl");
    let locales = en_us_locales();

    // Document model preserving rich per-item citation metadata across story conversions
    #[derive(Clone)]
    struct DocClusterItem {
        id: &'static str,
        locator: Option<&'static str>,
        label: Option<&'static str>,
        prefix: Option<&'static str>,
        suffix: Option<&'static str>,
        suppress_author: bool,
    }

    #[derive(Clone)]
    struct DocField {
        citation_id: &'static str,
        story: &'static str, // "main" | "fn" | "en"
        note_index: usize,
        items: Vec<DocClusterItem>,
    }

    let smith = zotero_item_to_csl_json(&json!({
        "key": "FNSM0001",
        "itemType": "journalArticle",
        "title": "Enhanced Recovery After Hepatic Resection",
        "shortTitle": "Enhanced Recovery",
        "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
        "publicationTitle": "Annals of Surgery",
        "volume": "280",
        "pages": "10-25",
        "date": "2024-03-01"
    }));
    let muller = zotero_item_to_csl_json(&json!({
        "key": "FNMU0002",
        "itemType": "book",
        "title": "Atlas of Hepatobiliary Pathology",
        "shortTitle": "Hepatobiliary Atlas",
        "creators": [{ "creatorType": "author", "firstName": "Anna", "lastName": "Müller" }],
        "publisher": "Springer",
        "date": "2023"
    }));

    let items_map = json!({
        "FNSM0001": smith,
        "FNMU0002": muller
    });

    // Initial document: 6 citations (initially in-text APA, story = "main", noteIndex = 0).
    // Per CSL 1.0.2:
    // - fn_c1: first mention of Smith (with prefix & suffix, no locator) -> full footnote
    // - fn_c2: immediate repeat of Smith (no locator) -> "ibid."
    // - fn_c3: immediate repeat of Smith (with page locator) -> "ibid., p. 29."
    // - fn_c4: first mention of Müller (with chapter locator) -> full footnote
    // - fn_c5: non-immediate repeat of Smith (with section locator) -> short subsequent form
    // - fn_c6: Müller with suppress-author + page locator
    let mut doc_fields = vec![
        DocField {
            citation_id: "fn_c1",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNSM0001",
                locator: None,
                label: None,
                prefix: Some("see e.g. "),
                suffix: Some(", especially Fig. 2"),
                suppress_author: false,
            }],
        },
        DocField {
            citation_id: "fn_c2",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNSM0001",
                locator: None,
                label: None,
                prefix: None,
                suffix: None,
                suppress_author: false,
            }],
        },
        DocField {
            citation_id: "fn_c3",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNSM0001",
                locator: Some("29"),
                label: Some("page"),
                prefix: None,
                suffix: None,
                suppress_author: false,
            }],
        },
        DocField {
            citation_id: "fn_c4",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNMU0002",
                locator: Some("3"),
                label: Some("chapter"),
                prefix: None,
                suffix: None,
                suppress_author: false,
            }],
        },
        DocField {
            citation_id: "fn_c5",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNSM0001",
                locator: Some("4"),
                label: Some("section"),
                prefix: None,
                suffix: None,
                suppress_author: false,
            }],
        },
        DocField {
            citation_id: "fn_c6",
            story: "main",
            note_index: 0,
            items: vec![DocClusterItem {
                id: "FNMU0002",
                locator: Some("88"),
                label: Some("page"),
                prefix: None,
                suffix: None,
                suppress_author: true,
            }],
        },
    ];

    let format_doc_fields = |style_xml: &str, fields: &[DocField]| -> Value {
        let citations: Vec<Value> = fields
            .iter()
            .map(|f| {
                let citems: Vec<Value> = f
                    .items
                    .iter()
                    .map(|it| {
                        let mut m = Map::new();
                        m.insert("id".into(), json!(it.id));
                        if let Some(l) = it.locator {
                            m.insert("locator".into(), json!(l));
                        }
                        if let Some(lb) = it.label {
                            m.insert("label".into(), json!(lb));
                        }
                        if let Some(p) = it.prefix {
                            m.insert("prefix".into(), json!(p));
                        }
                        if let Some(s) = it.suffix {
                            m.insert("suffix".into(), json!(s));
                        }
                        if it.suppress_author {
                            m.insert("suppress-author".into(), json!(true));
                        }
                        Value::Object(m)
                    })
                    .collect();
                json!({
                    "citationID": f.citation_id,
                    "noteIndex": f.note_index,
                    "items": citems
                })
            })
            .collect();
        let req = json!({
            "styleXml": style_xml,
            "locales": locales,
            "lang": "en-US",
            "citations": citations,
            "items": items_map,
            "uncited": [],
            "wantBibliography": true
        });
        serde_json::from_str(&hayagriva_format_doc_json(&req.to_string()).expect("format_doc"))
            .expect("valid json")
    };

    // Helper: simulate Word add-in converting all fields between in-text, footnote, and endnote stories
    let convert_document_story = |fields: &mut [DocField], target_story: &'static str| {
        for (idx, f) in fields.iter_mut().enumerate() {
            f.story = target_story;
            f.note_index = if target_story == "main" { 0 } else { idx + 1 };
        }
    };

    // Step 1: Format initially in APA (in-text, story="main", noteIndex=0)
    let apa_initial = format_doc_fields(&apa_xml, &doc_fields);
    assert!(apa_initial["citations"]["fn_c1"]
        .as_str()
        .unwrap()
        .contains("see e.g. "));
    assert!(apa_initial["citations"]["fn_c1"]
        .as_str()
        .unwrap()
        .contains(", especially Fig. 2"));
    assert!(apa_initial["citations"]["fn_c3"]
        .as_str()
        .unwrap()
        .contains("29"));
    assert!(!apa_initial["citations"]["fn_c6"]
        .as_str()
        .unwrap()
        .contains("Müller"));
    assert_eq!(
        apa_initial["bibliography"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Step 2: Switch to Chicago Note style -> convert inline fields to Footnotes (`story="fn"`, `noteIndex=1..6`)
    convert_document_story(&mut doc_fields, "fn");
    assert!(doc_fields
        .iter()
        .all(|f| f.story == "fn" && f.note_index > 0));
    let chicago_fn = format_doc_fields(CHICAGO_NOTE_TEST_CSL, &doc_fields);

    let n1 = chicago_fn["citations"]["fn_c1"].as_str().unwrap();
    let n2 = chicago_fn["citations"]["fn_c2"].as_str().unwrap();
    let n3 = chicago_fn["citations"]["fn_c3"].as_str().unwrap();
    let n4 = chicago_fn["citations"]["fn_c4"].as_str().unwrap();
    let n5 = chicago_fn["citations"]["fn_c5"].as_str().unwrap();

    // First mention: full author, italic title, year, prefix, suffix
    assert!(
        n1.contains("see e.g. ")
            && n1.contains("Jane Smith")
            && n1.contains("<i>Enhanced Recovery After Hepatic Resection</i>")
            && n1.contains("2024")
            && n1.contains(", especially Fig. 2"),
        "expected full first-mention footnote: {n1}"
    );
    // Immediate repeat without locator: ibid.
    assert_eq!(n2, "ibid.", "immediate repeat must render ibid.: {n2}");
    // Immediate repeat with locator: ibid., p. 29.
    assert_eq!(
        n3, "ibid., p. 29.",
        "immediate repeat with locator must render ibid. + locator: {n3}"
    );
    // First mention of second source in footnote 4
    assert!(
        n4.contains("Anna Müller")
            && n4.contains("<i>Atlas of Hepatobiliary Pathology</i>")
            && n4.contains("3"),
        "expected full first-mention for second item: {n4}"
    );
    // Subsequent non-immediate mention of Smith: short form (NOT ibid.), preserving section locator
    assert!(
        !n5.contains("ibid")
            && n5.contains("Smith")
            && !n5.contains("Jane Smith")
            && n5.contains("<i>Enhanced Recovery</i>")
            && n5.contains("4"),
        "expected short subsequent form for non-immediate repeat: {n5}"
    );
    assert_eq!(
        chicago_fn["bibliography"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Step 3: Switch back to in-text Vancouver (`story="main"`, `noteIndex=0`)
    convert_document_story(&mut doc_fields, "main");
    let van_roundtrip = format_doc_fields(&vancouver_xml, &doc_fields);
    assert!(van_roundtrip["citations"]["fn_c1"]
        .as_str()
        .unwrap()
        .contains("see e.g. "));
    assert!(van_roundtrip["citations"]["fn_c1"]
        .as_str()
        .unwrap()
        .contains('1'));
    assert!(van_roundtrip["citations"]["fn_c4"]
        .as_str()
        .unwrap()
        .contains('2'));
    assert_eq!(
        van_roundtrip["bibliography"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Step 4: Switch to Endnotes (`story="en"`, `noteIndex=1..6`) in Chicago Note style
    convert_document_story(&mut doc_fields, "en");
    assert!(doc_fields
        .iter()
        .all(|f| f.story == "en" && f.note_index > 0));
    let chicago_en = format_doc_fields(CHICAGO_NOTE_TEST_CSL, &doc_fields);
    assert_eq!(chicago_en["citations"], chicago_fn["citations"]);

    // Step 5: Switch back to in-text APA -> must match initial APA output byte-for-byte!
    convert_document_story(&mut doc_fields, "main");
    let apa_final = format_doc_fields(&apa_xml, &doc_fields);
    assert_eq!(
        apa_final["citations"], apa_initial["citations"],
        "round-tripping APA -> Chicago footnote -> Vancouver -> Chicago endnote -> APA must be lossless"
    );
    assert_eq!(
        apa_final["bibliography"]["entries"],
        apa_initial["bibliography"]["entries"]
    );
}

// =================================================================================================
// Test 1C — Large-Reference-Count Manuscript Stress Test (160 distinct items, 75 clusters)
// =================================================================================================

#[test]
fn test_1c_word_large_manuscript_160_references_stress_and_renumbering() {
    const TOTAL_ITEMS: usize = 160;
    let items = build_synthetic_manuscript_items(TOTAL_ITEMS);

    // Build 75 realistic citation clusters covering ALL 160 distinct references:
    // - 50 multi-item clusters of 2..4 items covering items 1..150
    // - 10 single-item clusters covering items 151..160
    // - 15 repeated / range-collapsing clusters revisiting earlier items
    let mut clusters: Vec<Vec<String>> = Vec::with_capacity(75);
    let mut cursor = 1usize;
    for c in 0..50 {
        let size = match c % 3 {
            0 => 2,
            1 => 3,
            _ => 4,
        };
        let mut group = Vec::with_capacity(size);
        for _ in 0..size {
            if cursor <= 150 {
                group.push(format!("MS{:06}", cursor));
                cursor += 1;
            }
        }
        if !group.is_empty() {
            clusters.push(group);
        }
    }
    while cursor <= TOTAL_ITEMS {
        clusters.push(vec![format!("MS{:06}", cursor)]);
        cursor += 1;
    }
    // Add 15 repeated & range clusters (e.g. [1,2,3,4], [10,50,100], etc.)
    for r in 0..15 {
        let a = 1 + (r * 7) % 140;
        clusters.push(vec![
            format!("MS{:06}", a),
            format!("MS{:06}", a + 1),
            format!("MS{:06}", a + 2),
        ]);
    }
    assert!(
        clusters.len() >= 65,
        "expected 65+ clusters, got {}",
        clusters.len()
    );

    let runtime = CiteRuntime::new();

    // 1. Format all 160 distinct references across 70+ clusters via CiteRuntime (Hayagriva)
    let t0 = Instant::now();
    let (van_cites, van_bib) = runtime
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "vancouver",
            &items,
            &clusters,
            CiteOutputFormat::Text,
        )
        .expect("format 160-ref Vancouver manuscript");
    let hayagriva_elapsed = t0.elapsed();

    assert_eq!(van_cites.len(), clusters.len());
    assert!(
        van_cites[0].contains('1') && van_cites[0].contains('2'),
        "first cluster should cite (1,2): {}",
        van_cites[0]
    );
    let bib_lines: Vec<&str> = van_bib.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        bib_lines.len(),
        TOTAL_ITEMS,
        "all {TOTAL_ITEMS} distinct references must appear in bibliography"
    );
    assert!(
        bib_lines[0].starts_with("1."),
        "first bibliography entry must start with 1.: {}",
        bib_lines[0]
    );
    assert!(
        bib_lines[TOTAL_ITEMS - 1].starts_with(&format!("{TOTAL_ITEMS}.")),
        "last bibliography entry must start with {TOTAL_ITEMS}.: {}",
        bib_lines[TOTAL_ITEMS - 1]
    );
    assert!(
        hayagriva_elapsed.as_secs_f64() < 10.0,
        "160-ref Hayagriva formatting exceeded budget: {:?}",
        hayagriva_elapsed
    );

    // 2. Insert a brand-new 161st citation at Cluster #1 -> verify full sequential renumbering 1..161
    let mut items_161 = items.clone();
    items_161.push(json!({
        "key": "MS000161",
        "itemType": "journalArticle",
        "title": "Newly Inserted Lead Citation at Paragraph One",
        "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
        "publicationTitle": "Nature",
        "volume": "650",
        "pages": "1-9",
        "date": "2026-01-01",
        "DOI": "10.5555/zinc.lead.161"
    }));
    let mut clusters_161 = Vec::with_capacity(clusters.len() + 1);
    clusters_161.push(vec!["MS000161".to_owned()]);
    clusters_161.extend(clusters.iter().cloned());

    let (renum_cites, renum_bib) = runtime
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "vancouver",
            &items_161,
            &clusters_161,
            CiteOutputFormat::Text,
        )
        .expect("re-format after inserting citation at cluster #1");
    assert_eq!(renum_cites.len(), clusters.len() + 1);
    assert_eq!(renum_cites[0], "(1)");
    assert!(
        renum_cites[1].contains('2') && renum_cites[1].contains('3'),
        "former cluster #1 (1,2) must shift to (2,3), got {}",
        renum_cites[1]
    );
    let renum_lines: Vec<&str> = renum_bib.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(renum_lines.len(), TOTAL_ITEMS + 1);
    assert!(
        renum_lines[0].starts_with("1.") && renum_lines[0].contains("Lovelace"),
        "new lead citation must be #1 in bibliography: {}",
        renum_lines[0]
    );
    assert!(
        renum_lines[TOTAL_ITEMS].starts_with("161."),
        "last entry must be renumbered to 161.: {}",
        renum_lines[TOTAL_ITEMS]
    );

    // 3. Also verify CiteprocJs handles a 160-item bibliography cleanly when available
    if runtime.citeproc_available() {
        let t_js = Instant::now();
        let (js_cites, js_bib) = runtime
            .format_document(
                CiteRuntimeEngine::CiteprocJs,
                "vancouver",
                &items,
                &clusters,
                CiteOutputFormat::Text,
            )
            .expect("CiteprocJs 160-ref format_document");
        assert_eq!(js_cites.len(), clusters.len());
        assert!(
            js_bib.contains("160.")
                || js_bib.lines().filter(|l| !l.trim().is_empty()).count() == TOTAL_ITEMS,
            "CiteprocJs bibliography must contain all 160 references"
        );
        assert!(
            t_js.elapsed().as_secs_f64() < 15.0,
            "CiteprocJs 160-ref formatting exceeded budget: {:?}",
            t_js.elapsed()
        );
    }

    // 4. Seed all 160 references into a temp SQLite DB and verify `POST /api/cite/format` over loopback HTTP
    let fixture = TempLibraryFixture::empty("t1c-160-refs").expect("empty fixture");
    {
        let db = fixture.open_db().expect("open temp db");
        for item in &items {
            let key = item["key"].as_str().unwrap().to_owned();
            create_item(
                &db,
                item.as_object().unwrap(),
                Some(1),
                CreateItemOptions {
                    key: Some(key),
                    now_iso: Some("2026-06-01T00:00:00Z".to_owned()),
                },
            )
            .expect("insert manuscript item");
        }
    }

    let mut mgr = ServicesManager::new();
    let (_, api_port) = mgr
        .start_dual(0, 0, Some(fixture.db_path_str().unwrap().to_owned()))
        .expect("start dual server for 160-ref HTTP test");
    let api_base = format!("http://127.0.0.1:{api_port}");
    let auth = format!("Bearer {}", mgr.access_token());
    let all_keys: Vec<String> = (1..=TOTAL_ITEMS).map(|i| format!("MS{:06}", i)).collect();

    let t_http = Instant::now();
    let resp = http_agent()
        .post(&format!("{api_base}/api/cite/format"))
        .header("Content-Type", "application/json")
        .header("Authorization", &auth)
        .send(
            json!({
                "itemKeys": all_keys,
                "style": "vancouver",
                "engine": "hayagriva",
                "format": "text"
            })
            .to_string(),
        )
        .expect("POST /api/cite/format (160 keys)");
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value =
        serde_json::from_str(&resp.into_body().read_to_string().expect("read body")).expect("json");
    assert_eq!(body["keys"].as_array().unwrap().len(), TOTAL_ITEMS);
    let http_bib = body["bibliography"].as_str().unwrap();
    let http_bib_lines: Vec<&str> = http_bib.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        http_bib_lines.len(),
        TOTAL_ITEMS,
        "HTTP /api/cite/format must emit all {TOTAL_ITEMS} bibliography entries"
    );
    assert!(
        t_http.elapsed().as_secs_f64() < 10.0,
        "HTTP 160-ref /api/cite/format exceeded budget: {:?}",
        t_http.elapsed()
    );

    mgr.stop_connector();
}

// =================================================================================================
// Test 2 — Live Word COM & Office.js Loopback HTTP Contract (`zn-services` dual-port)
// =================================================================================================

#[test]
fn test_2_live_word_com_and_officejs_dual_port_http_contract() {
    assert_eq!(DEFAULT_CONNECTOR_PORT, 23119);
    assert_eq!(DEFAULT_API_PORT, 23120);

    let fixture = TempLibraryFixture::seeded("t2-dual-http").expect("seed fixture");
    let _env_guard = EnvIsolationGuard::enter(Some(&fixture));
    let _offline_guard = OfflineEnvGuard::set_offline();

    // Augment seeded DB with library_key, web_user_id, and a dc:replaces merged URI alias
    {
        let db = fixture.open_db().expect("open temp db");
        db.execute(
            "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', 'LIBTEST7')",
            &[],
        )
        .expect("set library_key");
        db.execute(
            "INSERT OR REPLACE INTO sync_state(name, value) VALUES('web_user_id', '9001234')",
            &[],
        )
        .expect("set web_user_id");
        let aliased = json!({
            "itemType": "journalArticle",
            "title": "Merged alias validation study",
            "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
            "date": "2025",
            "DOI": "10.5555/alias.2025.1",
            "relations": {
                "dc:replaces": "http://zotero.org/users/local/LIBTEST7/items/MERGED01"
            }
        });
        create_item(
            &db,
            aliased.as_object().unwrap(),
            Some(1),
            CreateItemOptions {
                key: Some("ALIAS001".to_owned()),
                now_iso: None,
            },
        )
        .expect("create ALIAS001");
    }

    let db_path_str = fixture.db_path_str().unwrap().to_owned();
    let mut mgr = ServicesManager::new();
    let (conn_port, api_port) = mgr
        .start_dual(0, 0, Some(db_path_str.clone()))
        .expect("start dual ephemeral servers");
    assert!(conn_port > 0 && api_port > 0 && conn_port != api_port);

    let conn_base = mgr.connector_base_url().expect("connector base");
    let api_base = mgr.api_base_url().expect("api base");
    let auth = format!("Bearer {}", mgr.access_token());
    let agent = http_agent();

    // 1. GET & POST /api/ui/selection synced across BOTH ports
    mgr.set_ui_selection(
        "collection",
        Some(seed_keys::ITEM_LANCET),
        Some(seed_keys::COL_CLINICAL),
        1,
    );
    for base in [&conn_base, &api_base] {
        let resp = agent
            .get(&format!("{base}/api/ui/selection"))
            .header("Origin", "https://localhost:44321")
            .call()
            .expect("GET /api/ui/selection");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://localhost:44321")
        );
        let sel: Value = serde_json::from_str(&resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(sel["kind"], "collection");
        assert_eq!(sel["key"], seed_keys::ITEM_LANCET);
        assert_eq!(sel["collectionKey"], seed_keys::COL_CLINICAL);
        assert_eq!(sel["libraryId"], 1);
    }

    let post_sel = agent
        .post(&format!("{api_base}/api/ui/selection"))
        .header("Content-Type", "application/json")
        .header("Authorization", &auth)
        .send(json!({ "kind": "unfiled", "libraryId": 1 }).to_string())
        .expect("POST /api/ui/selection");
    assert_eq!(post_sel.status().as_u16(), 200);
    let sel_after: Value = serde_json::from_str(
        &agent
            .get(&format!("{conn_base}/api/ui/selection"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sel_after["kind"], "unfiled");

    // 2. GET /api/library (?count=0 omits items, ?count=1 includes exact count) + GET /api/libraries
    let lib0: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/library?count=0"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(lib0["dbPath"], db_path_str);
    assert_eq!(lib0["libraryKey"], "LIBTEST7");
    assert_eq!(lib0["userId"], "9001234");
    assert!(lib0.get("items").is_none());

    let lib1: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/library?count=1"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(lib1["items"], 9, "8 seeded top-level items + ALIAS001");

    let libs: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/libraries"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert!(!libs["libraries"].as_array().unwrap().is_empty());

    // 3. GET /api/items/index (both ?key= lookup and lightweight full index)
    let idx_key: Value = serde_json::from_str(
        &agent
            .get(&format!(
                "{api_base}/api/items/index?key={}",
                seed_keys::ITEM_LANCET
            ))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert!(idx_key["index"].as_i64().unwrap() >= 0);

    let idx_full: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/items/index"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(idx_full["total"], 9);
    assert_eq!(idx_full["items"].as_array().unwrap().len(), 9);

    // 4. POST /api/items/by-uri (alias + direct + missing)
    let by_uri: Value = serde_json::from_str(
        &agent
            .post(&format!("{api_base}/api/items/by-uri"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(
                json!({
                    "uris": [
                        "http://zotero.org/users/9001234/items/MERGED01",
                        format!("http://zotero.org/users/9001234/items/{}", seed_keys::ITEM_NEJM),
                        "http://zotero.org/users/9001234/items/MISSING9"
                    ]
                })
                .to_string(),
            )
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        by_uri["http://zotero.org/users/9001234/items/MERGED01"],
        "ALIAS001"
    );
    assert_eq!(
        by_uri[format!(
            "http://zotero.org/users/9001234/items/{}",
            seed_keys::ITEM_NEJM
        )],
        seed_keys::ITEM_NEJM
    );
    assert!(by_uri
        .get("http://zotero.org/users/9001234/items/MISSING9")
        .is_none());

    // 5. GET /api/cite/styles, /api/cite/styles/apa, /api/cite/locales/en-US, POST /api/cite/format
    let styles: Vec<Value> = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/cite/styles"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert!(styles.len() >= 35);
    assert!(styles.iter().any(|s| s["id"] == "apa"));
    assert!(styles.iter().any(|s| s["id"] == "vancouver"));

    let apa_json: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/cite/styles/apa"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(apa_json["id"], "apa");
    assert!(apa_json["xml"].as_str().unwrap().contains("<style"));

    let apa_xml_resp = agent
        .get(&format!("{api_base}/api/cite/styles/apa"))
        .header("Accept", "application/xml")
        .call()
        .unwrap();
    assert_eq!(apa_xml_resp.status().as_u16(), 200);
    assert!(apa_xml_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .starts_with("application/xml"));

    let loc_json: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/cite/locales/en-US"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(loc_json["lang"], "en-US");
    assert!(loc_json["xml"].as_str().unwrap().contains("<locale"));

    let fmt_json: Value = serde_json::from_str(
        &agent
            .post(&format!("{api_base}/api/cite/format"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(
                json!({
                    "itemKeys": [seed_keys::ITEM_LANCET, seed_keys::ITEM_NEJM],
                    "style": "apa",
                    "engine": "hayagriva",
                    "format": "html"
                })
                .to_string(),
            )
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert!(fmt_json["citation"].as_str().unwrap().contains("Patel"));
    assert!(fmt_json["bibliography"]
        .as_str()
        .unwrap()
        .contains("<i>The Lancet Digital Health</i>"));

    // 6. POST /api/searches/run (DOI condition)
    let search_json: Value = serde_json::from_str(
        &agent
            .post(&format!("{api_base}/api/searches/run"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(
                json!({
                    "conditions": [{
                        "field": "DOI",
                        "operator": "is",
                        "value": "10.1056/NEJMoa2511092"
                    }],
                    "options": { "topLevelOnly": true },
                    "fields": ["DOI"],
                    "limit": 10
                })
                .to_string(),
            )
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(search_json["total"], 1);
    assert_eq!(search_json["items"][0]["key"], seed_keys::ITEM_NEJM);

    // 7. GET /api/files/settings & GET /api/websync/status
    let files_settings: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/files/settings"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(files_settings["library"]["dbPath"], db_path_str);
    assert!(files_settings["library"]["sizeBytes"].as_u64().unwrap() > 0);

    let websync: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/websync/status"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    // Offline, no key stored: the status is still answered (default route, no account).
    assert_eq!(websync["mode"], "zotero-local");
    assert_eq!(websync["account"]["keySet"], false);
    assert!(websync["account"]["userId"].is_null());

    // 8. GET /api/references/lookup (400 without params, clean 503 under ZN_OFFLINE=1)
    let ref_400 = agent
        .get(&format!("{api_base}/api/references/lookup"))
        .call()
        .unwrap();
    assert_eq!(ref_400.status().as_u16(), 400);

    let ref_503 = agent
        .get(&format!(
            "{api_base}/api/references/lookup?doi=10.1056/NEJMoa2511092"
        ))
        .call()
        .unwrap();
    assert_eq!(ref_503.status().as_u16(), 503);
    let ref_503_json: Value =
        serde_json::from_str(&ref_503.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(ref_503_json["offline"], true);

    // 9. CORS + Private Network Access preflight (`OPTIONS`) on allowed & disallowed origins
    let preflight_ok = ureq::http::Request::builder()
        .method("OPTIONS")
        .uri(format!("{api_base}/api/cite/format"))
        .header("Origin", "https://localhost:44321")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "Content-Type, X-Zotero-Connector-API-Version",
        )
        .header("Access-Control-Request-Private-Network", "true")
        .body(())
        .unwrap();
    let pf_resp = agent.run(preflight_ok).expect("OPTIONS preflight");
    assert_eq!(pf_resp.status().as_u16(), 204);
    assert_eq!(
        pf_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("https://localhost:44321")
    );
    assert_eq!(
        pf_resp
            .headers()
            .get("access-control-allow-private-network")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );

    let preflight_bad = ureq::http::Request::builder()
        .method("OPTIONS")
        .uri(format!("{api_base}/api/cite/format"))
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "POST")
        .body(())
        .unwrap();
    let bad_resp = agent.run(preflight_bad).expect("OPTIONS disallowed origin");
    // Like the old server (`taskpane-cors.ts`), another origin gets no preflight answer and no
    // CORS headers, so the browser refuses the request; the status itself is not the guard.
    assert_ne!(bad_resp.status().as_u16(), 204);
    assert!(
        bad_resp
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "a disallowed origin gets no CORS access"
    );

    mgr.stop_connector();
}

// =================================================================================================
// Test 3 — Web / Browser Connector E2E against Live `AppState` in Headless GPUI
// (`POST /connector/saveItems`, `/api/ui/reveal`, `/reader/snapshot`, `/reader/epub`, BBT, MCP)
// =================================================================================================

#[gpui::test]
fn test_3_web_browser_connector_e2e_against_live_headless_gpui_app_state(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("t3-connector-gpui").expect("seed fixture");

    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("mount ZnTestHarness");
        let (running, port, initial_count, auth) = {
            let st = h.state.read(cx);
            (
                st.service_status.connector_running,
                st.service_status.connector_port,
                st.items.len(),
                format!("Bearer {}", st.local_api_access_token()),
            )
        };
        assert!(
            running,
            "AppState background connector service must be running"
        );
        assert!(port > 0, "connector port must be bound");
        assert_eq!(initial_count, 8);

        let base = format!("http://127.0.0.1:{port}");
        let agent = http_agent();

        // 1. GET & POST /connector/ping
        let ping_get: Value = serde_json::from_str(
            &agent
                .get(&format!("{base}/connector/ping"))
                .call()
                .expect("GET /connector/ping")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ping_get["zinc"], true);
        assert_eq!(ping_get["gpui"], true);

        let ping_post: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/connector/ping"))
                .header("Content-Type", "application/json")
                .send("{}")
                .expect("POST /connector/ping")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ping_post["zinc"], true);
        assert_eq!(ping_post["prefs"]["automaticSnapshots"], true);
        assert_eq!(ping_post["prefs"]["supportsAttachmentUpload"], true);

        // 2. POST /connector/saveItems -> persists to temp SQLite & emits ConnectorEvent::ItemsSaved
        //    -> verified live via AppState::poll_service_events(cx) in headless GPUI!
        let save_resp = agent
            .post(&format!("{base}/connector/saveItems"))
            .header("Content-Type", "application/json")
            .send(
                json!({
                    "items": [{
                        "itemType": "journalArticle",
                        "title": "Connector Saved Clinical Trial on Automated Triage",
                        "creators": [
                            { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
                        ],
                        "publicationTitle": "Nature Medicine",
                        "date": "2026-09-10",
                        "DOI": "10.5555/connector.saved.2026"
                    }]
                })
                .to_string(),
            )
            .expect("POST /connector/saveItems");
        assert_eq!(save_resp.status().as_u16(), 201);
        let save_json: Value =
            serde_json::from_str(&save_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(save_json["count"], 1);
        let saved_key = save_json["saved"][0]
            .as_str()
            .expect("saved key")
            .to_owned();

        // Drain into headless GPUI AppState
        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        {
            let st = h.state.read(cx);
            assert_eq!(
                st.items.len(),
                initial_count + 1,
                "AppState must reload newly saved connector item"
            );
            assert!(
                st.items.iter().any(|it| it.key == saved_key
                    && it.title == "Connector Saved Clinical Trial on Automated Triage"),
                "saved connector item must appear in headless AppState items"
            );
            assert!(
                st.toasts
                    .iter()
                    .any(|t| t.title == "Saved from Browser Connector"),
                "expected Saved from Browser Connector toast"
            );
        }

        // 3. POST /api/ui/reveal { key, open: true } -> AppState selects item & opens its PDF reader tab!
        let rev_resp = agent
            .post(&format!("{base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": seed_keys::ITEM_LANCET, "open": true }).to_string())
            .expect("POST /api/ui/reveal");
        assert_eq!(rev_resp.status().as_u16(), 200);
        let rev_json: Value =
            serde_json::from_str(&rev_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(rev_json["ok"], true);
        assert_eq!(rev_json["opened"], seed_keys::ATT_LANCET_PDF);

        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        {
            let st = h.state.read(cx);
            assert_eq!(
                st.primary_selected.as_deref(),
                Some(seed_keys::ITEM_LANCET),
                "reveal must select the target item in AppState"
            );
            assert_eq!(
                st.active_tab,
                ActiveTab::Reader(seed_keys::ATT_LANCET_PDF.to_owned()),
                "reveal with open=true must activate the item's PDF reader tab"
            );
            assert!(
                st.reader_tabs
                    .iter()
                    .any(|t| t.id == seed_keys::ATT_LANCET_PDF
                        && t.item_key == seed_keys::ITEM_LANCET),
                "reader_tabs must contain the opened PDF attachment tab"
            );
        }

        // 4. GET /reader/snapshot + /reader/asset + path traversal protection
        let snap_dir = fixture.dir.join("snapshot");
        fs::create_dir_all(&snap_dir).expect("create snapshot dir");
        let snap_html = snap_dir.join("article.html");
        let snap_css = snap_dir.join("paper.css");
        fs::write(
            &snap_html,
            r#"<!doctype html><html><head><link rel="stylesheet" href="paper.css"></head><body><h1>Archived Snapshot</h1></body></html>"#,
        )
        .expect("write snapshot html");
        fs::write(&snap_css, "h1 { color: #2B5FA8; }").expect("write snapshot css");

        // `/reader/*` serves only files of library attachments.
        let epub_path = fixture.dir.join("monograph.epub");
        {
            let db = fixture.open_db().expect("open fixture db");
            for (path, content_type) in
                [(&snap_html, "text/html"), (&epub_path, "application/epub+zip")]
            {
                let attachment = json!({
                    "itemType": "attachment",
                    "title": "Reader file",
                    "linkMode": "linked_file",
                    "contentType": content_type,
                });
                let item = create_item(
                    &db,
                    attachment.as_object().expect("object"),
                    None,
                    CreateItemOptions::default(),
                )
                .expect("attachment item");
                db.execute(
                    "UPDATE attachments SET path = ? WHERE item_key = ?",
                    &[
                        SqlValue::Text(path.to_string_lossy().into_owned()),
                        SqlValue::Text(item.data["key"].as_str().expect("key").to_owned()),
                    ],
                )
                .expect("record the path");
            }
        }

        let enc_snap = percent_encode_query_value(&snap_html.to_string_lossy());
        let snap_resp = agent
            .get(&format!("{base}/reader/snapshot?path={enc_snap}"))
            .call()
            .expect("GET /reader/snapshot");
        assert_eq!(snap_resp.status().as_u16(), 200);
        let snap_body = snap_resp.into_body().read_to_string().unwrap();
        assert!(snap_body.contains("<h1>Archived Snapshot</h1>"));
        assert!(snap_body.contains("/reader/asset?base=") && snap_body.contains("&rel=paper.css"));

        let enc_base = percent_encode_query_value(&snap_dir.to_string_lossy());
        let asset_resp = agent
            .get(&format!(
                "{base}/reader/asset?base={enc_base}&rel=paper.css"
            ))
            .call()
            .expect("GET /reader/asset");
        assert_eq!(asset_resp.status().as_u16(), 200);
        assert!(asset_resp
            .into_body()
            .read_to_string()
            .unwrap()
            .contains("#2B5FA8"));

        let trav_resp = agent
            .get(&format!(
                "{base}/reader/asset?base={enc_base}&rel=..%2Flibrary.sqlite"
            ))
            .call()
            .expect("GET traversal");
        assert_eq!(trav_resp.status().as_u16(), 403);

        // 5. GET /reader/epub (valid minimal EPUB archive -> Quiet Paper HTML, scripts stripped)
        let epub_bytes = write_zip(&[
            ZipWriteEntry {
                name: "META-INF/container.xml",
                data: br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
                deflate: false,
            },
            ZipWriteEntry {
                name: "OEBPS/content.opf",
                data: br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Clinical Monograph EPUB</dc:title><dc:creator>Elena Vance</dc:creator></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/ch1.xhtml",
                data: br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>Quiet Paper EPUB rendering.</p><script>evil()</script></body></html>"#,
                deflate: true,
            },
        ])
        .expect("build minimal EPUB zip");
        fs::write(&epub_path, &epub_bytes).expect("write epub");

        let enc_epub = percent_encode_query_value(&epub_path.to_string_lossy());
        let epub_resp = agent
            .get(&format!("{base}/reader/epub?path={enc_epub}"))
            .call()
            .expect("GET /reader/epub");
        assert_eq!(epub_resp.status().as_u16(), 200);
        let epub_html = epub_resp.into_body().read_to_string().unwrap();
        assert!(epub_html.contains("Clinical Monograph EPUB"));
        assert!(epub_html.contains("Elena Vance"));
        assert!(epub_html.contains("Quiet Paper EPUB rendering."));
        assert!(
            !epub_html.contains("evil()"),
            "EPUB script tags must be stripped"
        );

        // 6. POST /api/bbt/rpc (`item.search`)
        let bbt_resp: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/api/bbt/rpc"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 42,
                        "method": "item.search",
                        "params": ["Automated Triage"]
                    })
                    .to_string(),
                )
                .expect("POST /api/bbt/rpc")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bbt_resp["id"], 42);
        assert!(!bbt_resp["result"].as_array().unwrap().is_empty());

        // 7. POST /mcp (`initialize` + `tools/list` + `tools/call`)
        let mcp_init: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "clientInfo": { "name": "zn-ui-tests", "version": "0.1.0" }
                        }
                    })
                    .to_string(),
                )
                .expect("MCP initialize")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(mcp_init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(mcp_init["result"]["serverInfo"]["name"], "zotero-next");

        let mcp_list: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string())
                .expect("MCP tools/list")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        let mcp_tools = mcp_list["result"]["tools"].as_array().unwrap();
        assert!(mcp_tools.iter().any(|t| t["name"] == "search_library"));
        assert!(mcp_tools.iter().any(|t| t["name"] == "get_item"));

        let mcp_call: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {
                            "name": "get_item",
                            "arguments": { "key": seed_keys::ITEM_LANCET }
                        }
                    })
                    .to_string(),
                )
                .expect("MCP tools/call get_item")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        let call_text = mcp_call["result"]["content"][0]["text"]
            .as_str()
            .expect("MCP tool result text");
        assert!(
            call_text.contains("Diagnostic accuracy of foundation models"),
            "MCP get_item must return the seeded item details: {call_text}"
        );
    });
}

// =================================================================================================
// Test 4 — WASM Desktop-Shared Core Parity Verification
// (`zn-notes`, `zn-cite`, `zn-pdf-annot`, `hayro`, `check-wasm.ps1`, `zn-core-wasm/src/lib.rs`)
// =================================================================================================

#[test]
fn test_4_wasm_shared_core_parity_and_alignment() {
    // 1. `zn-notes`: HTML <-> GFM Markdown with RTL Arabic/Hebrew, aligned tables, and sanitization
    let rtl_table_html = concat!(
        r#"<div data-schema-version="9">"#,
        r#"<h1>ملخص سريري — מחקר קליני</h1>"#,
        r#"<p>Observed <strong>sensitivity</strong> with H<sub>2</sub>O and <script>alert(1)</script>safe text.</p>"#,
        r#"<table><thead><tr><th>Metric</th><th align="center">Cohort</th><th align="right">Value</th></tr></thead>"#,
        r#"<tbody><tr><td>AUC</td><td align="center">Multi-centre</td><td align="right">0.94</td></tr></tbody></table>"#,
        r#"</div>"#
    );
    let md = html_to_markdown(rtl_table_html);
    assert!(
        md.contains("# ملخص سريري — מחקר קליני"),
        "RTL heading preserved: {md}"
    );
    assert!(md.contains("**sensitivity**"));
    assert!(md.contains("| Metric | Cohort | Value |"));
    assert!(md.contains("| --- | :---: | ---: |"));
    assert!(!md.contains("alert(1)"), "script tag must be stripped");

    let back_html = markdown_to_html(&md);
    assert!(back_html.contains("<h1>ملخص سريري — מחקר קליני</h1>"));
    assert!(back_html.contains("<table>") && back_html.contains(r#"<td align="right">0.94</td>"#));
    assert_eq!(html_to_markdown(&back_html), md);

    let batch_json =
        batch_html_to_markdown_json(r#"["<p>الذكاء الاصطناعي</p>","<p>מחקר קליני</p>"]"#)
            .expect("batch_html_to_markdown_json");
    let batch: Vec<String> = serde_json::from_str(&batch_json).expect("batch json");
    assert_eq!(batch, vec!["الذكاء الاصطناعي", "מחקר קליני"]);

    let (plain, title) = note_plain_text_and_title(rtl_table_html);
    assert_eq!(title, "ملخص سريري — מחקר קליני");
    assert!(plain.contains("Observed sensitivity"));

    // 2. `zn-cite`: Pure-Rust Hayagriva formatting parity with `CiteRuntimeEngine::Hayagriva`
    let apa_xml = read_cite_fixture("apa.csl");
    let locales = en_us_locales();
    let sample_zotero = json!({
        "key": "WASM0001",
        "itemType": "journalArticle",
        "title": "Shared Rust Citation Core in Native and WebAssembly",
        "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
        "publicationTitle": "Journal of Scholarly Infrastructure",
        "volume": "12",
        "pages": "1-18",
        "date": "2026-05-01"
    });
    let sample_csl = zotero_item_to_csl_json(&sample_zotero);

    let direct_cite: Value = serde_json::from_str(
        &hayagriva_format_json(
            &json!({
                "styleXml": apa_xml,
                "locales": locales,
                "lang": "en-US",
                "items": [sample_csl.clone()],
                "mode": "citation",
                "formats": ["text"]
            })
            .to_string(),
        )
        .expect("hayagriva_format_json"),
    )
    .unwrap();
    let runtime = CiteRuntime::new();
    let rt_out = runtime
        .format_items(
            CiteRuntimeEngine::Hayagriva,
            "apa",
            &[sample_zotero],
            CiteOutputFormat::Text,
        )
        .expect("CiteRuntime Hayagriva");
    assert_eq!(
        direct_cite["text"].as_str().map(str::trim),
        Some(rt_out.citation.as_str()),
        "zn-core-wasm hayagriva_format_json must match desktop CiteRuntimeEngine::Hayagriva"
    );

    let preview: Value = serde_json::from_str(
        &hayagriva_preview_json(
            &json!({
                "styleXml": read_cite_fixture("vancouver.csl"),
                "locales": locales,
                "lang": "en-US",
                "items": [sample_csl]
            })
            .to_string(),
        )
        .expect("hayagriva_preview_json"),
    )
    .unwrap();
    assert_eq!(preview["citations"], json!(["(1)"]));
    hayagriva_clear_cache();

    // 3. `zn-pdf-annot`: Pure-Rust incremental-update read/write round-trip on minimal synthetic PDF
    let base_pdf = build_minimal_vector_pdf();
    let annots_in = json!([
        {
            "id": "WASM_HL1",
            "type": "highlight",
            "comment": "RTL parity: الذكاء الاصطناعي — מחקר קליני",
            "color": "#ffd400",
            "position": { "pageIndex": 0, "rects": [[72.0, 680.0, 320.0, 700.0]] },
            "authorName": "Dr. Müller",
            "dateModified": "2026-11-28T00:00:00Z",
            "tags": ["wasm", "parity"]
        }
    ]);
    let updated_pdf = write_pdf_annotations_json(&base_pdf, &annots_in.to_string())
        .expect("write_pdf_annotations_json");
    assert_eq!(
        &updated_pdf[..base_pdf.len()],
        base_pdf.as_slice(),
        "incremental update must preserve all original PDF bytes verbatim"
    );
    let read_back: Value = serde_json::from_str(
        &read_pdf_annotations_json(&updated_pdf).expect("read_pdf_annotations_json"),
    )
    .unwrap();
    assert_eq!(read_back["pageCount"], 1);
    assert_eq!(read_back["hasAnyAnnotations"], true);
    assert_eq!(read_back["annotations"][0]["id"], "WASM_HL1");
    assert_eq!(
        read_back["annotations"][0]["comment"],
        "RTL parity: الذكاء الاصطناعي — מחקר קליני"
    );
    assert_eq!(read_back["annotations"][0]["authorName"], "Dr. Müller");

    // 4. `hayro`: Pure-Rust PDF page rasterization (synthetic vector PDF + repo demo-article.pdf)
    let rasterize_first_page = |pdf_bytes: Vec<u8>| -> (u16, u16, usize) {
        let parsed = Pdf::new(Arc::new(pdf_bytes)).expect("hayro parse PDF");
        let page = parsed.pages().first().expect("at least 1 PDF page");
        let (pw, ph) = page.render_dimensions();
        let scale = 0.5_f32;
        let w = ((pw * scale).round() as u16).max(16);
        let h = ((ph * scale).round() as u16).max(16);
        let cache = RenderCache::new();
        let mut ctx = RenderContext::new(w, h);
        render_into(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &mut ctx,
            Affine::scale(f64::from(scale)),
        );
        ctx.flush();
        let mut pm = Pixmap::new(ctx.width(), ctx.height());
        ctx.render_with(
            &mut pm,
            &mut Resources::default(),
            RasterizerSettings {
                target_init: TargetInit::Clear(WHITE),
                ..Default::default()
            },
        );
        let rgba = pm.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied);
        let non_white = rgba
            .chunks_exact(4)
            .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
            .count();
        (w, h, non_white)
    };

    let (sw, sh, s_ink) = rasterize_first_page(updated_pdf);
    assert!(
        sw > 100 && sh > 100 && s_ink > 500,
        "expected rasterized vector ink pixels: {sw}x{sh}, ink={s_ink}"
    );

    if let Some(demo_pdf_path) = find_repo_demo_pdf() {
        let demo_bytes = fs::read(&demo_pdf_path).expect("read demo pdf");
        let (dw, dh, d_ink) = rasterize_first_page(demo_bytes);
        assert!(
            dw > 100 && dh > 100 && d_ink > 500,
            "expected non-blank rasterization of {}: {dw}x{dh}, ink={d_ink}",
            demo_pdf_path.display()
        );
    }

    // 5. Assert `gpui-rs/scripts/check-wasm.ps1` and `core/native/crates/zn-core-wasm/src/lib.rs` exist & align
    let root = repo_root();
    let check_wasm_path = root.join("gpui-rs").join("scripts").join("check-wasm.ps1");
    let wasm_lib_path = root
        .join("core")
        .join("native")
        .join("crates")
        .join("zn-core-wasm")
        .join("src")
        .join("lib.rs");

    assert!(
        check_wasm_path.is_file(),
        "missing {}",
        check_wasm_path.display()
    );
    assert!(
        wasm_lib_path.is_file(),
        "missing {}",
        wasm_lib_path.display()
    );

    let check_wasm_src = fs::read_to_string(&check_wasm_path).expect("read check-wasm.ps1");
    for required_crate in [
        "zn-notes",
        "zn-cite",
        "zn-pdf-annot",
        "zn-pdf",
        "zn-core",
        "zn-core-wasm",
        "hayro",
    ] {
        assert!(
            check_wasm_src.contains(required_crate),
            "check-wasm.ps1 must verify wasm32 crate `{required_crate}`"
        );
    }

    let wasm_lib_src = fs::read_to_string(&wasm_lib_path).expect("read zn-core-wasm/src/lib.rs");
    for required_export in [
        "pub fn html_to_markdown(",
        "pub fn markdown_to_html(",
        "pub fn batch_html_to_markdown_json(",
        "pub fn hayagriva_format_json(",
        "pub fn hayagriva_preview_json(",
        "pub fn hayagriva_format_doc_json(",
        "pub fn read_pdf_annotations_json(",
        "pub fn write_pdf_annotations_json(",
        "pub fn extract_pdf_text_json(",
    ] {
        assert!(
            wasm_lib_src.contains(required_export),
            "zn-core-wasm/src/lib.rs missing expected wasm_bindgen export `{required_export}`"
        );
    }
}

// =================================================================================================
// Test 5 — Word Tracked Changes: Deleted Citations Renumber & Preserve Clean Bibliography
// =================================================================================================

#[test]
fn word_tracked_changes_deleted_citations_renumber_and_preserve_clean_bibliography() {
    // Word `WdRevisionType` constants matching `word/addin/WordDoc.cs`
    const WD_REVISION_NONE: u8 = 0;
    const WD_REVISION_INSERT: u8 = 1;
    const WD_REVISION_DELETE: u8 = 2;

    #[derive(Clone)]
    struct WordTrackedField {
        citation_id: &'static str,
        item_key: &'static str,
        note_index: usize,
        revision: u8,
    }

    // 1. Seed a throwaway SQLite library with 6 distinct academic papers and start live `zn-services`
    let fixture = TempLibraryFixture::empty("t5-tracked-changes").expect("empty fixture");
    let papers: Vec<(&str, Value)> = vec![
        (
            "TC000001",
            json!({
                "itemType": "journalArticle",
                "title": "Alpha prospective calibration of radiology foundation models",
                "creators": [{ "creatorType": "author", "firstName": "David", "lastName": "Patel" }],
                "publicationTitle": "The Lancet Digital Health",
                "volume": "8",
                "pages": "10-22",
                "date": "2026-01-15",
                "DOI": "10.5555/tc.alpha.2026"
            }),
        ),
        (
            "TC000002",
            json!({
                "itemType": "journalArticle",
                "title": "Beta hepatobiliary enhanced recovery protocol",
                "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                "publicationTitle": "New England Journal of Medicine",
                "volume": "394",
                "pages": "101-114",
                "date": "2025-11-10",
                "DOI": "10.5555/tc.beta.2025"
            }),
        ),
        (
            "TC000003",
            json!({
                "itemType": "journalArticle",
                "title": "Gamma surgical outcomes meta-analysis across registries",
                "creators": [{ "creatorType": "author", "firstName": "Elena", "lastName": "Vance" }],
                "publicationTitle": "Nature Medicine",
                "volume": "32",
                "pages": "210-225",
                "date": "2025-07-04",
                "DOI": "10.5555/tc.gamma.2025"
            }),
        ),
        (
            "TC000004",
            json!({
                "itemType": "journalArticle",
                "title": "Delta footnote methodology for perioperative risk scoring",
                "creators": [{ "creatorType": "author", "firstName": "Marcus", "lastName": "Chen" }],
                "publicationTitle": "BMJ",
                "volume": "390",
                "pages": "e081234",
                "date": "2025-03-19",
                "DOI": "10.5555/tc.delta.2025"
            }),
        ),
        (
            "TC000005",
            json!({
                "itemType": "journalArticle",
                "title": "Epsilon reviewer-inserted validation cohort study",
                "creators": [{ "creatorType": "author", "firstName": "Priya", "lastName": "Nair" }],
                "publicationTitle": "Annals of Surgery",
                "volume": "283",
                "pages": "412-424",
                "date": "2026-05-01",
                "DOI": "10.5555/tc.epsilon.2026"
            }),
        ),
        (
            "TC000006",
            json!({
                "itemType": "book",
                "title": "Zeta uncited reference monograph in library",
                "creators": [{ "creatorType": "author", "firstName": "Richard", "lastName": "McElreath" }],
                "publisher": "CRC Press",
                "date": "2024",
                "ISBN": "978-0367139919"
            }),
        ),
    ];

    {
        let db = fixture.open_db().expect("open temp db");
        for (key, data) in &papers {
            create_item(
                &db,
                data.as_object().unwrap(),
                Some(1),
                CreateItemOptions {
                    key: Some((*key).to_owned()),
                    now_iso: Some("2026-06-01T00:00:00Z".to_owned()),
                },
            )
            .expect("seed tracked-changes paper");
        }
    }

    let mut mgr = ServicesManager::new();
    let (_, api_port) = mgr
        .start_dual(0, 0, Some(fixture.db_path_str().unwrap().to_owned()))
        .expect("start dual server for tracked-changes test");
    let api_base = format!("http://127.0.0.1:{api_port}");
    let auth = format!("Bearer {}", mgr.access_token());
    let agent = http_agent();

    // Verify live `zn-services` serves IEEE style XML and en-US locale XML over HTTP
    let style_resp: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/cite/styles/ieee"))
            .call()
            .expect("GET /api/cite/styles/ieee")
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .expect("ieee style json");
    assert!(
        style_resp["xml"]
            .as_str()
            .is_some_and(|s| s.contains("<style")),
        "GET /api/cite/styles/ieee must return CSL XML"
    );

    // Bracketed IEEE numeric CSL style matching CiteRuntime's built-in `ieee` `[1]..[N]` format
    // so the test is 100% deterministic even when optional vendored CSL files are absent.
    const IEEE_BRACKET_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>IEEE Bracket Numeric Test Style</title>
    <id>http://www.zotero.org/styles/ieee</id>
    <category citation-format="numeric"/>
  </info>
  <citation collapse="citation-number">
    <layout prefix="[" suffix="]" delimiter=", ">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" prefix="[" suffix="] "/>
      <group delimiter=", ">
        <names variable="author"><name initialize-with=". " delimiter=", "/></names>
        <text variable="title" quotes="true"/>
        <text variable="container-title" font-style="italic"/>
        <date variable="issued"><date-part name="year"/></date>
      </group>
    </layout>
  </bibliography>
</style>"#;
    let ieee_xml = IEEE_BRACKET_CSL.to_owned();

    let locale_resp: Value = serde_json::from_str(
        &agent
            .get(&format!("{api_base}/api/cite/locales/en-US"))
            .call()
            .expect("GET /api/cite/locales/en-US")
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .expect("locale json");
    let en_us_xml = locale_resp["xml"]
        .as_str()
        .expect("en-US locale xml")
        .to_owned();

    let mut live_items_by_key: HashMap<String, Value> = HashMap::new();
    let mut csl_items_map: Map<String, Value> = Map::new();
    for (key, _) in &papers {
        let resp = agent
            .get(&format!("{api_base}/api/items/{key}"))
            .call()
            .expect("GET /api/items/:key");
        assert_eq!(resp.status().as_u16(), 200);
        let detail: Value = serde_json::from_str(&resp.into_body().read_to_string().unwrap())
            .expect("item detail json");
        let item_data = detail.get("data").cloned().unwrap_or(detail);
        csl_items_map.insert((*key).to_owned(), zotero_item_to_csl_json(&item_data));
        live_items_by_key.insert((*key).to_owned(), item_data);
    }

    let mut locales = HashMap::new();
    locales.insert("en-US".to_owned(), en_us_xml);
    let runtime = CiteRuntime::new();

    // Helper simulating the Word add-in scan (`WordDoc.cs`: filters out `wdRevisionDelete` fields
    // before formatting document citations and refreshing the bibliography).
    let format_word_pass =
        |fields: &[WordTrackedField]| -> (Vec<(String, String)>, Vec<String>, String) {
            let active: Vec<&WordTrackedField> = fields
                .iter()
                .filter(|f| f.revision != WD_REVISION_DELETE)
                .collect();

            // 1. Format full document (preserving footnote `noteIndex` and repeated citations)
            let citations_json: Vec<Value> = active
                .iter()
                .map(|f| {
                    json!({
                        "citationID": f.citation_id,
                        "noteIndex": f.note_index,
                        "items": [{ "id": f.item_key }]
                    })
                })
                .collect();

            let mut cited_items_obj = Map::new();
            let mut unique_order: Vec<String> = Vec::new();
            for f in &active {
                if !cited_items_obj.contains_key(f.item_key) {
                    cited_items_obj
                        .insert(f.item_key.to_owned(), csl_items_map[f.item_key].clone());
                    unique_order.push(f.item_key.to_owned());
                }
            }

            let doc_req = json!({
                "styleXml": ieee_xml,
                "locales": locales,
                "lang": "en-US",
                "citations": citations_json,
                "items": Value::Object(cited_items_obj),
                "uncited": [],
                "wantBibliography": true
            });
            let doc_out: Value = serde_json::from_str(
                &hayagriva_format_doc_json(&doc_req.to_string()).expect("format_doc"),
            )
            .expect("format_doc json");

            let rendered_cites: Vec<(String, String)> = active
                .iter()
                .map(|f| {
                    let text = doc_out["citations"][f.citation_id]
                        .as_str()
                        .expect("formatted citation text")
                        .to_owned();
                    (f.citation_id.to_owned(), text)
                })
                .collect();

            let bib_entries: Vec<String> = doc_out["bibliography"]["entries"]
                .as_array()
                .expect("bibliography entries")
                .iter()
                .map(|e| e["html"].as_str().unwrap_or_default().to_owned())
                .collect();

            // 2. Also cross-check `CiteRuntime::format_document` and live HTTP `POST /api/cite/format`
            let rt_items: Vec<Value> = unique_order
                .iter()
                .map(|k| live_items_by_key[k].clone())
                .collect();
            let rt_clusters: Vec<Vec<String>> =
                active.iter().map(|f| vec![f.item_key.to_owned()]).collect();
            let (rt_cites, _rt_bib) = runtime
                .format_document(
                    CiteRuntimeEngine::Hayagriva,
                    "ieee",
                    &rt_items,
                    &rt_clusters,
                    CiteOutputFormat::Text,
                )
                .expect("CiteRuntime IEEE document");
            assert_eq!(rt_cites.len(), rendered_cites.len());
            for (i, (_, doc_text)) in rendered_cites.iter().enumerate() {
                assert_eq!(
                    rt_cites[i], *doc_text,
                    "CiteRuntime and hayagriva_format_doc must agree on citation #{i}"
                );
            }

            let http_resp = agent
                .post(&format!("{api_base}/api/cite/format"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "itemKeys": unique_order,
                        "style": "ieee",
                        "engine": "hayagriva",
                        "format": "text"
                    })
                    .to_string(),
                )
                .expect("POST /api/cite/format");
            assert_eq!(http_resp.status().as_u16(), 200);
            let http_body: Value =
                serde_json::from_str(&http_resp.into_body().read_to_string().unwrap())
                    .expect("format json");
            let http_bib = http_body["bibliography"]
                .as_str()
                .expect("http bibliography")
                .to_owned();
            let http_bib_lines: Vec<&str> =
                http_bib.lines().filter(|l| !l.trim().is_empty()).collect();
            assert_eq!(
                http_bib_lines.len(),
                bib_entries.len(),
                "live HTTP /api/cite/format bibliography count must match document bibliography"
            );

            (rendered_cites, bib_entries, http_bib)
        };

    // -------------------------------------------------------------------------
    // Pass 1 (initial manuscript): 5 citations across 4 distinct papers
    // (including 1 repeated citation + 1 footnote citation `noteIndex: 1`).
    // -------------------------------------------------------------------------
    let pass1_fields = vec![
        WordTrackedField {
            citation_id: "c1",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c2",
            item_key: "TC000002",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c3",
            item_key: "TC000003",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c4_repeat",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c5_footnote",
            item_key: "TC000004",
            note_index: 1,
            revision: WD_REVISION_NONE,
        },
    ];
    let (p1_cites, p1_bib, p1_http_bib) = format_word_pass(&pass1_fields);
    assert_eq!(
        p1_cites,
        vec![
            ("c1".to_owned(), "[1]".to_owned()),
            ("c2".to_owned(), "[2]".to_owned()),
            ("c3".to_owned(), "[3]".to_owned()),
            ("c4_repeat".to_owned(), "[1]".to_owned()),
            ("c5_footnote".to_owned(), "[4]".to_owned()),
        ],
        "Pass 1 must format 5 citations across 4 distinct papers (repeated c4=[1], footnote c5=[4])"
    );
    assert_eq!(
        p1_bib.len(),
        4,
        "Pass 1 bibliography must contain 4 distinct entries"
    );
    let p1_bib_joined = p1_bib.join("\n");
    assert!(p1_bib_joined.contains("Alpha prospective calibration"));
    assert!(p1_bib_joined.contains("Beta hepatobiliary enhanced recovery"));
    assert!(p1_bib_joined.contains("Gamma surgical outcomes"));
    assert!(p1_bib_joined.contains("Delta footnote methodology"));
    assert!(!p1_bib_joined.contains("Zeta uncited reference"));

    // -------------------------------------------------------------------------
    // Pass 2 (Track Changes ON): reviewer deletes citation #2 (`wdRevisionDelete`)
    // and inserts a new citation (`TC000005`, `wdRevisionInsert`) at the end.
    // Remaining active citations renumber cleanly `[1]..[4]`, deleted item vanishes
    // from the bibliography, and no stale/doubled citation text appears.
    // -------------------------------------------------------------------------
    let pass2_fields = vec![
        WordTrackedField {
            citation_id: "c1",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c2",
            item_key: "TC000002",
            note_index: 0,
            revision: WD_REVISION_DELETE,
        },
        WordTrackedField {
            citation_id: "c3",
            item_key: "TC000003",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c4_repeat",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c5_footnote",
            item_key: "TC000004",
            note_index: 1,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c6_inserted",
            item_key: "TC000005",
            note_index: 0,
            revision: WD_REVISION_INSERT,
        },
    ];
    let (p2_cites, p2_bib, p2_http_bib) = format_word_pass(&pass2_fields);
    assert_eq!(
        p2_cites,
        vec![
            ("c1".to_owned(), "[1]".to_owned()),
            ("c3".to_owned(), "[2]".to_owned()),
            ("c4_repeat".to_owned(), "[1]".to_owned()),
            ("c5_footnote".to_owned(), "[3]".to_owned()),
            ("c6_inserted".to_owned(), "[4]".to_owned()),
        ],
        "Pass 2 must exclude tracked-deleted c2 and cleanly renumber remaining citations [1]..[4]"
    );
    for (cid, text) in &p2_cites {
        assert_eq!(
            text.matches('[').count(),
            1,
            "citation {cid} must never contain doubled/stale bracket text: {text}"
        );
    }
    assert_eq!(p2_bib.len(), 4, "Pass 2 bibliography must have 4 entries");
    let p2_bib_joined = p2_bib.join("\n");
    assert!(
        !p2_bib_joined.contains("Beta hepatobiliary enhanced recovery")
            && !p2_http_bib.contains("Beta hepatobiliary enhanced recovery"),
        "tracked-deleted paper TC000002 MUST disappear from bibliography"
    );
    assert!(
        p2_bib_joined.contains("Epsilon reviewer-inserted validation")
            && p2_http_bib.contains("Epsilon reviewer-inserted validation"),
        "newly inserted paper TC000005 MUST appear in bibliography"
    );

    // -------------------------------------------------------------------------
    // Pass 3 (reviewer rejects the tracked deletion so citation #2 is restored):
    // 3a: Rejecting deletion while keeping c6 produces clean [1]..[5] + 5 bib entries.
    // 3b: Rejecting both tracked edits restores Pass 1 numbering & bibliography identically!
    // -------------------------------------------------------------------------
    let pass3_keep_insert = vec![
        WordTrackedField {
            citation_id: "c1",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c2",
            item_key: "TC000002",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c3",
            item_key: "TC000003",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c4_repeat",
            item_key: "TC000001",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c5_footnote",
            item_key: "TC000004",
            note_index: 1,
            revision: WD_REVISION_NONE,
        },
        WordTrackedField {
            citation_id: "c6_inserted",
            item_key: "TC000005",
            note_index: 0,
            revision: WD_REVISION_NONE,
        },
    ];
    let (p3a_cites, p3a_bib, _) = format_word_pass(&pass3_keep_insert);
    assert_eq!(
        p3a_cites,
        vec![
            ("c1".to_owned(), "[1]".to_owned()),
            ("c2".to_owned(), "[2]".to_owned()),
            ("c3".to_owned(), "[3]".to_owned()),
            ("c4_repeat".to_owned(), "[1]".to_owned()),
            ("c5_footnote".to_owned(), "[4]".to_owned()),
            ("c6_inserted".to_owned(), "[5]".to_owned()),
        ]
    );
    assert_eq!(p3a_bib.len(), 5);
    assert!(p3a_bib
        .join("\n")
        .contains("Beta hepatobiliary enhanced recovery"));

    let (p3b_cites, p3b_bib, p3b_http_bib) = format_word_pass(&pass1_fields);
    assert_eq!(
        p3b_cites, p1_cites,
        "Pass 3 restored citations must match Pass 1 identically"
    );
    assert_eq!(
        p3b_bib, p1_bib,
        "Pass 3 restored bibliography must match Pass 1 identically"
    );
    assert_eq!(
        p3b_http_bib, p1_http_bib,
        "Pass 3 live HTTP bibliography must match Pass 1 identically"
    );

    // -------------------------------------------------------------------------
    // Corrupted / glued field-code JSON from older locked-tracking bug
    // (`WordDoc.cs`: old JSON glued beside new JSON -> `{...}{...}`)
    // Must be rejected gracefully with structured 4xx error without crashing the server,
    // while subsequent valid requests continue succeeding!
    // -------------------------------------------------------------------------
    let glued_field_code = concat!(
        r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2","citationItems":[{"id":"TC000002"}]}"#,
        r#"{"citationID":"c2","citationItems":[{"id":"TC000002","locator":"42"}]}"#
    );
    assert!(
        parse_zotero_word_field_code(glued_field_code).is_none(),
        "glued tracked-changes field code JSON must be rejected cleanly"
    );

    let glued_http_body = concat!(
        r#"{"itemKeys":["TC000001"],"style":"ieee","engine":"hayagriva"}"#,
        r#"{"itemKeys":["TC000002"],"style":"ieee","engine":"hayagriva"}"#
    );
    let bad_resp = agent
        .post(&format!("{api_base}/api/cite/format"))
        .header("Content-Type", "application/json")
        .header("Authorization", &auth)
        .send(glued_http_body)
        .expect("POST glued JSON to /api/cite/format");
    assert_eq!(
        bad_resp.status().as_u16(),
        400,
        "glued JSON payload must return structured HTTP 400"
    );
    let bad_json: Value = serde_json::from_str(&bad_resp.into_body().read_to_string().unwrap())
        .expect("structured 400 JSON error");
    assert!(
        bad_json["error"].as_str().is_some_and(|e| !e.is_empty()),
        "400 response must include structured error message: {bad_json}"
    );

    // Server remains healthy and immediately serves valid requests after the malformed payload
    let recovery_resp = agent
        .post(&format!("{api_base}/api/cite/format"))
        .header("Content-Type", "application/json")
        .header("Authorization", &auth)
        .send(
            json!({
                "itemKeys": ["TC000001", "TC000002"],
                "style": "ieee",
                "engine": "hayagriva",
                "format": "text"
            })
            .to_string(),
        )
        .expect("recovery POST /api/cite/format");
    assert_eq!(recovery_resp.status().as_u16(), 200);
    let recovery_json: Value =
        serde_json::from_str(&recovery_resp.into_body().read_to_string().unwrap()).unwrap();
    assert!(recovery_json["bibliography"]
        .as_str()
        .unwrap()
        .contains("Alpha prospective calibration"));

    mgr.stop_connector();
}
