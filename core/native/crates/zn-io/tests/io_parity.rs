//! Ports of `core/test/io/io.test.ts`, `formats.test.ts` (RDF and MODS) and `import-fixes.test.ts` (RDF and BibTeX
//! parts) to the public API of `zn-io`. The TypeScript tests went through an HTTP API and a database; here the
//! exporters and readers are called directly. The database and collection rules (DOI duplicates, deepest collection,
//! default collection) are tested in `zn-connector-host/src/io_tests.rs`.
//!
//! Sample files were copied from the TypeScript tests into `tests/data/`.

use serde_json::{json, Value};
use zn_io::{bibtex, csljson, detect, endnote, export, mods, pubmed, rdf, ris};

const RDF_SAMPLE: &str = include_str!("data/zotero-sample.rdf");
const MODS_SAMPLE: &str = include_str!("data/mods-sample.xml");
const RIS_MULTI: &str = include_str!("data/ris-multi.ris");
const NBIB_SAMPLE: &str = include_str!("data/pubmed-sample.nbib");
const ENDNOTE_SAMPLE: &str = include_str!("data/endnote-sample.xml");

// ---------------------------------------------------------------------------------------------- helpers

fn parse_with(format: &str, text: &str) -> Value {
    let raw = match format {
        "bibtex" | "biblatex" => bibtex::parse_bibtex_json(text),
        "ris" => ris::parse_ris_json(text),
        "csljson" => csljson::parse_csl_json(text),
        "mods" => mods::parse_mods_json(text),
        "rdf" => rdf::parse_zotero_rdf_json(text),
        "pubmed-nbib" => pubmed::parse_nbib_json(text),
        "endnote-xml" => endnote::parse_endnote_xml_json(text),
        other => panic!("no reader for {other}"),
    };
    serde_json::from_str(&raw).expect("a reader returns JSON")
}

fn export_items(format: &str, items: Value, opts: Option<Value>) -> String {
    let opts = opts.map(|o| o.to_string());
    export::export_items_json(format, &items.to_string(), opts.as_deref())
        .unwrap_or_else(|e| panic!("export as {format} failed: {e:?}"))
}

fn export_one(format: &str, data: &Value, tags: &[&str]) -> String {
    export_items(
        format,
        json!([{ "data": data, "tags": tags, "notes": [] }]),
        None,
    )
}

fn items_of(v: &Value) -> &Vec<Value> {
    v["items"].as_array().expect("items array")
}

fn assert_no_errors(v: &Value, what: &str) {
    assert_eq!(v["errors"], json!([]), "errors for {what}");
}

fn data_of<'a>(v: &'a Value, index: usize) -> &'a Value {
    &items_of(v)[index]["data"]
}

fn by_title<'a>(v: &'a Value, title: &str) -> &'a Value {
    items_of(v)
        .iter()
        .map(|i| &i["data"])
        .find(|d| d["title"] == title)
        .unwrap_or_else(|| panic!("no item titled {title}"))
}

fn assert_fields(d: &Value, expect: &[(&str, &str)], what: &str) {
    for (k, v) in expect {
        assert_eq!(d[*k].as_str(), Some(*v), "{k} of {what}");
    }
}

