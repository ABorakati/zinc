//! Fuzz targets ported from the old TypeScript suite (`core/test/fuzz`): the bibliography
//! importers one by one (no format detection in front), export -> import round trips, import into
//! a library, and the Word field helpers (`docfields`). A child module of `fuzz_rust.rs`: it uses
//! that file's `Rng64` and `run_fuzz_target`, so the same `ZN_FUZZ_RUNS`, `ZN_FUZZ_SEED` and
//! `ZN_FUZZ_CASE` settings, replay line and per-case hang watchdog apply.
//!
//! The sync `apply_changes` property lives next to the code, in
//! `core/native/crates/zn-sync/src/sync/apply_props.rs`.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use zn_base::traits::SqlBackend;
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_ops::import::{import_text_into_library, ImportTextRequest};
use zn_wasm_runtime::io_bridge::export_items;
use zn_zport::integration::{
    build_bibl_code, build_item_code, build_prefs_xml, decode_entities, html_to_runs,
    is_hand_edited, keys_of_citation_item, merge_citation_data, parse_field_code, parse_prefs_xml,
    prepare_for_editing, rich_to_runs, rtf_to_plain, rtf_to_runs, runs_to_html, runs_to_plain,
    runs_to_rtf, split_citation_data, style_id_to_url, style_url_to_id, uri_to_key,
    BibliographyData, CitationData, CitationItem, CitationProperties, DocPrefs, ParsedFieldCode,
    Run,
};

use super::{run_fuzz_target, Rng64};

// =================================================================================================
// Importers: one target per format, no auto-detect in front
// =================================================================================================

const IMPORT_FORMATS: &[&str] = &[
    "bibtex",
    "ris",
    "csljson",
    "endnote-xml",
    "mods",
    "rdf",
    "pubmed-nbib",
    "enw",
    "csv",
];

fn parse_with(format: &str, text: &str) -> String {
    match format {
        "bibtex" => zn_io::bibtex::parse_bibtex_json(text),
        "ris" => zn_io::ris::parse_ris_json(text),
        "csljson" => zn_io::csljson::parse_csl_json(text),
        "endnote-xml" => zn_io::endnote::parse_endnote_xml_json(text),
        "mods" => zn_io::mods::parse_mods_json(text),
        "rdf" => zn_io::rdf::parse_zotero_rdf_json(text),
        "pubmed-nbib" => zn_io::pubmed::parse_nbib_json(text),
        "enw" => zn_io::enw::parse_enw_json(text),
        "csv" => zn_io::csv::parse_csv_json(text),
        other => panic!("unknown importer {other}"),
    }
}

