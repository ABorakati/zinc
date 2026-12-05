//! Port of `core/test/zotero-compat/translator-import.test.ts` and its helper `translator-cases.ts`:
//! Zotero's own translator test cases, run through zn-io's own importers.
//!
//! Source: the `testCases` embedded in the import translators BibTeX.js, RIS.js, CSL JSON.js, Endnote XML.js and
//! MODS.js (zotero/translators @ 9d04f4b8b4e44b46782c8572fdb834147df18979, AGPL-3.0; see
//! `core/test/zotero-compat/README.md` for the licence notice). The `/** BEGIN TEST CASES **/ .. /** END TEST CASES **/`
//! block of each translator is stored (re-indented, same content) in `tests/data/translator-cases/<translator>.json`
//! (a JSON array of `{type, input, items}`).
//!
//! Each case is a pair {input text, expected Zotero items}. The INPUT goes through zn-io's importer and the expected
//! items are compared on the fields both sides express: item type, 22 text fields (title, publication/book/proceedings
//! title, volume, issue, pages, publisher, university, institution, DOI, ISBN, ISSN, url, place, edition, numPages,
//! series, seriesNumber, thesisType, reportNumber, conferenceName), date (by its sortable form), creators (type,
//! last, first), tags. Anything else a translator emits (extra, attachments, notes) is not compared.
//!
//! A case listed in `KNOWN` is a documented difference: it is skipped with the reason, and a guard test fails when
//! such a case starts to pass, so the list cannot go stale.

use std::collections::BTreeSet;

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use zn_io::bibtex::parse_bibtex_json;
use zn_io::csljson::parse_csl_json;
use zn_io::endnote::parse_endnote_xml_json;
use zn_io::mods::parse_mods_json;
use zn_io::ris::parse_ris_json;
use zn_sync::zotero_db::date::str_to_multipart_now;

struct Suite {
    /// the translator's file name, as in the TypeScript `SUITES`
    file: &'static str,
    /// the translator's embedded test cases
    cases: &'static str,
    parse: fn(&str) -> String,
}

const BIBTEX: Suite = Suite {
    file: "BibTeX.js",
    cases: include_str!("data/translator-cases/BibTeX.json"),
    parse: parse_bibtex_json,
};
const RIS: Suite = Suite {
    file: "RIS.js",
    cases: include_str!("data/translator-cases/RIS.json"),
    parse: parse_ris_json,
};
const CSL_JSON: Suite = Suite {
    file: "CSL JSON.js",
    cases: include_str!("data/translator-cases/CSL-JSON.json"),
    parse: parse_csl_json,
};
const ENDNOTE_XML: Suite = Suite {
    file: "Endnote XML.js",
    cases: include_str!("data/translator-cases/Endnote-XML.json"),
    parse: parse_endnote_xml_json,
};
const MODS: Suite = Suite {
    file: "MODS.js",
    cases: include_str!("data/translator-cases/MODS.json"),
    parse: parse_mods_json,
};

const SUITES: &[&Suite] = &[&BIBTEX, &RIS, &CSL_JSON, &ENDNOTE_XML, &MODS];