/// `lastName`, or `name` for single-field creators, of every creator of a type.
fn last_names(d: &Value, creator_type: &str) -> Vec<String> {
    d["creators"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .filter(|c| c["creatorType"] == creator_type)
        .map(|c| {
            c.get("lastName")
                .or_else(|| c.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

fn creator_summary(d: &Value) -> Vec<String> {
    d["creators"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|c| {
            format!(
                "{}:{}",
                c["creatorType"].as_str().unwrap_or(""),
                c.get("lastName")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            )
        })
        .collect()
}

fn tag_names(d: &Value) -> Vec<String> {
    d["tags"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|t| t["tag"].as_str().unwrap_or("").to_owned())
        .collect()
}

fn samples() -> Vec<(&'static str, Value)> {
    vec![
        (
            "journalArticle",
            json!({
                "key": "SAMPLE01",
                "itemType": "journalArticle",
                "title": "Outcomes after liver transplantation: a cohort study",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "José", "lastName": "Müller-García" }
                ],
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "volume": "383",
                "issue": "9",
                "pages": "100–110",
                "date": "2023-11-02",
                "DOI": "10.1016/s0140-6736(23)00001-1",
                "url": "https://example.org/a",
                "abstractNote": "We studied 100% of patients & found $5 effects.",
                "ISSN": "0140-6736",
                "language": "en"
            }),
        ),
        (
            "book",
            json!({
                "key": "SAMPLE02",
                "itemType": "book",
                "title": "Surgical Anatomy",
                "creators": [
                    { "creatorType": "author", "firstName": "Cara", "lastName": "Brown" },
                    { "creatorType": "editor", "firstName": "Dev", "lastName": "Patel" }
                ],
                "publisher": "Oxford University Press",
                "place": "Oxford",
                "date": "2018",
                "edition": "3",
                "ISBN": "9780198000000",
                "numPages": "320"
            }),
        ),
        (
            "bookSection",
            json!({
                "key": "SAMPLE03",
                "itemType": "bookSection",
                "title": "The spleen",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Lee" },
                    { "creatorType": "editor", "firstName": "Bo", "lastName": "Kim" }
                ],
                "bookTitle": "Textbook of Surgery",
                "publisher": "Elsevier",
                "place": "London",
                "date": "2020-05",
                "pages": "45–67"
            }),
        ),
        (
            "conferencePaper",
            json!({
                "key": "SAMPLE04",
                "itemType": "conferencePaper",
                "title": "Attention is all you need",
                "creators": [
                    { "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" }
                ],
                "proceedingsTitle": "Advances in Neural Information Processing Systems",
                "conferenceName": "NIPS 2017",
                "date": "2017",
                "pages": "5998–6008",
                "place": "Long Beach"
            }),
        ),
        (
            "thesis",
            json!({
                "key": "SAMPLE05",
                "itemType": "thesis",
                "title": "Machine learning in transplant allocation",
                "creators": [
                    { "creatorType": "author", "firstName": "Aditya", "lastName": "Borakati" }
                ],
                "thesisType": "PhD thesis",
                "university": "King's College London",
                "place": "London",
                "date": "2024-09"
            }),
        ),
        (
            "webpage",
            json!({
                "key": "SAMPLE06",
                "itemType": "webpage",
                "title": "NHS Blood and Transplant",
                "creators": [
                    { "creatorType": "author", "name": "NHS Blood and Transplant" }
                ],
                "websiteTitle": "NHSBT",
                "url": "https://www.nhsbt.nhs.uk/",
                "date": "2024-01-15",
                "accessDate": "2024-02-01"
            }),
        ),
    ]
}

/// Tags of the TypeScript samples: only the journal article carries any.
fn sample_tags(name: &str) -> Vec<&'static str> {
    if name == "journalArticle" {
        vec!["transplant", "liver"]
    } else {
        Vec::new()
    }
}

// ------------------------------------------------------------------------------------------ round trips

fn check_round_trip(format: &str) {
    for (name, sample) in samples() {
        let ctx = format!("{name} via {format}");
        let tags = sample_tags(name);
        let text = export_one(format, &sample, &tags);
        let parsed = parse_with(format, &text);
        assert_no_errors(&parsed, &ctx);
        assert_eq!(items_of(&parsed).len(), 1, "created for {ctx}\n{text}");
        let d = data_of(&parsed, 0);
        assert_eq!(d["itemType"], sample["itemType"], "itemType of {ctx}");
        assert_eq!(d["title"], sample["title"], "title of {ctx}");
        assert_eq!(
            last_names(d, "author"),
            last_names(&sample, "author"),
            "authors of {ctx}"
        );

        let want_date = sample["date"].as_str().unwrap();
        let got_date = d["date"].as_str().unwrap_or("");
        assert_eq!(got_date.get(..4), want_date.get(..4), "year of {ctx}");
        // BibTeX has year + month only; every other format keeps the day
        let want = if format == "bibtex" {
            &want_date[..want_date.len().min(7)]
        } else {
            want_date
        };
        if want_date.len() > 4 {
            assert_eq!(d["date"].as_str(), Some(want), "date of {ctx}");
        }

        for f in [
            "publicationTitle",
            "bookTitle",
            "proceedingsTitle",
            "websiteTitle",
            "volume",
            "pages",
            "publisher",
            "university",
            "place",
            "DOI",
            "url",
            "ISBN",
        ] {
            if let Some(want) = sample.get(f).and_then(Value::as_str) {
                assert_eq!(d[f].as_str(), Some(want), "{f} of {ctx}");
            }
        }
        if !tags.is_empty() {
            let mut got = tag_names(d);
            got.sort();
            let mut want: Vec<String> = tags.iter().map(|t| (*t).to_owned()).collect();
            want.sort();
            assert_eq!(got, want, "tags of {ctx}");
        }
        if let Some(want) = sample.get("abstractNote").and_then(Value::as_str) {
            assert_eq!(d["abstractNote"].as_str(), Some(want), "abstract of {ctx}");
        }
    }
}

#[test]
fn six_item_types_round_trip_through_bibtex() {
    check_round_trip("bibtex");
}

#[test]
fn six_item_types_round_trip_through_biblatex() {
    check_round_trip("biblatex");
}

#[test]
fn six_item_types_round_trip_through_ris() {
    check_round_trip("ris");
}

#[test]
fn six_item_types_round_trip_through_csljson() {
    check_round_trip("csljson");
}

#[test]
fn thesis_type_survives_bibtex() {
    let (_, thesis) = samples().into_iter().find(|(n, _)| *n == "thesis").unwrap();
    let text = export_one("bibtex", &thesis, &[]);
    assert!(text.contains("@phdthesis{"), "{text}");
    assert!(text.contains("school = {King's College London}"), "{text}");
    let parsed = parse_with("bibtex", &text);
    assert_eq!(data_of(&parsed, 0)["thesisType"], "PhD thesis");
}

#[test]
fn bibtex_escapes_latex_specials_and_non_ascii_and_reads_them_back() {
    let data = json!({
        "key": "ESC00001",
        "itemType": "journalArticle",
        "title": "R&D costs of 50% of drugs: Müller's ß_test #1 {braces}",
        "creators": [
            { "creatorType": "author", "firstName": "Søren", "lastName": "Kierkegård" },
            { "creatorType": "author", "name": "World Health Organization" }
        ],
        "date": "2021"
    });
    let text = export_one("bibtex", &data, &[]);
    assert!(text.contains(r"R\&D costs of 50\% of drugs"), "{text}");
    assert!(
        text.contains(r#"M{\"u}ller's {\ss}\_test \#1 \{braces\}"#),
        "{text}"
    );
    assert!(text.contains(r"Kierkeg{\aa}rd, S{\o}ren"), "{text}");
    assert!(text.contains("{World Health Organization}"), "{text}");

    let parsed = parse_with("bibtex", &text);
    assert_no_errors(&parsed, "escaped BibTeX");
    let d = data_of(&parsed, 0);
    assert_eq!(
        d["title"],
        "R&D costs of 50% of drugs: Müller's ß_test #1 {braces}"
    );
    assert_eq!(d["creators"][0]["firstName"], "Søren");
    assert_eq!(d["creators"][0]["lastName"], "Kierkegård");
    assert_eq!(d["creators"][1]["name"], "World Health Organization");
}

// ------------------------------------------------------------------------------------------------ RIS

#[test]
fn ris_multi_entry_file_with_tags_notes_and_two_dates() {
    assert_eq!(detect::detect_format(RIS_MULTI), Some("ris"));
    let parsed = parse_with("ris", RIS_MULTI);
    assert_no_errors(&parsed, "the RIS file");
    assert_eq!(items_of(&parsed).len(), 3);
    let titles: Vec<&str> = items_of(&parsed)
        .iter()
        .map(|i| i["data"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["First paper", "Surgical anatomy", "The spleen"]);

    let paper = by_title(&parsed, "First paper");
    assert_fields(
        paper,
        &[
            ("date", "2023-11-02"),
            ("publicationTitle", "BMJ"),
            ("volume", "383"),
            ("issue", "7"),
            ("pages", "e078378"),
            ("ISSN", "1756-1833"),
            ("DOI", "10.1136/bmj-2023-078378"),
            ("abstractNote", "An abstract\nspanning lines."),
        ],
        "the first RIS record",
    );
    assert_eq!(tag_names(paper), ["surgery", "outcomes"]);
    let notes = items_of(&parsed)[0]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].as_str().unwrap().contains("A note about it"));

    let chapter = by_title(&parsed, "The spleen");
    assert_eq!(chapter["itemType"], "bookSection");
    assert_eq!(chapter["bookTitle"], "Textbook of Surgery");
    assert_eq!(chapter["pages"], "45–67");
    assert_eq!(last_names(chapter, "editor"), ["Kim"]);

    let book = by_title(&parsed, "Surgical anatomy");
    assert_eq!(book["itemType"], "book");
    assert_eq!(book["ISBN"], "978-0-19-800000-0");
}

// ------------------------------------------------------------------------------------- other formats

#[test]
fn pubmed_nbib_import() {
    assert_eq!(detect::detect_format(NBIB_SAMPLE), Some("pubmed-nbib"));
    let parsed = parse_with("pubmed-nbib", NBIB_SAMPLE);
    assert_no_errors(&parsed, "the nbib file");
    assert_eq!(items_of(&parsed).len(), 2);
    let d = by_title(&parsed, "Fetal growth: a new chart");
    assert_fields(
        d,
        &[
            ("itemType", "journalArticle"),
            ("date", "2020-02"),
            ("volume", "55"),
            ("issue", "2"),
            ("pages", "150–160"),
            ("DOI", "10.1002/uog.20000"),
            (
                "abstractNote",
                "Background text that wraps onto a second line.",
            ),
        ],
        "the first nbib record",
    );
    // the PMID is a field of the item, or a line of Extra when the item type has no such field
    let pmid_field = d["PMID"].as_str() == Some("31452104");
    let pmid_extra = d["extra"]
        .as_str()
        .is_some_and(|e| e.contains("PMID: 31452104"));
    assert!(pmid_field || pmid_extra, "PMID missing from {d}");
    assert_eq!(last_names(d, "author"), ["Smith", "Lee"]);
    assert_eq!(tag_names(d), ["Female", "Fetal Development"]);
    assert_eq!(by_title(&parsed, "Second record")["date"], "2019");
}

#[test]
fn endnote_xml_import() {
    assert_eq!(detect::detect_format(ENDNOTE_SAMPLE), Some("endnote-xml"));
    let parsed = parse_with("endnote-xml", ENDNOTE_SAMPLE);
    assert_no_errors(&parsed, "the EndNote file");
    assert_eq!(items_of(&parsed).len(), 2);
    let d = by_title(&parsed, "Cells & tissues");
    assert_fields(
        d,
        &[
            ("itemType", "journalArticle"),
            ("publicationTitle", "Journal of Cells"),
            ("pages", "11–19"),
            ("volume", "4"),
            ("issue", "2"),
            ("date", "2019"),
            ("DOI", "10.5555/cells.1"),
            ("url", "https://example.org/cells"),
        ],
        "the EndNote article",
    );
    assert_eq!(tag_names(d), ["cell", "tissue"]);
    assert_eq!(last_names(d, "author"), ["Smith", "Lee"]);
    let book = by_title(&parsed, "A book");
    assert_eq!(book["itemType"], "book");
    assert_eq!(book["publisher"], "Pub");
}

// ------------------------------------------------------------------------------------------ Zotero RDF

#[test]
fn zotero_rdf_imports_items_creators_tags_notes_collections_and_attachments() {
    assert_eq!(detect::detect_format(RDF_SAMPLE), Some("rdf"));
    let parsed = parse_with("rdf", RDF_SAMPLE);
    assert_no_errors(&parsed, "the Zotero RDF file");
    assert_eq!(items_of(&parsed).len(), 2);

    let article = by_title(&parsed, "Outcomes after liver transplantation");
    assert_fields(
        article,
        &[
            ("itemType", "journalArticle"),
            ("publicationTitle", "The Lancet"),
            ("journalAbbreviation", "Lancet"),
            ("pages", "100–110"),
            ("date", "2023-11-02"),
            ("DOI", "10.1016/s0140-6736(23)00001-1"),
            ("url", "https://example.org/a"),
            ("abstractNote", "We studied 100% of patients."),
            ("ISSN", "0140-6736"),
            ("extra", "Citation Key: smith2023outcomes"),
        ],
        "the RDF article",
    );
    assert_eq!(
        creator_summary(article),
        ["author:Smith", "author:Müller-García", "editor:Patel"]
    );
    let tags: Vec<String> = article["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{}|{}",
                t["tag"].as_str().unwrap(),
                t["type"].as_i64().unwrap_or(0)
            )
        })
        .collect();
    assert_eq!(tags, ["transplant|0", "liver|1"]);

    let first = &items_of(&parsed)[0];
    assert_eq!(first["notes"], json!(["<p>Remember this</p>"]));
    let attachments = first["attachments"].as_array().expect("attachments");
    assert_eq!(attachments.len(), 2);
    let file = attachments
        .iter()
        .find(|a| a.get("path").is_some())
        .expect("a file attachment");
    assert_eq!(file["path"], "files/1/paper.pdf");
    assert_eq!(file["contentType"], "application/pdf");
    let link = attachments
        .iter()
        .find(|a| a.get("url").is_some())
        .expect("a link attachment");
    assert_eq!(link["url"], "https://example.org/supplement");

    let book = by_title(&parsed, "Surgical Anatomy");
    assert_fields(
        book,
        &[
            ("itemType", "book"),
            ("publisher", "Oxford University Press"),
            ("place", "Oxford"),
            ("date", "2018"),
            ("ISBN", "9780198000000"),
        ],
        "the RDF book",
    );

    // the collection tree: the article is in the root, the book in the nested collection
    assert_eq!(first["collections"], json!([["Imported"]]));
    assert_eq!(
        items_of(&parsed)[1]["collections"],
        json!([["Imported", "Trials"]])
    );
}

