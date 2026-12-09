//! Unit tests for Part 2 of the Reference Manager Import overhaul:
//! - JabRef BibTeX (`file`, `groups`, `mendeley-groups`, `jabref-meta: grouping:`, `comment`, `review`)
//! - BibDesk BibTeX (`Local-Url`, `Bdsk-File-N` bplist00 UTF-8 & UTF-16, Static Groups XML plist)
//! - RIS `L1` attachments
//! - EndNote XML `<pdf-urls>`, `<web-urls>`, `<related-urls>` with `internal-pdf://`
//! - Refer / EndNote Tagged (`.enw`) parsing & detection
//! - Zotero / ReadCube / EndNote CSV parsing, round-trip & detection

use serde_json::{Value, json};
use zn_io::{bibtex, csv, detect, endnote, enw, ris};

fn parse_json(raw: &str) -> Value {
    serde_json::from_str(raw).expect("parser must return valid JSON")
}

/// Minimal clean-room base64 encoder for constructing synthetic BibDesk `Bdsk-File-N` bplist tests.
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn push_bplist_header(buf: &mut Vec<u8>, kind: u8, len: usize) {
    if len < 0x0f {
        buf.push((kind << 4) | (len as u8));
    } else if len <= 0xff {
        buf.push((kind << 4) | 0x0f);
        buf.push(0x10);
        buf.push(len as u8);
    } else {
        buf.push((kind << 4) | 0x0f);
        buf.push(0x11);
        buf.extend_from_slice(&(len as u16).to_be_bytes());
    }
}

/// Construct a genuine NSKeyedArchiver `bplist00` payload storing `relativePath` (ASCII or UTF-16BE).
fn make_nskeyed_bdsk_bplist(relative_path: &str, as_utf16: bool) -> String {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"bplist00");

    let mut offsets: Vec<usize> = Vec::new();

    // obj 0: top dict { "$objects" (1) -> array (2) }
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0xD, 1);
    buf.push(1); // key ref
    buf.push(2); // val ref

    // obj 1: "$objects"
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0x5, "$objects".len());
    buf.extend_from_slice(b"$objects");

    // obj 2: array [ "$null" (3), archived_dict (4), relative_path_str (6) ]
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0xA, 3);
    buf.push(3);
    buf.push(4);
    buf.push(6);

    // obj 3: "$null"
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0x5, "$null".len());
    buf.extend_from_slice(b"$null");

    // obj 4: archived dict { "relativePath" (5) -> UID(2) (7) }
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0xD, 1);
    buf.push(5);
    buf.push(7);

    // obj 5: "relativePath"
    offsets.push(buf.len());
    push_bplist_header(&mut buf, 0x5, "relativePath".len());
    buf.extend_from_slice(b"relativePath");

    // obj 6: relative path string (ASCII 0x5 or UTF-16BE 0x6)
    offsets.push(buf.len());
    if as_utf16 {
        let units: Vec<u16> = relative_path.encode_utf16().collect();
        push_bplist_header(&mut buf, 0x6, units.len());
        for u in units {
            buf.extend_from_slice(&u.to_be_bytes());
        }
    } else {
        push_bplist_header(&mut buf, 0x5, relative_path.len());
        buf.extend_from_slice(relative_path.as_bytes());
    }

    // obj 7: UID pointing to $objects[2]
    offsets.push(buf.len());
    buf.push(0x80); // UID, 1 byte
    buf.push(2);

    let offset_table_offset = buf.len() as u64;
    let offset_int_size: u8 = 2;
    for off in &offsets {
        buf.extend_from_slice(&(*off as u16).to_be_bytes());
    }

    // 32-byte trailer
    buf.extend_from_slice(&[0u8; 6]);
    buf.push(offset_int_size);
    buf.push(1); // object_ref_size
    buf.extend_from_slice(&(offsets.len() as u64).to_be_bytes());
    buf.extend_from_slice(&0u64.to_be_bytes()); // top_object = 0
    buf.extend_from_slice(&offset_table_offset.to_be_bytes());

    encode_base64(&buf)
}