/// (translator file, n-th import case in the translator, why zn-io's importer differs)
const KNOWN: &[(&str, usize, &str)] = &[
    (
        "BibTeX.js",
        3,
        "name suffix: 'von Hicks, III, Michael' - Zotero keeps 'III' in the given name, zotero-next appends it to the family name",
    ),
    ("BibTeX.js", 5, "a bare \\~ (LaTeX tilde accent without a letter) is not turned into the tilde operator"),
    (
        "BibTeX.js",
        6,
        "LaTeX markup (\\textit, \\textbf, \\textsc, $_{..}$, $^{..}$) becomes HTML tags in Zotero (<i>, <b>, <sub>, <sup>); zotero-next keeps the math source / strips the commands",
    ),
    (
        "BibTeX.js",
        7,
        "@misc with a url: Zotero makes a document, zotero-next a webpage; the lowercase word 'at' in 'American Rights at Work' stays with the family name",
    ),
    (
        "BibTeX.js",
        8,
        "Zotero tolerates a missing comma between two fields (title = {..} file = {..}); zotero-next reports a parse error and skips that entry",
    ),
    ("BibTeX.js", 9, "\\textbackslash / escaped braces: the exact text Zotero keeps differs"),
    (
        "BibTeX.js",
        13,
        "@mastersthesis / @phdthesis type text is 'Master's Thesis' / 'PhD Thesis' in Zotero; zotero-next writes and reads 'Master's thesis' / 'PhD thesis' (its own export round-trips)",
    ),
    (
        "BibTeX.js",
        15,
        "MathSciNet FJOURNAL (full journal name) is not read; zotero-next uses JOURNAL (the abbreviation) as publication title",
    ),
    (
        "BibTeX.js",
        17,
        "a lowercase word in a corporate-style name ('Corporation for Digital Scholarship') stays with the family name",
    ),
    ("BibTeX.js", 18, "LaTeX symbols (\\textcircled, \\ı, \\textTEL ...) are not all mapped to Unicode"),
    (
        "BibTeX.js",
        19,
        "initials without spaces ('KC') are expanded by Zotero to 'K. C.'; zotero-next keeps them as typed",
    ),
    ("BibTeX.js", 22, "TeX math ($\\Sigma^0$) is not converted to Unicode (Σ⁰)"),
    ("RIS.js", 1, "patent A2 'Epitope, I.' is dropped by Zotero (assignee-like); zotero-next adds it as a contributor"),
    (
        "RIS.js",
        2,
        "exhaustive mapping test of every RIS tag, with continuation keywords split on ';' and TA/AU variants; zotero-next maps the common tags only",
    ),
    (
        "RIS.js",
        4,
        "exhaustive mapping test of every RIS type (48 entry types); zotero-next maps the common types and falls back to document",
    ),
    ("RIS.js", 11, "TY - GEN: Zotero makes a journalArticle (its default), zotero-next a document"),
    (
        "Endnote XML.js",
        0,
        "series editors become editors; initials lose their trailing period ('John S.' -> 'John S'); a url in related-urls is not read",
    ),
    (
        "Endnote XML.js",
        1,
        "rich text runs (bold, italic, superscript) are flattened to plain text; Zotero keeps <b> <i> <sup> <sub> in the title",
    ),
    ("Endnote XML.js", 2, "a 'Jr.' suffix keeps its period in zotero-next, Zotero drops it"),
    ("MODS.js", 2, "role 'artist' is a contributor, not an artist creator"),
    ("MODS.js", 4, "originInfo place and copyright dates (c1999) are not read; zotero-next keeps the 'c' prefix"),
    ("MODS.js", 6, "dates in part/date or dateOther are not read"),
    ("MODS.js", 7, "dates in part/date or dateOther are not read"),
    ("MODS.js", 8, "dates in part/date or dateOther are not read"),
    ("MODS.js", 9, "page range '17' is written '17-17'; part/date not read"),
    ("MODS.js", 10, "copyright dates (c1984) keep their 'c' prefix"),
    ("MODS.js", 11, "date ranges (1985-1988) are not reduced to the start year"),
    ("MODS.js", 12, "originInfo place not read; marcrelator roles (programmer) become contributors"),
    ("MODS.js", 13, "originInfo place not read; corporate names lose their colon form"),
    ("MODS.js", 14, "originInfo place not read; marcrelator roles (cartographer) become contributors"),
    ("MODS.js", 15, "copyright dates (c1984) keep their 'c' prefix"),
    ("MODS.js", 16, "originInfo place not read; date prefixes (p1980)"),
    ("MODS.js", 18, "originInfo place not read; initials spacing in names"),
    ("MODS.js", 19, "genre 'letter' is not recognised; recipient role becomes author"),
    ("MODS.js", 20, "genre 'hearing' is not recognised; publisher and corporate names differ"),
    ("MODS.js", 21, "genre 'government publication' is not recognised; publisher and corporate names differ"),
    ("MODS.js", 22, "genre 'bill' is not recognised; the official title is not preferred"),
];

// ---------------------------------------------------------------- translator-cases.ts

/// The import cases of a translator (`type: "import"` with an item array), in file order: the n-th is case `#n`.
fn load_cases(suite: &Suite) -> Vec<Value> {
    let all: Vec<Value> = serde_json::from_str(suite.cases)
        .unwrap_or_else(|e| panic!("{}: bad test cases: {e}", suite.file));
    all.into_iter()
        .filter(|c| c["type"] == "import" && c["items"].is_array())
        .collect()
}