#[test]
fn rdf_export_and_reimport_keeps_the_item_collection_and_note() {
    let data = json!({
        "key": "ALPHA001",
        "itemType": "journalArticle",
        "title": "Alpha study",
        "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
        "publicationTitle": "The Lancet",
        "journalAbbreviation": "Lancet",
        "volume": "383",
        "issue": "9",
        "pages": "100–110",
        "date": "2023-11-02",
        "DOI": "10.1016/s0140-6736(23)00001-1",
        "ISSN": "0140-6736",
        "abstractNote": "An abstract"
    });
    let text = export_items(
        "rdf",
        json!([{
            "data": data,
            "tags": ["transplant"],
            "notes": ["Child note"],
            "noteHtml": ["<p>Child note</p>"]
        }]),
        Some(json!({
            "collections": [{
                "key": "PAPERS01",
                "name": "Papers",
                "parentKey": null,
                "itemKeys": ["ALPHA001"]
            }]
        })),
    );
    assert!(text.contains("<z:itemType>journalArticle</z:itemType>"));
    assert!(text.contains("<foaf:surname>Smith</foaf:surname>"));
    assert!(text.contains("<dc:identifier>DOI 10.1016/s0140-6736(23)00001-1</dc:identifier>"));
    assert!(text.contains("<z:Collection"));

    let parsed = parse_with("rdf", &text);
    assert_no_errors(&parsed, "the re-imported RDF");
    assert_eq!(items_of(&parsed).len(), 1);
    let back = data_of(&parsed, 0);
    assert_fields(
        back,
        &[
            ("itemType", "journalArticle"),
            ("title", "Alpha study"),
            ("publicationTitle", "The Lancet"),
            ("journalAbbreviation", "Lancet"),
            ("volume", "383"),
            ("issue", "9"),
            ("pages", "100–110"),
            ("date", "2023-11-02"),
            ("DOI", "10.1016/s0140-6736(23)00001-1"),
            ("ISSN", "0140-6736"),
            ("abstractNote", "An abstract"),
        ],
        "the re-imported article",
    );
    assert_eq!(last_names(back, "author"), ["Smith"]);
    assert_eq!(tag_names(back), ["transplant"]);
    assert_eq!(items_of(&parsed)[0]["notes"], json!(["<p>Child note</p>"]));
    assert_eq!(items_of(&parsed)[0]["collections"], json!([["Papers"]]));
}

