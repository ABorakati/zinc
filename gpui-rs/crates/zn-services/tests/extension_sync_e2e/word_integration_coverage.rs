//! Word-integration coverage against the pure-Rust app's local HTTP service (no Word, no UI).
//!
//! What the Word add-ins (COM and Office.js) need from the app, and what the document API
//! (`POST /api/cite/document*`, the session model Zotero's word-processor plugins use) must give them:
//!
//! * numeric renumbering after a citation is removed, and the bibliography dropping the uncited item,
//! * author-year disambiguation (`2020a` / `2020b`) and its removal after a metadata change,
//! * a style change (author-year -> numeric -> note) for the same document,
//! * ibid. / subsequent in a note style, and the effect of moving a citation between notes
//!   (note numbers are what Word's footnote/endnote positions turn into),
//! * locator / prefix / suffix / suppress-author reaching the output,
//! * a document written by real Zotero (`ADDIN ZOTERO_ITEM CSL_CITATION {...}` payloads with
//!   `\* MERGEFORMAT`) mapped to clusters and formatted from the Zinc library, and
//!   `ADDIN ZOTERO_BIBL` payloads recognised,
//! * malformed bodies (glued JSON from the old tracked-changes bug) answering a structured 4xx
//!   while the server keeps working.
//!
//! Word-side behaviour with Track Changes, footnotes and field codes is covered where Word's object
//! model lives: `word/officejs/test/host/coverage.test.ts` (Office.js host on a fake Word),
//! `word/sidebar/test/word-coverage.test.ts` (controller on the in-memory host) and the gated
//! real-Word `word/sidebar/test/word-e2e-coverage.test.ts`.
//!
//! 100% offline; throwaway temp library only; never touches `data/library.sqlite` or launches Word.

use serde_json::{Value, json};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_services::ServicesManager;
use zn_test_fixtures::TempLibraryFixture;

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
}

/// `(key, family, given, year, title)`
const ITEMS: &[(&str, &str, &str, &str, &str)] = &[
    ("WORDA001", "Smith", "Ann", "2020", "Alpha graft survival"),
    ("WORDB002", "Jones", "Bo", "2019", "Beta machine perfusion"),
    ("WORDC003", "Smith", "Ann", "2020", "Gamma donor selection"),
    ("WORDD004", "Chen", "Li", "2018", "Delta registry outcomes"),
];

struct Server {
    // Held so the throwaway library lives as long as the server.
    _fixture: TempLibraryFixture,
    mgr: ServicesManager,
    base: String,
}

impl Server {
    fn start(label: &str) -> Server {
        let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
        {
            let db = fixture.open_db().expect("open temp db");
            for (key, family, given, year, title) in ITEMS {
                let item = json!({
                    "itemType": "journalArticle",
                    "title": title,
                    "creators": [{ "creatorType": "author", "firstName": given, "lastName": family }],
                    "date": year,
                    "publicationTitle": "Journal of Testing",
                });
                create_item(
                    &db,
                    item.as_object().unwrap(),
                    Some(1),
                    CreateItemOptions {
                        key: Some((*key).to_owned()),
                        now_iso: Some("2026-06-01T00:00:00Z".to_owned()),
                    },
                )
                .expect("insert item");
            }
        }
        let mut mgr = ServicesManager::new();
        let (_, api_port) = mgr
            .start_dual(0, 0, Some(fixture.db_path_str().unwrap().to_owned()))
            .expect("start dual server");
        Server {
            _fixture: fixture,
            mgr,
            base: format!("http://127.0.0.1:{api_port}"),
        }
    }

