//! Ports of `core/test/io/xml.test.ts` (the XML reader behind the EndNote, MODS and Zotero RDF importers).
//! The importer-output cases live in `tests/xml_importers.rs`, where they use the public parsers.
//!
//! The TypeScript reader returns a node object (`text`, `own`, `children`). The Rust reader returns an arena
//! (`XmlDoc`) addressed by node id: id 0 is the root, `full_text_id` is `text`, `own_text_id` is `own`.

use super::*;
use std::time::{Duration, Instant};

fn child(doc: &XmlDoc, id: u32, n: usize) -> u32 {
    doc.node_children(id)[n]
}

#[test]
fn mixed_content_keeps_document_order() {
    let doc = parse_xml_str("<a>one<b>two</b>three<c>four<d>five</d></c>six</a>");
    let a = child(&doc, 0, 0);
    assert_eq!(doc.full_text_id(a), "onetwothreefourfivesix");
    assert_eq!(doc.own_text_id(a), "onethreesix");
    assert_eq!(doc.full_text_id(child(&doc, a, 0)), "two");
    assert_eq!(doc.full_text_id(child(&doc, a, 1)), "fourfive");
    assert_eq!(doc.own_text_id(child(&doc, a, 1)), "four");
    assert_eq!(doc.text_of_id(a), "onetwothreefourfivesix");
}

#[test]
fn the_root_holds_everything_in_order() {
    let doc = parse_xml_str(
        "<?xml version='1.0'?><!-- c --><r>a <x>b</x> c<y/>d<z><![CDATA[<e>]]></z></r>",
    );
    assert_eq!(doc.full_text_id(0), "a b cd<e>");
    assert_eq!(doc.own_text_id(0), "");
    assert_eq!(doc.own_text_id(child(&doc, 0, 0)), "a  cd");
}

#[test]
fn entities_are_decoded_and_whitespace_is_collapsed_by_text_of_and_kept_by_block_text() {
    let doc = parse_xml_str("<p>R&amp;D  and\n\n\n\n  more <b>bold &lt;x&gt;</b></p>");
    let p = child(&doc, 0, 0);
    assert_eq!(doc.full_text_id(p), "R&D  and\n\n\n\n  more bold <x>");
    assert_eq!(doc.text_of(p), "R&D and more bold <x>");
    assert_eq!(doc.text_of_id(p), "R&D and more bold <x>");
    assert_eq!(doc.block_text(p), "R&D and\n\n more bold <x>");
}

#[test]
fn numeric_named_and_unknown_entities() {
    let doc = parse_xml_str("<p>&#65;&#x42;&AMP;&quot;&apos;&unknown;&#0;&#x110000;&amp</p>");
    assert_eq!(
        doc.full_text_id(child(&doc, 0, 0)),
        "AB&\"'&unknown;&#0;&#x110000;&amp"
    );
}

#[test]
fn a_closing_tag_with_nothing_open_and_an_unclosed_element_do_not_panic() {
    let doc = parse_xml_str("</x><a>text");
    assert_eq!(doc.node_children(0).len(), 1);
    assert_eq!(doc.full_text_id(child(&doc, 0, 0)), "text");

    let doc = parse_xml_str("<a><b>one<c>two");
    let a = child(&doc, 0, 0);
    assert_eq!(doc.full_text_id(a), "onetwo");
    assert_eq!(doc.own_text_id(a), "");
}

#[test]
fn a_document_nested_50000_deep_is_read_without_recursion() {
    let depth = 50_000;
    let xml = format!("{}deep{}", "<a>".repeat(depth), "</a>".repeat(depth));
    let doc = parse_xml_str(&xml);
    assert_eq!(doc.full_text_id(0), "deep");
    assert_eq!(doc.full_text_id(child(&doc, 0, 0)), "deep");
    assert_eq!(doc.descendants_named_ids(0, "a").len(), depth);
}

#[test]
fn deep_nesting_with_many_text_pieces_stays_fast() {
    let depth = 3000;
    let xml = format!(
        "{}{}{}",
        "<a>".repeat(depth),
        "piece <i>x</i>".repeat(20_000),
        "</a>".repeat(depth)
    );
    let started = Instant::now();
    let doc = parse_xml_str(&xml);
    let text = doc.full_text_id(0);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "reading took {:?}",
        started.elapsed()
    );
    assert_eq!(text.len(), "piece x".len() * 20_000);
}