#[test]
fn jabref_bibtex_parses_files_groups_hierarchy_and_notes() {
    let bib = r#"
@article{smith2024,
  title = {Neural Decoding of Speech},
  author = {Smith, Jane and Lee, Bo},
  journal = {Nature Neuroscience},
  year = {2024},
  doi = {10.1038/s41593-024-00001-1},
  file = {Full Text:papers/smith\:2024\;v1.pdf:PDF;Supplement:C\:\\Users\\me\\docs\\supp.docx:DOCX;Preprint:https\://arxiv.org/pdf/2401.00001.pdf:PDF},
  groups = {Deep Learning, Reviews},
  mendeley-groups = {Neuroscience/Imaging, Clinical/Trials},
  annote = {Primary annotation},
  comment = {JabRef comment note},
  review = {Peer review summary}
}

@article{jones2023,
  title = {Plain File Path Paper},
  author = {Jones, Cy},
  year = {2023},
  file = {pdfs/jones2023.pdf}
}

@Comment{jabref-meta: grouping:
0 AllEntriesGroup:;
1 StaticGroup:Research\;0\;1\;\;\;\;;
2 StaticGroup:Deep Learning\;0\;1\;\;\;\;;
1 StaticGroup:Reviews\;0\;1\;\;\;\;;
}
"#;

    let parsed = parse_json(&bibtex::parse_bibtex_json(bib));
    assert_eq!(parsed["errors"], json!([]));
    let items = parsed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    let first = &items[0];
    // Notes: annote + comment + review
    let notes = first["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 3, "notes: {notes:?}");
    assert_eq!(notes[0], "<p>Primary annotation</p>");
    assert_eq!(notes[1], "<p>JabRef comment note</p>");
    assert_eq!(notes[2], "<p>Peer review summary</p>");

    // Attachments: escaped colon & semicolon, Windows path, web URL
    let atts = first["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 3, "attachments: {atts:?}");
    assert_eq!(atts[0]["title"], "Full Text");
    assert_eq!(atts[0]["path"], "papers/smith:2024;v1.pdf");
    assert_eq!(atts[0]["contentType"], "application/pdf");

    assert_eq!(atts[1]["title"], "Supplement");
    assert_eq!(atts[1]["path"], r"C:\Users\me\docs\supp.docx");
    assert_eq!(
        atts[1]["contentType"],
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );

    assert_eq!(atts[2]["title"], "Preprint");
    assert_eq!(atts[2]["url"], "https://arxiv.org/pdf/2401.00001.pdf");
    assert_eq!(atts[2]["contentType"], "application/pdf");

    // Collections: JabRef tree resolved "Deep Learning" -> ["Research", "Deep Learning"]
    let cols = first["collections"].as_array().unwrap();
    assert_eq!(
        cols,
        &vec![
            json!(["Research", "Deep Learning"]),
            json!(["Reviews"]),
            json!(["Neuroscience", "Imaging"]),
            json!(["Clinical", "Trials"]),
        ]
    );

    // Second item: plain relative path
    let second_atts = items[1]["attachments"].as_array().unwrap();
    assert_eq!(second_atts.len(), 1);
    assert_eq!(second_atts[0]["path"], "pdfs/jones2023.pdf");
    assert_eq!(second_atts[0]["contentType"], "application/pdf");
}

#[test]
fn bibdesk_bibtex_parses_local_url_bdsk_bplist_and_static_groups() {
    let b64_utf8 = make_nskeyed_bdsk_bplist("Papers/2024/smith2024.pdf", false);
    let b64_utf16 = make_nskeyed_bdsk_bplist("Papers/2024/müller_café.pdf", true);

    let bib = format!(
        r#"
@article{{smith2024,
  title = {{BibDesk Entry}},
  author = {{Smith, Ann}},
  year = {{2024}},
  Local-Url = {{file://localhost/Users/me/Papers/local.pdf}},
  Bdsk-File-1 = {{{b64_utf8}}},
  Bdsk-File-2 = {{{b64_utf16}}},
  Bdsk-File-3 = {{not-valid-bplist!!!}}
}}

@comment{{BibDesk Static Groups{{
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<array>
  <dict>
    <key>group name</key>
    <string>Machine Learning</string>
    <key>keys</key>
    <string>smith2024,other2020</string>
  </dict>
  <dict>
    <key>group name</key>
    <string>Favorites</string>
    <key>keys</key>
    <string>smith2024</string>
  </dict>
</array>
</plist>}}}}
"#
    );

    let parsed = parse_json(&bibtex::parse_bibtex_json(&bib));
    assert_eq!(parsed["errors"], json!([]));
    let items = parsed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);

    let atts = items[0]["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 3, "attachments: {atts:?}");
    assert_eq!(atts[0]["path"], "file://localhost/Users/me/Papers/local.pdf");
    assert_eq!(atts[1]["path"], "Papers/2024/smith2024.pdf");
    assert_eq!(atts[1]["contentType"], "application/pdf");
    assert_eq!(atts[2]["path"], "Papers/2024/müller_café.pdf");
    assert_eq!(atts[2]["contentType"], "application/pdf");

    let cols = items[0]["collections"].as_array().unwrap();
    assert_eq!(cols, &vec![json!(["Machine Learning"]), json!(["Favorites"])]);
}

#[test]
fn ris_parses_multiple_l1_attachments() {
    let ris_text = "\
TY  - JOUR
TI  - Liver Transplantation Outcomes
AU  - Smith, Jane
PY  - 2024
L1  - internal-pdf://1234567890/smith2024.pdf
L1  - file:///Users/me/Papers/supplement.pdf
L1  - https://example.org/preprint.pdf
ER  - 
";
    let parsed = parse_json(&ris::parse_ris_json(ris_text));
    assert_eq!(parsed["errors"], json!([]));
    let atts = parsed["items"][0]["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 3, "attachments: {atts:?}");
    assert_eq!(atts[0]["path"], "internal-pdf://1234567890/smith2024.pdf");
    assert_eq!(atts[0]["contentType"], "application/pdf");
    assert_eq!(atts[1]["path"], "file:///Users/me/Papers/supplement.pdf");
    assert_eq!(atts[2]["url"], "https://example.org/preprint.pdf");
}

#[test]
fn endnote_xml_parses_pdf_urls_and_web_related_urls() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xml><records>
  <record>
    <ref-type name="Journal Article">17</ref-type>
    <contributors><authors><author>Doe, Jane</author></authors></contributors>
    <titles><title>EndNote Attachment Study</title><secondary-title>Lancet</secondary-title></titles>
    <dates><year>2023</year></dates>
    <urls>
      <web-urls>
        <url>https://example.org/primary</url>
        <url>https://example.org/extra-link</url>
      </web-urls>
      <related-urls>
        <url>internal-pdf://0011223344/related.pdf</url>
      </related-urls>
      <pdf-urls>
        <url><style face="normal">internal-pdf://9988776655/main.pdf</style></url>
        <url>https://example.org/open-access.pdf</url>
      </pdf-urls>
    </urls>
  </record>
</records></xml>"#;

    let parsed = parse_json(&endnote::parse_endnote_xml_json(xml));
    assert_eq!(parsed["errors"], json!([]));
    let item = &parsed["items"][0];
    assert_eq!(item["data"]["url"], "https://example.org/primary");

    let atts = item["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 4, "attachments: {atts:?}");
    assert_eq!(atts[0]["path"], "internal-pdf://0011223344/related.pdf");
    assert_eq!(atts[1]["url"], "https://example.org/extra-link");
    assert_eq!(atts[2]["path"], "internal-pdf://9988776655/main.pdf");
    assert_eq!(atts[2]["contentType"], "application/pdf");
    assert_eq!(atts[3]["url"], "https://example.org/open-access.pdf");
    assert_eq!(atts[3]["contentType"], "application/pdf");
}

#[test]
fn enw_refer_parses_all_fields_and_auto_detects() {
    let enw_text = "\
%0 Journal Article
%T Precision Medicine in Hepatology
%A Smith, Jane
%A Patel, Raj
%E Brown, Alex
%D 2024
%J Journal of Hepatology
%V 80
%N 3
%P 410-425
%I Elsevier
%C Amsterdam
%R https://doi.org/10.1016/j.jhep.2024.01.001
%@ 0168-8278
%U https://example.org/jhep
%X Background: Precision medicine improves outcomes.
Methods: Multi-center study.
%K hepatology; precision medicine
%Z Important clinical trial
%O Follow-up in 2025
%> internal-pdf://1234567890/precision.pdf
%> papers/appendix.pdf

%0 Book Section
%T Chapter One
%A Lee, Bo
%B Handbook of Surgery
%D 2022
%@ 978-0-12-345678-9
";

    assert_eq!(detect::detect_format(enw_text), Some("enw"));
    // LaTeX comment alone must not be detected as ENW
    assert_eq!(detect::detect_format("% This is just a comment\nHello world"), None);

    let parsed = parse_json(&enw::parse_enw_json(enw_text));
    assert_eq!(parsed["errors"], json!([]));
    let items = parsed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    let d = &items[0]["data"];
    assert_eq!(d["itemType"], "journalArticle");
    assert_eq!(d["title"], "Precision Medicine in Hepatology");
    assert_eq!(d["publicationTitle"], "Journal of Hepatology");
    assert_eq!(d["volume"], "80");
    assert_eq!(d["issue"], "3");
    assert_eq!(d["pages"], "410\u{2013}425");
    assert_eq!(d["date"], "2024");
    assert_eq!(d["DOI"], "10.1016/j.jhep.2024.01.001");
    assert_eq!(d["ISSN"], "0168-8278");
    assert_eq!(d["url"], "https://example.org/jhep");
    assert!(d["abstractNote"].as_str().unwrap().contains("Multi-center study."));
    assert_eq!(d["creators"].as_array().unwrap().len(), 3);
    assert_eq!(d["tags"].as_array().unwrap().len(), 2);

    let notes = items[0]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0], "<p>Important clinical trial</p>");
    assert_eq!(notes[1], "<p>Follow-up in 2025</p>");

    let atts = items[0]["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0]["path"], "internal-pdf://1234567890/precision.pdf");
    assert_eq!(atts[1]["path"], "papers/appendix.pdf");

    let ch = &items[1]["data"];
    assert_eq!(ch["itemType"], "bookSection");
    assert_eq!(ch["bookTitle"], "Handbook of Surgery");
    assert_eq!(ch["ISBN"], "978-0-12-345678-9");
}

#[test]
fn csv_parses_zotero_roundtrip_and_readcube_aliases_and_detects() {
    // 1. Zotero CSV export -> import roundtrip
    let export_input = json!([{
        "data": {
            "key": "KEY12345",
            "itemType": "journalArticle",
            "title": "Outcomes after \"liver\" transplantation",
            "creators": [
                {"creatorType": "author", "firstName": "Jane", "lastName": "Smith"},
                {"creatorType": "author", "firstName": "José", "lastName": "Müller-García"}
            ],
            "publicationTitle": "The Lancet",
            "volume": "383",
            "issue": "9",
            "pages": "100\u{2013}110",
            "date": "2023-11-02",
            "DOI": "10.1016/s0140-6736(23)00001-1",
            "url": "https://example.org/a",
            "abstractNote": "Line one\nLine two",
            "ISSN": "0140-6736"
        },
        "tags": ["liver", "transplant"],
        "autoTags": ["liver"],
        "notes": ["First note", "Second note"],
        "files": ["files/paper.pdf"],
        "links": ["https://example.org/supp"]
    }]);
    let exported = csv::export_csv(&export_input.to_string()).unwrap();
    assert_eq!(detect::detect_format(&exported), Some("csv"));

    let parsed = parse_json(&csv::parse_csv_json(&exported));
    assert_eq!(parsed["errors"], json!([]));
    let item = &parsed["items"][0];
    assert_eq!(item["data"]["itemType"], "journalArticle");
    assert_eq!(item["data"]["title"], "Outcomes after \"liver\" transplantation");
    assert_eq!(item["data"]["publicationTitle"], "The Lancet");
    assert_eq!(item["data"]["date"], "2023-11-02");
    assert_eq!(item["data"]["DOI"], "10.1016/s0140-6736(23)00001-1");
    assert_eq!(item["data"]["creators"].as_array().unwrap().len(), 2);
    assert_eq!(item["notes"].as_array().unwrap().len(), 2);
    assert_eq!(item["attachments"].as_array().unwrap().len(), 2);
    assert_eq!(item["attachments"][0]["path"], "files/paper.pdf");
    assert_eq!(item["attachments"][1]["url"], "https://example.org/supp");

    // 2. ReadCube / EndNote CSV header aliases
    let alias_csv = "\
Title,Authors,Year,Journal,DOI,Abstract,Tags,File Attachments,Collections
\"Graph Neural Nets, Revisited\",\"Smith, Ann; Doe, Bo\",2024,Nature ML,https://doi.org/10.1000/gnn,\"Short abstract\",ml; graphs,papers/gnn.pdf,Research/AI; Favorites
";
    assert_eq!(detect::detect_format(alias_csv), Some("csv"));
    // Plain prose with commas must not be detected as CSV
    assert_eq!(detect::detect_format("Hello, world\nThis is just text, not a table."), None);

    let parsed2 = parse_json(&csv::parse_csv_json(alias_csv));
    assert_eq!(parsed2["errors"], json!([]));
    let item2 = &parsed2["items"][0];
    assert_eq!(item2["data"]["itemType"], "journalArticle");
    assert_eq!(item2["data"]["title"], "Graph Neural Nets, Revisited");
    assert_eq!(item2["data"]["publicationTitle"], "Nature ML");
    assert_eq!(item2["data"]["date"], "2024");
    assert_eq!(item2["data"]["DOI"], "10.1000/gnn");
    assert_eq!(item2["data"]["abstractNote"], "Short abstract");
    assert_eq!(item2["attachments"][0]["path"], "papers/gnn.pdf");
    assert_eq!(
        item2["collections"],
        json!([["Research", "AI"], ["Favorites"]])
    );
}
