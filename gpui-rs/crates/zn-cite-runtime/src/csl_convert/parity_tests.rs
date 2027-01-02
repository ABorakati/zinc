//! Rust twin of `core/test/cite/csl.test.ts` (item -> CSL-JSON, Extra parsing, date formats).
//!
//! Known, deliberate differences from the TypeScript converter:
//! - a paper journal/magazine/newspaper article with pages loses `URL` and `accessed` unless the
//!   "include URLs of paper articles" setting is on (`zotero_item_to_csl_json_with`),
//! - the converter does not emit the deprecated CSL `event` variable (only `event-title`).

use super::{
    normalize_item_for_bbt, parse_extra_field, to_csl_date, zotero_item_to_csl_json,
    zotero_item_to_csl_json_with, zotero_type_to_csl,
};
use serde_json::{json, Value};

/// A Zotero item with the fixed test key `ABCD2345`.
fn d(mut item: Value) -> Value {
    item.as_object_mut()
        .expect("item is an object")
        .insert("key".to_owned(), json!("ABCD2345"));
    item
}

/// Every field of `expected` is present in `actual` with exactly that value (Jest `toMatchObject`, one level).
fn assert_has(actual: &Value, expected: Value) {
    for (k, v) in expected.as_object().expect("expected is an object") {
        assert_eq!(actual.get(k), Some(v), "field `{k}` of {actual}");
    }
}

#[test]
fn a_statutes_code_number_is_its_volume_not_also_its_number() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "statute", "nameOfAct": "Data Protection Act", "code": "c.", "codeNumber": "12"
    })));
    assert_eq!(c["type"], "legislation");
    assert_eq!(c["volume"], "12");
    assert!(
        c.get("number").is_none(),
        "codeNumber must not also become `number`: {c}"
    );
}

#[test]
fn journal_article() {
    let item = d(json!({
        "itemType": "journalArticle",
        "title": "A trial",
        "creators": [
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "name": "The Trial Group" },
            { "creatorType": "editor", "firstName": "Ed", "lastName": "Itor" }
        ],
        "publicationTitle": "N Engl J Med",
        "journalAbbreviation": "NEJM",
        "volume": "382",
        "issue": "5",
        "pages": "123-130",
        "date": "2020-03-15",
        "DOI": "10.1000/xyz",
        "ISSN": "0028-4793",
        "url": "https://example.org/a",
        "accessDate": "2021-01-02T10:00:00Z",
        "series": "Ser"
    }));
    let c = zotero_item_to_csl_json_with(&item, true);
    assert_has(
        &c,
        json!({
            "id": "ABCD2345",
            "type": "article-journal",
            "title": "A trial",
            "container-title": "N Engl J Med",
            "container-title-short": "NEJM",
            "volume": "382",
            "issue": "5",
            "page": "123-130",
            "DOI": "10.1000/xyz",
            "ISSN": "0028-4793",
            "URL": "https://example.org/a",
            "collection-title": "Ser",
            "issued": { "date-parts": [[2020, 3, 15]] }
        }),
    );
    assert_eq!(
        c["author"],
        json!([{ "family": "Smith", "given": "Jane" }, { "literal": "The Trial Group" }])
    );
    assert_eq!(c["editor"], json!([{ "family": "Itor", "given": "Ed" }]));
    assert!(c.get("accessed").is_some(), "accessed date is kept: {c}");

    // Zotero's default (paper-article URLs off): URL and accessed are dropped, everything else stays.
    let default = zotero_item_to_csl_json(&item);
    assert!(default.get("URL").is_none() && default.get("accessed").is_none());
    assert_eq!(default["page"], "123-130");
}

