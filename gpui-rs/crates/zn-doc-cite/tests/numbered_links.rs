//! `#zn-cite:<number>:v1:...` means the same citation as `#zn-cite:v1:...` to everything that reads
//! one, so the number can carry a checksum of a link's text.

use std::io::{Cursor, Read as _, Write as _};

use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};
use zn_cite_runtime::CiteRuntime;
use zn_doc_cite::{
    ScanDocumentOptions, decode_zn_cite_href, refresh_clipboard_citations, scan_docx_bytes,
    scan_odt_bytes,
};

const NUMBERS: [&str; 4] = ["000000:", "004217:", "999999:", "4294967295:"];

fn library() -> Vec<Value> {
    let item = |key: &str, citekey: &str, last: &str, year: &str| {
        json!({
            "key": key, "citationKey": citekey, "itemType": "book", "title": format!("By {last}"),
            "date": year, "creators": [{"creatorType": "author", "firstName": "A", "lastName": last}]
        })
    };
    vec![item("SMITH20A", "smith2020", "Smith", "2020"), item("JONES21A", "jones2021", "Jones", "2021")]
}

fn payloads() -> [String; 4] {
    [
        "smith2020".to_owned(),
        "smith2020|id=SMITH20A|loc=12;jones2021|id=JONES21A|pre=see".to_owned(),
        "smith2020%7Cid=SMITH20A%7Cloc=12;jones2021%7Cid=JONES21A%7Cpre=see".to_owned(),
        "m%C3%BCller%3A2020|suf=and%20more".to_owned(),
    ]
}

#[test]
fn the_shared_decoder_skips_the_number() {
    for payload in payloads() {
        for before in ["#zn-cite:", "https://docs.example/d/1#zn-cite:", "zn-cite:"] {
            let plain = decode_zn_cite_href(&format!("{before}v1:{payload}")).expect("plain");
            for number in NUMBERS {
                let numbered = decode_zn_cite_href(&format!("{before}{number}v1:{payload}"));
                assert_eq!(numbered.as_ref(), Some(&plain), "{before}{number}v1:{payload}");
            }
        }
    }
}

#[test]
fn clipboard_html_with_a_number_is_refreshed_the_same() {
    let runtime = CiteRuntime::new();
    let options = ScanDocumentOptions::default();
    let refresh = |number: &str| {
        let html = format!(
            "<p>A <a href=\"#zn-cite:{number}v1:smith2020%7Cid=SMITH20A%7Cloc=12\">old</a>, \
             <a href='https://x.org/#zn-cite:{number}v1:jones2021'>old</a>.</p>"
        );
        refresh_clipboard_citations("", Some(&html), &library(), &runtime, &options).unwrap()
    };
    let plain = refresh("");
    assert_eq!((plain.citations_found, plain.unique_items), (2, 2));
    for number in NUMBERS {
        assert_eq!(refresh(number), plain);
    }
}

fn archive(parts: &[(&str, String)]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in parts {
        writer.start_file(*name, SimpleFileOptions::default()).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn part(bytes: &[u8], name: &str) -> String {
    let mut text = String::new();
    let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
    archive.by_name(name).unwrap().read_to_string(&mut text).unwrap();
    text
}

#[test]
fn word_and_libreoffice_documents_with_a_number_are_refreshed_the_same() {
    let runtime = CiteRuntime::new();
    let options = ScanDocumentOptions::default();
    let payload = "smith2020|id=SMITH20A|loc=12";

    let docx = |number: &str| {
        let xml = format!(
            r#"<w:document xmlns:w="w"><w:body><w:p><w:sdt><w:sdtPr><w:tag w:val="zn-cite:{number}v1:{payload}"/></w:sdtPr><w:sdtContent><w:r><w:t>old</w:t></w:r></w:sdtContent></w:sdt></w:p><w:sectPr/></w:body></w:document>"#
        );
        let bytes = archive(&[("word/document.xml", xml)]);
        let (new, result) = scan_docx_bytes(&bytes, &library(), &runtime, &options).unwrap();
        assert_eq!((result.total_clusters, result.matched_clusters), (1, 1), "{number}");
        part(&new, "word/document.xml")
    };
    let plain = docx("");
    assert!(plain.contains("(Smith, 2020, p. 12)"), "{plain}");

    // LibreOffice documents always carry a number, which tells equal citations apart.
    let odt = |number: &str| {
        let name = format!("zn-cite:{number}v1:{payload}");
        let xml = format!(
            r#"<office:document-content xmlns:office="o" xmlns:text="t"><office:body><office:text><text:p><text:bookmark-start text:name="{name}"/>old<text:bookmark-end text:name="{name}"/></text:p></office:text></office:body></office:document-content>"#
        );
        let bytes = archive(&[
            ("mimetype", "application/vnd.oasis.opendocument.text".to_owned()),
            ("content.xml", xml),
        ]);
        let (new, result) = scan_odt_bytes(&bytes, &library(), &runtime, &options).unwrap();
        assert_eq!((result.total_clusters, result.matched_clusters), (1, 1), "{number}");
        part(&new, "content.xml")
    };
    let first = odt("1:");
    assert!(first.contains("(Smith, 2020, p. 12)"), "{first}");
    for number in NUMBERS {
        assert_eq!(docx(number), plain);
        assert_eq!(odt(number), first);
    }
}