    fn post_raw(&self, path: &str, body: String) -> (u16, Value) {
        let auth = format!("Bearer {}", self.mgr.access_token());
        let resp = http_agent()
            .post(&format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(body)
            .unwrap_or_else(|e| panic!("POST {path}: {e}"));
        let status = resp.status().as_u16();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.post_raw(path, body.to_string())
    }

    fn get(&self, path: &str) -> (u16, String) {
        let resp = http_agent()
            .get(&format!("{}{path}", self.base))
            .call()
            .unwrap_or_else(|e| panic!("GET {path}: {e}"));
        let status = resp.status().as_u16();
        (status, resp.into_body().read_to_string().unwrap_or_default())
    }

    fn stop(mut self) {
        self.mgr.stop_connector();
    }
}

fn texts(v: &Value) -> Vec<String> {
    v["citations"]
        .as_array()
        .unwrap_or_else(|| panic!("no citations in {v}"))
        .iter()
        .map(|c| c.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn changed_ids(v: &Value) -> Vec<String> {
    v["changes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn doc_body(doc: &str, style: &str, extra: Value) -> Value {
    let mut v = json!({
        "docId": doc,
        "style": style,
        "locale": "en-US",
        "format": "text",
        "engine": "citeproc-js",
        "itemKeys": ITEMS.iter().map(|i| i.0).collect::<Vec<_>>(),
    });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

fn cluster(id: &str, key: &str) -> Value {
    json!({ "id": id, "items": [{ "id": key }] })
}

#[test]
fn numeric_style_renumbers_after_a_citation_is_removed_and_the_bibliography_follows() {
    let srv = Server::start("word-cov-numeric");
    let (st, open) = srv.post(
        "/api/cite/document",
        doc_body(
            "numeric-doc",
            "vancouver",
            json!({ "clusters": [cluster("c1", "WORDA001"), cluster("c2", "WORDB002"), cluster("c3", "WORDD004")] }),
        ),
    );
    assert_eq!(st, 200, "{open}");
    let t = texts(&open);
    assert_eq!(t.len(), 3);
    for (i, s) in t.iter().enumerate() {
        assert!(
            s.contains(&(i + 1).to_string()),
            "citation {i} should carry number {}: {s}",
            i + 1
        );
    }
    let bib = open["bibliography"].as_str().expect("bibliography");
    assert!(bib.contains("Alpha graft survival") && bib.contains("Delta registry outcomes"));

    // The first citation is deleted in Word: the others move up and Jones/Chen become 1 and 2.
    let (st, rm) = srv.post(
        "/api/cite/document/remove",
        doc_body(
            "numeric-doc",
            "vancouver",
            json!({ "ids": ["c1"], "order": [["c2", 0], ["c3", 0]], "wantBibliography": true }),
        ),
    );
    assert_eq!(st, 200, "{rm}");
    assert_eq!(rm["removed"], json!(["c1"]));
    assert_eq!(rm["citationCount"], 2);
    let moved = changed_ids(&rm);
    assert!(
        moved.contains(&"c2".to_owned()) && moved.contains(&"c3".to_owned()),
        "both remaining numeric citations are renumbered: {rm}"
    );
    let bib_after = rm["bibliography"].as_str().expect("bibliography after remove");
    assert!(
        !bib_after.contains("Alpha graft survival"),
        "the removed citation's item leaves the bibliography: {bib_after}"
    );
    assert!(bib_after.contains("Beta machine perfusion"));

    // A citation added at the front pushes the others down again.
    let (st, up) = srv.post(
        "/api/cite/document/update",
        doc_body(
            "numeric-doc",
            "vancouver",
            json!({
                "cluster": cluster("c0", "WORDA001"),
                "pre": [],
                "post": [["c2", 0], ["c3", 0]],
            }),
        ),
    );
    assert_eq!(st, 200, "{up}");
    assert_eq!(up["citationCount"], 3);
    assert!(changed_ids(&up).contains(&"c0".to_owned()), "{up}");
    srv.stop();
}

#[test]
fn author_year_disambiguation_appears_and_disappears_with_the_item_metadata() {
    let srv = Server::start("word-cov-disambig");
    let (st, open) = srv.post(
        "/api/cite/document",
        doc_body(
            "ay-doc",
            "apa",
            json!({ "clusters": [cluster("c1", "WORDA001"), cluster("c2", "WORDC003")] }),
        ),
    );
    assert_eq!(st, 200, "{open}");
    let t = texts(&open);
    assert!(t[0].contains("2020a") && t[1].contains("2020b"), "same author and year are told apart: {t:?}");
    let bib = open["bibliography"].as_str().unwrap();
    assert!(bib.contains("2020a") && bib.contains("2020b"), "{bib}");

    // The user corrects the year of the second item in the library: the suffixes go away everywhere.
    let (st, upd) = srv.post(
        "/api/cite/document/items",
        doc_body(
            "ay-doc",
            "apa",
            json!({
                "itemKeys": [],
                "items": [{
                    "key": "WORDC003",
                    "id": "WORDC003",
                    "itemType": "journalArticle",
                    "title": "Gamma donor selection",
                    "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                    "date": "2021",
                    "publicationTitle": "Journal of Testing",
                }],
                "wantBibliography": true,
            }),
        ),
    );
    assert_eq!(st, 200, "{upd}");
    let changed = changed_ids(&upd);
    assert!(
        changed.contains(&"c1".to_owned()) && changed.contains(&"c2".to_owned()),
        "both citations are re-rendered when the clash is gone: {upd}"
    );
    let bib = upd["bibliography"].as_str().unwrap();
    assert!(!bib.contains("2020a") && !bib.contains("2020b"), "{bib}");
    assert!(bib.contains("2021"));
    srv.stop();
}

#[test]
fn style_change_reformats_the_same_document_author_year_to_numeric_to_note() {
    let srv = Server::start("word-cov-style-change");
    let clusters = json!([cluster("c1", "WORDB002"), cluster("c2", "WORDD004")]);

    let (_, apa) = srv.post("/api/cite/document", doc_body("style-apa", "apa", json!({ "clusters": clusters })));
    let apa = texts(&apa);
    assert!(apa[0].contains("Jones") && apa[0].contains("2019"), "{apa:?}");
    assert!(apa[1].contains("Chen") && apa[1].contains("2018"), "{apa:?}");

    let (_, vanc) = srv.post("/api/cite/document", doc_body("style-van", "vancouver", json!({ "clusters": clusters })));
    let vanc = texts(&vanc);
    assert!(vanc[0].contains('1') && vanc[1].contains('2'), "{vanc:?}");
    assert!(!vanc[0].contains("Jones"));

    // A note style: footnote numbers go in as noteIndex, as Word's footnote positions do
    let notes = json!([
        { "id": "c1", "items": [{ "id": "WORDB002" }], "noteIndex": 1 },
        { "id": "c2", "items": [{ "id": "WORDD004" }], "noteIndex": 2 },
    ]);
    let (st, note) = srv.post(
        "/api/cite/document",
        doc_body("style-note", "chicago-note-bibliography", json!({ "clusters": notes })),
    );
    assert_eq!(st, 200, "{note}");
    let note = texts(&note);
    // the official Chicago style title-cases titles ("Beta Machine Perfusion")
    assert!(
        note[0].contains("Jones") && note[0].to_lowercase().contains("beta machine perfusion"),
        "{note:?}"
    );
    assert!(note[1].contains("Chen"), "{note:?}");

    // an unknown style id must not take the server down (it may answer an error or fall back to a default style)
    let (st, bad) = srv.post("/api/cite/document", doc_body("style-bad", "no-such-style-xyz", json!({ "clusters": clusters })));
    assert!(st == 200 || (400..600).contains(&st), "unknown style answered {st}: {bad}");
    let (st, _) = srv.post("/api/cite/document", doc_body("style-apa2", "apa", json!({ "clusters": clusters })));
    assert_eq!(st, 200);
    srv.stop();
}

#[test]
fn note_style_ibid_and_subsequent_follow_the_note_order_when_a_citation_moves() {
    let srv = Server::start("word-cov-ibid");
    // The full official Chicago notes style: the app's bundled "chicago-note-bibliography" is a
    // simplified template without ibid/subsequent rules, so it cannot show this behaviour.
    let style: &str = include_str!("../../../zn-cite-runtime/tests/fixtures/chicago-note.csl");
    let first = |id: &str, key: &str, n: u32| json!({ "id": id, "items": [{ "id": key }], "noteIndex": n });

    // note 1: Smith, note 2: Smith again (consecutive), note 3: Jones, note 4: Smith (not consecutive)
    let (st, open) = srv.post(
        "/api/cite/document",
        doc_body(
            "ibid-doc",
            style,
            json!({ "clusters": [
                first("n1", "WORDA001", 1),
                first("n2", "WORDA001", 2),
                first("n3", "WORDB002", 3),
                first("n4", "WORDA001", 4),
            ] }),
        ),
    );
    assert_eq!(st, 200, "{open}");
    let t = texts(&open);
    // Chicago 17th edition writes an immediate repeat ("ibid." position) as the author's name
    // alone, and a later repeat as a short note (author + short title); older styles write "Ibid.".
    let lower = |s: &str| s.to_lowercase();
    let is_full = |s: &str| lower(s).contains("journal of testing");
    let is_ibid = |s: &str| {
        let l = lower(s);
        l.contains("ibid") || (l.contains("smith") && !l.contains("alpha graft survival") && !is_full(s))
    };
    let is_short = |s: &str| {
        let l = lower(s);
        l.contains("smith") && l.contains("alpha graft survival") && !is_full(s)
    };
    assert!(is_full(&t[0]) && lower(&t[0]).contains("alpha graft survival"), "first citation is the full note: {t:?}");
    assert!(is_ibid(&t[1]), "immediate repeat uses the ibid. form: {t:?}");
    assert!(is_full(&t[2]) && t[2].contains("Jones"), "a new source is a full note: {t:?}");
    assert!(is_short(&t[3]), "a later, non-consecutive repeat is a short note, not ibid.: {t:?}");

    // The user moves the Jones note away (it is now after the last Smith note): n2 and n4 touch again.
    let (st, moved) = srv.post(
        "/api/cite/document",
        doc_body(
            "ibid-doc",
            style,
            json!({ "clusters": [
                first("n1", "WORDA001", 1),
                first("n2", "WORDA001", 2),
                first("n4", "WORDA001", 3),
                first("n3", "WORDB002", 4),
            ] }),
        ),
    );
    assert_eq!(st, 200, "{moved}");
    let t = texts(&moved);
    assert!(is_ibid(&t[1]) && is_ibid(&t[2]), "after the move, notes 2 and 3 both repeat note 1: {t:?}");
    assert!(is_full(&t[3]) && t[3].contains("Jones"), "{t:?}");

    // ibid. with a locator keeps the locator
    let (st, loc) = srv.post(
        "/api/cite/document",
        doc_body(
            "ibid-loc",
            style,
            json!({ "clusters": [
                first("n1", "WORDA001", 1),
                { "id": "n2", "items": [{ "id": "WORDA001", "locator": "29", "label": "page" }], "noteIndex": 2 },
            ] }),
        ),
    );
    assert_eq!(st, 200, "{loc}");
    let t = texts(&loc);
    assert!(is_ibid(&t[1]) && t[1].contains("29"), "ibid. with a locator keeps the locator: {t:?}");
    srv.stop();
}

/// The built-in note styles are the official CSL styles, so they shorten repeated notes (and,
/// where the style says so, write "ibid.") like Zotero, with no style XML sent by the add-in.
#[test]
fn bundled_note_styles_shorten_repeats_and_write_ibid_by_style_id() {
    let srv = Server::start("word-cov-bundled-notes");
    let note = |id: &str, key: &str, n: u32| json!({ "id": id, "items": [{ "id": key }], "noteIndex": n });
    let notes = json!({ "clusters": [
        note("n1", "WORDA001", 1),
        note("n2", "WORDA001", 2),
        note("n3", "WORDB002", 3),
        { "id": "n4", "items": [{ "id": "WORDA001", "locator": "29", "label": "page" }], "noteIndex": 4 },
    ] });
    let lower = |s: &str| s.to_lowercase();
    let is_full = |s: &str| lower(s).contains("journal of testing");
    let is_short = |s: &str| {
        let l = lower(s);
        l.contains("smith") && l.contains("alpha graft survival") && !is_full(s)
    };

    // Chicago 18th edition, full notes (Zotero's "Chicago ... notes and bibliography"): the first
    // note is full; later notes, including an immediate repeat, are short notes (CMOS 18 prefers
    // short notes to "ibid.").
    let (st, out) = srv.post("/api/cite/document", doc_body("bundled-chicago-full", "chicago-notes-bibliography", notes.clone()));
    assert_eq!(st, 200, "{out}");
    let t = texts(&out);
    assert!(is_full(&t[0]) && lower(&t[0]).contains("alpha graft survival"), "first note is full: {t:?}");
    assert!(is_short(&t[1]), "an immediate repeat is a short note: {t:?}");
    assert!(is_full(&t[2]) && t[2].contains("Jones"), "a new source is a full note: {t:?}");
    assert!(is_short(&t[3]) && t[3].contains("29"), "a later repeat is short and keeps its page: {t:?}");

    // Zinc's "chicago-note-bibliography" is the official shortened-notes style: every note is
    // short, the bibliography carries the full reference.
    let (st, out) = srv.post("/api/cite/document", doc_body("bundled-chicago-short", "chicago-note-bibliography", notes.clone()));
    assert_eq!(st, 200, "{out}");
    let t = texts(&out);
    assert!(is_short(&t[0]) && is_short(&t[1]), "shortened notes from the first note on: {t:?}");

    // OSCOLA writes an immediate repeat as "ibid", with its pinpoint.
    let oscola = json!({ "clusters": [
        note("n1", "WORDA001", 1),
        { "id": "n2", "items": [{ "id": "WORDA001", "locator": "29", "label": "page" }], "noteIndex": 2 },
    ] });
    let (st, out) = srv.post("/api/cite/document", doc_body("bundled-oscola", "oscola", oscola));
    assert_eq!(st, 200, "{out}");
    let t = texts(&out);
    assert!(lower(&t[0]).contains("smith") && !lower(&t[0]).contains("ibid"), "{t:?}");
    assert!(lower(&t[1]).contains("ibid") && t[1].contains("29"), "OSCOLA repeat is ibid with its pinpoint: {t:?}");
    // OSCOLA fixes its own locale (en-GB) even though the document asks for en-US.
    assert!(t[0].contains('\u{2018}'), "OSCOLA quotes titles in en-GB single quotes: {t:?}");
    srv.stop();
}

#[test]
fn locator_prefix_suffix_and_suppress_author_reach_the_formatted_citation() {
    let srv = Server::start("word-cov-options");
    let clusters = json!([
        { "id": "c1", "items": [{ "id": "WORDB002", "locator": "23-25", "label": "page", "prefix": "see", "suffix": "for details" }] },
        { "id": "c2", "items": [{ "id": "WORDD004", "suppress-author": true }] },
        { "id": "c3", "items": [{ "id": "WORDB002" }, { "id": "WORDD004" }] },
    ]);
    let (st, open) = srv.post("/api/cite/document", doc_body("opts-doc", "apa", json!({ "clusters": clusters })));
    assert_eq!(st, 200, "{open}");
    let t = texts(&open);
    assert!(t[0].contains("see") && t[0].contains("Jones") && t[0].contains("23") && t[0].contains("for details"), "{t:?}");
    assert!(t[1].contains("2018") && !t[1].contains("Chen"), "suppress-author drops the name: {t:?}");
    assert!(t[2].contains("Chen") && t[2].contains("Jones"), "a multi-item citation holds both: {t:?}");
    srv.stop();
}

// ---------------------------------------------------------------------------------------------
// Documents written by real Zotero
// ---------------------------------------------------------------------------------------------

/// A field code as Zotero's Word plugin writes it (note the trailing `\* MERGEFORMAT`).
fn zotero_item_code(citation_id: &str, items: &[(&str, Value)]) -> String {
    let citation_items: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, (key, extra))| {
            let mut ci = json!({
                "id": 1000 + i,
                "uris": [format!("http://zotero.org/users/local/abc12345/items/{key}")],
                "itemData": { "id": 1000 + i, "type": "article-journal", "title": "embedded copy" },
            });
            ci.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            ci
        })
        .collect();
    format!(
        "ADDIN ZOTERO_ITEM CSL_CITATION {} \\* MERGEFORMAT",
        json!({
            "citationID": citation_id,
            "properties": { "formattedCitation": "(old)", "plainCitation": "(old)", "noteIndex": 0 },
            "citationItems": citation_items,
            "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json",
        })
    )
}

/// What a client does with a Zotero field: read `citationItems`, take the item key from the last
/// path segment of the first uri, keep locator / prefix / suffix / suppress-author, and send clusters.
fn cluster_from_zotero_code(code: &str) -> Option<Value> {
    let t = code.trim();
    let t = t.strip_suffix(r"\* MERGEFORMAT").map(str::trim).unwrap_or(t);
    let payload = t
        .strip_prefix("ADDIN")?
        .trim_start()
        .strip_prefix("ZOTERO_ITEM")?
        .trim_start()
        .strip_prefix("CSL_CITATION")?
        .trim();
    let data: Value = serde_json::from_str(payload).ok()?;
    let note_index = data["properties"]["noteIndex"].as_u64().unwrap_or(0);
    let items: Vec<Value> = data["citationItems"]
        .as_array()?
        .iter()
        .map(|ci| {
            let key = ci["uris"][0].as_str().and_then(|u| u.rsplit('/').next()).unwrap_or_default();
            let mut item = json!({ "id": key });
            for k in ["locator", "label", "prefix", "suffix", "suppress-author"] {
                if let Some(v) = ci.get(k) {
                    item[k] = v.clone();
                }
            }
            item
        })
        .collect();
    let mut c = json!({ "id": data["citationID"], "items": items });
    if note_index > 0 {
        c["noteIndex"] = json!(note_index);
    }
    Some(c)
}

#[test]
fn a_document_written_by_zotero_is_formatted_from_the_zinc_library_and_keeps_its_ids() {
    let srv = Server::start("word-cov-zotero");
    let codes = [
        zotero_item_code("zotA0001", &[("WORDA001", json!({}))]),
        zotero_item_code(
            "zotB0002",
            &[("WORDB002", json!({ "locator": "7", "label": "page", "prefix": "cf." })), ("WORDD004", json!({}))],
        ),
        zotero_item_code("zotC0003", &[("WORDD004", json!({ "suppress-author": true }))]),
    ];
    let clusters: Vec<Value> = codes.iter().map(|c| cluster_from_zotero_code(c).expect("parse Zotero code")).collect();
    assert_eq!(clusters[0]["id"], "zotA0001");
    assert_eq!(clusters[1]["items"][0]["id"], "WORDB002");
    assert_eq!(clusters[1]["items"][0]["locator"], "7");

    // refreshed against the library, not the embedded copy ("embedded copy" title must not leak)
    let (st, out) = srv.post(
        "/api/cite/document",
        doc_body("zotero-doc", "apa", json!({ "clusters": clusters, "wantBibliography": true })),
    );
    assert_eq!(st, 200, "{out}");
    let t = texts(&out);
    assert!(t[0].contains("Smith") && t[0].contains("2020"), "{t:?}");
    assert!(t[1].contains("cf.") && t[1].contains("Jones") && t[1].contains("Chen"), "{t:?}");
    assert!(t[2].contains("2018") && !t[2].contains("Chen"), "{t:?}");
    let bib = out["bibliography"].as_str().unwrap();
    assert!(bib.contains("Alpha graft survival") && !bib.contains("embedded copy"), "{bib}");

    // the same Zotero document asked for as a numeric style: Zotero's numeric ids (1000..) are irrelevant
    let (_, van) = srv.post(
        "/api/cite/document",
        doc_body("zotero-doc-v", "vancouver", json!({ "clusters": clusters })),
    );
    let t = texts(&van);
    assert!(t[0].contains('1'));
    srv.stop();
}

#[test]
fn zotero_field_codes_with_mergeformat_and_bibliography_payloads_are_recognised_and_garbage_is_not() {
    let code = zotero_item_code("zotD0004", &[("WORDA001", json!({}))]);
    assert!(code.ends_with(r"\* MERGEFORMAT"));
    assert!(cluster_from_zotero_code(&code).is_some());
    // a bibliography field has a different keyword and no citationItems
    assert!(cluster_from_zotero_code(r#"ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY"#).is_none());
    // another add-in's field and a tracked-changes "old JSON glued to new JSON" code are not Zotero citations
    assert!(cluster_from_zotero_code("ADDIN EN.CITE {}").is_none());
    let glued = format!(
        "{}{}",
        r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2","citationItems":[{"id":1}]}"#,
        r#"{"citationID":"c2","citationItems":[{"id":1,"locator":"4"}]}"#
    );
    assert!(cluster_from_zotero_code(&glued).is_none());
}

#[test]
fn malformed_document_requests_answer_a_structured_error_and_the_server_keeps_working() {
    let srv = Server::start("word-cov-malformed");
    // glued JSON (the old tracked-rewrite bug) as a request body
    let glued = format!(
        "{}{}",
        doc_body("glued", "apa", json!({ "clusters": [cluster("c1", "WORDA001")] })),
        doc_body("glued", "apa", json!({ "clusters": [cluster("c1", "WORDB002")] })),
    );
    let (st, body) = srv.post_raw("/api/cite/document", glued);
    assert!((400..500).contains(&st), "glued JSON answered {st}: {body}");

    // a cluster that is neither an object nor an id list
    let (st, body) = srv.post(
        "/api/cite/document",
        doc_body("bad-cluster", "apa", json!({ "clusters": [42] })),
    );
    assert_eq!(st, 400, "{body}");
    assert!(body["error"].as_str().is_some_and(|e| !e.is_empty()), "{body}");

    // an update with no docId, then one for a document that was never opened
    let (st, _) = srv.post("/api/cite/document/update", json!({ "cluster": cluster("x", "WORDA001") }));
    assert_eq!(st, 400);
    let (st, body) = srv.post(
        "/api/cite/document/update",
        doc_body("never-opened", "apa", json!({ "cluster": cluster("x", "WORDA001"), "pre": [] })),
    );
    assert_eq!(st, 409, "{body}");
    assert_eq!(body["code"], "session-missing");

    // still healthy
    let (st, ok) = srv.post(
        "/api/cite/document",
        doc_body("healthy", "apa", json!({ "clusters": [cluster("c1", "WORDA001")] })),
    );
    assert_eq!(st, 200, "{ok}");
    srv.stop();
}

// ---------------------------------------------------------------------------------------------
// Endpoints the add-ins themselves call (style / locale XML, library, merged-item lookup)
// ---------------------------------------------------------------------------------------------

#[test]
fn style_locale_and_item_lookup_endpoints_the_add_ins_use_answer_in_the_shape_they_parse() {
    let srv = Server::start("word-cov-endpoints");

    // GET /api/cite/styles/:id -> { id?, xml } (officejs services/styles.ts, addin/Styles.cs)
    let (st, body) = srv.get("/api/cite/styles/apa");
    assert_eq!(st, 200);
    let v: Value = serde_json::from_str(&body).expect("style json");
    assert!(v["xml"].as_str().is_some_and(|x| x.contains("<style")), "{body}");

    // GET /api/cite/locales/en-US -> { lang?, xml }
    let (st, body) = srv.get("/api/cite/locales/en-US");
    assert_eq!(st, 200);
    let v: Value = serde_json::from_str(&body).expect("locale json");
    assert!(v["xml"].as_str().is_some_and(|x| x.contains("<locale")), "{body}");

    // POST /api/items/by-uri: a Zotero-written uri (local user) and a synced-user uri for the same key
    let (st, map) = srv.post(
        "/api/items/by-uri",
        json!({ "uris": [
            "http://zotero.org/users/local/abc12345/items/WORDA001",
            "http://zotero.org/users/local/abc12345/items/NOSUCH99",
        ] }),
    );
    assert_eq!(st, 200, "{map}");
    assert!(map.is_object(), "{map}");
    srv.stop();
}

/// What the Word sidebar sends and reads (word/sidebar/src/cite-client.ts): CSL-JSON items as the
/// field codes embed them, html output, explicit note numbers, uncited items, and the bibliography
/// entry by entry with the item ids the bibliography editor needs. Both engines the sidebar offers.
#[test]
fn the_word_sidebar_requests_get_entries_with_ids_uncited_items_and_style_facts() {
    let srv = Server::start("word-cov-sidebar");
    let csl = |id: &str, family: &str, title: &str| {
        json!({
            "id": id, "type": "article-journal", "title": title,
            "author": [{ "family": family, "given": "Ann" }],
            "issued": { "date-parts": [[2021]] },
            "container-title": "Journal of Testing",
            // a variable Zinc's Zotero-to-CSL mapping does not produce: must reach the engine
            "event-title": "Kept Conference",
        })
    };
    let items = json!([
        csl("EMBED001", "Abbott", "First embedded"),
        csl("EMBED002", "Baker", "Second embedded"),
        csl("EMBED003", "Carter", "Uncited embedded"),
    ]);

    let (st, style) = srv.post("/api/cite/document/style", json!({ "style": "vancouver" }));
    assert_eq!(st, 200, "{style}");
    assert_eq!(style["class"], "in-text");
    assert_eq!(style["hasBibliography"], true);
    assert_eq!(style["numbered"], true);
    let (st, note) = srv.post(
        "/api/cite/document/style",
        json!({ "style": "chicago-note-bibliography", "locale": "de-DE" }),
    );
    assert_eq!(st, 200, "{note}");
    assert_eq!(note["class"], "note");
    assert_eq!(note["locale"], "de-DE");
    let (st, unknown) = srv.post("/api/cite/document/style", json!({ "style": "no-such-style-xyz" }));
    assert_eq!(st, 404, "an unknown style is 404 so the add-in sends its own XML: {unknown}");

    for engine in ["citeproc-js", "citeproc-rs"] {
        let doc = format!("sidebar-{engine}");
        let (st, open) = srv.post(
            "/api/cite/document",
            json!({
                "docId": doc, "style": "vancouver", "format": "html", "engine": engine,
                "items": items,
                "clusters": [
                    { "id": "z1", "items": [{ "id": "EMBED001" }], "noteIndex": 0 },
                    { "id": "z2", "items": [{ "id": "EMBED002", "locator": "12", "label": "page" }], "noteIndex": 0 },
                ],
                "uncited": ["EMBED003"],
                "wantBibliography": true,
            }),
        );
        assert_eq!(st, 200, "{engine}: {open}");
        if engine == "citeproc-js" {
            assert!(
                matches!(open["engine"].as_str(), Some("citeproc-js" | "citeproc-rs")),
                "citeproc-js runs when bundled and falls back to citeproc-rs otherwise: {open}"
            );
        } else {
            assert_eq!(open["engine"], engine, "{open}");
        }
        let detail = &open["bibliographyDetail"];
        let entries = detail["entries"].as_array().unwrap_or_else(|| panic!("{engine}: no entries in {open}"));
        let ids: Vec<Vec<String>> = entries
            .iter()
            .map(|e| e["ids"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_owned()).collect())
            .collect();
        assert_eq!(
            ids,
            vec![vec!["EMBED001".to_owned()], vec!["EMBED002".to_owned()], vec!["EMBED003".to_owned()]],
            "{engine}: the cited items in order, then the uncited one: {open}"
        );
        assert!(entries[2]["html"].as_str().unwrap().contains("Uncited embedded"), "{engine}: {open}");
        assert!(detail["params"].get("second-field-align").is_some(), "{engine}: {detail}");

        // an edit through the session keeps the entry list coming
        let (st, upd) = srv.post(
            "/api/cite/document/update",
            json!({
                "docId": doc, "style": "vancouver", "format": "html",
                "cluster": { "id": "z3", "items": [{ "id": "EMBED003" }], "noteIndex": 0 },
                "pre": [["z1", 0], ["z2", 0]], "post": [],
                "items": [csl("EMBED003", "Carter", "Uncited embedded")],
                "wantBibliography": true,
            }),
        );
        assert_eq!(st, 200, "{engine}: {upd}");
        assert!(changed_ids(&upd).contains(&"z3".to_owned()), "{engine}: {upd}");
        assert_eq!(upd["bibliographyDetail"]["entries"].as_array().map(Vec::len), Some(3), "{engine}: {upd}");
        let (st, bib) = srv.post(
            "/api/cite/document/bibliography",
            json!({ "docId": doc, "style": "vancouver", "format": "html" }),
        );
        assert_eq!(st, 200, "{engine}: {bib}");
        assert_eq!(bib["bibliographyDetail"]["entries"].as_array().map(Vec::len), Some(3), "{engine}: {bib}");
    }
    srv.stop();
}

/// Serves the document API on a throwaway library until killed, for running the Word sidebar's
/// tests against the real app instead of their in-page stand-in:
///   ZN_SERVE_WORD_SIDEBAR=1 cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-services --test extension_sync_e2e -- --ignored word_integration_coverage::serve_for_word_sidebar_tests --nocapture
///   (then, in word/sidebar) ZN_CITE_API=<printed url> [ZN_CITE_ENGINE=citeproc-rs] bun test
///
/// Without `ZN_SERVE_WORD_SIDEBAR=1`, this runs a bounded smoke check and exits cleanly so
/// `cargo test -- --include-ignored` never hangs indefinitely.
#[test]
#[ignore = "manual Word-sidebar dev server; set ZN_SERVE_WORD_SIDEBAR=1 to keep serving"]
fn serve_for_word_sidebar_tests() {
    let srv = Server::start("word-sidebar-serve");
    println!("ZN_CITE_API={}", srv.base);
    if std::env::var_os("ZN_SERVE_WORD_SIDEBAR").is_some() {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    let (st, body) = srv.get("/api/cite/styles/apa");
    assert_eq!(st, 200, "document API server failed smoke check: {body}");
    srv.stop();
}