fn journal_article(key: &str, title: &str, volume: &str, issue: &str) -> Value {
    json!({
        "data": {
            "key": key,
            "itemType": "journalArticle",
            "title": title,
            "publicationTitle": "The Lancet",
            "journalAbbreviation": "Lancet",
            "ISSN": "0140-6736",
            "volume": volume,
            "issue": issue
        },
        "tags": [],
        "notes": []
    })
}

#[test]
fn two_articles_of_one_journal_keep_their_own_volume_and_issue() {
    let text = export_items(
        "rdf",
        json!([
            journal_article("FIRST001", "First", "1", "2"),
            journal_article("SECOND01", "Second", "9", "7")
        ]),
        None,
    );
    // the first container takes the ISSN uri, as Zotero's own exporter does; the next one is a separate resource
    assert_eq!(
        text.matches("rdf:about=\"urn:issn:0140-6736\"").count(),
        1,
        "{text}"
    );
    assert_eq!(text.matches("<prism:volume>").count(), 2, "{text}");

    let parsed = parse_with("rdf", &text);
    assert_no_errors(&parsed, "the two-article RDF");
    for (title, volume, issue) in [("First", "1", "2"), ("Second", "9", "7")] {
        assert_fields(
            by_title(&parsed, title),
            &[
                ("volume", volume),
                ("issue", issue),
                ("publicationTitle", "The Lancet"),
                ("journalAbbreviation", "Lancet"),
                ("ISSN", "0140-6736"),
            ],
            title,
        );
    }
}

