//! Rust twin of the engine-level parts of `core/test/cite/hayagriva.test.ts` (cross-engine sanity,
//! style cache invalidation) and `core/test/cite/format.test.ts` (a dependent style formats like
//! its parent, a warm engine keeps no state between calls, a style file edited on disk is picked
//! up at once).
//!
//! Zinc has three engines: citeproc-js (only when it can start here), Hayagriva and citeproc-rs;
//! every test runs each available engine. `engine_used` is checked so a silent fallback to another
//! engine cannot hide a failure.

use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::{json, Value};
use zn_cite_runtime::{user_styles_dir, CiteRuntime};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};

/// A throwaway app config folder (`ZN_CONFIG_DIR`), so the user styles folder is a fresh one.
static SANDBOX: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("zn-format-parity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the sandbox folder");
    // SAFETY: every test calls `sandbox()` first, and `LazyLock` makes them wait until this has
    // finished, so nothing reads the environment meanwhile.
    unsafe {
        std::env::set_var("ZN_CONFIG_DIR", &dir);
        std::env::remove_var("ZN_STYLES_DIR");
    }
    dir
});

fn sandbox() -> &'static PathBuf {
    &SANDBOX
}

/// The runtime and the engines that can run here.
fn runtime_and_engines() -> (CiteRuntime, Vec<CiteRuntimeEngine>) {
    sandbox();
    let rt = CiteRuntime::new();
    let mut engines = vec![CiteRuntimeEngine::Hayagriva, CiteRuntimeEngine::CiteprocRs];
    if rt.citeproc_available() {
        engines.insert(0, CiteRuntimeEngine::CiteprocJs);
    } else if std::env::var_os("CI").is_some()
        || std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some()
    {
        panic!(
            "zinc-citeproc-worker not found while CI or ZN_PARITY_REQUIRE_JS is set \
             (set ZN_CITEPROC_WORKER or install zinc-citeproc-worker)"
        );
    }
    (rt, engines)
}

fn format(
    rt: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style: &str,
    items: &[Value],
    fmt: CiteOutputFormat,
) -> (String, String) {
    let out = rt
        .format_items(engine, style, items, fmt)
        .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
    assert_eq!(
        out.engine_used, engine,
        "{style}: no silent engine fallback"
    );
    (out.citation, out.bibliography)
}

// ---------------------------------------------------------------- the six-type dataset

fn rich_dataset() -> Vec<Value> {
    vec![
        json!({
            "key": "JOURNAL1", "itemType": "journalArticle",
            "title": "Enhanced recovery after surgery in liver transplantation",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
            ],
            "publicationTitle": "New England Journal of Medicine", "journalAbbreviation": "N Engl J Med",
            "volume": "382", "issue": "5", "pages": "123-130", "date": "2020-03-15", "DOI": "10.1000/xyz123"
        }),
        json!({
            "key": "BOOK0001", "itemType": "book", "title": "Principles of Surgery",
            "creators": [{ "creatorType": "author", "firstName": "Seymour", "lastName": "Schwartz" }],
            "publisher": "McGraw-Hill", "place": "New York", "date": "2019", "edition": "11"
        }),
        json!({
            "key": "CHAPT001", "itemType": "bookSection", "title": "Cellular pathways in oncology",
            "creators": [
                { "creatorType": "author", "firstName": "Priya", "lastName": "Patel" },
                { "creatorType": "editor", "firstName": "David", "lastName": "Miller" }
            ],
            "bookTitle": "Modern Molecular Biology", "publisher": "Oxford University Press",
            "place": "Oxford", "pages": "45-78", "date": "2021"
        }),
        json!({
            "key": "CONF0001", "itemType": "conferencePaper", "title": "Scaling citation engines",
            "creators": [
                { "creatorType": "author", "firstName": "Wei", "lastName": "Chen" },
                { "creatorType": "author", "firstName": "Lucas", "lastName": "Meyer" }
            ],
            "proceedingsTitle": "Proceedings of the International Symposium on Document Systems",
            "conferenceName": "ISDS", "place": "Berlin", "pages": "101-112", "date": "2022",
            "DOI": "10.1000/conf2022"
        }),
        json!({
            "key": "WEBP0001", "itemType": "webpage", "title": "Global health guidelines",
            "creators": [{ "creatorType": "author", "name": "World Health Organization" }],
            "websiteTitle": "WHO Digital Library", "url": "https://example.org/who/guidelines",
            "date": "2023-06-01", "accessDate": "2024-02-10T00:00:00Z"
        }),
        json!({
            "key": "MARK0001", "itemType": "journalArticle",
            "title": "Alpha & omega: <i>in vitro</i> analysis of <i>E. coli</i>",
            "creators": [{ "creatorType": "author", "firstName": "Maria", "lastName": "Garcia" }],
            "publicationTitle": "Journal of Microbiology & Genetics", "journalAbbreviation": "J Microbiol Genet",
            "volume": "19", "issue": "2", "pages": "88-96", "date": "2024-01-20", "DOI": "10.1000/micro2024"
        }),
    ]
}