fn head(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Fields every item may carry whatever its type.
const FREE_KEYS: &[&str] = &[
    "itemType",
    "creators",
    "tags",
    "collections",
    "relations",
    "extra",
    "note",
    "dateAdded",
    "dateModified",
    "accessDate",
    "key",
    "parentItem",
];

/// Why a parsed item is not valid Zotero item JSON for the schema (empty = valid).
fn item_problems(item: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(d) = item.get("data").and_then(Value::as_object) else {
        return vec!["data is not an object".to_owned()];
    };
    let item_type = d.get("itemType").and_then(Value::as_str).unwrap_or("");
    let Some(schema) = zn_base::schema::item_type_schemas().get(item_type) else {
        return vec![format!("unknown itemType {:?}", d.get("itemType"))];
    };
    for (k, v) in d {
        match k.as_str() {
            "creators" => match v.as_array() {
                None => out.push("creators not an array".to_owned()),
                Some(list) => {
                    for (i, c) in list.iter().enumerate() {
                        let Some(c) = c.as_object() else {
                            out.push(format!("creator {i} not an object"));
                            continue;
                        };
                        let ctype = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
                        if !schema.creator_types.iter().any(|(t, _)| t == ctype) {
                            out.push(format!(
                                "creator {i} type {ctype:?} not valid for {item_type}"
                            ));
                        }
                        let single = c
                            .get("name")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        let dual = c.get("lastName").is_some_and(Value::is_string)
                            || c.get("firstName").is_some_and(Value::is_string);
                        if single == dual {
                            out.push(format!(
                                "creator {i} must be either name or first/last: {c:?}"
                            ));
                        }
                        let blank = |f: &str| {
                            c.get(f)
                                .and_then(Value::as_str)
                                .is_none_or(|s| s.trim().is_empty())
                        };
                        if dual && blank("lastName") && blank("firstName") {
                            out.push(format!("creator {i} empty"));
                        }
                        for f in ["name", "firstName", "lastName"] {
                            if c.get(f).is_some_and(|x| !x.is_string()) {
                                out.push(format!("creator {i}.{f} not a string"));
                            }
                        }
                    }
                }
            },
            "tags" => match v.as_array() {
                None => out.push("tags not an array".to_owned()),
                Some(list) => {
                    for (i, t) in list.iter().enumerate() {
                        let ok = t
                            .get("tag")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        if !ok {
                            out.push(format!("tag {i} invalid: {t}"));
                        }
                    }
                }
            },
            "collections" => {
                if !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                    out.push("collections invalid".to_owned());
                }
            }
            "relations" => {
                if !v.is_object() {
                    out.push("relations invalid".to_owned());
                }
            }
            _ => {
                if !v.is_string() {
                    out.push(format!("{k} is not a string: {v}"));
                } else if !FREE_KEYS.contains(&k.as_str()) && !schema.direct_fields.contains(k) {
                    out.push(format!("field {k} does not belong to {item_type}"));
                }
            }
        }
    }
    if !item
        .get("notes")
        .is_none_or(|n| n.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
    {
        out.push("notes invalid".to_owned());
    }
    if let Some(atts) = item.get("attachments").and_then(Value::as_array) {
        for a in atts {
            let Some(a) = a.as_object() else {
                out.push("attachment invalid".to_owned());
                continue;
            };
            for f in ["title", "path", "url", "contentType"] {
                if a.get(f).is_some_and(|x| !x.is_null() && !x.is_string()) {
                    out.push(format!("attachment.{f} not a string"));
                }
            }
        }
    }
    if let Some(colls) = item.get("collections").and_then(Value::as_array) {
        for c in colls {
            if !c.as_array().is_some_and(|p| p.iter().all(Value::is_string)) {
                out.push("collection path invalid".to_owned());
            }
        }
    }
    out
}

/// Parses `text` with one importer and checks the shape of the answer and of every item.
fn check_parse(format: &str, text: &str) -> Value {
    let raw = parse_with(format, text);
    let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
        panic!(
            "{format} importer returned invalid JSON ({e}): {}\ninput: {}",
            head(&raw, 200),
            head(text, 200)
        )
    });
    let items = parsed
        .get("items")
        .and_then(Value::as_array)
        .unwrap_or_else(|| {
            panic!(
                "{format}: the answer has no items array: {}",
                head(&raw, 200)
            )
        });
    let errors = parsed
        .get("errors")
        .and_then(Value::as_array)
        .unwrap_or_else(|| {
            panic!(
                "{format}: the answer has no errors array: {}",
                head(&raw, 200)
            )
        });
    assert!(
        errors.iter().all(Value::is_string),
        "{format}: errors are not all strings"
    );
    for (i, it) in items.iter().enumerate() {
        let problems = item_problems(it);
        assert!(
            problems.is_empty(),
            "{format} item {i} is not valid Zotero JSON: {}\n{}\ninput: {}",
            problems.join("; "),
            head(&it.to_string(), 400),
            head(text, 300)
        );
    }
    parsed
}

// ---- generators for valid items ------------------------------------------------------------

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

/// One to three words with single spaces (the XML formats collapse runs of white space).
fn words(rng: &mut Rng64) -> String {
    let n = rng.gen_range_usize(1, 3);
    let mut parts = Vec::with_capacity(n);
    for _ in 0..n {
        parts.push(letters(rng, 2, 8, false));
    }
    parts.join(" ")
}

