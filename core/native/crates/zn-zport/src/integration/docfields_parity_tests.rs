//! Rust twin of `core/test/cite/docfields.test.ts` and `core/test/cite/entry-trailing.test.ts`
//! (the `html_to_runs` part): RTF/HTML/plain runs, document data, field codes, citation merging
//! and hand-edit detection.

use super::*;

fn plain(t: &str) -> Run {
    Run {
        t: t.to_owned(),
        ..Default::default()
    }
}

fn italic(t: &str) -> Run {
    Run {
        t: t.to_owned(),
        i: Some(1),
        ..Default::default()
    }
}

fn superscript(t: &str) -> Run {
    Run {
        t: t.to_owned(),
        sup: Some(1),
        ..Default::default()
    }
}

// ---------------------------------------------------------------- rtf <-> runs

#[test]
fn rtf_round_trip_with_formatting_non_ascii_braces_backslash_and_tab() {
    let runs = vec![
        plain("Smith J. "),
        italic("A \u{2013} title"),
        superscript(" 5"),
        plain("x{y}\\z\t"),
    ];
    let rtf = runs_to_rtf(&runs);
    assert!(
        rtf.contains("\\uc0\\u8211{}"),
        "en dash is written as an RTF unicode escape: {rtf}"
    );
    assert!(
        rtf.contains("x\\{y\\}\\\\z\\tab{}"),
        "braces, backslash and tab are escaped: {rtf}"
    );
    assert_eq!(rtf_to_runs(&rtf), runs);
}

#[test]
fn rtf_reads_zoteros_own_output_shapes() {
    assert_eq!(
        rtf_to_runs("{\\i{}Nature}, \\super 2\\nosupersub{}"),
        vec![italic("Nature"), plain(", "), superscript("2")]
    );
    assert_eq!(
        rtf_to_runs("{\\rtf (Smith, 2020)}"),
        vec![plain("(Smith, 2020)")]
    );
    // \uc0\u233 is e-acute; the negative pair -10179/-8704 is the surrogate pair of U+1F600
    assert_eq!(
        rtf_to_runs("caf\\uc0\\u233{} \\uc0\\u-10179{}\\uc0\\u-8704{}"),
        vec![plain("caf\u{e9} \u{1F600}")]
    );
}

#[test]
fn a_bare_fragment_ending_in_an_escaped_brace_keeps_it_and_the_rtf_wrappers_own_brace_is_dropped() {
    assert_eq!(rtf_to_runs("{\\i{}x}\\}"), vec![italic("x"), plain("}")]);
    assert_eq!(rtf_to_runs("a\\}"), vec![plain("a}")]);
    assert_eq!(rtf_to_runs("{\\rtf a\\}}"), vec![plain("a}")]);
    assert_eq!(rich_to_runs("{\\i{}x}\\}"), vec![italic("x"), plain("}")]);
}

#[test]
fn rich_to_runs_picks_rtf_html_or_plain() {
    assert_eq!(rich_to_runs("<i>a</i> b"), vec![italic("a"), plain(" b")]);
    assert_eq!(rich_to_runs("{\\i{}a} b"), vec![italic("a"), plain(" b")]);
    assert_eq!(rich_to_runs("1 < 2"), vec![plain("1 < 2")]);
}

#[test]
fn runs_to_html_escapes_and_nests() {
    assert_eq!(
        runs_to_html(&[italic("a<b"), superscript("2")]),
        "<i>a&lt;b</i><sup>2</sup>"
    );
    assert_eq!(runs_to_html(&[plain("a & b > c")]), "a &amp; b &gt; c");
    // formatting nests in a fixed order: italic outside bold outside superscript
    let all = Run {
        t: "x".to_owned(),
        i: Some(1),
        b: Some(1),
        sup: Some(1),
        ..Default::default()
    };
    assert_eq!(runs_to_html(&[all]), "<i><b><sup>x</sup></b></i>");
}

// ---------------------------------------------------------------- html_to_runs (entry-trailing.test.ts)

#[test]
fn html_to_runs_collapses_the_closing_divs_indentation_to_one_space() {
    let entry = |indent: &str| {
        format!(
            "<div class=\"csl-entry\"><div class=\"csl-left-margin\">1. </div><div class=\"csl-right-inline\">Cho S. Outcomes.</div>\n{indent}</div>"
        )
    };
    for indent in ["", " ", "  ", "   ", "      "] {
        assert_eq!(
            runs_to_plain(&html_to_runs(&entry(indent))),
            "1. \tCho S. Outcomes. ",
            "indent {indent:?}"
        );
    }
}

