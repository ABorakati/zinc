//! Zotero note HTML reader and writer: the fixtures against what Zotero's own note editor saves (goldens made by
//! `fuzz/gen-goldens.ts` from the real editor code), and the behaviours the differential fuzzer found (each one a test).

use serde_json::{json, Value};
use zn_richtext::html::{citation_label, parse_note, parse_note_pm, serialize_note, serialize_note_pm, NoteMeta};
use zn_richtext::pm::to_pm;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/html");

fn enc(v: &Value) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn save(html: &str) -> String {
    let (doc, meta) = parse_note(html).unwrap();
    serialize_note(&doc, &meta)
}

fn fixtures() -> Vec<(String, String, String)> {
    let mut v = vec![];
    for e in std::fs::read_dir(DIR).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|e| e == "html") {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            let html = std::fs::read_to_string(&p).unwrap().trim().to_string();
            let expected = std::fs::read_to_string(format!("{DIR}/expected/{name}")).unwrap();
            v.push((name, html, expected));
        }
    }
    v.sort();
    v
}

/// Every fixture is saved exactly as Zotero's note editor saves it, and that output is a fixed point.
#[test]
fn fixtures_are_saved_byte_for_byte_as_zotero_does() {
    let all = fixtures();
    assert_eq!(all.len(), 14);
    for (name, html, expected) in all {
        assert_eq!(save(&html), expected, "{name}");
        assert_eq!(save(&expected), expected, "{name}: saving the saved note changes it");
    }
}

/// The fixtures whose output the legacy TypeScript writer produced identically (the others differ from Zotero in attribute
/// order and `style` formatting, which this writer follows Zotero in).
#[test]
fn fixtures_the_legacy_writer_also_wrote_identically() {
    for name in ["05-lists", "06-quote-code", "07-math", "10-rules-breaks", "13-unknown-element"] {
        let html = std::fs::read_to_string(format!("{DIR}/{name}.html")).unwrap();
        let expected = std::fs::read_to_string(format!("{DIR}/expected/{name}.html")).unwrap();
        assert_eq!(save(html.trim()), expected, "{name}");
    }
}

fn raw_attrs(html: &str) -> Vec<String> {
    let mut out = vec![];
    for key in [" data-citation=\"", " data-annotation=\""] {
        let mut from = 0;
        while let Some(i) = html[from..].find(key) {
            let s = from + i + key.len();
            let e = html[s..].find('"').unwrap();
            out.push(format!("{key}{}", &html[s..s + e]));
            from = s + e;
        }
    }
    out.sort();
    out
}

/// Citation, annotation and image attributes survive loading and saving, and typing, deleting and formatting beside them.
#[test]
fn citation_and_annotation_attrs_are_byte_identical_after_edits() {
    use zn_richtext::editor::core::{next_grapheme, Core, Pos, Selection};
    let mut checked = 0;
    for name in ["09-images", "11-citations", "12-annotations"] {
        let html = std::fs::read_to_string(format!("{DIR}/{name}.html")).unwrap();
        let before = raw_attrs(html.trim());
        assert_eq!(raw_attrs(&save(html.trim())), before, "{name}: load and save");
        let (doc, meta) = parse_note(html.trim()).unwrap();
        let mut core = Core::new(doc);
        let mut ids = vec![];
        core.doc.for_each_block(|b| ids.push(b.id));
        for id in ids {
            let len = core.len_of(id);
            let offsets: Vec<usize> = (0..=len).filter(|o| core.text_of(id).is_some_and(|t| t.text.is_char_boundary(*o))).collect();
            for off in offsets {
                core.sel = Selection::caret(Pos::new(id, off));
                core.insert_text("z");
                core.backspace();
                let end = next_grapheme(&core.text_of(id).unwrap().text, off);
                core.sel = Selection { anchor: Pos::new(id, off), head: Pos::new(id, end) };
                core.toggle_mark(|m| m.italic, |m, v| m.italic = v);
            }
        }
        let out = serialize_note(&core.doc, &meta);
        assert_eq!(raw_attrs(&out), before, "{name}: after edits");
        checked += before.len();
    }
    assert!(checked >= 10);
}

fn root(inner: &str) -> String {
    format!("<div data-schema-version=\"10\">{inner}</div>")
}

#[test]
fn schema_version_is_9_unless_there_is_an_underline_annotation() {
    assert!(save(&root("<p>a</p>")).contains("data-schema-version=\"9\""));
    let ann = enc(&json!({"annotationKey": "K", "color": "#ffd400"}));
    let out = save(&root(&format!("<p><span class=\"underline\" data-annotation=\"{ann}\">u</span></p>")));
    assert!(out.contains("data-schema-version=\"10\""));
}

