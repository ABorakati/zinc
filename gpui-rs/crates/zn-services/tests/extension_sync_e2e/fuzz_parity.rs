//! Fuzz targets ported from the old TypeScript suite (`core/test/fuzz`) for the Word field helpers
//! (`docfields`) behind the document API. `zn_test_fixtures::fuzz` gives the `ZN_FUZZ_RUNS`,
//! `ZN_FUZZ_SEED` and `ZN_FUZZ_CASE` settings, replay line and per-case hang watchdog. The importer
//! targets are in `zn-wasm-runtime/src/fuzz_parity.rs`.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use zn_test_fixtures::fuzz::{self, Rng64};
use zn_zport::integration::{
    build_bibl_code, build_item_code, build_prefs_xml, decode_entities, html_to_runs,
    is_hand_edited, keys_of_citation_item, merge_citation_data, parse_field_code, parse_prefs_xml,
    prepare_for_editing, rich_to_runs, rtf_to_plain, rtf_to_runs, runs_to_html, runs_to_plain,
    runs_to_rtf, split_citation_data, style_id_to_url, style_url_to_id, uri_to_key,
    BibliographyData, CitationData, CitationItem, CitationProperties, DocPrefs, ParsedFieldCode,
    Run,
};

fn run_fuzz_target(target: &str, body: impl FnMut(&mut Rng64, usize)) {
    fuzz::run_fuzz_target("-p zn-services --test extension_sync_e2e", target, body);
}

fn letters(rng: &mut Rng64, lo: usize, hi: usize, upper_first: bool) -> String {
    let n = rng.gen_range_usize(lo, hi);
    let mut s = String::with_capacity(n);
    for i in 0..n {
        let c = (b'a' + rng.gen_usize(26) as u8) as char;
        s.push(if i == 0 && upper_first {
            c.to_ascii_uppercase()
        } else {
            c
        });
    }
    s
}

// =================================================================================================
// Word field codes, document preferences and formatted text (`docfields`)
// =================================================================================================

/// Text with characters that need escaping in JSON, XML, HTML and RTF.
fn gen_text(rng: &mut Rng64, max_tokens: usize) -> String {
    const TOKENS: &[&str] = &[
        "a", "b", "Z", "7", " ", " ", "-", ".", ",", ";", "#", "%", "<", ">", "&", "\"", "'", "\\",
        "{", "}", "\t", "\n", "é", "ß", "日", "😀", "\u{202E}", "&amp;", "&#233;", "\\i",
    ];
    let n = rng.gen_usize(max_tokens + 1);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(rng.choose(TOKENS));
    }
    s
}

/// Plain text without the characters that make a string markup.
fn gen_plain(rng: &mut Rng64) -> String {
    gen_text(rng, 12)
        .chars()
        .filter(|c| !matches!(c, '\\' | '{' | '<'))
        .collect()
}

fn gen_json(rng: &mut Rng64, depth: usize) -> Value {
    match rng.gen_usize(if depth == 0 { 5 } else { 7 }) {
        0 => Value::Null,
        1 => json!(rng.gen_bool()),
        2 => json!(rng.gen_usize(2000) as i64 - 1000),
        3 => json!(gen_text(rng, 4)),
        4 => json!(""),
        5 => {
            let n = rng.gen_usize(3);
            Value::Array((0..n).map(|_| gen_json(rng, depth - 1)).collect())
        }
        _ => {
            let n = rng.gen_usize(3);
            let mut m = Map::new();
            for _ in 0..n {
                let k = format!("k{}", rng.gen_usize(5));
                m.insert(k, gen_json(rng, depth - 1));
            }
            Value::Object(m)
        }
    }
}

fn opt_text(rng: &mut Rng64) -> Option<String> {
    rng.gen_bool().then(|| gen_text(rng, 5))
}

fn opt_bool(rng: &mut Rng64) -> Option<bool> {
    rng.gen_bool().then(|| rng.gen_bool())
}

