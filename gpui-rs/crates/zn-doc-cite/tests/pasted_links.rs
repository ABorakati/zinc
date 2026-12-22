//! Rich citations pasted into documents stay refreshable: the link's text changes, nothing else.
//!
//! `fixtures/pasted-links` holds files saved by WordCraft 0.21 (`edit.paste`) and LibreOffice.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _, Write as _};

use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};
use zn_cite_runtime::CiteRuntime;
use zn_doc_cite::{
    NoteLibrary, ScanDocumentOptions, ScanDocumentResult, UniversalCiteFormat, UniversalCiteItem,
    UniversalCiteOptions, format_universal_cluster, refresh_note, scan_docx_bytes, scan_odt_bytes,
};

fn library() -> Vec<Value> {
    vec![
        json!({
            "key": "SMITH26", "citationKey": "smith2026", "itemType": "journalArticle",
            "title": "Surgical precision in clinical trials", "date": "2026",
            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
            "publicationTitle": "The Lancet", "volume": "407", "pages": "10-20"
        }),
        json!({
            "key": "JONES25", "citationKey": "jones2025", "itemType": "book",
            "title": "Modern Biostatistics", "date": "2025", "publisher": "Cambridge",
            "creators": [{ "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }]
        }),
    ]
}

fn fixture(name: &str) -> Vec<u8> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pasted-links/");
    std::fs::read(format!("{dir}{name}")).expect("read fixture")
}

fn parts(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).expect("open zip");
    (0..archive.len())
        .map(|i| {
            let mut file = archive.by_index(i).expect("entry");
            let mut content = Vec::new();
            file.read_to_end(&mut content).expect("read entry");
            (file.name().expect("name").into_owned(), content)
        })
        .collect()
}

fn part(bytes: &[u8], name: &str) -> String {
    String::from_utf8(parts(bytes).remove(name).expect("part")).expect("utf-8")
}