#[test]
fn text_is_nfc_and_empty_notes_are_empty() {
    assert!(save(&root("<p>e\u{301} \u{1112}\u{1161}\u{11ab}</p>")).contains("\u{e9} \u{d55c}"));
    for h in ["<h2></h2>", "<pre></pre>", "<pre class=\"math\"></pre>", "<p></p>"] {
        assert_eq!(save(&root(h)), "", "{h}");
    }
    assert_ne!(save(&root("<h2></h2><p></p>")), "");
    assert_eq!(save(""), "");
}

#[test]
fn hr_is_void_and_list_items_unwrap_their_only_paragraph() {
    let out = save(&root("<p>a</p><hr><p>b</p>"));
    assert!(out.contains("<hr>\n<p>b</p>") && !out.contains("</hr>"), "{out}");
    let out = save(&root("<ul><li><p>one</p><ul><li><p>nested</p></li></ul></li><li><p>two</p></li></ul>"));
    assert!(out.contains("<li>\n<p>one</p>") && out.contains("<li>\nnested\n</li>") && out.contains("<li>\ntwo\n</li>"), "{out}");
}

fn items(n: &[u32]) -> Value {
    Value::Array(n.iter().map(|n| json!({"uris": [format!("http://zotero.org/users/local/x/items/I{n}")], "itemData": {"id": format!("i{n}"), "type": "book", "title": format!("T{n}")}})).collect())
}

fn cite(n: u32) -> String {
    format!(
        "<span class=\"citation\" data-citation=\"{}\">(x)</span>",
        enc(&json!({"citationItems": [{"uris": [format!("http://zotero.org/users/local/x/items/I{n}")]}], "properties": {}}))
    )
}

fn saved_items(h: &str) -> Vec<String> {
    let i = h.find("data-citation-items=\"").map(|i| i + 21).unwrap();
    let e = h[i..].find('"').unwrap();
    let dec = String::from_utf8(percent(&h[i..i + e])).unwrap();
    let v: Vec<Value> = serde_json::from_str(&dec).unwrap();
    v.iter().map(|x| x["uris"][0].as_str().unwrap().rsplit('I').next().unwrap().to_string()).collect()
}