fn extra_map(rng: &mut Rng64) -> Map<String, Value> {
    let mut m = Map::new();
    for i in 0..rng.gen_usize(3) {
        // Keys that no typed field owns, so a round trip keeps them in `extra`.
        m.insert(format!("zz{i}"), gen_json(rng, 2));
    }
    m
}

fn gen_citation_item(rng: &mut Rng64) -> CitationItem {
    let id = if rng.gen_bool() {
        json!(gen_text(rng, 3))
    } else {
        json!(rng.gen_usize(100_000))
    };
    let n_uris = rng.gen_usize(3);
    let uris: Vec<String> = (0..n_uris)
        .map(|_| {
            if rng.gen_bool() {
                format!(
                    "http://zotero.org/users/1/items/{}",
                    letters(rng, 8, 8, false).to_ascii_uppercase()
                )
            } else {
                gen_text(rng, 4)
            }
        })
        .collect();
    let item_data = rng.gen_bool().then(|| {
        let mut m = Map::new();
        m.insert("title".to_owned(), json!(gen_text(rng, 5)));
        m.insert("type".to_owned(), json!("article-journal"));
        m
    });
    CitationItem {
        id,
        uris,
        item_data,
        locator: opt_text(rng),
        label: opt_text(rng),
        prefix: opt_text(rng),
        suffix: opt_text(rng),
        suppress_author: opt_bool(rng),
        author_only: opt_bool(rng),
        extra: extra_map(rng),
    }
}

fn gen_citation_data(rng: &mut Rng64) -> CitationData {
    let n = rng.gen_range_usize(1, 3);
    let properties = CitationProperties {
        formatted_citation: opt_text(rng),
        plain_citation: opt_text(rng),
        note_index: rng.gen_bool().then(|| rng.gen_usize(20)),
        dont_update: opt_bool(rng),
        custom: opt_text(rng),
        unsorted: opt_bool(rng),
        extra: extra_map(rng),
    };
    CitationData {
        citation_id: letters(rng, 8, 8, false),
        properties,
        citation_items: (0..n).map(|_| gen_citation_item(rng)).collect(),
        schema: rng.gen_bool().then(|| {
            "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
                .to_owned()
        }),
        extra: extra_map(rng),
    }
}

fn gen_bibl_data(rng: &mut Rng64) -> BibliographyData {
    let list = |rng: &mut Rng64| -> Vec<Value> {
        let n = rng.gen_usize(3);
        (0..n).map(|_| gen_json(rng, 2)).collect()
    };
    BibliographyData {
        uncited: list(rng),
        omitted: list(rng),
        custom: list(rng),
        extra: extra_map(rng),
    }
}

fn gen_runs(rng: &mut Rng64) -> Vec<Run> {
    let n = rng.gen_usize(7);
    (0..n)
        .map(|_| {
            let flag = |rng: &mut Rng64| rng.gen_bool().then_some(1u8);
            let sup = flag(rng);
            // `\super` resets `\sub` in RTF: only valid styled runs are generated.
            let sub = if sup.is_some() { None } else { flag(rng) };
            Run {
                t: gen_text(rng, 8),
                i: flag(rng),
                b: flag(rng),
                sup,
                sub,
                sc: flag(rng),
            }
        })
        .collect()
}

/// What reading back the text of `runs` gives: line breaks become `\n`, empty runs vanish and
/// neighbours with the same style merge.
fn norm_runs(runs: &[Run]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for r in runs {
        let t = r.t.replace("\r\n", "\n").replace('\r', "\n");
        if t.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if last.i == r.i
                && last.b == r.b
                && last.sup == r.sup
                && last.sub == r.sub
                && last.sc == r.sc
            {
                last.t.push_str(&t);
                continue;
            }
        }
        out.push(Run { t, ..r.clone() });
    }
    out
}