#[test]
fn book() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "book",
        "title": "The Book",
        "creators": [
            { "creatorType": "author", "firstName": "A", "lastName": "Writer" },
            { "creatorType": "translator", "firstName": "T", "lastName": "Rans" }
        ],
        "publisher": "Oxford University Press",
        "place": "Oxford",
        "edition": "3rd",
        "numPages": "320",
        "numberOfVolumes": "2",
        "ISBN": "9780000000000",
        "seriesTitle": "Great Books",
        "seriesNumber": "7",
        "date": "May 2019"
    })));
    assert_has(
        &c,
        json!({
            "type": "book",
            "publisher": "Oxford University Press",
            "publisher-place": "Oxford",
            "edition": "3rd",
            "number-of-pages": "320",
            "number-of-volumes": "2",
            "ISBN": "9780000000000",
            "collection-title": "Great Books",
            "collection-number": "7",
            "issued": { "date-parts": [[2019, 5]] }
        }),
    );
    assert_eq!(c["translator"], json!([{ "family": "Rans", "given": "T" }]));
    assert!(c.get("event-place").is_none());
}

#[test]
fn book_section_book_title_is_the_container() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "bookSection",
        "title": "A chapter",
        "bookTitle": "The Handbook",
        "creators": [
            { "creatorType": "author", "firstName": "C", "lastName": "Hapter" },
            { "creatorType": "editor", "firstName": "E", "lastName": "Ditor" },
            { "creatorType": "bookAuthor", "firstName": "B", "lastName": "Ook" }
        ],
        "pages": "10-20",
        "publisher": "Springer",
        "date": "2015"
    })));
    assert_eq!(c["type"], "chapter");
    assert_eq!(c["container-title"], "The Handbook");
    assert_eq!(c["editor"], json!([{ "family": "Ditor", "given": "E" }]));
    assert_eq!(
        c["container-author"],
        json!([{ "family": "Ook", "given": "B" }])
    );
    assert_eq!(c["page"], "10-20");
}

#[test]
fn conference_paper() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "conferencePaper",
        "title": "A talk",
        "proceedingsTitle": "Proc. of X",
        "conferenceName": "XCon 2020",
        "place": "Berlin",
        "date": "2020-06",
        "pages": "1-9",
        "creators": [{ "creatorType": "author", "firstName": "P", "lastName": "Resenter" }]
    })));
    assert_has(
        &c,
        json!({
            "type": "paper-conference",
            "container-title": "Proc. of X",
            "event-title": "XCon 2020",
            "event-place": "Berlin",
            "publisher-place": "Berlin",
            "issued": { "date-parts": [[2020, 6]] }
        }),
    );
}

#[test]
fn webpage() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "webpage",
        "title": "Page title",
        "websiteTitle": "Some Site",
        "url": "https://example.org/p",
        "accessDate": "2023-04-05",
        "date": "4 July 2022",
        "creators": [{ "creatorType": "author", "firstName": "W", "lastName": "Eb" }]
    })));
    assert_has(
        &c,
        json!({
            "type": "webpage",
            "container-title": "Some Site",
            "URL": "https://example.org/p",
            "accessed": { "date-parts": [[2023, 4, 5]] },
            "issued": { "date-parts": [[2022, 7, 4]] }
        }),
    );
}

#[test]
fn thesis() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "thesis",
        "title": "My thesis",
        "thesisType": "PhD thesis",
        "university": "King's College London",
        "place": "London",
        "date": "2021",
        "numPages": "250",
        "creators": [{ "creatorType": "author", "firstName": "T", "lastName": "Hesis" }]
    })));
    assert_has(
        &c,
        json!({
            "type": "thesis",
            "genre": "PhD thesis",
            "publisher": "King's College London",
            "publisher-place": "London",
            "number-of-pages": "250"
        }),
    );
}

#[test]
fn report() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "report",
        "title": "A report",
        "reportNumber": "WHO/2020/1",
        "reportType": "Technical report",
        "institution": "WHO",
        "place": "Geneva",
        "seriesTitle": "WHO Reports",
        "date": "2020-11-30",
        "creators": [{ "creatorType": "author", "name": "World Health Organization" }]
    })));
    assert_has(
        &c,
        json!({
            "type": "report",
            "number": "WHO/2020/1",
            "genre": "Technical report",
            "publisher": "WHO",
            "publisher-place": "Geneva",
            "collection-title": "WHO Reports"
        }),
    );
    assert_eq!(
        c["author"],
        json!([{ "literal": "World Health Organization" }])
    );
}

