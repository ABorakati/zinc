//! Ports of the importer cases of `core/test/io/xml.test.ts` and of the generator `core/test/io/xml-fixtures.ts`:
//! the EndNote XML, MODS and Zotero RDF readers on generated documents with mixed content (text around `<style>`
//! runs and other child elements).
//!
//! The TypeScript test compared SHA-1 hashes taken from the old TypeScript reader. Those hashes cannot be reused,
//! so these tests check the content of every generated record instead.

use serde_json::{json, Value};
use zn_io::{endnote, mods, rdf};

// ------------------------------------------------------------------------------------- generators

/// `endnoteXml(n)` of `xml-fixtures.ts`.
fn endnote_xml(n: usize) -> String {
    let lorem = "Lorem ipsum dolor sit amet. ".repeat(20);
    let mut out = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xml><records>"#);
    for i in 0..n {
        let j50 = i % 50;
        let v40 = i % 40;
        let k9 = i % 9;
        let year = 1990 + (i % 30);
        out.push_str(&format!(
            r#"<record><database name="lib.enl" path="C:\lib.enl">lib.enl</database><ref-type name="Journal Article">17</ref-type>
<contributors><authors><author><style face="normal" font="default" size="100%">Smith{i}, Jane</style></author><author><style face="normal" font="default" size="100%">Lee, Ann {i}</style></author></authors></contributors>
<titles><title><style face="normal" font="default" size="100%">Cells </style><style face="italic" font="default" size="100%">and</style><style face="normal" font="default" size="100%"> tissues {i} part </style><style face="bold">two</style></title><secondary-title><style face="normal">Journal of Cells {j50}</style></secondary-title></titles>
<periodical><full-title><style face="normal">Journal of Cells</style></full-title></periodical>
<pages><style face="normal">11-19</style></pages><volume>{v40}</volume><number>2</number>
<keywords><keyword><style face="normal">cell{k9}</style></keyword><keyword><style face="normal">tissue</style></keyword></keywords>
<dates><year><style face="normal">{year}</style></year></dates>
<abstract><style face="normal">About cells, lead-in text </style><style face="italic">emphasis</style><style face="normal"> and trailing text {i}. {lorem}</style></abstract>
<electronic-resource-num><style>10.5555/cells.{i}</style></electronic-resource-num>
<urls><related-urls><url><style>https://example.org/cells/{i}</style></url></related-urls></urls>
<notes><style face="normal">Remember this {i}</style> and <style face="italic">more</style> afterwards</notes></record>
"#
        ));
    }
    out.push_str("</records></xml>");
    out
}

/// `modsXml(n)` of `xml-fixtures.ts`.
fn mods_xml(n: usize) -> String {
    let studied = "Studied the spleen in detail. ".repeat(20);
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><modsCollection xmlns="http://www.loc.gov/mods/v3">"#,
    );
    for i in 0..n {
        let year = 1990 + (i % 30);
        let v40 = i % 40;
        let s7 = i % 7;
        out.push_str(&format!(
            r#"<mods>
<titleInfo><nonSort>The </nonSort><title>Spleen {i}</title><subTitle>an atlas</subTitle></titleInfo>
<name type="personal"><namePart type="family">Smith{i}</namePart><namePart type="given">Jane</namePart><role><roleTerm type="code" authority="marcrelator">aut</roleTerm></role></name>
<name type="personal"><namePart type="family">Patel</namePart><namePart type="given">Dev</namePart><role><roleTerm type="code" authority="marcrelator">edt</roleTerm></role></name>
<typeOfResource>text</typeOfResource><genre authority="marcgt">article</genre>
<originInfo><dateIssued>{year}-05</dateIssued><publisher>Elsevier</publisher><place><placeTerm type="text">London</placeTerm></place></originInfo>
<language><languageTerm type="code" authority="iso639-2b">eng</languageTerm></language><language>fre</language>
<abstract>{studied}</abstract>
<subject><topic>anatomy</topic></subject><subject><topic>surgery {s7}</topic></subject>
<relatedItem type="host"><titleInfo><title>Textbook of Surgery</title></titleInfo><part><detail type="volume"><number>{v40}</number></detail><detail type="issue"><number>2</number></detail><extent unit="page"><start>45</start><end>67</end></extent></part></relatedItem>
<identifier type="doi">10.5555/spleen.{i}</identifier><identifier type="issn">1234-5678</identifier>
<note>Remember {i}</note>
</mods>
"#
        ));
    }
    out.push_str("</modsCollection>");
    out
}