/// Characters the exporters must escape or encode.
const TRICKY: &[&str] = &[
    "R&D",
    "50% of {x}",
    "Müller_test #1",
    "café ß ø",
    "$5 effects",
    "tilde~here",
    "caret^up",
    "Zoë Łódź",
];

fn gen_title(rng: &mut Rng64) -> String {
    if rng.gen_bool() {
        return words(rng);
    }
    let a = words(rng);
    let mid = (*rng.choose(TRICKY)).to_owned();
    let b = words(rng);
    format!("{a} {mid} {b}")
}

fn gen_creator(rng: &mut Rng64) -> Value {
    if rng.gen_bool() {
        let first = letters(rng, 2, 10, true);
        let last = letters(rng, 3, 12, true);
        json!({ "creatorType": "author", "firstName": first, "lastName": last })
    } else {
        let a = letters(rng, 3, 10, true);
        let b = letters(rng, 3, 10, true);
        json!({ "creatorType": "author", "name": format!("{a} {b}") })
    }
}

fn gen_date(rng: &mut Rng64) -> String {
    let y = rng.gen_range_usize(1800, 2030);
    let m = rng.gen_range_usize(1, 12);
    let d = rng.gen_range_usize(1, 28);
    match rng.gen_usize(3) {
        0 => y.to_string(),
        1 => format!("{y}-{m:02}"),
        _ => format!("{y}-{m:02}-{d:02}"),
    }
}

/// An export item (`{data, tags, notes}`) with a core set of fields for one of six item types.
fn gen_item(rng: &mut Rng64, index: usize) -> Value {
    const KINDS: &[&str] = &[
        "journalArticle",
        "book",
        "bookSection",
        "conferencePaper",
        "thesis",
        "webpage",
    ];
    let kind = *rng.choose(KINDS);
    let title = gen_title(rng);
    let n_creators = rng.gen_range_usize(1, 4);
    let mut creators = Vec::with_capacity(n_creators);
    for _ in 0..n_creators {
        creators.push(gen_creator(rng));
    }
    let date = gen_date(rng);
    let container = words(rng);
    let volume = rng.gen_range_usize(1, 999).to_string();
    let first_page = rng.gen_range_usize(1, 900);
    let pages = format!("{first_page}–{}", first_page + rng.gen_range_usize(1, 99));
    let doi_tail = letters(rng, 4, 10, false);
    let doi = format!("10.{}/{doi_tail}", rng.gen_range_usize(1000, 9999));
    let n_tags = rng.gen_usize(4);
    let mut tag_texts: Vec<String> = Vec::new();
    for _ in 0..n_tags {
        let t = letters(rng, 3, 10, false);
        if !tag_texts.contains(&t) {
            tag_texts.push(t);
        }
    }

    let mut d = Map::new();
    d.insert("key".into(), json!(format!("KEY{index:05}")));
    d.insert("itemType".into(), json!(kind));
    d.insert("title".into(), json!(title));
    d.insert("creators".into(), Value::Array(creators));
    d.insert("date".into(), json!(date));
    d.insert(
        "tags".into(),
        Value::Array(tag_texts.iter().map(|t| json!({ "tag": t })).collect()),
    );
    if rng.gen_bool() {
        let abs = if rng.gen_bool() {
            words(rng)
        } else {
            (*rng.choose(TRICKY)).to_owned()
        };
        d.insert("abstractNote".into(), json!(abs));
    }
    match kind {
        "journalArticle" => {
            d.insert("publicationTitle".into(), json!(container));
            d.insert("volume".into(), json!(volume));
            d.insert("pages".into(), json!(pages));
            d.insert("DOI".into(), json!(doi));
        }
        "book" => {
            d.insert("publisher".into(), json!(container));
            d.insert("place".into(), json!("London"));
        }
        "bookSection" => {
            d.insert("bookTitle".into(), json!(container));
            d.insert("publisher".into(), json!("Elsevier"));
            d.insert("pages".into(), json!(pages));
        }
        "conferencePaper" => {
            d.insert("proceedingsTitle".into(), json!(container));
            d.insert("pages".into(), json!(pages));
        }
        "thesis" => {
            d.insert("university".into(), json!(container));
            d.insert("thesisType".into(), json!("PhD thesis"));
        }
        _ => {
            d.insert("websiteTitle".into(), json!(container));
            d.insert("url".into(), json!("https://example.org/x"));
        }
    }
    json!({ "data": Value::Object(d), "tags": tag_texts, "notes": [] })
}