#[test]
fn a_file_written_with_one_shared_journal_container_still_imports() {
    let old = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#"
         xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
         xmlns:prism="http://prismstandard.org/namespaces/1.2/basic/" xmlns:z="http://www.zotero.org/namespaces/export#">
  <bib:Article rdf:about="#item_1"><z:itemType>journalArticle</z:itemType><dcterms:isPartOf rdf:resource="urn:issn:0140-6736"/><dc:title>One</dc:title></bib:Article>
  <bib:Article rdf:about="#item_2"><z:itemType>journalArticle</z:itemType><dcterms:isPartOf rdf:resource="urn:issn:0140-6736"/><dc:title>Two</dc:title></bib:Article>
  <bib:Journal rdf:about="urn:issn:0140-6736"><dc:title>The Lancet</dc:title><prism:volume>1</prism:volume><prism:number>2</prism:number></bib:Journal>
</rdf:RDF>"##;
    let parsed = parse_with("rdf", old);
    assert_no_errors(&parsed, "the old RDF file");
    for title in ["One", "Two"] {
        assert_fields(
            by_title(&parsed, title),
            &[("volume", "1"), ("issue", "2"), ("publicationTitle", "The Lancet")],
            title,
        );
    }
}

#[test]
fn a_collection_that_contains_its_own_ancestor_does_not_overflow_the_stack() {
    let rdf = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#"
         xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
         xmlns:z="http://www.zotero.org/namespaces/export#">
  <bib:Book rdf:about="#item_1"><z:itemType>book</z:itemType><dc:title>In B</dc:title></bib:Book>
  <z:Collection rdf:about="#c_r"><dc:title>R</dc:title><dcterms:hasPart rdf:resource="#c_a"/></z:Collection>
  <z:Collection rdf:about="#c_a"><dc:title>A</dc:title><dcterms:hasPart rdf:resource="#c_b"/></z:Collection>
  <z:Collection rdf:about="#c_b"><dc:title>B</dc:title><dcterms:hasPart rdf:resource="#c_a"/><dcterms:hasPart rdf:resource="#c_b"/><dcterms:hasPart rdf:resource="#item_1"/></z:Collection>
</rdf:RDF>"##;
    let parsed = parse_with("rdf", rdf);
    assert_no_errors(&parsed, "the cyclic RDF file");
    assert_eq!(items_of(&parsed).len(), 1);
    // R holds A, A holds B, B holds the item: the cycle back to A and B itself are dropped
    assert_eq!(
        items_of(&parsed)[0]["collections"],
        json!([["R", "A", "B"]])
    );
}

