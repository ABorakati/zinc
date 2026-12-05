//! Rust twins of `core/test/cite/{format-multi,hayagriva,docformat-unresolved,format}.test.ts`
//! (the parts that run on the pure-Rust Hayagriva backend through its JSON entry points).
//!
//! The style fixtures are copies of the TypeScript ones (`tests/fixtures/`).
//!
//! Not ported, because `zn-cite` has no equivalent: bibliography edits (omitted/custom entries),
//! the twips conversion of the bibliography style (`bibliographyStyleFormat`), a kept document engine
//! (`formatDocument` after `format`: `format_doc` is stateless) and the HTTP routes/settings.

use serde_json::{Value, json};
use zn_cite::{
    hayagriva_clear_cache, hayagriva_format_doc_json, hayagriva_format_json, hayagriva_preview_json,
};

const APA: &str = include_str!("fixtures/apa.csl");
const VANCOUVER: &str = include_str!("fixtures/vancouver.csl");
const LOCALE_EN_US: &str = include_str!("fixtures/locales-en-US.xml");

/// A note style: full form first, "ibid" / "supra" afterwards, a year suffix to tell same-year works apart.
const MINI_NOTE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info><title>Mini Note</title><id>http://www.zotero.org/styles/mini-note</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation disambiguate-add-year-suffix="true" disambiguate-add-names="true">
    <layout delimiter="; " suffix=".">
      <choose>
        <if position="ibid-with-locator"><text term="ibid"/></if>
        <else-if position="ibid"><text term="ibid"/></else-if>
        <else-if position="subsequent"><names variable="author"><name form="short"/></names><text value=", supra"/></else-if>
        <else>
          <names variable="author"><name/></names>
          <text variable="title" font-style="italic" prefix=", "/>
          <date variable="issued" prefix=" (" suffix=")"><date-part name="year"/></date>
        </else>
      </choose>
    </layout>
  </citation>
  <bibliography><sort><key variable="author"/></sort><layout><names variable="author"><name/></names><text variable="title" prefix=". " font-style="italic"/></layout></bibliography>
</style>"#;

/// A style with no `<bibliography>`: citation mode works, bibliography mode is a 422.
const NO_BIB: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Citation Only</title><id>http://www.zotero.org/styles/no-bib</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout prefix="(" suffix=")" delimiter="; ">
      <names variable="author"><name form="short"/></names>
      <date variable="issued" prefix=", "><date-part name="year"/></date>
    </layout>
  </citation>
</style>"#;

fn editable_style(prefix: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Editable Style</title><id>http://www.zotero.org/styles/editable</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout prefix="[" suffix="]">
      <names variable="author"><name form="short"/></names>
    </layout>
  </citation>
  <bibliography>
    <layout>
      <text value="{prefix}: "/>
      <names variable="author"><name form="short"/></names>
      <text variable="title" prefix=" - "/>
    </layout>
  </bibliography>
</style>"#
    )
}

fn style_xml(name: &str) -> &'static str {
    match name {
        "apa" => APA,
        "vancouver" => VANCOUVER,
        "mini-note" => MINI_NOTE,
        other => panic!("unknown test style {other}"),
    }
}

// ---------------------------------------------------------------- items (CSL-JSON)

fn journal() -> Value {
    json!({
        "id": "JOURNAL1",
        "type": "article-journal",
        "title": "Enhanced recovery after surgery in liver transplantation",
        "author": [
            { "family": "Smith", "given": "Jane" },
            { "family": "Jones", "given": "Alan B" }
        ],
        "container-title": "New England Journal of Medicine",
        "container-title-short": "N Engl J Med",
        "volume": "382",
        "issue": "5",
        "page": "123-130",
        "issued": { "date-parts": [[2020, 3, 15]] },
        "DOI": "10.1000/xyz123"
    })
}

fn book() -> Value {
    json!({
        "id": "BOOK0001",
        "type": "book",
        "title": "Principles of Surgery",
        "author": [{ "family": "Schwartz", "given": "Seymour" }],
        "publisher": "McGraw-Hill",
        "publisher-place": "New York",
        "issued": { "date-parts": [[2019]] },
        "edition": "11"
    })
}