#[test]
fn every_engine_formats_a_six_type_dataset_in_bibliography_and_citation_modes() {
    let (rt, engines) = runtime_and_engines();
    let items = rich_dataset();
    for style in ["apa", "vancouver"] {
        for &engine in &engines {
            let (cit_text, bib_text) = format(&rt, engine, style, &items, CiteOutputFormat::Text);
            let (cit_html, bib_html) = format(&rt, engine, style, &items, CiteOutputFormat::Html);
            let label = format!("{style} {engine:?}");

            for (what, out) in [
                ("citation text", &cit_text),
                ("bibliography text", &bib_text),
                ("citation html", &cit_html),
                ("bibliography html", &bib_html),
            ] {
                assert!(!out.trim().is_empty(), "{label}: {what} is empty");
            }

            // structure of the HTML reference list: one entry per item
            assert!(
                bib_html.contains("class=\"csl-bib-body\""),
                "{label}: {bib_html}"
            );
            assert_eq!(
                bib_html.matches("class=\"csl-entry\"").count(),
                items.len(),
                "{label}: one csl-entry per item\n{bib_html}"
            );

            // inline markup and the ampersand survive (citeproc-js writes &#38;, the others &amp;)
            assert!(
                bib_html.contains("&amp;") || bib_html.contains("&#38;"),
                "{label}: {bib_html}"
            );
            // APA begins a subtitle with a capital
            let subtitle = if style == "apa" { "In vitro" } else { "in vitro" };
            assert!(bib_html.contains(&format!("<i>{subtitle}</i>")), "{label}: {bib_html}");
            assert!(bib_html.contains("<i>E. coli</i>"), "{label}: {bib_html}");

            // key data of every item type is in the plain text reference list
            for needle in [
                "Smith",
                "Jones",
                "2020",
                "Enhanced recovery after surgery in liver transplantation",
                "10.1000/xyz123",
                "Schwartz",
                "2019",
                "Principles of Surgery",
                "Patel",
                "2021",
                "Cellular pathways in oncology",
                "Chen",
                "2022",
                "Scaling citation engines",
                "10.1000/conf2022",
                "World Health Organization",
                "2023",
                "Global health guidelines",
                "Garcia",
                "2024",
                "Alpha & omega",
                subtitle,
                "E. coli",
            ] {
                assert!(
                    bib_text.contains(needle),
                    "{label}: `{needle}` missing from\n{bib_text}"
                );
            }

            if style == "apa" {
                for author in [
                    "Smith",
                    "Schwartz",
                    "Patel",
                    "Chen",
                    "World Health Organization",
                    "Garcia",
                ] {
                    assert!(
                        cit_text.contains(author),
                        "{label}: `{author}` missing from {cit_text}"
                    );
                }
                for year in ["2019", "2020", "2021", "2022", "2023", "2024"] {
                    assert!(
                        cit_text.contains(year),
                        "{label}: `{year}` missing from {cit_text}"
                    );
                }
            } else {
                assert!(
                    cit_text.contains('1') && cit_text.contains('6'),
                    "{label}: {cit_text}"
                );
            }
        }
    }
}

