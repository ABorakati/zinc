//! APA and styles like it begin subtitles with a capital, as in Zotero. Other styles do not.
#![cfg(not(target_arch = "wasm32"))]

use serde_json::{Value, json};
use zn_cite_format::{CiteCluster, CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::{CiteRuntime, CiteSessionKey};

const PLAIN: &str = "Sleep and memory: a five-year study";
const CAPITAL: &str = "Sleep and memory: A five-year study";

fn article(key: &str, title: &str) -> Value {
    json!({"key": key, "itemType": "journalArticle", "title": title, "date": "2020",
        "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Quarles"}],
        "publicationTitle": "Acta - series two", "journalAbbreviation": "Act. B", "volume": "7"})
}

fn engines(runtime: &CiteRuntime) -> Vec<CiteRuntimeEngine> {
    let mut engines = vec![CiteRuntimeEngine::CiteprocRs, CiteRuntimeEngine::Hayagriva];
    if runtime.citeproc_available() {
        engines.push(CiteRuntimeEngine::CiteprocJs);
    } else {
        eprintln!("citeproc-js is not installed: not checked");
    }
    engines
}

fn dependent(id: &str, parent: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><style xmlns="http://purl.org/net/xbiblio/csl" version="1.0"><info><title>Journal</title>
        <id>http://www.zotero.org/styles/{id}</id>
        <link href="http://www.zotero.org/styles/{parent}" rel="independent-parent"/></info></style>"#
    )
}

#[test]
fn every_formatter_follows_the_name_of_the_style_or_of_its_parent() {
    let runtime = CiteRuntime::new();
    let items = [article("AAAAAAA2", PLAIN)];
    for engine in engines(&runtime) {
        for (style, title) in [
            ("apa", CAPITAL),
            (&dependent("some-journal", "apa"), CAPITAL),
            (&dependent("academy-of-management-journal", "vancouver"), CAPITAL),
            ("vancouver", PLAIN),
            (&dependent("some-journal", "vancouver"), PLAIN),
            ("chicago-author-date", "Sleep and Memory: A Five-Year Study"),
        ] {
            for numbers in [true, false] {
                let made = runtime
                    .format_references(engine, style, &items, CiteOutputFormat::Text, numbers)
                    .expect("format");
                assert_eq!(made.engine_used, engine);
                assert!(made.bibliography.contains(title), "{engine:?} {style}: {}", made.bibliography);
            }
        }
    }
    // The library item itself stays as it was.
    assert_eq!(items[0]["title"], PLAIN);
}

#[test]
fn a_journal_in_title_case_keeps_its_name() {
    let runtime = CiteRuntime::new();
    for engine in engines(&runtime) {
        let list = runtime
            .format_items(engine, "apa", &[article("AAAAAAA2", PLAIN)], CiteOutputFormat::Text)
            .expect("format")
            .bibliography;
        // As in Zotero: no long dash, and not the abbreviation.
        assert!(list.contains("Acta - Series Two, 7"), "{engine:?}: {list}");
    }
}

#[test]
fn an_open_document_keeps_the_capitals_through_edits() {
    let runtime = CiteRuntime::new();
    for engine in engines(&runtime) {
        for (style, title, new_title) in [
            ("apa", CAPITAL, "Quiet rooms: The second part"),
            ("vancouver", PLAIN, "Quiet rooms: the second part"),
        ] {
            let key = CiteSessionKey::new("doc", style, None, CiteOutputFormat::Text);
            let cluster = |id: &str, item: &str| CiteCluster::from_ids(id, &[item.to_owned()]);
            let first = cluster("c1", "AAAAAAA2");
            let open = runtime
                .session_open(&key, engine, &[article("AAAAAAA2", PLAIN)], &[first], &[], true)
                .expect("open");
            assert!(open.bibliography.unwrap_or_default().contains(title), "{engine:?} {style}");

            let added = [article("AAAAAAA3", "Quiet houses")];
            runtime
                .session_update_citation(&key, &cluster("c2", "AAAAAAA3"), &[("c1".to_owned(), 0)], &[], &added, true)
                .expect("add");
            let edited = [article("AAAAAAA3", "Quiet rooms: the second part")];
            let list = runtime
                .session_update_items(&key, &edited, true)
                .expect("edit")
                .bibliography
                .unwrap_or_default();
            assert!(list.contains(title) && list.contains(new_title), "{engine:?} {style}: {list}");
        }
    }
}