fn chapter() -> Value {
    json!({
        "id": "CHAPT001",
        "type": "chapter",
        "title": "Cellular pathways in oncology",
        "author": [{ "family": "Patel", "given": "Priya" }],
        "editor": [{ "family": "Miller", "given": "David" }],
        "container-title": "Modern Molecular Biology",
        "publisher": "Oxford University Press",
        "publisher-place": "Oxford",
        "page": "45-78",
        "issued": { "date-parts": [[2021]] }
    })
}

/// `item("ITEM0001", "Smith", "Alpha & omega: <i>first</i> results", 2020)`: markup and an ampersand in the data.
fn markup_item(id: &str, family: &str, title: &str, year: i32) -> Value {
    json!({
        "id": id,
        "type": "article-journal",
        "title": title,
        "author": [{ "family": family, "given": "Anna" }],
        "container-title": "Journal of <i>Tests</i> & Trials",
        "volume": "4",
        "page": "10-19",
        "issued": { "date-parts": [[year]] }
    })
}

/// A short article used by the unresolved-citation tests.
fn study(id: &str, family: &str, year: i32) -> Value {
    json!({
        "id": id,
        "type": "article-journal",
        "title": format!("Study of {}", id.to_lowercase()),
        "author": [{ "family": family, "given": "Anna" }],
        "container-title": "Journal of Tests",
        "volume": "3",
        "page": "1-9",
        "issued": { "date-parts": [[year]] }
    })
}

// ---------------------------------------------------------------- calls

fn format_items(style_xml: &str, mode: &str, formats: &[&str], items: &[Value]) -> Value {
    let req = json!({
        "styleXml": style_xml,
        "locales": { "en-US": LOCALE_EN_US },
        "lang": "en-US",
        "items": items,
        "mode": mode,
        "formats": formats
    });
    let out = hayagriva_format_json(&req.to_string()).unwrap_or_else(|e| panic!("format {mode}: {e:?}"));
    serde_json::from_str(&out).expect("format response is JSON")
}

fn format_doc(style_xml: &str, citations: Value, items: Value, uncited: &[&str], want_bibliography: bool) -> Value {
    let req = json!({
        "styleXml": style_xml,
        "locales": { "en-US": LOCALE_EN_US },
        "lang": "en-US",
        "citations": citations,
        "items": items,
        "uncited": uncited,
        "wantBibliography": want_bibliography
    });
    let out = hayagriva_format_doc_json(&req.to_string()).unwrap_or_else(|e| panic!("format_doc: {e:?}"));
    serde_json::from_str(&out).expect("format_doc response is JSON")
}

fn preview(style_xml: &str, items: &[Value]) -> Value {
    let req = json!({
        "styleXml": style_xml,
        "locales": { "en-US": LOCALE_EN_US },
        "lang": "en-US",
        "items": items
    });
    let out = hayagriva_preview_json(&req.to_string()).unwrap_or_else(|e| panic!("preview: {e:?}"));
    serde_json::from_str(&out).expect("preview response is JSON")
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("expected a string, got {v}"))
}

// ---------------------------------------------------------------- format-multi.test.ts

#[test]
fn several_formats_give_for_each_format_what_asking_for_it_alone_gives() {
    let items = [
        markup_item("ITEM0001", "Smith", "Alpha & omega: <i>first</i> results", 2020),
        markup_item("ITEM0002", "Smith", "Beta results", 2020),
        markup_item("ITEM0003", "Jones", "Gamma results", 2019),
        markup_item("ITEM0004", "Patel", "Delta results", 2018),
    ];
    let all = ["html", "text", "rtf"];
    for style in ["apa", "vancouver", "mini-note"] {
        for mode in ["bibliography", "citation"] {
            let together = format_items(style_xml(style), mode, &all, &items);
            for f in all {
                assert!(together.get(f).is_some(), "{style} {mode}: {f} missing");
                let alone = format_items(style_xml(style), mode, &[f], &items);
                assert_eq!(together[f], alone[f], "{style} {mode}: {f} together vs alone");
            }
            // a different order of the same formats changes nothing
            let mut reversed_formats = all;
            reversed_formats.reverse();
            let reversed = format_items(style_xml(style), mode, &reversed_formats, &items);
            for f in all {
                assert_eq!(reversed[f], together[f], "{style} {mode}: {f} reversed order");
            }
            // the formats really differ (so the comparisons above are not trivially equal)
            if mode == "bibliography" {
                assert_ne!(together["html"], together["text"], "{style}: html equals text");
                assert_ne!(together["rtf"], together["html"], "{style}: rtf equals html");
            }
        }
    }
}