#[test]
fn citeproc_rs_gives_every_output_format_for_both_modes() {
    sandbox();
    let rt = CiteRuntime::new();
    let items = rich_dataset();
    for style in ["apa", "vancouver"] {
        for mode in ["bibliography", "citation"] {
            let mut outputs = Vec::new();
            for fmt in ["html", "text", "rtf"] {
                let out = rt
                    .format_items_citeproc_rs_for(style, &items, mode, fmt, false)
                    .unwrap_or_else(|e| panic!("{style} {mode} {fmt}: {e:#}"));
                assert!(!out.trim().is_empty(), "{style} {mode} {fmt} is empty");
                outputs.push(out);
            }
            if mode == "bibliography" {
                assert!(
                    outputs[2].starts_with("{\\rtf1\\ansi"),
                    "{style} {mode}: {}",
                    outputs[2]
                );
                assert!(outputs[2].ends_with('}'));
                assert_ne!(outputs[0], outputs[1], "{style}: html equals text");
                assert_ne!(outputs[2], outputs[0], "{style}: rtf equals html");
            }
        }
    }
}

// ---------------------------------------------------------------- a dependent style

fn dependent_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" class="in-text" default-locale="en-US">
  <info><title>Vancouver Dependent</title><id>http://www.zotero.org/styles/vancouver-dep</id>
  <link href="http://www.zotero.org/styles/vancouver-dep" rel="self"/>
  <link href="http://www.zotero.org/styles/vancouver" rel="independent-parent"/>
  <updated>2020-01-01T00:00:00+00:00</updated></info>
</style>"#
}

#[test]
fn a_dependent_style_formats_like_its_parent() {
    let (rt, engines) = runtime_and_engines();
    let all = rich_dataset();
    let items = &all[..2];
    for engine in engines {
        for fmt in [CiteOutputFormat::Text, CiteOutputFormat::Html] {
            let own = format(&rt, engine, dependent_xml(), items, fmt);
            let parent = format(&rt, engine, "vancouver", items, fmt);
            assert_eq!(own, parent, "{engine:?} {fmt:?}");
            assert!(parent.1.contains("Smith"), "{engine:?}: {}", parent.1);
        }
    }
}

// ---------------------------------------------------------------- state between calls

fn smith(key: &str, title: &str, date: &str) -> Value {
    json!({
        "key": key, "itemType": "journalArticle", "title": title,
        "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
        "date": date
    })
}

#[test]
fn a_warm_engine_keeps_no_state_between_calls() {
    let (rt, engines) = runtime_and_engines();
    let a = smith("ITEM0001", "First Title", "2020");
    let b = smith("ITEM0002", "Second Title", "2020");
    for engine in engines {
        // a disambiguated pair
        let (pair_cit, _) = format(
            &rt,
            engine,
            "apa",
            &[a.clone(), b.clone()],
            CiteOutputFormat::Text,
        );
        assert!(
            pair_cit.contains("2020a") && pair_cit.contains("2020b"),
            "{engine:?}: {pair_cit}"
        );

        // a single item after the pair keeps no suffix, and a repeated call gives the same text
        let (single_cit, _) = format(
            &rt,
            engine,
            "apa",
            std::slice::from_ref(&a),
            CiteOutputFormat::Text,
        );
        assert!(
            single_cit.contains("Smith, 2020") && !single_cit.contains("2020a"),
            "{engine:?}: {single_cit}"
        );
        let (again, _) = format(&rt, engine, "apa", std::slice::from_ref(&a), CiteOutputFormat::Text);
        assert_eq!(single_cit, again, "{engine:?}: a repeated call gives the same text");

        // an item edited under the same key shows its new data
        let edited = smith("ITEM0001", "Updated Title", "2024");
        let (_, bib) = format(&rt, engine, "apa", &[edited], CiteOutputFormat::Text);
        assert!(
            bib.contains("Updated Title") && bib.contains("(2024)"),
            "{engine:?}: {bib}"
        );
        assert!(!bib.contains("First Title"), "{engine:?}: {bib}");
    }
}