/// `rdfXml(n)` of `xml-fixtures.ts`.
fn rdf_xml(n: usize) -> String {
    let patients = "We studied patients. ".repeat(20);
    let mut out = String::from(
        r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:prism="http://prismstandard.org/namespaces/1.2/basic/" xmlns:foaf="http://xmlns.com/foaf/0.1/" xmlns:link="http://purl.org/rss/1.0/modules/link/" xmlns:z="http://www.zotero.org/namespaces/export#">"##,
    );
    for i in 0..n {
        let issn = i % 90;
        let tag = i % 20;
        out.push_str(&format!(
            r##"  <bib:Article rdf:about="#item_{i}">
    <z:itemType>journalArticle</z:itemType>
    <dcterms:isPartOf rdf:resource="urn:issn:0140-{issn}"/>
    <dc:title>Outcomes {i}</dc:title>
    <bib:authors><rdf:Seq>
      <rdf:li><foaf:Person><foaf:surname>Smith{i}</foaf:surname><foaf:givenName>Jane</foaf:givenName></foaf:Person></rdf:li>
    </rdf:Seq></bib:authors>
    <dc:date>2023-11-02</dc:date>
    <dcterms:abstract>{patients}</dcterms:abstract>
    <dc:subject>tag {tag}</dc:subject>
    <dcterms:isReferencedBy rdf:resource="#item_{i}_note"/>
  </bib:Article>
  <bib:Memo rdf:about="#item_{i}_note"><rdf:value>&lt;p&gt;Note {i}&lt;/p&gt;</rdf:value></bib:Memo>
  <bib:Journal rdf:about="urn:issn:0140-{issn}"><dc:title>Journal {issn}</dc:title></bib:Journal>
"##
        ));
    }
    out.push_str(r##"  <z:Collection rdf:about="#c"><dc:title>All</dc:title>"##);
    let mut i = 0;
    while i < n {
        out.push_str(&format!(r##"<dcterms:hasPart rdf:resource="#item_{i}"/>"##));
        i += 7;
    }
    out.push_str("</z:Collection></rdf:RDF>");
    out
}

// ----------------------------------------------------------------------------------------- helpers

fn parsed(raw: String) -> Value {
    serde_json::from_str(&raw).expect("a reader returns JSON")
}

fn items(v: &Value) -> &Vec<Value> {
    v["items"].as_array().expect("items array")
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

fn creator_pairs(d: &Value) -> Vec<(String, String)> {
    d["creators"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|c| {
            (
                c["creatorType"].as_str().unwrap_or("").to_owned(),
                c["lastName"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

// ------------------------------------------------------------------------------------------ tests

#[test]
fn endnote_importer_reads_150_generated_records() {
    let v = parsed(endnote::parse_endnote_xml_json(&endnote_xml(150)));
    assert_eq!(v["errors"], json!([]));
    assert_eq!(items(&v).len(), 150);
    for (i, item) in items(&v).iter().enumerate() {
        let d = &item["data"];
        assert_eq!(d["itemType"], "journalArticle", "record {i}");
        assert_eq!(
            d["title"].as_str(),
            Some(format!("Cells and tissues {i} part two").as_str()),
            "title of record {i}"
        );
        assert_eq!(d["publicationTitle"], "Journal of Cells", "record {i}");
        assert_eq!(d["pages"], "11–19", "record {i}");
        assert_eq!(
            d["volume"].as_str(),
            Some((i % 40).to_string().as_str()),
            "volume of record {i}"
        );
        assert_eq!(d["issue"], "2", "record {i}");
        assert_eq!(
            d["date"].as_str(),
            Some((1990 + i % 30).to_string().as_str()),
            "date of record {i}"
        );
        assert_eq!(
            d["DOI"].as_str(),
            Some(format!("10.5555/cells.{i}").as_str()),
            "DOI of record {i}"
        );
        assert_eq!(
            d["url"].as_str(),
            Some(format!("https://example.org/cells/{i}").as_str()),
            "url of record {i}"
        );
        assert!(
            d["abstractNote"]
                .as_str()
                .unwrap()
                .starts_with(&format!("About cells, lead-in text emphasis and trailing text {i}. Lorem ipsum")),
            "abstract of record {i}: {}",
            d["abstractNote"]
        );
        assert_eq!(
            creator_pairs(d),
            [
                ("author".to_owned(), format!("Smith{i}")),
                ("author".to_owned(), "Lee".to_owned())
            ],
            "creators of record {i}"
        );
        assert_eq!(
            tag_names(d),
            [format!("cell{}", i % 9), "tissue".to_owned()],
            "tags of record {i}"
        );
        let notes = item["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "notes of record {i}");
        assert!(
            notes[0]
                .as_str()
                .unwrap()
                .contains(&format!("Remember this {i} and more afterwards")),
            "note of record {i}: {}",
            notes[0]
        );
    }
}

#[test]
fn endnote_title_and_note_are_built_from_several_styled_runs() {
    let v = parsed(endnote::parse_endnote_xml_json(&endnote_xml(1)));
    assert_eq!(items(&v).len(), 1);
    assert_eq!(
        items(&v)[0]["data"]["title"],
        "Cells and tissues 0 part two"
    );
    assert!(items(&v)[0]["notes"][0]
        .as_str()
        .unwrap()
        .contains("Remember this 0 and more afterwards"));
}

#[test]
fn mods_importer_reads_150_generated_records() {
    let v = parsed(mods::parse_mods_json(&mods_xml(150)));
    assert_eq!(v["errors"], json!([]));
    assert_eq!(items(&v).len(), 150);
    for (i, item) in items(&v).iter().enumerate() {
        let d = &item["data"];
        assert!(
            d["title"].as_str().unwrap().contains(&format!("Spleen {i}")),
            "title of record {i}: {}",
            d["title"]
        );
        assert_eq!(
            d["DOI"].as_str(),
            Some(format!("10.5555/spleen.{i}").as_str()),
            "DOI of record {i}"
        );
        assert_eq!(
            d["date"].as_str(),
            Some(format!("{}-05", 1990 + i % 30).as_str()),
            "date of record {i}"
        );
        assert_eq!(
            creator_pairs(d),
            [
                ("author".to_owned(), format!("Smith{i}")),
                ("editor".to_owned(), "Patel".to_owned())
            ],
            "creators of record {i}"
        );
        assert_eq!(
            tag_names(d),
            ["anatomy".to_owned(), format!("surgery {}", i % 7)],
            "tags of record {i}"
        );
        assert_eq!(
            item["notes"],
            json!([format!("<p>Remember {i}</p>")]),
            "notes of record {i}"
        );
    }
}

#[test]
fn zotero_rdf_importer_reads_150_generated_records() {
    let v = parsed(rdf::parse_zotero_rdf_json(&rdf_xml(150)));
    assert_eq!(v["errors"], json!([]));
    assert_eq!(items(&v).len(), 150);
    for (i, item) in items(&v).iter().enumerate() {
        let d = &item["data"];
        assert_eq!(d["itemType"], "journalArticle", "record {i}");
        assert_eq!(
            d["title"].as_str(),
            Some(format!("Outcomes {i}").as_str()),
            "title of record {i}"
        );
        assert_eq!(
            d["publicationTitle"].as_str(),
            Some(format!("Journal {}", i % 90).as_str()),
            "journal of record {i}"
        );
        assert_eq!(d["date"], "2023-11-02", "record {i}");
        assert!(
            d["abstractNote"]
                .as_str()
                .unwrap()
                .starts_with("We studied patients."),
            "abstract of record {i}"
        );
        assert_eq!(
            creator_pairs(d),
            [("author".to_owned(), format!("Smith{i}"))],
            "creators of record {i}"
        );
        assert_eq!(
            tag_names(d),
            [format!("tag {}", i % 20)],
            "tags of record {i}"
        );
        assert_eq!(
            item["notes"],
            json!([format!("<p>Note {i}</p>")]),
            "notes of record {i}"
        );
        // every seventh record is in the collection "All"
        if i % 7 == 0 {
            assert_eq!(item["collections"], json!([["All"]]), "record {i}");
        } else {
            assert!(
                item.get("collections")
                    .map_or(true, |c| c.as_array().is_some_and(Vec::is_empty)),
                "record {i} must not be in a collection: {item}"
            );
        }
    }
}