#[test]
fn items_without_a_collection_in_a_file_with_collections_stay_loose() {
    let rdf = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#"
         xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
         xmlns:z="http://www.zotero.org/namespaces/export#">
  <bib:Book rdf:about="#item_1"><z:itemType>book</z:itemType><dc:title>Filed</dc:title></bib:Book>
  <bib:Book rdf:about="#item_2"><z:itemType>book</z:itemType><dc:title>Loose</dc:title></bib:Book>
  <z:Collection rdf:about="#collection_1"><dc:title>Only</dc:title><dcterms:hasPart rdf:resource="#item_1"/></z:Collection>
</rdf:RDF>"##;
    let parsed = parse_with("rdf", rdf);
    assert_no_errors(&parsed, "the filed-then-loose file");
    assert_eq!(items_of(&parsed)[0]["collections"], json!([["Only"]]));
    let loose = &items_of(&parsed)[1];
    assert_eq!(loose["data"]["title"], "Loose");
    assert!(
        loose
            .get("collections")
            .map_or(true, |c| c.as_array().is_some_and(Vec::is_empty)),
        "the loose item must carry no collection path: {loose}"
    );
}

#[test]
fn exported_nested_collections_come_back_as_one_deepest_path_per_item() {
    let book = |key: &str, title: &str| {
        json!({
            "data": { "key": key, "itemType": "book", "title": title },
            "tags": [],
            "notes": []
        })
    };
    let text = export_items(
        "rdf",
        json!([book("AAAAAAA1", "A"), book("BBBBBBB1", "B")]),
        Some(json!({
            "collections": [
                { "key": "TOPKEY01", "name": "Top", "parentKey": null, "itemKeys": [] },
                { "key": "MIDKEY01", "name": "Mid", "parentKey": "TOPKEY01", "itemKeys": [] },
                { "key": "LEAFKEY1", "name": "Leaf", "parentKey": "MIDKEY01", "itemKeys": ["AAAAAAA1", "BBBBBBB1"] }
            ]
        })),
    );
    let parsed = parse_with("rdf", &text);
    assert_no_errors(&parsed, "the nested-collection RDF");
    assert_eq!(items_of(&parsed).len(), 2);
    for item in items_of(&parsed) {
        assert_eq!(item["collections"], json!([["Top", "Mid", "Leaf"]]));
    }
}