// ---------------------------------------------------------------- hayagriva.test.ts

#[test]
fn note_style_preview_gives_ibid_and_subsequent_forms() {
    let a = json!({
        "id": "NOTE0001",
        "type": "article-journal",
        "title": "First study on note citations",
        "author": [{ "family": "Smith", "given": "Anna" }],
        "issued": { "date-parts": [[2020]] }
    });
    let b = json!({
        "id": "NOTE0002",
        "type": "book",
        "title": "Second monograph",
        "author": [{ "family": "Jones", "given": "Ben" }],
        "issued": { "date-parts": [[2019]] }
    });
    let pv = preview(MINI_NOTE, &[a.clone(), a.clone(), b, a]);
    assert_eq!(pv["note"], true);
    let cites: Vec<&str> = pv["citations"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(cites.len(), 4, "{cites:?}");
    assert!(
        cites[0].contains("Smith") && cites[0].contains("First study on note citations") && cites[0].contains("2020"),
        "{}",
        cites[0]
    );
    assert!(cites[1].to_lowercase().contains("ibid"), "{}", cites[1]);
    assert!(
        cites[2].contains("Jones") && cites[2].contains("Second monograph"),
        "{}",
        cites[2]
    );
    assert!(cites[3].contains("Smith") && cites[3].contains("supra"), "{}", cites[3]);
    let bib = s(&pv["bibliography"]);
    assert!(bib.contains("csl-entry") && bib.contains("Smith") && bib.contains("Jones"), "{bib}");
}

#[test]
fn same_author_and_year_is_disambiguated_without_stale_state_between_calls() {
    hayagriva_clear_cache();
    let work1 = json!({
        "id": "SAMEKEY1",
        "type": "article-journal",
        "title": "Alpha cohort study",
        "author": [{ "family": "Smith", "given": "Anna" }],
        "container-title": "Journal of Clinical Trials",
        "volume": "10",
        "page": "1-10",
        "issued": { "date-parts": [[2020]] }
    });
    let work2 = json!({
        "id": "SAMEKEY2",
        "type": "article-journal",
        "title": "Beta cohort study",
        "author": [{ "family": "Smith", "given": "Anna" }],
        "container-title": "Journal of Clinical Trials",
        "volume": "11",
        "page": "11-20",
        "issued": { "date-parts": [[2020]] }
    });

    // 1. two same-author same-year works get a year suffix, in both modes
    let both_bib = format_items(APA, "bibliography", &["text"], &[work1.clone(), work2.clone()]);
    let text = s(&both_bib["text"]);
    assert!(text.contains("2020a") && text.contains("2020b"), "{text}");
    let both_cit = format_items(APA, "citation", &["text"], &[work1.clone(), work2.clone()]);
    let text = s(&both_cit["text"]);
    assert!(text.contains("2020a") && text.contains("2020b"), "{text}");

    // 2. the next call with a single item keeps no stale suffix
    let single = format_items(APA, "bibliography", &["text"], &[work1.clone()]);
    let text = s(&single["text"]);
    assert!(text.contains("2020") && !text.contains("2020a") && !text.contains("2020b"), "{text}");

    // 3. the same key with an edited title and year shows the new data
    let mut edited = work1.clone();
    edited["title"] = json!("Updated gamma cohort analysis");
    edited["issued"] = json!({ "date-parts": [[2023]] });
    let after_edit = format_items(APA, "bibliography", &["text"], &[edited.clone()]);
    let text = s(&after_edit["text"]);
    assert!(text.contains("Updated gamma cohort analysis") && text.contains("2023"), "{text}");
    assert!(!text.contains("Alpha cohort study") && !text.contains("2020"), "{text}");

    // clearing the cache is safe and later calls still work
    hayagriva_clear_cache();
    let after_clear = format_items(APA, "citation", &["text"], &[edited]);
    let text = s(&after_clear["text"]);
    assert!(text.contains("Smith") && text.contains("2023"), "{text}");
}

#[test]
fn warm_calls_give_what_cold_calls_give() {
    let a = json!({
        "id": "ITEM0001", "type": "article-journal", "title": "First Title",
        "author": [{ "family": "Smith", "given": "Jane" }], "issued": { "date-parts": [[2020]] }
    });
    let b = json!({
        "id": "ITEM0002", "type": "article-journal", "title": "Second Title",
        "author": [{ "family": "Smith", "given": "Jane" }], "issued": { "date-parts": [[2020]] }
    });
    hayagriva_clear_cache();
    let cold_preview = preview(APA, &[a.clone(), b.clone()]);
    let warm_preview = preview(APA, &[a.clone(), b.clone()]);
    assert_eq!(warm_preview, cold_preview);

    // a single item after a disambiguated pair keeps no "2020a" suffix
    let single = format_items(APA, "citation", &["text", "html"], &[a.clone()]);
    hayagriva_clear_cache();
    let single_cold = format_items(APA, "citation", &["text", "html"], &[a.clone()]);
    assert_eq!(single, single_cold);
    assert_eq!(single["text"], "(Smith, 2020)");

    // an item edited under the same key shows the new metadata
    let mut edited = a;
    edited["title"] = json!("Updated Title");
    edited["issued"] = json!({ "date-parts": [[2024]] });
    let out = format_items(APA, "bibliography", &["text"], &[edited]);
    let text = s(&out["text"]);
    assert!(text.contains("Updated Title") && text.contains("(2024)") && !text.contains("First Title"), "{text}");
}

#[test]
fn editing_the_style_changes_the_output_on_the_next_call() {
    let item = journal();
    let first = format_items(&editable_style("PREFIX-ONE"), "bibliography", &["text"], &[item.clone()]);
    let text = s(&first["text"]);
    assert!(text.contains("PREFIX-ONE") && !text.contains("PREFIX-TWO-UPDATED"), "{text}");
    let second = format_items(&editable_style("PREFIX-TWO-UPDATED"), "bibliography", &["text"], &[item.clone()]);
    let text = s(&second["text"]);
    assert!(text.contains("PREFIX-TWO-UPDATED") && !text.contains("PREFIX-ONE"), "{text}");
    // and back again: the first version is not stuck in a cache either
    let third = format_items(&editable_style("PREFIX-ONE"), "bibliography", &["text"], &[item]);
    assert!(s(&third["text"]).contains("PREFIX-ONE"));

    let citation_style = |prefix: &str| {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Editable</title><id>http://www.zotero.org/styles/editable</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout><text value="{prefix}"/><text variable="title"/></layout></citation>
  <bibliography><layout><text value="{prefix}"/><text variable="title"/></layout></bibliography>
</style>"#
        )
    };
    let hello = json!({ "id": "K1", "type": "book", "title": "Hello", "issued": { "date-parts": [[2020]] } });
    let r1 = format_items(&citation_style("V1: "), "citation", &["text"], &[hello.clone()]);
    assert!(s(&r1["text"]).starts_with("V1: Hello"), "{}", r1["text"]);
    let r2 = format_items(&citation_style("V2: "), "citation", &["text"], &[hello]);
    assert!(s(&r2["text"]).starts_with("V2: Hello"), "{}", r2["text"]);
}