fn data_of(item: &Value) -> &Map<String, Value> {
    item["data"].as_object().expect("export item has data")
}

// ---- seeds ---------------------------------------------------------------------------------

/// A clean document of every importer format, written by the exporters (EndNote and nbib by hand).
fn seed_docs() -> Vec<(&'static str, String)> {
    let items: Vec<Value> = vec![
        json!({ "data": {
            "key": "SEED0001", "itemType": "journalArticle", "title": "Diagnostic accuracy of foundation models",
            "creators": [
                { "creatorType": "author", "firstName": "David", "lastName": "Patel" },
                { "creatorType": "author", "firstName": "Anna", "lastName": "Müller" }
            ],
            "date": "2026-04-12", "publicationTitle": "The Lancet Digital Health", "volume": "8",
            "pages": "214–228", "DOI": "10.1016/S2589-7500(26)00042-1",
            "abstractNote": "Plain abstract.", "tags": [{ "tag": "ai" }, { "tag": "radiology" }]
        }, "tags": ["ai", "radiology"], "notes": [] }),
        json!({ "data": {
            "key": "SEED0002", "itemType": "book", "title": "A history of reading",
            "creators": [{ "creatorType": "author", "name": "Jane Smith" }],
            "date": "2019", "publisher": "Penguin", "place": "London", "tags": []
        }, "tags": [], "notes": [] }),
    ];
    let make =
        |fmt: &str| export_items(&items, fmt).unwrap_or_else(|e| panic!("seed export {fmt}: {e}"));
    vec![
        ("bibtex", make("bibtex")),
        ("ris", make("ris")),
        ("csljson", make("csljson")),
        ("endnote-xml", make("endnote")),
        ("mods", make("mods")),
        ("rdf", make("rdf")),
        (
            "pubmed-nbib",
            "PMID- 39991234\nOWN - NLM\nTI  - Prospective multicentre radiology calibration.\nFAU - Patel, David\nAU  - Patel D\nJT  - The Lancet Digital Health\nDP  - 2026 Apr\nPG  - e214-e228\nLID - 10.1016/S2589-7500(26)00042-1 [doi]\n".to_owned(),
        ),
    ]
}

fn seed_for(seeds: &[(&'static str, String)], format: &str) -> String {
    seeds
        .iter()
        .find(|(f, _)| *f == format)
        .map(|(_, s)| s.clone())
        .unwrap_or_else(|| panic!("no seed for {format}"))
}

fn fuzz_one_importer(format: &'static str, target: &'static str) {
    let seed = seed_for(&seed_docs(), format);
    run_fuzz_target(target, |rng, case_idx| {
        let text = if case_idx == 0 {
            seed.clone()
        } else if rng.gen_usize(4) == 0 {
            rng.gen_mixed_utf8(40)
        } else {
            rng.mutate_utf8(&seed, 1500)
        };
        check_parse(format, &text);
    });
}

#[test]
fn importer_bibtex_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "bibtex",
        "fuzz_parity::importer_bibtex_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_ris_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "ris",
        "fuzz_parity::importer_ris_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_csljson_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "csljson",
        "fuzz_parity::importer_csljson_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_endnote_xml_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "endnote-xml",
        "fuzz_parity::importer_endnote_xml_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_mods_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "mods",
        "fuzz_parity::importer_mods_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_rdf_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "rdf",
        "fuzz_parity::importer_rdf_never_panics_and_yields_valid_items",
    );
}

#[test]
fn importer_pubmed_nbib_never_panics_and_yields_valid_items() {
    fuzz_one_importer(
        "pubmed-nbib",
        "fuzz_parity::importer_pubmed_nbib_never_panics_and_yields_valid_items",
    );
}