// ----------------------------------------------------------------------------------------------- MODS

#[test]
fn mods_imports_a_mods_collection() {
    assert_eq!(detect::detect_format(MODS_SAMPLE), Some("mods"));
    let parsed = parse_with("mods", MODS_SAMPLE);
    assert_no_errors(&parsed, "the MODS file");
    assert_eq!(items_of(&parsed).len(), 2);
    let d = by_title(&parsed, "The spleen");
    assert_fields(
        d,
        &[
            ("itemType", "journalArticle"),
            ("shortTitle", "Spleen"),
            ("publicationTitle", "Textbook of Surgery"),
            ("journalAbbreviation", "Textbook Surg"),
            ("volume", "4"),
            ("issue", "2"),
            ("pages", "45–67"),
            ("date", "2020-05"),
            ("DOI", "10.5555/spleen.1"),
            ("ISSN", "1234-5678"),
            ("abstractNote", "About the spleen."),
            ("language", "en"),
            ("url", "https://example.org/spleen"),
            ("accessDate", "2024-02-01"),
            ("publisher", "Elsevier"),
            ("place", "London"),
        ],
        "the MODS article",
    );
    assert_eq!(creator_summary(d), ["author:Lee", "editor:Kim"]);
    assert_eq!(tag_names(d), ["anatomy", "surgery"]);
    assert_eq!(items_of(&parsed)[0]["notes"], json!(["<p>Remember this</p>"]));
    assert_fields(
        by_title(&parsed, "Surgical Anatomy"),
        &[
            ("itemType", "book"),
            ("ISBN", "9780198000001"),
            ("publisher", "Oxford University Press"),
            ("date", "2018"),
        ],
        "the MODS book",
    );
}