#[test]
fn extra_csl_variables_original_date_type_override_leftovers() {
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "journalArticle",
        "title": "T",
        "date": "2020",
        "extra": "PMID: 12345678\nPMCID: PMC999\nOriginal Date: 1999-05\ntype: article-newspaper\nsomething else\nnot a var: x"
    })));
    assert_eq!(c["PMID"], "12345678");
    assert_eq!(c["PMCID"], "PMC999");
    assert_eq!(c["original-date"], json!({ "date-parts": [[1999, 5]] }));
    assert_eq!(c["type"], "article-newspaper");
    assert_eq!(c["note"], "something else\nnot a var: x");
}

#[test]
fn extra_invalid_type_ignored_author_lines_and_title_line_never_replaces_the_title() {
    let e = parse_extra_field("type: nonsense\nauthor: Doe || John\nTitle: ignored title");
    assert_eq!(e.csl_type, None, "`type: nonsense` is not a CSL type");
    assert_eq!(
        e.names,
        vec![(
            "author".to_owned(),
            json!({ "family": "Doe", "given": "John" })
        )]
    );

    let c = zotero_item_to_csl_json(&d(
        json!({ "itemType": "book", "title": "Real", "extra": "Title: Other" }),
    ));
    assert_eq!(c["title"], "Real");

    // A lone value is a one-field name, and Extra names replace the creators of that variable.
    let c = zotero_item_to_csl_json(&d(json!({
        "itemType": "book",
        "title": "Real",
        "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
        "extra": "author: Doe || John\nauthor: Acme Corp\neditor: Ed || Itor"
    })));
    assert_eq!(
        c["author"],
        json!([{ "family": "Doe", "given": "John" }, { "literal": "Acme Corp" }])
    );
    assert_eq!(c["editor"], json!([{ "family": "Ed", "given": "Itor" }]));
    assert!(
        c.get("note").is_none(),
        "name lines are consumed from Extra: {c}"
    );
}

#[test]
fn unknown_item_types_fall_back_to_document() {
    let c = zotero_item_to_csl_json(&d(json!({ "itemType": "weird" })));
    assert_eq!(c["type"], "document");
    assert_eq!(zotero_type_to_csl("weird"), "document");
}

#[test]
fn to_csl_date_formats() {
    assert_eq!(to_csl_date("2020"), Some(json!({ "date-parts": [[2020]] })));
    assert_eq!(
        to_csl_date("2020-02"),
        Some(json!({ "date-parts": [[2020, 2]] }))
    );
    assert_eq!(
        to_csl_date("2020-02-29"),
        Some(json!({ "date-parts": [[2020, 2, 29]] }))
    );
    assert_eq!(
        to_csl_date("March 5, 2019"),
        Some(json!({ "date-parts": [[2019, 3, 5]] }))
    );
    assert_eq!(
        to_csl_date("5 Mar 2019"),
        Some(json!({ "date-parts": [[2019, 3, 5]] }))
    );
    assert_eq!(
        to_csl_date("2019-2021"),
        Some(json!({ "date-parts": [[2019], [2021]] }))
    );
    assert_eq!(
        to_csl_date("Spring 2020"),
        Some(json!({ "raw": "Spring 2020" }))
    );
    assert_eq!(to_csl_date("n.d."), Some(json!({ "literal": "n.d." })));
    assert_eq!(to_csl_date("  "), None);
}