/// JavaScript `\s` (also what `String.prototype.trim` strips)
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String(v ?? "")`
fn js_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn norm(s: &str) -> String {
    let mapped: String = s
        .nfc()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            c => c,
        })
        .collect();
    // replace(/\s+/g, " ").trim()
    let mut out = String::with_capacity(mapped.len());
    let mut pending_space = false;
    for c in mapped.chars() {
        if is_js_space(c) {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        }
    }
    out
}

fn lc(s: &str) -> String {
    norm(s).to_lowercase()
}

/// `strToMultipart(String(d ?? "")).slice(0, 10)`
fn sortable_date(d: &str) -> String {
    str_to_multipart_now(d).chars().take(10).collect()
}

// Fields compared when the translator's item has them. Dates compare by their sortable form; pages ignore dash type.
const TEXT_FIELDS: &[&str] = &[
    "title",
    "publicationTitle",
    "bookTitle",
    "proceedingsTitle",
    "volume",
    "issue",
    "pages",
    "publisher",
    "university",
    "institution",
    "DOI",
    "ISBN",
    "ISSN",
    "url",
    "place",
    "edition",
    "numPages",
    "series",
    "seriesNumber",
    "thesisType",
    "reportNumber",
    "conferenceName",
];

/// `${c.creatorType}|${lc(c.lastName ?? c.name)}|${lc(c.firstName)}`
fn creator_key(c: &Value) -> String {
    let last = c
        .get("lastName")
        .filter(|v| !v.is_null())
        .or_else(|| c.get("name"));
    format!(
        "{}|{}|{}",
        js_str(c.get("creatorType")),
        lc(&js_str(last)),
        lc(&js_str(c.get("firstName")))
    )
}

fn creator_keys(item: &Value) -> Vec<String> {
    item.get("creators")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(creator_key).collect())
        .unwrap_or_default()
}

/// A tag is a plain string or `{tag}`.
fn tag_set(item: &Value) -> BTreeSet<String> {
    item.get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|t| match t {
                    Value::String(s) => lc(s),
                    other => lc(&js_str(other.get("tag"))),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn show(v: Option<&Value>) -> String {
    v.map_or_else(|| "undefined".to_owned(), |v| v.to_string())
}

/// Differences between the translator's item and ours, over the fields both sides can express.
fn compare_item(expected: &Value, got: Option<&Value>) -> Vec<String> {
    let Some(got) = got else {
        return vec![format!(
            "(item): expected {:?}, got no item",
            js_str(expected.get("title"))
        )];
    };
    let mut out: Vec<String> = Vec::new();
    if expected.get("itemType") != got.get("itemType") {
        out.push(format!(
            "itemType: expected {}, got {}",
            show(expected.get("itemType")),
            show(got.get("itemType"))
        ));
    }
    for &f in TEXT_FIELDS {
        let Some(e) = expected.get(f) else { continue };
        let (a, b) = if f == "DOI" {
            (lc(&js_str(Some(e))), lc(&js_str(got.get(f))))
        } else {
            (norm(&js_str(Some(e))), norm(&js_str(got.get(f))))
        };
        if a != b {
            out.push(format!("{f}: expected {e}, got {}", show(got.get(f))));
        }
    }
    if let Some(expected_date) = expected.get("date") {
        if sortable_date(&js_str(Some(expected_date))) != sortable_date(&js_str(got.get("date"))) {
            out.push(format!(
                "date: expected {expected_date}, got {}",
                show(got.get("date"))
            ));
        }
    }
    let (ec, gc) = (creator_keys(expected), creator_keys(got));
    if ec.join("\n") != gc.join("\n") {
        out.push(format!("creators: expected {ec:?}, got {gc:?}"));
    }
    let (et, gt) = (tag_set(expected), tag_set(got));
    if !et.is_empty() && et.iter().any(|t| !gt.contains(t)) {
        out.push(format!("tags: expected {et:?}, got {gt:?}"));
    }
    out
}

// ---------------------------------------------------------------- translator-import.test.ts

fn run(suite: &Suite, case: &Value) -> Vec<String> {
    let input = case["input"].as_str().expect("a case has an input string");
    let expected = case["items"]
        .as_array()
        .expect("an import case has an items array");
    let out: Value =
        serde_json::from_str(&(suite.parse)(input)).expect("the importer returns JSON");
    let got: Vec<&Value> = out["items"]
        .as_array()
        .map(|items| items.iter().map(|item| &item["data"]).collect())
        .unwrap_or_default();
    let mut problems: Vec<String> = Vec::new();
    if got.len() != expected.len() {
        problems.push(format!(
            "(item count): expected {}, got {}",
            expected.len(),
            got.len()
        ));
    }
    for (j, e) in expected.iter().enumerate() {
        problems.extend(compare_item(e, got.get(j).copied()));
    }
    problems
}

fn known_reason(file: &str, index: usize) -> Option<&'static str> {
    KNOWN
        .iter()
        .find(|(f, i, _)| *f == file && *i == index)
        .map(|(_, _, reason)| *reason)
}

fn check_case(suite: &Suite, index: usize) {
    let cases = load_cases(suite);
    let case = cases
        .get(index)
        .unwrap_or_else(|| panic!("{} has no import case #{index}", suite.file));
    if let Some(reason) = known_reason(suite.file, index) {
        eprintln!(
            "KNOWN difference, skipped: {}#{index}: {reason}",
            suite.file
        );
        return;
    }
    let first_title = js_str(case["items"].get(0).and_then(|item| item.get("title")));
    let problems = run(suite, case);
    assert!(
        problems.is_empty(),
        "{}#{index} {}:\n{}",
        suite.file,
        first_title.chars().take(60).collect::<String>(),
        problems.join("\n")
    );
}

/// One `#[test]` per import case of a translator (the TypeScript test loop made one test per case).
macro_rules! cases {
    ($suite:expr; $($name:ident: $index:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                check_case(&$suite, $index);
            }
        )*
    };
}