fn gen_prefs(rng: &mut Rng64) -> DocPrefs {
    const RESERVED: &[&str] = &[
        "fieldType",
        "noteType",
        "automaticJournalAbbreviations",
        "delayCitationUpdates",
        "dontAskDelayCitationUpdates",
    ];
    let style_id = if rng.gen_bool() {
        "http://www.zotero.org/styles/vancouver".to_owned()
    } else {
        format!("http://example.org/{}", gen_text(rng, 6))
    };
    let locale = match rng.gen_usize(3) {
        0 => "en-GB".to_owned(),
        1 => String::new(),
        _ => gen_text(rng, 5),
    };
    let session_id = if rng.gen_bool() {
        letters(rng, 8, 8, false)
    } else {
        gen_text(rng, 5)
    };
    let mut extra_prefs = BTreeMap::new();
    for _ in 0..rng.gen_usize(4) {
        let k = letters(rng, 1, 11, false);
        if !RESERVED.contains(&k.as_str()) {
            extra_prefs.insert(k, gen_text(rng, 5));
        }
    }
    DocPrefs {
        style_id,
        locale,
        session_id,
        has_bibliography: rng.gen_bool(),
        bibliography_style_has_been_set: rng.gen_bool(),
        field_type: (*rng.choose(&["Field", "Bookmark"])).to_owned(),
        note_type: rng.gen_usize(3) as i64,
        automatic_journal_abbreviations: rng.gen_bool(),
        delay_citation_updates: rng.gen_bool(),
        dont_ask_delay_citation_updates: rng.gen_bool(),
        extra_prefs,
    }
}

#[test]
fn field_code_of_a_citation_parses_back_to_the_same_citation() {
    run_fuzz_target(
        "fuzz_parity::field_code_of_a_citation_parses_back_to_the_same_citation",
        |rng, _| {
            let d = gen_citation_data(rng);
            let code = build_item_code(&d);
            match parse_field_code(&code) {
                Some(ParsedFieldCode::Item(back)) => assert_eq!(back, d, "{code}"),
                other => {
                    panic!("an item field code was not read back as an item: {other:?}\n{code}")
                }
            }
        },
    );
}

#[test]
fn field_code_of_a_bibliography_parses_back_to_the_same_bibliography() {
    run_fuzz_target(
        "fuzz_parity::field_code_of_a_bibliography_parses_back_to_the_same_bibliography",
        |rng, _| {
            let d = gen_bibl_data(rng);
            let code = build_bibl_code(&d);
            match parse_field_code(&code) {
                Some(ParsedFieldCode::Bibl(back)) => assert_eq!(back, d, "{code}"),
                other => panic!("a bibliography field code was not read back: {other:?}\n{code}"),
            }
        },
    );
}

#[test]
fn spaces_and_line_breaks_around_a_field_code_do_not_matter() {
    run_fuzz_target(
        "fuzz_parity::spaces_and_line_breaks_around_a_field_code_do_not_matter",
        |rng, _| {
            let ws = |rng: &mut Rng64| -> String {
                (0..rng.gen_usize(5))
                    .map(|_| *rng.choose(&[' ', '\t', '\r', '\n']))
                    .collect()
            };
            let d = gen_citation_data(rng);
            let a = ws(rng);
            let b = ws(rng);
            let code = format!("{a}{}{b}", build_item_code(&d));
            assert!(
                matches!(parse_field_code(&code), Some(ParsedFieldCode::Item(_))),
                "not read as an item: {code:?}"
            );
        },
    );
}

#[test]
fn document_preferences_parse_back_to_the_same_preferences() {
    run_fuzz_target(
        "fuzz_parity::document_preferences_parse_back_to_the_same_preferences",
        |rng, _| {
            let p = gen_prefs(rng);
            let xml = build_prefs_xml(&p, None);
            let back = parse_prefs_xml(Some(&xml));
            assert_eq!(back.as_ref(), Some(&p), "{xml}");
        },
    );
}

#[test]
fn parsing_garbage_preferences_never_panics() {
    const JSON_SEED: &str = r#"{"style":{"styleID":"x","locale":"en"},"prefs":{"noteType":1,"zz":2},"sessionID":"abc"}"#;
    run_fuzz_target(
        "fuzz_parity::parsing_garbage_preferences_never_panics",
        |rng, _| {
            let xml_seed = {
                let mut r2 = Rng64::new(7);
                build_prefs_xml(&gen_prefs(&mut r2), None)
            };
            let text = match rng.gen_usize(3) {
                0 => rng.gen_mixed_utf8(60),
                1 => rng.mutate_utf8(&xml_seed, 600),
                _ => rng.mutate_utf8(JSON_SEED, 200),
            };
            let _ = parse_prefs_xml(Some(&text));
        },
    );
}