#[test]
fn html_to_runs_does_not_double_a_space_the_entry_text_holds() {
    let inline = "<div class=\"csl-entry\">Smith J. Title. 2020; 1: 5. </div>";
    assert_eq!(
        runs_to_plain(&html_to_runs(inline)),
        "Smith J. Title. 2020; 1: 5. "
    );
    let no_space = "<div class=\"csl-entry\">Smith J. Title. 2020; 1: 5.</div>";
    assert_eq!(
        runs_to_plain(&html_to_runs(no_space)),
        "Smith J. Title. 2020; 1: 5."
    );
}

#[test]
fn html_to_runs_keeps_the_space_after_italic_text_plain() {
    let runs = html_to_runs("<div class=\"csl-entry\">Smith J. <i>Title.</i> </div>");
    assert_eq!(runs, vec![plain("Smith J. "), italic("Title."), plain(" ")]);
}

// ---------------------------------------------------------------- document data

#[test]
fn delayed_updates_round_trip_and_are_absent_when_off() {
    let mut p = default_prefs("vancouver", "en-GB");
    assert!(!build_prefs_xml(&p, None).contains("delayCitationUpdates"));
    p.delay_citation_updates = true;
    p.dont_ask_delay_citation_updates = true;
    p.note_type = 2;
    let xml = build_prefs_xml(&p, None);
    assert!(
        xml.contains("<pref name=\"delayCitationUpdates\" value=\"true\"/>"),
        "{xml}"
    );
    let back = parse_prefs_xml(Some(xml.as_str())).expect("prefs parse");
    assert!(back.delay_citation_updates);
    assert!(back.dont_ask_delay_citation_updates);
    assert_eq!(back.note_type, 2);
    assert_eq!(back.locale, "en-GB");
    assert_eq!(back.style_id, "http://www.zotero.org/styles/vancouver");
    assert!(back.extra_prefs.is_empty());

    // a preference this code does not know survives a round trip (`extraPrefs`)
    p.extra_prefs
        .insert("custom".to_owned(), "x \"y\" & z".to_owned());
    let back = parse_prefs_xml(Some(build_prefs_xml(&p, None).as_str())).expect("prefs parse");
    assert_eq!(
        back.extra_prefs.get("custom").map(String::as_str),
        Some("x \"y\" & z")
    );
}

#[test]
fn reads_the_json_form_of_document_data_version_4() {
    let j = json!({
        "style": {
            "styleID": "http://www.zotero.org/styles/apa",
            "locale": "en-US",
            "hasBibliography": true,
            "bibliographyStyleHasBeenSet": false
        },
        "prefs": { "fieldType": "Bookmark", "noteType": 1, "automaticJournalAbbreviations": true },
        "sessionID": "abc",
        "dataVersion": 4
    })
    .to_string();
    let p = parse_prefs_xml(Some(j.as_str())).expect("json prefs parse");
    assert_eq!(p.style_id, "http://www.zotero.org/styles/apa");
    assert_eq!(p.locale, "en-US");
    assert_eq!(p.field_type, "Bookmark");
    assert_eq!(p.note_type, 1);
    assert!(p.has_bibliography);
    assert!(!p.bibliography_style_has_been_set);
    assert!(p.automatic_journal_abbreviations);
    assert_eq!(p.session_id, "abc");
    assert!(p.extra_prefs.is_empty());
    // JSON without a style block is not document data
    assert_eq!(parse_prefs_xml(Some("{\"prefs\":{}}")), None);
}

// ---------------------------------------------------------------- field codes

#[test]
fn citation_code_round_trip_keeps_unknown_keys() {
    let data: CitationData = serde_json::from_value(json!({
        "citationID": "abc12345",
        "properties": { "noteIndex": 0, "custom": "see x", "unsorted": true, "zzUnknown": { "k": [1, 2] } },
        "citationItems": [{ "id": 1, "uris": ["http://zotero.org/users/1/items/ABCD2345"], "futureKey": "kept" }],
        "topLevelUnknown": 7
    }))
    .expect("citation data");
    let code = build_item_code(&data);
    match parse_field_code(&code) {
        Some(ParsedFieldCode::Item(p)) => {
            assert_eq!(p.citation_id, "abc12345");
            assert_eq!(p.properties.custom.as_deref(), Some("see x"));
            assert_eq!(p.properties.unsorted, Some(true));
            assert_eq!(
                p.properties.extra.get("zzUnknown"),
                Some(&json!({ "k": [1, 2] }))
            );
            assert_eq!(
                p.citation_items[0].extra.get("futureKey"),
                Some(&json!("kept"))
            );
            assert_eq!(p.extra.get("topLevelUnknown"), Some(&json!(7)));
            assert_eq!(p, data);
        }
        other => panic!("expected a citation field, got {other:?}"),
    }
}