#[test]
fn every_importer_survives_every_other_formats_text() {
    let seeds = seed_docs();
    run_fuzz_target(
        "fuzz_parity::every_importer_survives_every_other_formats_text",
        |rng, _| {
            let (_, base) = rng.choose(&seeds);
            let text = rng.mutate_utf8(base, 1500);
            for f in IMPORT_FORMATS {
                check_parse(f, &text);
            }
        },
    );
}

#[test]
fn deeply_nested_and_long_documents_stay_fast() {
    run_fuzz_target(
        "fuzz_parity::deeply_nested_and_long_documents_stay_fast",
        |rng, _| {
            // Deeply nested XML for the XML importers.
            let open = *rng.choose(&["<a>", "<rdf:RDF><b>", "<mods>", "<record>"]);
            let n = rng.gen_range_usize(100, 4000);
            let doc = format!("{}text", open.repeat(n));
            for f in ["endnote-xml", "rdf", "mods"] {
                check_parse(f, &doc);
            }
            // Long lines of delimiters for every importer.
            let tok = *rng.choose(&[
                "{",
                "}",
                "\"",
                "@article{",
                "ER  - \n",
                "TY  - JOUR\n",
                "\\",
                "$",
                "[",
                "<![CDATA[",
                "&amp;",
            ]);
            let n = rng.gen_range_usize(500, 8000);
            let doc = tok.repeat(n);
            for f in IMPORT_FORMATS {
                check_parse(f, &doc);
            }
        },
    );
}

#[test]
fn format_detection_is_total_and_finds_every_clean_seed() {
    let seeds = seed_docs();
    for (format, text) in &seeds {
        assert_eq!(
            zn_io::detect::detect_format(text),
            Some(*format),
            "detect_format does not recognise the clean {format} seed"
        );
    }
    run_fuzz_target(
        "fuzz_parity::format_detection_is_total_and_finds_every_clean_seed",
        |rng, _| {
            let text = if rng.gen_bool() {
                rng.gen_mixed_utf8(40)
            } else {
                let (_, base) = rng.choose(&seeds);
                rng.mutate_utf8(base, 1500)
            };
            if let Some(f) = zn_io::detect::detect_format(&text) {
                assert!(
                    IMPORT_FORMATS.contains(&f),
                    "detect_format answered an unknown format {f:?}"
                );
            }
        },
    );
}

#[test]
fn clean_seeds_parse_to_valid_items() {
    for (format, text) in seed_docs() {
        let parsed = check_parse(format, &text);
        let items = parsed["items"].as_array().unwrap();
        assert!(
            !items.is_empty(),
            "the clean {format} seed gave no items: {parsed}"
        );
    }
}

// ---- import into a library -------------------------------------------------------------------

/// Library health: integrity check and foreign keys.
fn expect_library_healthy(db: &dyn SqlBackend) {
    let integrity: Vec<String> = db
        .query_rows("PRAGMA integrity_check", &[])
        .unwrap()
        .iter()
        .map(|r| r.get_str("integrity_check").unwrap_or("?").to_owned())
        .collect();
    assert_eq!(integrity, vec!["ok".to_owned()], "integrity_check");
    assert!(
        db.query_rows("PRAGMA foreign_key_check", &[])
            .unwrap()
            .is_empty(),
        "foreign_key_check found broken references"
    );
}

#[test]
fn import_into_a_library_never_panics_and_keeps_it_consistent() {
    let seeds = seed_docs();
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    run_fuzz_target(
        "fuzz_parity::import_into_a_library_never_panics_and_keeps_it_consistent",
        |rng, _| {
            let text = if rng.gen_usize(4) == 0 {
                rng.gen_mixed_utf8(40)
            } else {
                let (_, base) = rng.choose(&seeds);
                rng.mutate_utf8(base, 1500)
            };
            let mut req = ImportTextRequest::new(text);
            req.format = Some(
                rng.choose(&[
                    "auto",
                    "bibtex",
                    "ris",
                    "csljson",
                    "endnote-xml",
                    "mods",
                    "rdf",
                    "pubmed-nbib",
                ])
                .to_string(),
            );
            // An `Err` is a refusal of the request; a panic is the failure.
            let _ = import_text_into_library(&db, req);
        },
    );
    expect_library_healthy(&db);
}