#[test]
fn style_id_and_url_convert_back_and_forth() {
    run_fuzz_target(
        "fuzz_parity::style_id_and_url_convert_back_and_forth",
        |rng, _| {
            let id = format!(
                "{}-{}",
                letters(rng, 1, 8, false),
                letters(rng, 0, 10, false)
            );
            assert_eq!(style_url_to_id(&style_id_to_url(&id)), id);
        },
    );
}

#[test]
fn rtf_of_runs_reads_back_as_the_runs() {
    run_fuzz_target(
        "fuzz_parity::rtf_of_runs_reads_back_as_the_runs",
        |rng, _| {
            let runs = gen_runs(rng);
            let rtf = runs_to_rtf(&runs);
            assert_eq!(rtf_to_runs(&rtf), norm_runs(&runs), "rtf: {rtf:?}");
            assert_eq!(
                rtf_to_plain(&rtf),
                runs_to_plain(&norm_runs(&runs)),
                "plain text of rtf: {rtf:?}"
            );
        },
    );
}

#[test]
fn html_of_runs_reads_back_as_the_runs() {
    run_fuzz_target(
        "fuzz_parity::html_of_runs_reads_back_as_the_runs",
        |rng, _| {
            let runs = gen_runs(rng);
            let html = runs_to_html(&runs);
            assert_eq!(html_to_runs(&html), norm_runs(&runs), "html: {html:?}");
        },
    );
}

#[test]
fn rich_text_keeps_the_text_of_plain_strings() {
    run_fuzz_target(
        "fuzz_parity::rich_text_keeps_the_text_of_plain_strings",
        |rng, _| {
            let s = gen_plain(rng);
            assert_eq!(runs_to_plain(&rich_to_runs(&s)), s);
        },
    );
}

#[test]
fn accepted_field_codes_are_safe_for_the_other_helpers() {
    let seed_codes: Vec<String> = {
        let mut r2 = Rng64::new(7);
        vec![
            build_item_code(&gen_citation_data(&mut r2)),
            build_bibl_code(&BibliographyData::default()),
            r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"x","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/ABCD2345"]}],"properties":{}}"#.to_owned(),
        ]
    };
    run_fuzz_target(
        "fuzz_parity::accepted_field_codes_are_safe_for_the_other_helpers",
        |rng, _| {
            let code = match rng.gen_usize(3) {
                0 => rng.gen_mixed_utf8(40),
                1 => {
                    let seed = rng_pick(rng, &seed_codes).to_owned();
                    rng.mutate_utf8(&seed, 800)
                }
                _ => {
                    // Well-formed JSON with the wrong shapes inside.
                    let n = rng.gen_usize(4);
                    let items: Vec<Value> = (0..n).map(|_| gen_json(rng, 2)).collect();
                    let props = gen_json(rng, 2);
                    let head = *rng.choose(&["ZOTERO_ITEM CSL_CITATION", "ZOTERO_ITEM"]);
                    format!(
                        "ADDIN {head} {}",
                        json!({ "citationID": "x", "citationItems": items, "properties": props })
                    )
                }
            };
            if let Some(ParsedFieldCode::Item(d)) = parse_field_code(&code) {
                for ci in &d.citation_items {
                    let _ = keys_of_citation_item(ci);
                }
                let _ = merge_citation_data(&d, &[&d]);
                let _ = split_citation_data(&d);
                let _ = prepare_for_editing(&d.properties);
                let _ = is_hand_edited(&d.properties, "text");
            }
        },
    );
}

fn rng_pick<'a>(rng: &mut Rng64, xs: &'a [String]) -> &'a str {
    &xs[rng.gen_usize(xs.len())]
}