fn percent(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[test]
fn unused_citation_items_are_dropped_as_the_note_opens_not_on_later_edits() {
    let html = format!("<div data-citation-items=\"{}\" data-schema-version=\"10\"><p>{} {}</p></div>", enc(&items(&[1, 2, 3])), cite(3), cite(1));
    assert_eq!(saved_items(&save(&html)), ["1", "3"]);
    // a citation deleted since the note was opened keeps its item until the next open
    let (mut doc, meta) = parse_note_pm(&html).unwrap();
    doc["content"][0]["content"].as_array_mut().unwrap().retain(|c| c["type"] != "citation");
    assert_eq!(meta.citation_items.len(), 2);
    assert_eq!(saved_items(&serialize_note_pm(&doc, &meta)), ["1", "3"]);
    // a note from a newer schema opens read-only in Zotero: its metadata is left alone
    assert_eq!(saved_items(&save(&html.replace("data-schema-version=\"10\"", "data-schema-version=\"11\""))).len(), 3);
}

#[test]
fn metadata_comes_from_a_top_level_div_with_a_schema_version_only() {
    let it = items(&[7]);
    let c = cite(7);
    assert!(!save(&format!("<div data-citation-items=\"{}\"><p>{c}</p></div>", enc(&it))).contains("data-citation-items"));
    let ok = format!("<div data-citation-items=\"{}\" data-schema-version=\"10\"><p>{c}</p></div>", enc(&it));
    assert!(save(&ok).contains("data-citation-items"));
    let (_, meta) = parse_note(&ok).unwrap();
    assert_eq!(meta.schema_version, 10);
    assert_eq!(meta.citation_items.len(), 1);
}

#[test]
fn citation_text_is_written_from_the_items_and_labels_are_display_only() {
    let it = json!([{"uris": ["u1"], "itemData": {"type": "book", "title": "T", "author": [{"family": "Smith"}], "issued": {"date-parts": [["2020"]]}}},
                    {"uris": ["u2"], "itemData": {"type": "book", "author": [{"family": "Jones"}, {"family": "B"}, {"family": "C"}], "issued": {"date-parts": [["2019"]]}}}]);
    let c = enc(&json!({"citationItems": [{"uris": ["u1"], "locator": "3-4"}, {"uris": ["u2"]}], "properties": {}}));
    let html = format!("<div data-citation-items=\"{}\" data-schema-version=\"10\"><p><span class=\"citation\" data-citation=\"{c}\">(old)</span></p></div>", enc(&it));
    let out = save(&html);
    assert!(out.contains("(<span class=\"citation-item\">Smith, 2020, pp. 3-4</span>; <span class=\"citation-item\">Jones et al., 2019</span>)"), "{out}");
    let (doc, meta) = parse_note_pm(&html).unwrap();
    let attrs = &doc["content"][0]["content"][0]["attrs"];
    assert_eq!(citation_label(attrs, &meta), "(Smith, 2020, pp. 3-4; Jones et al., 2019)");
    assert_eq!(citation_label(&json!({"citation": {"citationItems": [], "properties": {}}}), &meta), "(citation)");
}

#[test]
fn load_image_keeps_no_marks_and_code_stays_on_text_only() {
    let c = enc(&json!({"citationItems": [], "properties": {}}));
    let (doc, _) = parse_note_pm(&root(&format!("<p><a href=\"https://x.org/\"><img src=\"a.png\"></a> <code>a<br><span class=\"citation\" data-citation=\"{c}\"></span></code></p>"))).unwrap();
    for n in doc["content"][0]["content"].as_array().unwrap() {
        match n["type"].as_str().unwrap() {
            "image" => assert!(n.get("marks").is_none()),
            "text" => {}
            _ => assert!(!n.to_string().contains("\"code\"")),
        }
    }
}

/// Fuzzer find: an annotation inside inline code carried the code mark; the editor removes it on opening.
#[test]
fn an_annotation_in_inline_code_loses_the_code_mark() {
    let ann = enc(&json!({"annotationKey": "K"}));
    let (doc, _) = parse_note_pm(&root(&format!("<p><samp><s>q<span class=\"underline\" data-annotation=\"{ann}\">Note<br></span></s></samp></p>"))).unwrap();
    let kids = doc["content"][0]["content"].as_array().unwrap();
    assert_eq!(kids[0]["marks"][0]["type"], "code");
    assert_eq!(kids[1]["type"], "underline_annotation");
    assert!(kids[1].get("marks").is_none());
}

#[test]
fn src_and_background_image_become_a_link_and_an_image() {
    let (doc, _) = parse_note_pm(&root("<p>a<iframe src=\"https://example.org/f\"></iframe><span style=\"background-image: url('https://example.org/bg.png')\">b</span></p>")).unwrap();
    let s = doc.to_string();
    assert!(s.contains("\"text\":\"https://example.org/f\"") && s.contains("\"href\":\"https://example.org/f\""), "{s}");
    assert!(s.contains("\"src\":\"https://example.org/bg.png\""), "{s}");
}

#[test]
fn root_style_nul_and_the_newline_after_pre() {
    let (doc, _) = parse_note_pm("<div data-schema-version=\"10\" style=\"color: red\"><p>a\u{0}b</p><pre>\ncode</pre></div>").unwrap();
    let c = &doc["content"];
    assert_eq!(c[0]["content"][0]["marks"][0]["type"], "textColor");
    assert_eq!(c[0]["content"][0]["text"], "ab");
    assert_eq!(c[1]["content"][0]["text"], "code");
    let (doc, _) = parse_note_pm("<pre>\n\n\ncode</pre>").unwrap();
    assert_eq!(doc["content"][0]["content"][0]["text"], "\ncode");
}

#[test]
fn text_beside_an_entity_is_one_text_node() {
    let (doc, _) = parse_note_pm(&root("<pre>x</pre>\n\n\n&#38;&#60;\n<p>b</p>")).unwrap();
    let texts: Vec<&str> = doc["content"].as_array().unwrap().iter().flat_map(|b| b["content"].as_array().into_iter().flatten()).filter_map(|t| t["text"].as_str()).collect();
    assert_eq!(texts, ["x", " &<", "b"]);
}

#[test]
fn a_palette_colour_written_in_hex_stays_opaque() {
    let out = save(&root("<p><span style=\"background-color: #ffd400\">yellow</span></p>"));
    assert!(out.contains("background-color: rgb(255, 212, 0);") && !out.contains("#ffd40080"), "{out}");
}

#[test]
fn consecutive_spaces_in_code_become_space_and_no_break_space() {
    let once = save(&root("<pre>a  b</pre>"));
    assert!(once.contains("a &nbsp;b"), "{once}");
    assert_eq!(save(&once), once);
}

/// Fuzzer find: a list start that is not a number is NaN in the editor, written as `start="NaN"`.
#[test]
fn a_list_start_that_is_not_a_number_is_written_as_nan() {
    let out = save(&root("<ol start=\"x\"><li>a</li></ol>"));
    assert!(out.contains("<ol start=\"NaN\">"), "{out}");
    assert_eq!(save(&root("<ol start=\"3\"><li>a</li></ol>")).matches("<ol start=\"3\">").count(), 1);
}

#[test]
fn document_api_and_pm_api_agree() {
    let (doc, meta) = parse_note(&root("<h1>t</h1><p>x <em>y</em></p>")).unwrap();
    let (pm, meta2) = parse_note_pm(&root("<h1>t</h1><p>x <em>y</em></p>")).unwrap();
    assert_eq!(meta, meta2);
    assert_eq!(to_pm(&doc), pm);
    assert_eq!(serialize_note(&doc, &meta), serialize_note_pm(&pm, &meta));
    assert_eq!(NoteMeta::default().citation_items.len(), 0);
}