#[test]
fn a_style_without_a_bibliography_still_cites() {
    let cit = format_items(NO_BIB, "citation", &["text"], &[journal()]);
    let text = s(&cit["text"]);
    assert!(text.contains("Smith") && text.contains("2020"), "{text}");
    let req = json!({
        "styleXml": NO_BIB, "locales": { "en-US": LOCALE_EN_US }, "lang": "en-US",
        "items": [journal()], "mode": "bibliography", "formats": ["html"]
    });
    assert!(hayagriva_format_json(&req.to_string()).is_err(), "bibliography mode needs a bibliography");
}

#[test]
fn apa_document_locator_prefix_suffix_suppress_author_uncited_and_unresolved_items() {
    let citations = json!([
        {
            "citationID": "c-affix", "noteIndex": 0,
            "items": [{ "id": "JOURNAL1", "locator": "42", "label": "page", "prefix": "see ", "suffix": ", for details" }]
        },
        { "citationID": "c-suppress", "noteIndex": 0, "items": [{ "id": "JOURNAL1", "suppress-author": true }] },
        { "citationID": "c-missing-only", "noteIndex": 0, "items": [{ "id": "NO_SUCH_ITEM" }] },
        { "citationID": "c-mixed", "noteIndex": 0, "items": [{ "id": "BOOK0001" }, { "id": "NO_SUCH_ITEM" }] }
    ]);
    let items = json!({ "JOURNAL1": journal(), "BOOK0001": book(), "CHAPT001": chapter() });
    let out = format_doc(APA, citations.clone(), items.clone(), &["CHAPT001"], true);
    let cites = out["citations"].as_object().unwrap();

    // locator, prefix, suffix
    let affix = s(&cites["c-affix"]);
    assert!(affix.contains("see") && affix.contains("for details"), "{affix}");
    assert!(affix.contains("p.") && affix.contains("42"), "locator keeps its page label: {affix}");

    // suppress-author omits the names but keeps the year
    let suppressed = s(&cites["c-suppress"]);
    assert!(suppressed.contains("2020") && !suppressed.contains("Smith") && !suppressed.contains("Jones"), "{suppressed}");

    // a citation with only unresolved items is skipped; a mixed one keeps the valid item
    assert!(!cites.contains_key("c-missing-only"));
    let mixed = s(&cites["c-mixed"]);
    assert!(mixed.contains("Schwartz") && mixed.contains("2019"), "{mixed}");

    // the uncited chapter is in the bibliography next to the cited works
    let bib = &out["bibliography"];
    let entries = bib["entries"].as_array().expect("bibliography entries");
    assert_eq!(entries.len(), 3);
    assert!(
        entries.iter().any(|e| {
            let h = s(&e["html"]);
            h.contains("Patel") && h.contains("Cellular pathways")
        }),
        "{entries:?}"
    );
    assert_eq!(bib["params"]["hangingindent"], true);
    assert!(bib["params"]["linespacing"].as_i64().unwrap() > 0);

    // wantBibliography = false gives no bibliography
    let without = format_doc(APA, citations, items, &["CHAPT001"], false);
    assert!(without["bibliography"].is_null());
}