#[test]
fn every_parsed_item_can_be_stored() {
    let seeds = seed_docs();
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    run_fuzz_target("fuzz_parity::every_parsed_item_can_be_stored", |rng, _| {
        let (format, base) = rng.choose(&seeds);
        let text = rng.mutate_utf8(base, 1500);
        let parsed = check_parse(format, &text);
        for it in parsed["items"].as_array().unwrap() {
            let data = data_of(it);
            if let Err(e) = create_item(&db, data, None, CreateItemOptions::default()) {
                panic!(
                    "a parsed {format} item cannot be stored: {e:?}\n{}",
                    head(&it.to_string(), 400)
                );
            }
        }
    });
    expect_library_healthy(&db);
}

// ---- export then import ----------------------------------------------------------------------

/// (export format, import format, whether the day of the date survives)
const ROUND_TRIPS: &[(&str, &str, bool)] = &[
    ("bibtex", "bibtex", false),
    ("biblatex", "bibtex", true),
    ("ris", "ris", true),
    ("csljson", "csljson", true),
    ("mods", "mods", true),
    ("rdf", "rdf", true),
];

fn creator_names(d: &Map<String, Value>) -> Vec<String> {
    d.get("creators")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|c| match c.get("name").and_then(Value::as_str) {
                    Some(n) => n.trim().to_owned(),
                    None => format!(
                        "{}, {}",
                        c.get("lastName").and_then(Value::as_str).unwrap_or(""),
                        c.get("firstName").and_then(Value::as_str).unwrap_or("")
                    )
                    .trim()
                    .to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn tag_texts(d: &Map<String, Value>) -> Vec<String> {
    let mut v: Vec<String> = d
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("tag").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn round_trip_target(
    export_format: &'static str,
    import_format: &'static str,
    day: bool,
    target: &'static str,
) {
    run_fuzz_target(target, |rng, _| {
        let n = rng.gen_range_usize(1, 3);
        let items: Vec<Value> = (0..n).map(|i| gen_item(rng, i)).collect();
        let text = export_items(&items, export_format)
            .unwrap_or_else(|e| panic!("export to {export_format} failed: {e}"));
        let parsed = check_parse(import_format, &text);
        let errors = parsed["errors"].as_array().unwrap();
        assert!(
            errors.is_empty(),
            "{export_format}: import reported errors {errors:?}\n{}",
            head(&text, 600)
        );
        let got = parsed["items"].as_array().unwrap();
        assert_eq!(
            got.len(),
            items.len(),
            "{export_format}: item count\n{}",
            head(&text, 600)
        );
        for (want, have) in items.iter().zip(got) {
            let d = data_of(want);
            let g = data_of(have);
            let ctx = || {
                format!(
                    "{export_format} round trip\nwanted: {}\ngot: {}\ndocument: {}",
                    head(&want.to_string(), 500),
                    head(&have.to_string(), 500),
                    head(&text, 800)
                )
            };
            assert_eq!(g.get("itemType"), d.get("itemType"), "itemType\n{}", ctx());
            assert_eq!(g.get("title"), d.get("title"), "title\n{}", ctx());
            assert_eq!(creator_names(g), creator_names(d), "creators\n{}", ctx());
            let want_date = d["date"].as_str().unwrap();
            let want_date = if day {
                want_date.to_owned()
            } else {
                head(want_date, 7)
            };
            assert_eq!(
                g.get("date").and_then(Value::as_str),
                Some(want_date.as_str()),
                "date\n{}",
                ctx()
            );
            for f in [
                "publicationTitle",
                "bookTitle",
                "proceedingsTitle",
                "websiteTitle",
                "volume",
                "pages",
                "publisher",
                "university",
                "DOI",
                "url",
            ] {
                if let Some(v) = d.get(f) {
                    assert_eq!(g.get(f), Some(v), "{f}\n{}", ctx());
                }
            }
            if let Some(a) = d.get("abstractNote") {
                assert_eq!(g.get("abstractNote"), Some(a), "abstractNote\n{}", ctx());
            }
            assert_eq!(tag_texts(g), tag_texts(d), "tags\n{}", ctx());
        }
    });
}

#[test]
fn bibtex_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[0];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::bibtex_generated_items_keep_their_core_fields",
    );
}

#[test]
fn biblatex_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[1];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::biblatex_generated_items_keep_their_core_fields",
    );
}