#[test]
fn uri_and_style_helpers_never_panic() {
    run_fuzz_target(
        "fuzz_parity::uri_and_style_helpers_never_panic",
        |rng, _| {
            let s = if rng.gen_usize(3) == 0 {
                format!("http://zotero.org/users/1/items/{}", rng.gen_mixed_utf8(4))
            } else {
                rng.gen_mixed_utf8(40)
            };
            if let Some(k) = uri_to_key(&s) {
                assert!(
                    k.len() == 8
                        && k.bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
                    "uri_to_key gave {k:?} for {s:?}"
                );
            }
            let _ = style_url_to_id(&s);
        },
    );
}

#[test]
fn text_converters_never_panic_on_garbage() {
    const SEED: &str = "<i>a &amp; b</i><sup>2</sup>&#233;&#x1F600;{\\i{}x}\\uc0\\u233{}";
    run_fuzz_target(
        "fuzz_parity::text_converters_never_panic_on_garbage",
        |rng, _| {
            let s = if rng.gen_bool() {
                rng.gen_mixed_utf8(60)
            } else {
                rng.mutate_utf8(SEED, 200)
            };
            let _ = decode_entities(&s);
            let _ = html_to_runs(&s);
            let _ = rtf_to_runs(&s);
            let _ = rich_to_runs(&s);
            let _ = rtf_to_plain(&s);
        },
    );
}

#[test]
fn numeric_entities_outside_unicode_do_not_panic() {
    run_fuzz_target(
        "fuzz_parity::numeric_entities_outside_unicode_do_not_panic",
        |rng, _| {
            let cp: u64 = match rng.gen_usize(3) {
                0 => 0x11_0000 + (rng.next_u64() % (1u64 << 40)),
                1 => 0xD800 + (rng.next_u64() % 0x800),
                _ => rng.next_u64() % 41,
            };
            let _ = decode_entities(&format!("&#{cp};"));
            let _ = decode_entities(&format!("&#x{cp:x};"));
        },
    );
}

#[test]
fn deeply_nested_or_very_long_markup_stays_fast() {
    run_fuzz_target(
        "fuzz_parity::deeply_nested_or_very_long_markup_stays_fast",
        |rng, _| {
            let tok = *rng.choose(&["<i>", "<sup>", "{", "{\\i{}", "<span>", "\\super ", "&amp;"]);
            let n = rng.gen_range_usize(200, 6000);
            let s = tok.repeat(n);
            let _ = html_to_runs(&s);
            let _ = rtf_to_runs(&s);
            let _ = rich_to_runs(&s);
        },
    );
}

#[test]
fn docfields_regressions_found_by_the_old_fuzzer() {
    // A code point above U+10FFFF is not an error; real entities still decode.
    let _ = decode_entities("&#1114112; &#x110000;");
    assert_eq!(decode_entities("&#233;&#x1F600;"), "é\u{1F600}");
    // An escaped backslash before `i` or `b` is text, not a control word.
    assert_eq!(rtf_to_plain(r"\\i and \\b"), r"\i and \b");
    assert_eq!(
        rtf_to_plain(&runs_to_rtf(&[Run {
            t: r"\i".to_owned(),
            ..Default::default()
        }])),
        r"\i"
    );
    // A session id with XML specials survives the preferences round trip.
    let mut p = gen_prefs(&mut Rng64::new(1));
    p.session_id = "a&b\"<c>".to_owned();
    p.extra_prefs.clear();
    let back = parse_prefs_xml(Some(&build_prefs_xml(&p, None))).expect("prefs read back");
    assert_eq!(back.session_id, "a&b\"<c>");
    // Field codes with null items, non-object properties, wrong-typed uris or a null bibliography
    // are not citations.
    for code in [
        r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[null],"properties":{}}"#,
        r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[],"properties":"x"}"#,
        r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[{"id":1,"uris":"u"}]}"#,
        "ADDIN ZOTERO_BIBL null CSL_BIBLIOGRAPHY",
    ] {
        assert!(parse_field_code(code).is_none(), "accepted: {code}");
    }
}