#[test]
fn vancouver_document_skips_an_unresolved_citation_without_shifting_the_numbering() {
    let items = json!({ "JOURNAL1": journal(), "BOOK0001": book() });
    let with_missing = json!([
        { "citationID": "c1", "noteIndex": 0, "items": [{ "id": "BOOK0001" }] },
        { "citationID": "c-bad", "noteIndex": 0, "items": [{ "id": "MISSING1" }] },
        { "citationID": "c2", "noteIndex": 0, "items": [{ "id": "JOURNAL1" }] }
    ]);
    let without_missing = json!([
        { "citationID": "c1", "noteIndex": 0, "items": [{ "id": "BOOK0001" }] },
        { "citationID": "c2", "noteIndex": 0, "items": [{ "id": "JOURNAL1" }] }
    ]);
    let got = format_doc(VANCOUVER, with_missing, items.clone(), &[], true);
    let want = format_doc(VANCOUVER, without_missing, items, &[], true);
    assert!(got["citations"].get("c-bad").is_none());
    assert_eq!(got, want);
    assert!(s(&got["citations"]["c1"]).contains('1'));
    assert!(s(&got["citations"]["c2"]).contains('2'));
    assert_eq!(got["bibliography"]["params"]["second-field-align"], "flush");
}

// ---------------------------------------------------------------- docformat-unresolved.test.ts

fn cite(id: &str, ids: &[&str]) -> Value {
    json!({
        "citationID": id,
        "noteIndex": 0,
        "items": ids.iter().map(|i| json!({ "id": i })).collect::<Vec<_>>()
    })
}

/// What each citation and bibliography entry shows, for comparing two results.
fn shape(out: &Value) -> Value {
    json!({ "citations": out["citations"], "bibliography": out["bibliography"]["entries"] })
}