// ---------------------------------------------------------------- a style file edited on disk

fn editable_style(prefix: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Editable</title><id>http://www.zotero.org/styles/editable</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout><text value="{prefix}"/><text variable="title"/></layout></citation>
  <bibliography><layout><text value="{prefix}"/><text variable="title"/></layout></bibliography>
</style>"#
    )
}

#[test]
fn a_style_file_edited_on_disk_changes_the_output_on_the_next_call() {
    let (rt, engines) = runtime_and_engines();
    let dir = user_styles_dir();
    fs::create_dir_all(&dir).expect("styles folder");
    let file = dir.join("editable.csl");
    let item = json!({ "key": "K1", "itemType": "book", "title": "Hello", "date": "2020" });
    for engine in engines {
        fs::write(&file, editable_style("V1: ")).expect("write v1");
        let (cit, bib) = format(
            &rt,
            engine,
            "editable",
            std::slice::from_ref(&item),
            CiteOutputFormat::Text,
        );
        assert!(cit.starts_with("V1: Hello"), "{engine:?}: {cit}");
        assert!(bib.starts_with("V1: Hello"), "{engine:?}: {bib}");

        fs::write(&file, editable_style("V2: ")).expect("write v2");
        let (cit, bib) = format(
            &rt,
            engine,
            "editable",
            std::slice::from_ref(&item),
            CiteOutputFormat::Text,
        );
        assert!(cit.starts_with("V2: Hello"), "{engine:?}: {cit}");
        assert!(bib.starts_with("V2: Hello"), "{engine:?}: {bib}");
    }
    let _ = fs::remove_file(&file);
}

// ---------------------------------------------------------------- unresolved items in a document

fn study(key: &str, family: &str, year: &str) -> Value {
    let word = match key {
        "ITEMA" => "alpha",
        "ITEMC" => "charlie",
        _ => "delta",
    };
    json!({
        "key": key, "itemType": "journalArticle", "title": format!("Study of {word}"),
        "creators": [{ "creatorType": "author", "firstName": "Anna", "lastName": family }],
        "publicationTitle": "Journal of Tests", "volume": "3", "pages": "1-9", "date": year
    })
}

fn study_items() -> Vec<Value> {
    vec![study("ITEMA", "Smith", "2020"), study("ITEMC", "Jones", "2019"), study("ITEMD", "Patel", "2018")]
}

fn clusters(spec: &[&[&str]]) -> Vec<Vec<String>> {
    spec.iter().map(|c| c.iter().map(|id| (*id).to_owned()).collect()).collect()
}

/// `got` is the document with unresolved clusters, `want` the same without them: `kept[i]` is the
/// position in `got` of cluster `i` of `want`.
fn assert_as_if_absent(label: &str, got: &(Vec<String>, String), want: &(Vec<String>, String), kept: &[usize]) {
    assert_eq!(got.0.len(), want.0.len() + (got.0.len() - kept.len()), "{label}");
    for (i, &at) in kept.iter().enumerate() {
        assert_eq!(got.0[at], want.0[i], "{label}: citation {at}");
    }
    for (at, text) in got.0.iter().enumerate() {
        if !kept.contains(&at) {
            assert!(text.is_empty(), "{label}: citation {at} has no resolvable item but shows {text:?}");
        }
    }
    assert_eq!(got.1, want.1, "{label}: bibliography");
}