#[test]
fn a_bare_mods_element_is_detected_and_imported() {
    let bare = MODS_SAMPLE
        .replace("<modsCollection xmlns=\"http://www.loc.gov/mods/v3\">", "")
        .replace("</modsCollection>", "")
        .replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>", "");
    assert!(!bare.contains("modsCollection"));
    assert_eq!(detect::detect_format(&bare), Some("mods"));
    let parsed = parse_with("mods", &bare);
    assert_eq!(items_of(&parsed).len(), 2);
    assert_no_errors(&parsed, "the bare MODS file");
}

#[test]
fn mods_export_and_reimport_round_trips_the_fields() {
    let data = json!({
        "key": "MODS0001",
        "itemType": "journalArticle",
        "title": "The spleen",
        "creators": [
            { "creatorType": "author", "firstName": "Ann", "lastName": "Lee" },
            { "creatorType": "editor", "firstName": "Bo", "lastName": "Kim" }
        ],
        "publicationTitle": "Textbook of Surgery",
        "journalAbbreviation": "Textbook Surg",
        "volume": "4",
        "issue": "2",
        "pages": "45–67",
        "date": "2020-05",
        "DOI": "10.5555/spleen.1",
        "ISSN": "1234-5678",
        "abstractNote": "About the spleen.",
        "language": "en",
        "url": "https://example.org/spleen",
        "publisher": "Elsevier",
        "place": "London"
    });
    let text = export_one("mods", &data, &["anatomy"]);
    assert!(text.contains("<genre authority=\"local\">journalArticle</genre>"));
    assert!(text.contains("<url usage=\"primary display\""));
    let parsed = parse_with("mods", &text);
    assert_no_errors(&parsed, "the re-imported MODS");
    let back = data_of(&parsed, 0);
    assert_fields(
        back,
        &[
            ("itemType", "journalArticle"),
            ("publicationTitle", "Textbook of Surgery"),
            ("journalAbbreviation", "Textbook Surg"),
            ("volume", "4"),
            ("issue", "2"),
            ("pages", "45–67"),
            ("date", "2020-05"),
            ("DOI", "10.5555/spleen.1"),
            ("ISSN", "1234-5678"),
            ("url", "https://example.org/spleen"),
            ("publisher", "Elsevier"),
            ("place", "London"),
        ],
        "the re-imported MODS article",
    );
    assert_eq!(creator_summary(back), ["author:Lee", "editor:Kim"]);
    assert_eq!(tag_names(back), ["anatomy"]);
}