fn study_items() -> Value {
    json!({
        "ITEMA": study("ITEMA", "Smith", 2020),
        "ITEMC": study("ITEMC", "Jones", 2019),
        "ITEMD": study("ITEMD", "Patel", 2018)
    })
}

#[test]
fn a_citation_with_no_resolvable_item_is_skipped_and_the_rest_is_formatted_as_if_it_were_absent() {
    // (name, document with unresolved citations, the same document without them)
    let docs: Vec<(&str, Vec<Value>, Vec<Value>)> = vec![
        (
            "in the middle",
            vec![cite("1", &["ITEMA"]), cite("2", &["ITEMB"]), cite("3", &["ITEMC"])],
            vec![cite("1", &["ITEMA"]), cite("3", &["ITEMC"])],
        ),
        (
            "first",
            vec![cite("2", &["ITEMB"]), cite("1", &["ITEMA"]), cite("3", &["ITEMC"])],
            vec![cite("1", &["ITEMA"]), cite("3", &["ITEMC"])],
        ),
        (
            "several in a row",
            vec![cite("1", &["ITEMA"]), cite("2", &["ITEMB"]), cite("4", &["ITEMB"]), cite("3", &["ITEMC"])],
            vec![cite("1", &["ITEMA"]), cite("3", &["ITEMC"])],
        ),
        (
            "after a repeat",
            vec![cite("1", &["ITEMA"]), cite("2", &["ITEMX"]), cite("3", &["ITEMA"]), cite("4", &["ITEMD"])],
            vec![cite("1", &["ITEMA"]), cite("3", &["ITEMA"]), cite("4", &["ITEMD"])],
        ),
    ];
    for style in [APA, VANCOUVER] {
        for (name, doc, without) in &docs {
            let got = format_doc(style, json!(doc), study_items(), &[], true);
            let want = format_doc(style, json!(without), study_items(), &[], true);
            assert!(got["citations"].get("2").is_none(), "{name}: citation 2 has no resolvable item");
            assert_eq!(shape(&got), shape(&want), "{name}: as if the unresolved citations were absent");
            assert!(
                got["bibliography"]["entries"].as_array().is_some_and(|e| !e.is_empty()),
                "{name}: the remaining citations still have a bibliography"
            );
        }
    }
}

#[test]
fn an_item_that_goes_missing_leaves_what_the_document_without_it_gives() {
    let doc = vec![cite("1", &["ITEMA"]), cite("2", &["ITEMC"]), cite("3", &["ITEMD"]), cite("4", &["ITEMA", "ITEMC"])];
    for style in [APA, VANCOUVER] {
        let full = format_doc(style, json!(doc), study_items(), &[], true);
        assert_eq!(full["citations"].as_object().unwrap().len(), 4);

        // ITEMC is gone: citation 2 has nothing left and citation 4 only ITEMA
        let mut left = study_items();
        left.as_object_mut().unwrap().remove("ITEMC");
        let got = format_doc(style, json!(doc), left, &[], true);
        let want_doc = vec![cite("1", &["ITEMA"]), cite("3", &["ITEMD"]), cite("4", &["ITEMA"])];
        let want = format_doc(style, json!(want_doc), study_items(), &[], true);
        assert!(got["citations"].get("2").is_none());
        assert_eq!(shape(&got), shape(&want));
        let bib = serde_json::to_string(&got["bibliography"]).unwrap();
        assert!(
            !bib.to_lowercase().contains("study of itemc"),
            "the missing item is gone from the bibliography: {bib}"
        );
    }
}

#[test]
fn a_document_with_no_citations_left_has_no_bibliography() {
    for style in [APA, VANCOUVER] {
        let before = format_doc(
            style,
            json!([cite("1", &["ITEMA"]), cite("2", &["ITEMC"]), cite("3", &["ITEMD"])]),
            study_items(),
            &[],
            true,
        );
        assert_eq!(before["bibliography"]["entries"].as_array().unwrap().len(), 3);
        let after = format_doc(style, json!([]), study_items(), &[], true);
        assert!(after["citations"].as_object().unwrap().is_empty());
        assert!(after["bibliography"].is_null(), "no citations, no bibliography entries");
    }
}