#[test]
fn a_citation_with_no_resolvable_item_is_skipped_and_the_rest_is_formatted_as_if_it_were_absent() {
    let (rt, engines) = runtime_and_engines();
    let items = study_items();
    // (name, document, the document without its unresolved clusters, positions of the resolved ones)
    let docs: Vec<(&str, Vec<Vec<String>>, Vec<Vec<String>>, Vec<usize>)> = vec![
        (
            "in the middle",
            clusters(&[&["ITEMA"], &["ITEMB"], &["ITEMC"]]),
            clusters(&[&["ITEMA"], &["ITEMC"]]),
            vec![0, 2],
        ),
        (
            "first",
            clusters(&[&["ITEMB"], &["ITEMA"], &["ITEMC"]]),
            clusters(&[&["ITEMA"], &["ITEMC"]]),
            vec![1, 2],
        ),
        (
            "several in a row",
            clusters(&[&["ITEMA"], &["ITEMB"], &["ITEMB"], &["ITEMC"]]),
            clusters(&[&["ITEMA"], &["ITEMC"]]),
            vec![0, 3],
        ),
        (
            "after a repeat",
            clusters(&[&["ITEMA"], &["ITEMX"], &["ITEMA"], &["ITEMD"]]),
            clusters(&[&["ITEMA"], &["ITEMA"], &["ITEMD"]]),
            vec![0, 2, 3],
        ),
    ];
    for engine in engines {
        for style in ["apa", "vancouver"] {
            for (name, doc, without, kept) in &docs {
                let run = |c: &[Vec<String>]| {
                    rt.format_document(engine, style, &items, c, CiteOutputFormat::Text)
                        .unwrap_or_else(|e| panic!("{engine:?} {style} {name}: {e:#}"))
                };
                let got = run(doc);
                let want = run(without);
                assert!(!want.1.is_empty(), "{engine:?} {style} {name}: the rest has a bibliography");
                assert_as_if_absent(&format!("{engine:?} {style} {name}"), &got, &want, kept);
            }
        }
    }
}

#[test]
fn an_item_that_goes_missing_leaves_what_the_document_without_it_gives() {
    let (rt, engines) = runtime_and_engines();
    let doc = clusters(&[&["ITEMA"], &["ITEMC"], &["ITEMD"], &["ITEMA", "ITEMC"]]);
    for engine in engines {
        for style in ["apa", "vancouver"] {
            let all = study_items();
            let full = rt
                .format_document(engine, style, &all, &doc, CiteOutputFormat::Text)
                .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
            assert!(full.0.iter().all(|c| !c.is_empty()), "{engine:?} {style}: {:?}", full.0);

            // ITEMC is gone: citation 1 has nothing left and citation 3 only ITEMA
            let left: Vec<Value> = all.iter().filter(|i| i["key"] != "ITEMC").cloned().collect();
            let got = rt
                .format_document(engine, style, &left, &doc, CiteOutputFormat::Text)
                .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
            let want_doc = clusters(&[&["ITEMA"], &["ITEMD"], &["ITEMA"]]);
            let want = rt
                .format_document(engine, style, &all, &want_doc, CiteOutputFormat::Text)
                .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
            assert!(got.0[1].is_empty(), "{engine:?} {style}: {:?}", got.0);
            assert_eq!(got.0[0], want.0[0], "{engine:?} {style}");
            assert_eq!(got.0[2], want.0[1], "{engine:?} {style}");
            assert_eq!(got.0[3], want.0[2], "{engine:?} {style}");
            assert_eq!(got.1, want.1, "{engine:?} {style}: bibliography");
            assert!(!got.1.to_lowercase().contains("charlie"), "{engine:?} {style}: {}", got.1);
        }
    }
}

#[test]
fn a_document_with_no_citations_left_has_no_bibliography() {
    let (rt, engines) = runtime_and_engines();
    let items = study_items();
    for engine in engines {
        for style in ["apa", "vancouver"] {
            let before = rt
                .format_document(
                    engine,
                    style,
                    &items,
                    &clusters(&[&["ITEMA"], &["ITEMC"], &["ITEMD"]]),
                    CiteOutputFormat::Text,
                )
                .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
            assert_eq!(before.0.len(), 3);
            let bib = before.1.to_lowercase();
            assert!(bib.contains("study of alpha") && bib.contains("study of delta"), "{}", before.1);
            let after = rt
                .format_document(engine, style, &items, &[], CiteOutputFormat::Text)
                .unwrap_or_else(|e| panic!("{engine:?} {style}: {e:#}"));
            assert!(after.0.is_empty());
            assert!(after.1.is_empty(), "{engine:?} {style}: no citations, no bibliography entries");
        }
    }
}