mod bibtex_js {
    use super::*;
    cases!(BIBTEX;
        case_00: 0, case_01: 1, case_02: 2, case_03: 3, case_04: 4, case_05: 5, case_06: 6, case_07: 7,
        case_08: 8, case_09: 9, case_10: 10, case_11: 11, case_12: 12, case_13: 13, case_14: 14, case_15: 15,
        case_16: 16, case_17: 17, case_18: 18, case_19: 19, case_20: 20, case_21: 21, case_22: 22, case_23: 23,
    );
}

mod ris_js {
    use super::*;
    cases!(RIS;
        case_00: 0, case_01: 1, case_02: 2, case_03: 3, case_04: 4, case_05: 5, case_06: 6, case_07: 7,
        case_08: 8, case_09: 9, case_10: 10, case_11: 11,
    );
}

mod csl_json_js {
    use super::*;
    cases!(CSL_JSON; case_00: 0);
}

mod endnote_xml_js {
    use super::*;
    cases!(ENDNOTE_XML; case_00: 0, case_01: 1, case_02: 2);
}

mod mods_js {
    use super::*;
    cases!(MODS;
        case_00: 0, case_01: 1, case_02: 2, case_03: 3, case_04: 4, case_05: 5, case_06: 6, case_07: 7,
        case_08: 8, case_09: 9, case_10: 10, case_11: 11, case_12: 12, case_13: 13, case_14: 14, case_15: 15,
        case_16: 16, case_17: 17, case_18: 18, case_19: 19, case_20: 20, case_21: 21, case_22: 22,
    );
}

/// The generated tests above must cover every import case of every translator.
#[test]
fn every_import_case_has_a_generated_test() {
    let counts: Vec<(&str, usize)> = SUITES
        .iter()
        .map(|s| (s.file, load_cases(s).len()))
        .collect();
    assert_eq!(
        counts,
        vec![
            ("BibTeX.js", 24),
            ("RIS.js", 12),
            ("CSL JSON.js", 1),
            ("Endnote XML.js", 3),
            ("MODS.js", 23)
        ]
    );
}

// ---------------------------------------------------------------- KNOWN guards

#[test]
fn a_case_in_known_that_now_passes_must_be_removed_from_known_and_become_a_real_test() {
    let mut now_pass: Vec<String> = Vec::new();
    for suite in SUITES {
        for (index, case) in load_cases(suite).iter().enumerate() {
            if known_reason(suite.file, index).is_some() && run(suite, case).is_empty() {
                now_pass.push(format!("{}#{index}", suite.file));
            }
        }
    }
    assert_eq!(now_pass, Vec::<String>::new());
}

#[test]
fn every_known_entry_names_an_existing_case() {
    let mut keys: BTreeSet<(&str, usize)> = BTreeSet::new();
    for suite in SUITES {
        for index in 0..load_cases(suite).len() {
            keys.insert((suite.file, index));
        }
    }
    let stale: Vec<String> = KNOWN
        .iter()
        .filter(|(file, index, _)| !keys.contains(&(*file, *index)))
        .map(|(file, index, _)| format!("{file}#{index}"))
        .collect();
    assert_eq!(stale, Vec::<String>::new());
    let unique: BTreeSet<(&str, usize)> = KNOWN
        .iter()
        .map(|(file, index, _)| (*file, *index))
        .collect();
    assert_eq!(unique.len(), KNOWN.len(), "KNOWN lists a case twice");
}