fn docx(document: &str, rels: &str) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in [
        ("word/_rels/document.xml.rels", format!("<Relationships>{rels}</Relationships>")),
        (
            "word/document.xml",
            format!(r#"<w:document xmlns:w="w" xmlns:r="r"><w:body>{document}<w:sectPr/></w:body></w:document>"#),
        ),
    ] {
        writer.start_file(name, SimpleFileOptions::default()).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

type Scan = (Vec<u8>, ScanDocumentResult);

/// Refreshes `bytes` in `style` and checks that a second refresh changes nothing.
fn refresh(bytes: &[u8], style: &str) -> Scan {
    let runtime = CiteRuntime::new();
    let options = ScanDocumentOptions {
        style_id: style.into(),
        locale: Some("en-US".into()),
        ..Default::default()
    };
    let is_odt = parts(bytes).contains_key("content.xml");
    let scan = |bytes: &[u8]| {
        if is_odt {
            scan_odt_bytes(bytes, &library(), &runtime, &options)
        } else {
            scan_docx_bytes(bytes, &library(), &runtime, &options)
        }
        .expect("scan")
    };
    let first = scan(bytes);
    assert!(scan(&first.0).0 == first.0, "a second refresh changed the file");
    first
}

/// The text of the document, with the text of links in `[ ]` and italic and raised text marked.
fn visible(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let end = rest[open..].find('>').map_or(rest.len(), |e| open + e + 1);
        let tag = &rest[open..end];
        match tag {
            _ if tag.starts_with("<w:hyperlink ") || tag.starts_with("<text:a ") => out.push('['),
            "</w:hyperlink>" | "</text:a>" => out.push(']'),
            "<w:i/>" => out.push('_'),
            r#"<w:vertAlign w:val="superscript"/>"# => out.push('^'),
            "</w:p>" | "</text:p>" => out.push('\n'),
            _ => {}
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn changed_parts(before: &[u8], after: &[u8]) -> Vec<String> {
    let after = parts(after);
    let before = parts(before);
    assert!(before.keys().eq(after.keys()));
    before
        .into_iter()
        .filter(|(name, content)| after[name] != *content)
        .map(|(name, _)| name)
        .collect()
}

/// `xml` with the inside of every element called `name` taken out.
fn without_inside(xml: &str, name: &str) -> String {
    let (open, close) = (format!("<{name} "), format!("</{name}>"));
    let mut out = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let inner = start + rest[start..].find('>').unwrap() + 1;
        out.push_str(&rest[..inner]);
        rest = &rest[inner + rest[inner..].find(&close).unwrap()..];
    }
    out + rest
}

#[test]
fn wordcraft_links_in_the_text_and_in_a_footnote_are_refreshed_in_place() {
    let before = fixture("wordcraft.docx");
    let (after, result) = refresh(&before, "apa");
    assert_eq!((result.total_clusters, result.matched_clusters), (4, 4));
    assert!(!result.bibliography_inserted);
    assert_eq!(changed_parts(&before, &after), ["word/document.xml", "word/footnotes.xml"]);

    let (old, new) = (part(&before, "word/document.xml"), part(&after, "word/document.xml"));
    assert_eq!(without_inside(&old, "w:hyperlink"), without_inside(&new, "w:hyperlink"));
    let text = visible(&new);
    assert!(text.contains("First [(Smith, 2026, p. 12)] and [(Jones, 2025)] here, [plain link]."), "{text}");
    assert!(text.contains("Then [(Jones, 2025; Smith, 2026)] end"), "{text}");
    assert!(visible(&part(&after, "word/footnotes.xml")).contains("See [(Smith, 2026, p. 12)]"));
}

#[test]
fn numbers_follow_the_reading_order_through_notes_and_emphasis_follows_the_style() {
    let (numbered, _) = refresh(&fixture("wordcraft-endnote.docx"), "vancouver");
    assert!(visible(&part(&numbered, "word/document.xml")).contains("First [(1)]."));
    assert!(visible(&part(&numbered, "word/endnotes.xml")).contains("See [(2)]"));

    // raised numbers, and back to plain text in brackets
    let (raised, _) = refresh(&numbered, "nature");
    let xml = part(&raised, "word/endnotes.xml");
    assert!(xml.contains(r#"<w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve">2</w:t>"#), "{xml}");
    let (plain, _) = refresh(&raised, "apa");
    let xml = part(&plain, "word/endnotes.xml");
    assert!(visible(&xml).contains("See [(Jones, 2025)]"), "{}", visible(&xml));
    // WordCraft marks the note numbers themselves with a style, so no raised text is left
    assert!(!xml.contains("vertAlign"), "{xml}");
}

#[test]
fn libreoffice_docx_fields_are_refreshed_and_cut_addresses_are_reported() {
    // Each citation in this file lost something when LibreOffice saved it, so the texts stay.
    // It keeps 40 characters of a link into the document, which drops the page of the first and
    // the second work of the last, and it ends a link where the formatting changes.
    let before = fixture("libreoffice.docx");
    let (after, result) = refresh(&before, "apa");
    assert_eq!((result.total_clusters, result.matched_clusters), (3, 0));
    assert_eq!(result.unmatched_markers.len(), 3);
    assert!(after == before);

    // a link to a web address, in one formatting, is kept whole
    let before = fixture("libreoffice-address.docx");
    let (after, result) = refresh(&before, "apa");
    assert_eq!((result.total_clusters, result.matched_clusters), (2, 2));
    let xml = part(&after, "word/document.xml");
    assert!(xml.contains(">(Jones, 2025; Smith, 2026, p. 12)</w:t>"), "{xml}");
    // the link still looks like the text around it
    let run = &xml[..xml.find(">(Jones, 2025; ").unwrap()];
    assert!(run[run.rfind("<w:rPr>").unwrap()..].contains(r#"<w:u w:val="none"/>"#));
    assert!(part(&after, "word/footnotes.xml").contains(">(Smith, 2026)</w:t>"));
    assert_eq!(changed_parts(&before, &after), ["word/document.xml", "word/footnotes.xml"]);
}

#[test]
fn odt_links_keep_their_look_and_split_links_are_one_citation() {
    for (name, text) in [
        ("libreoffice.odt", "First [(Smith, 2026, p. 12)] and [(Jones, 2025)] here, [plain link]."),
        // WordCraft saves one link per piece of formatting
        ("wordcraft.odt", "First [(Smith, 2026, p. 12)] and [(Jones, 2025)] here."),
        ("libreoffice-footnote.odt", "See [(Smith, 2026, p. 12)]"),
    ] {
        let before = fixture(name);
        let (after, result) = refresh(&before, "apa");
        assert_eq!(result.matched_clusters, result.total_clusters, "{name}");
        assert_eq!(changed_parts(&before, &after), ["content.xml"], "{name}");
        let xml = part(&after, "content.xml");
        assert!(visible(&xml).contains(text), "{name}: {}", visible(&xml));
        assert!(!xml.contains("zn-bibliography"));
    }
    let xml = part(&refresh(&fixture("libreoffice.odt"), "apa").0, "content.xml");
    let jones = &xml[..xml.find("(Jones, 2025)").unwrap()];
    assert!(jones.ends_with(r#"<text:span text:style-name="T1">"#), "{}", &jones[jones.len() - 80..]);

    // raised numbers get a style that keeps the rest of the look
    let (raised, _) = refresh(&fixture("libreoffice.odt"), "nature");
    let xml = part(&raised, "content.xml");
    let style = &xml[xml.find(r#"style:name="ZnLink1""#).expect("new style")..];
    let style = &style[..style.find("</style:style>").unwrap()];
    assert!(style.contains("super 58%") && style.contains("text-underline-style=\"none\""), "{style}");
    let (plain, _) = refresh(&raised, "apa");
    assert!(visible(&part(&plain, "content.xml")).contains("and [(Jones, 2025)] here"));
}

const JONES: &str = "zn-cite:v1:jones2025%7Cid=JONES25";

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn field(instruction: &str, begin: &str, result: &str) -> String {
    format!(
        r#"<w:r><w:fldChar w:fldCharType="begin"{begin}/></w:r><w:r><w:instrText xml:space="preserve"> {instruction} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>{result}<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    )
}

#[test]
fn every_way_word_can_store_a_link_is_read() {
    let rel = format!(r#"<Relationship Id="rId5" Target="https://z.example/c" TargetMode="External"/><Relationship Id="rId6" Target="https://z.example/c#{JONES}"/>"#);
    let simple = |instr: &str| format!(r#"<w:fldSimple w:instr="{instr}">{}</w:fldSimple>"#, run("old"));
    // the instruction of one field can be spread over runs
    let spread = field("HYPERLINK \"https://z.example/c\"", "", &run("old")).replacen(
        " </w:instrText></w:r>",
        &format!("</w:instrText></w:r><w:r><w:instrText> \\l \"{JONES}\" \\o \"a tip\"</w:instrText></w:r>"),
        1,
    );
    for link in [
        format!(r#"<w:hyperlink r:id="rId6" w:history="1">{}</w:hyperlink>"#, run("old")),
        format!(r#"<w:hyperlink r:id="rId5" w:anchor="{JONES}">{}</w:hyperlink>"#, run("old")),
        format!(r#"<w:hyperlink w:anchor="{JONES}">{}</w:hyperlink>"#, run("old")),
        format!(r#"<w:hyperlink w:anchor="zn-cite:v1:jones2025|id=JONES25">{}</w:hyperlink>"#, run("old")),
        field(&format!("HYPERLINK \"https://z.example/c#{JONES}\""), "", &run("old")),
        field(&format!("HYPERLINK \\l \"{JONES}\""), "", &run("old")),
        simple(&format!("HYPERLINK \\l &quot;{JONES}&quot;")),
        spread,
        // a bookmark and the spelling marks stay where they are
        format!(r#"<w:hyperlink w:anchor="{JONES}"><w:bookmarkStart w:id="1"/>{}<w:proofErr/>{}<w:bookmarkEnd w:id="1"/></w:hyperlink>"#, run("ol"), run("d")),
        // pasted while changes are tracked
        format!(r#"<w:ins w:id="3"><w:hyperlink w:anchor="{JONES}">{}</w:hyperlink></w:ins>"#, run("old")),
        format!(r#"<w:hyperlink w:anchor="{JONES}"><w:ins w:id="3">{}</w:ins></w:hyperlink>"#, run("old")),
    ] {
        let before = docx(&format!("<w:p>{}{link}{}</w:p>", run("A "), run(" b")), &rel);
        let (after, result) = refresh(&before, "apa");
        assert_eq!((result.total_clusters, result.matched_clusters), (1, 1), "{link}");
        let (old, new) = (part(&before, "word/document.xml"), part(&after, "word/document.xml"));
        let expected = old
            .replace(&run("ol"), &run("(Jones, 2025)"))
            .replace(&run("d"), "")
            .replace(&run("old"), &run("(Jones, 2025)"));
        assert_eq!(new, expected);
        assert_eq!(changed_parts(&before, &after), ["word/document.xml"]);
    }
}

#[test]
fn links_that_are_not_zincs_to_change_stay_and_nothing_is_counted_twice() {
    let link = |inner: &str| format!(r#"<w:hyperlink w:anchor="{JONES}">{inner}</w:hyperlink>"#);
    let deleted = r#"<w:del w:id="4"><w:r><w:delText>old</w:delText></w:r></w:del>"#;
    // (paragraph, citations counted)
    for (body, counted) in [
        (format!(r#"<w:del w:id="4">{}</w:del>"#, link(&run("old"))), 0),
        (link(deleted), 0),
        // edited with changes tracked: still a citation, but its text is the writer's
        (link(&format!("{}{deleted}", run("mine"))), 1),
        (field("ADDIN ZOTERO_ITEM CSL_CITATION {}", "", &link(&run("old"))), 0),
        (field(&format!("HYPERLINK \\l \"{JONES}\""), r#" w:fldLock="1""#, &run("old")), 1),
        (link(r#"<w:r><w:drawing/></w:r>"#), 1),
        (link("").replace(JONES, "zn-cite:v2:x"), 0),
    ] {
        let before = docx(&format!("<w:p>{body}</w:p>"), "");
        let (after, result) = refresh(&before, "apa");
        assert_eq!(result.total_clusters, counted, "{body}");
        assert!(after == before, "{body}");
    }

    // Zotero's reference list runs over paragraphs
    let list = field("ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY", "", &format!("{}</w:p><w:p>{}", link(&run("old")), link(&run("old"))));
    let before = docx(&format!("<w:p>{list}</w:p><w:p>{}</w:p>", link(&run("old"))), "");
    let (after, result) = refresh(&before, "apa");
    assert_eq!(result.total_clusters, 1);
    assert_eq!(part(&after, "word/document.xml").matches("(Jones, 2025)").count(), 1);

    // a link inside Zinc's own control is that control's citation
    let sdt = format!(r#"<w:sdt><w:sdtPr><w:tag w:val="{JONES}"/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt>"#, link(&run("old")));
    assert_eq!(refresh(&docx(&format!("<w:p>{sdt}</w:p>"), ""), "apa").1.total_clusters, 1);
}

#[test]
fn a_reference_list_is_made_only_for_citations_zinc_formats_itself() {
    let link = format!(r#"<w:hyperlink w:anchor="{JONES}">{}</w:hyperlink>"#, run("old"));
    let (_, result) = refresh(&docx(&format!("<w:p>{link}</w:p>"), ""), "vancouver");
    assert!(!result.bibliography_inserted);

    // numbered together, in one list
    let body = format!("<w:p>{link}{}</w:p>", run(" and [@smith2026]"));
    let (after, result) = refresh(&docx(&body, ""), "vancouver");
    assert_eq!((result.total_clusters, result.bibliography_inserted), (2, true));
    let xml = part(&after, "word/document.xml");
    assert!(visible(&xml).starts_with("[(1)] and (2)"), "{}", visible(&xml));
    assert!(xml.find("Modern Biostatistics") < xml.find("Surgical precision"));
}

#[test]
fn bold_around_a_citation_stays_and_run_properties_keep_their_order() {
    let bold = |text: &str| {
        format!(r#"<w:r><w:rPr><w:b/><w:color w:val="FF0000"/><w:sz w:val="40"/></w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
    };
    let link = |inner: String| docx(&format!(r#"<w:p><w:hyperlink w:anchor="{JONES}">{inner}</w:hyperlink></w:p>"#), "");
    let (after, _) = refresh(&link(bold("old")), "apa");
    assert!(part(&after, "word/document.xml").contains(&bold("(Jones, 2025)")));
    let (after, _) = refresh(&link(bold("old")), "nature");
    let raised = bold("1").replace("</w:rPr>", r#"<w:vertAlign w:val="superscript"/></w:rPr>"#);
    assert!(part(&after, "word/document.xml").contains(&raised));
    let (after, _) = refresh(&link(bold("old")), "chicago-notes-bibliography");
    let xml = part(&after, "word/document.xml");
    assert!(xml.contains(r#"<w:rPr><w:b/><w:i/><w:color w:val="FF0000"/><w:sz w:val="40"/></w:rPr><w:t xml:space="preserve">Modern Biostatistics</w:t>"#), "{xml}");
}

#[test]
fn zotero_marks_and_tracked_deletions_in_odt_are_left_to_their_owners() {
    let link = |text: &str| format!(r##"<text:a xlink:href="#{JONES}">{text}</text:a>"##);
    let mark = r#"text:name="ZOTERO_ITEM CSL_CITATION {} RNDx""#;
    let content = format!(
        r#"<office:document-content xmlns:style="s" xmlns:fo="f"><office:automatic-styles/><office:body><office:text><text:tracked-changes><text:p>{0}</text:p></text:tracked-changes><text:section text:name="ZOTERO_BIBL {{}}"><text:p>{0}</text:p></text:section><text:p><text:reference-mark-start {mark}/>{0}<text:reference-mark-end {mark}/> and {1}</text:p></office:text></office:body></office:document-content>"#,
        link("old"),
        link("mine"),
    );
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file("content.xml", SimpleFileOptions::default()).unwrap();
    writer.write_all(content.as_bytes()).unwrap();
    let before = writer.finish().unwrap().into_inner();
    let (after, result) = refresh(&before, "apa");
    assert_eq!(result.total_clusters, 1);
    assert_eq!(part(&after, "content.xml"), content.replace(&link("mine"), &link("(Jones, 2025)")));
}

/// The clipboard, the note watcher and the .docx scanner each have their own code for the link.
#[test]
fn a_copied_citation_is_refreshed_the_same_in_a_note_and_in_a_docx() {
    let items = library();
    let cluster = [
        UniversalCiteItem {
            id: "SMITH26".into(),
            citekey: "smith2026".into(),
            locator: Some("4".into()),
            label: Some("chapter".into()),
            prefix: Some("see | (also)".into()),
            suffix: Some(", 50% \"off\"".into()),
            ..Default::default()
        },
        UniversalCiteItem {
            id: "JONES25".into(),
            citekey: "jones2025".into(),
            suppress_author: true,
            ..Default::default()
        },
    ];
    let runtime = CiteRuntime::new();
    let copy = |style: &str| {
        let options = UniversalCiteOptions {
            format: UniversalCiteFormat::Formatted,
            style_id: style.into(),
            ..Default::default()
        };
        format_universal_cluster(&runtime, &items, &cluster, &options)
            .expect("copy")
    };
    let html = copy("vancouver").html.expect("rich text");
    let href = html
        .split_once("<a href=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .expect("one link")
        .0;
    let wanted = copy("apa").plain;
    assert!(wanted.contains("Chapter 4, 50%"), "{wanted}");

    // As a Markdown editor turns the pasted link into text, inside a table. In another style than
    // the note's it stays as it is.
    let note = |text: &str| format!("| a | b |\n|---|---|\n| [{text}]({href}) | x |\n");
    let refresh_note = |note: &str| {
        refresh_note(&runtime, note, &NoteLibrary::new(&items), "apa")
            .expect("refresh note")
    };
    let foreign = refresh_note(&note("(1,2)"));
    assert_eq!((foreign.text, foreign.problems.len()), (None, 1));
    let refreshed = refresh_note(&note(&wanted.replace('|', "\\|")));
    assert!(refreshed.problems.is_empty(), "{:?}", refreshed.problems);
    let text = refreshed.text.expect("the link gets its checksum");
    let (shown, address) = text.split_once("| [").unwrap().1.split_once("](").unwrap();
    assert_eq!(shown.replace('\\', ""), wanted);
    let numbered = address.split_once(')').unwrap().0;
    let (number, payload) = numbered.strip_prefix("#zn-cite:").unwrap().split_once(':').unwrap();
    assert_eq!((number.len(), format!("#zn-cite:{payload}").as_str()), (6, href));
    assert_eq!(refresh_note(&text).text, None);

    for href in [href, numbered] {
        let anchor = href.strip_prefix('#').expect("a link into the document");
        let link = format!(r#"<w:hyperlink w:anchor="{anchor}">{}</w:hyperlink>"#, run("(1,2)"));
        let (after, result) = refresh(&docx(&format!("<w:p>{link}</w:p>"), ""), "apa");
        assert_eq!((result.total_clusters, result.matched_clusters), (1, 1));
        let xml = part(&after, "word/document.xml");
        assert!(xml.contains(&format!(r#"w:anchor="{anchor}""#)), "{xml}");
        let shown = visible(&xml).replace("&quot;", "\"");
        assert!(shown.contains(&format!("[{wanted}]")), "{shown} / {wanted}");
    }
}

/// LibreOffice encodes the `:` of a place in the document. In `.docx` it also keeps only the first
/// 40 characters, and an `.odt` made from such a file has what was left.
#[test]
fn addresses_libreoffice_encoded_are_read_with_and_without_a_number_and_cut_ones_are_reported() {
    let field_docx = |address: &str| {
        let place = field(&format!("HYPERLINK \\l \"{address}\""), "", &run("old"));
        docx(&format!("<w:p>{place}</w:p>"), "")
    };
    let web_docx = |address: &str| {
        let link = field(&format!("HYPERLINK \"https://z.example/#{address}\""), "", &run("old"));
        docx(&format!("<w:p>{link}</w:p>"), "")
    };
    let odt = |address: &str| {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in [
            ("mimetype", "application/vnd.oasis.opendocument.text".to_owned()),
            ("content.xml", format!(r##"<office:document-content xmlns:office="o" xmlns:text="t" xmlns:xlink="x"><office:body><office:text><text:p><text:a xlink:href="#{address}">old</text:a></text:p></office:text></office:body></office:document-content>"##)),
        ] {
            writer.start_file(name, SimpleFileOptions::default()).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    };
    let kinds: [(&str, &dyn Fn(&str) -> Vec<u8>, &str); 3] = [
        ("place in .docx", &field_docx, "word/document.xml"),
        ("web address in .docx", &web_docx, "word/document.xml"),
        ("place in .odt", &odt, "content.xml"),
    ];
    for number in ["", "004217%3A", "004217%3a"] {
        for (kind, file, name) in kinds {
            let whole = file(&format!("zn-cite%3A{number}v1%3Ajones2025"));
            let (after, result) = refresh(&whole, "apa");
            assert_eq!((result.total_clusters, result.matched_clusters), (1, 1), "{kind} {number}");
            assert!(part(&after, name).contains("(Jones, 2025)"), "{kind} {number}");
        }
        // Cut after the page of the citation, or inside its key: what is left still looks whole.
        let long = format!("zn-cite%3A{number}v1%3Asmith2026|id=SMITH26|loc=1234567890");
        let cut = &long[..40];
        for (kind, file, _) in [&kinds[0], &kinds[2]] {
            let before = file(cut);
            let (after, result) = refresh(&before, "apa");
            assert_eq!((result.total_clusters, result.matched_clusters), (1, 0), "{kind} {number}");
            assert_eq!(result.unmatched_markers.len(), 1, "{kind} {number}");
            assert!(after == before, "{kind} {number}");
        }
        // An .odt has no limit of its own.
        let (_, result) = refresh(&odt(&long), "apa");
        assert_eq!(result.matched_clusters, 1, "{number}");
    }
}