#[test]
fn ris_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[2];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::ris_generated_items_keep_their_core_fields",
    );
}

#[test]
fn csljson_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[3];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::csljson_generated_items_keep_their_core_fields",
    );
}

#[test]
fn mods_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[4];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::mods_generated_items_keep_their_core_fields",
    );
}

#[test]
fn rdf_generated_items_keep_their_core_fields() {
    let (e, i, day) = ROUND_TRIPS[5];
    round_trip_target(
        e,
        i,
        day,
        "fuzz_parity::rdf_generated_items_keep_their_core_fields",
    );
}

#[test]
fn importing_an_exported_document_creates_every_item_and_reports_no_error() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    run_fuzz_target(
        "fuzz_parity::importing_an_exported_document_creates_every_item_and_reports_no_error",
        |rng, _| {
            let (export_format, _, _) = *rng.choose(ROUND_TRIPS);
            let n = rng.gen_range_usize(1, 3);
            let mut items: Vec<Value> = (0..n).map(|i| gen_item(rng, i)).collect();
            for it in &mut items {
                // A DOI already in the library is skipped as a duplicate.
                if let Some(d) = it["data"].as_object_mut() {
                    d.remove("DOI");
                }
            }
            let text = export_items(&items, export_format).unwrap();
            let res = import_text_into_library(&db, ImportTextRequest::new(text.clone()))
                .unwrap_or_else(|e| {
                    panic!(
                        "{export_format}: import refused: {e:?}\n{}",
                        head(&text, 600)
                    )
                });
            assert!(
                res.errors.is_empty(),
                "{export_format}: {:?}\n{}",
                res.errors,
                head(&text, 600)
            );
            assert_eq!(
                res.created,
                items.len(),
                "{export_format}: created\n{}",
                head(&text, 600)
            );
        },
    );
    expect_library_healthy(&db);
}

// ---- regressions found by the old fuzzer --------------------------------------------------------

fn plain_item(key: &str, item_type: &str, extra: Value) -> Value {
    let mut d = json!({ "key": key, "itemType": item_type, "date": "2020", "tags": [] });
    for (k, v) in extra.as_object().unwrap() {
        d[k] = v.clone();
    }
    json!({ "data": d, "tags": [], "notes": [] })
}

#[test]
fn a_literal_tilde_survives_bibtex() {
    let item = plain_item(
        "AAAAAAA1",
        "journalArticle",
        json!({ "title": "tilde~here", "abstractNote": "tilde~here" }),
    );
    let text = export_items(&[item], "bibtex").unwrap();
    let parsed = check_parse("bibtex", &text);
    let d = &parsed["items"][0]["data"];
    assert_eq!(d["title"], "tilde~here", "{text}");
    assert_eq!(d["abstractNote"], "tilde~here", "{text}");
}

#[test]
fn zotero_rdf_keeps_the_url_of_every_item_also_when_two_items_share_one_url() {
    let mk = |key: &str, title: &str| {
        plain_item(
            key,
            "webpage",
            json!({ "title": title, "websiteTitle": "w", "url": "https://example.org/x" }),
        )
    };
    let text = export_items(&[mk("AAAAAAA1", "one"), mk("BBBBBBB2", "two")], "rdf").unwrap();
    let parsed = check_parse("rdf", &text);
    let urls: Vec<&str> = parsed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["data"]["url"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        urls,
        vec!["https://example.org/x", "https://example.org/x"],
        "{text}"
    );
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