#[test]
fn bibliography_code_with_omitted_and_custom() {
    let data = BibliographyData {
        uncited: vec![],
        omitted: vec![json!(["http://zotero.org/users/1/items/ABCD2345"])],
        custom: vec![json!([
            ["http://zotero.org/users/1/items/EFGH2345"],
            "My text"
        ])],
        extra: Map::new(),
    };
    match parse_field_code(&build_bibl_code(&data)) {
        Some(ParsedFieldCode::Bibl(p)) => {
            assert_eq!(p.omitted.len(), 1);
            assert_eq!(p.custom.len(), 1);
            assert_eq!(p.custom[0][1], json!("My text"));
            assert!(p.uncited.is_empty());
        }
        other => panic!("expected a bibliography field, got {other:?}"),
    }
}

#[test]
fn non_zotero_field_codes_are_not_parsed() {
    assert_eq!(parse_field_code("ADDIN EN.CITE x"), None);
    assert_eq!(
        parse_field_code("ADDIN ZOTERO_ITEM CSL_CITATION {bad json"),
        None
    );
}

// ---------------------------------------------------------------- merging citations

fn cite(id: &str, items: &[Value]) -> CitationData {
    let items: Vec<Value> = items
        .iter()
        .map(|extra| {
            let mut item = json!({ "id": 1, "uris": ["http://zotero.org/users/1/items/AAAAAAA1"] });
            if let (Some(base), Some(over)) = (item.as_object_mut(), extra.as_object()) {
                for (k, v) in over {
                    base.insert(k.clone(), v.clone());
                }
            }
            item
        })
        .collect();
    serde_json::from_value(json!({
        "citationID": id,
        "properties": { "formattedCitation": "", "plainCitation": "", "noteIndex": 0 },
        "citationItems": items,
        "schema": "x"
    }))
    .expect("citation data")
}

#[test]
fn merging_the_same_work_at_different_pages_keeps_both_locators() {
    let a = cite("a", &[json!({ "locator": "5", "label": "page" })]);
    let b = cite("b", &[json!({ "locator": "9", "label": "page" })]);
    let merged = merge_citation_data(&a, &[&b]);
    let locators: Vec<Option<&str>> = merged
        .citation_items
        .iter()
        .map(|i| i.locator.as_deref())
        .collect();
    assert_eq!(locators, vec![Some("5"), Some("9")]);
    // the first citation's own identity is kept
    assert_eq!(merged.citation_id, "a");
}

#[test]
fn prefix_suffix_and_author_flags_keep_citations_apart_and_exact_duplicates_collapse() {
    let a = cite("a", &[json!({})]);
    let merge_with = |extra: Value| {
        merge_citation_data(&a, &[&cite("b", &[extra])])
            .citation_items
            .len()
    };
    assert_eq!(merge_with(json!({ "prefix": "see" })), 2);
    assert_eq!(merge_with(json!({ "suffix": "ff." })), 2);
    assert_eq!(merge_with(json!({ "suppress-author": true })), 2);
    assert_eq!(merge_with(json!({ "author-only": true })), 2);
    assert_eq!(merge_with(json!({})), 1);
}

// ---------------------------------------------------------------- hand-edit detection

#[test]
fn line_endings_written_by_word_do_not_count_as_an_edit() {
    let props = CitationProperties {
        formatted_citation: Some(String::new()),
        plain_citation: Some("(Smith 2020;\nJones 2021)".to_owned()),
        note_index: Some(0),
        ..Default::default()
    };
    assert!(!is_hand_edited(&props, "(Smith 2020;\rJones 2021)"));
    assert!(!is_hand_edited(&props, "(Smith 2020;\r\nJones 2021)"));
    assert!(is_hand_edited(&props, "(Smith 2020; Jones 2022)"));
    // no stored plain text: nothing to compare with, so never "edited"
    assert!(!is_hand_edited(&CitationProperties::default(), "anything"));
}