#[test]
fn to_csl_date_preserves_ranges_circa_ancient_and_multipart_dates() {
    assert_eq!(
        to_csl_date("2019/2021"),
        Some(json!({ "date-parts": [[2019], [2021]] }))
    );
    assert_eq!(
        to_csl_date("2019-05/2021-06"),
        Some(json!({ "date-parts": [[2019, 5], [2021, 6]] }))
    );
    assert_eq!(
        to_csl_date("1850~"),
        Some(json!({ "date-parts": [[1850]], "circa": true }))
    );
    assert_eq!(
        to_csl_date("c. 1890"),
        Some(json!({ "date-parts": [[1890]], "circa": true }))
    );
    assert_eq!(
        to_csl_date("2019~/2021~"),
        Some(json!({ "date-parts": [[2019], [2021]], "circa": true }))
    );
    assert_eq!(
        to_csl_date("-0429"),
        Some(json!({ "date-parts": [[-429]] }))
    );
    assert_eq!(
        to_csl_date("429 BCE"),
        Some(json!({ "date-parts": [[-429]] }))
    );
    assert_eq!(
        to_csl_date("January 10, 200 BCE"),
        Some(json!({ "date-parts": [[-200, 1, 10]] }))
    );
    assert_eq!(
        to_csl_date("1000-900 BCE"),
        Some(json!({ "date-parts": [[-1000], [-900]] }))
    );
    assert_eq!(
        to_csl_date("2021-00-00 2021/2026"),
        Some(json!({ "date-parts": [[2021], [2026]] }))
    );
    assert_eq!(
        to_csl_date("1900-00-00 ca. 1900"),
        Some(json!({ "date-parts": [[1900]], "circa": true }))
    );
    assert_eq!(
        to_csl_date("08/2020"),
        Some(json!({ "date-parts": [[2020, 8]] }))
    );
    assert_eq!(
        to_csl_date("\"Spring 2020\""),
        Some(json!({ "literal": "Spring 2020" }))
    );
    assert_eq!(
        to_csl_date("\u{201c}c. 1850\u{201d}"),
        Some(json!({ "literal": "c. 1850" }))
    );
    assert_eq!(
        to_csl_date("2020-02-31"),
        Some(json!({ "raw": "2020-02-31" }))
    );
    assert_eq!(
        to_csl_date("2021-02-29"),
        Some(json!({ "raw": "2021-02-29" }))
    );
    assert_eq!(
        to_csl_date("2020-04-31"),
        Some(json!({ "raw": "2020-04-31" }))
    );
    assert_eq!(
        to_csl_date("February 30, 2020"),
        Some(json!({ "raw": "February 30, 2020" }))
    );
    let quoted_item = zotero_item_to_csl_json(&d(json!({
        "itemType": "book",
        "title": "Quoted Date",
        "date": "\"2020-05-01\""
    })));
    assert_eq!(quoted_item["issued"], json!({ "literal": "2020-05-01" }));
}

#[test]
fn normalize_item_for_bbt_and_citation_preserve_range_circa_and_negative_years() {
    for (issued, expected) in [
        (json!({ "date-parts": [[2019], [2021]] }), "2019/2021"),
        (
            json!({ "date-parts": [[2019, 5], [2021, 6]] }),
            "2019-05/2021-06",
        ),
        (json!({ "date-parts": [[1850]], "circa": true }), "c. 1850"),
        (
            json!({ "date-parts": [[2019], [2021]], "circa": true }),
            "c. 2019/2021",
        ),
        (json!({ "date-parts": [[-50]] }), "-0050"),
        (json!({ "date-parts": [[-500], [-400]] }), "-0500/-0400"),
    ] {
        let norm = normalize_item_for_bbt(&json!({
            "id": "k1",
            "type": "book",
            "title": "Test",
            "issued": issued
        }));
        assert_eq!(norm["date"], expected, "normalize {issued}");
        assert_eq!(to_csl_date(expected), Some(issued.clone()));
    }

    let patent = zotero_item_to_csl_json(&d(json!({
        "itemType": "patent",
        "title": "Sensor",
        "issueDate": "2021/2022",
        "filingDate": "2019-01-10",
        "priorityDate": "c. 2018-05"
    })));
    assert_eq!(patent["issued"], json!({ "date-parts": [[2021], [2022]] }));
    assert_eq!(patent["submitted"], json!({ "date-parts": [[2019, 1, 10]] }));
    assert_eq!(
        patent["original-date"],
        json!({ "date-parts": [[2018, 5]], "circa": true })
    );
}

/// `version` in the data of an item counts its syncs. Only `versionNumber` is a version to cite.
#[test]
fn the_sync_version_of_an_item_is_not_cited() {
    let book = json!({ "itemType": "book", "title": "T", "version": 7 });
    assert!(zotero_item_to_csl_json(&book).get("version").is_none());
    let program = json!({ "itemType": "computerProgram", "title": "T", "version": 7, "versionNumber": "2.1" });
    assert_eq!(zotero_item_to_csl_json(&program)["version"], "2.1");
}
