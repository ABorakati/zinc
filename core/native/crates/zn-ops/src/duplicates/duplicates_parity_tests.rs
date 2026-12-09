// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn book_numbers_produce_ordered_distinct_keys_across_separator_styles() {
    for (raw, expected) in [
        ("1885736215", "9781885736215"),
        ("9781885736215", "9781885736215"),
        ("1-885-73624-x", "9781885736246"),
        ("188573624X", "9781885736246"),
        ("978-1-885-73624-6", "9781885736246"),
        ("979-1-947-28631-2", "9791947286312"),
        ("1-768-40731-2", "9781768407317"),
        ("978-1-768-40731-7", "9781768407317"),
        ("1\u{2009}94728631 5", "9781947286313"),
    ] {
        assert_eq!(normalize_isbns(Some(raw)), [expected], "{raw:?}");
    }
    assert_eq!(
        normalize_isbns(Some(
            "188573624x; 978-1-885-73624-6 / 9791947286312,\n 1885736215\rshort"
        )),
        ["9781885736246", "9791947286312", "9781885736215"]
    );
    assert!(normalize_isbns(None).is_empty());
    assert!(normalize_isbns(Some("  / ; , ")).is_empty());
}

#[test]
fn shared_isbn_from_a_list_links_matching_titles_in_the_same_type() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for data in [
        json!({"key": "INKED121", "itemType": "book", "title": "Rain Looms", "ISBN": "9791947286312; 1-885-73624-x", "date": "2011"}),
        json!({"key": "INKED122", "itemType": "book", "title": "Rain Looms, Collector Edition", "ISBN": "9781885736246", "date": "2031"}),
        json!({"key": "INKED123", "itemType": "bookSection", "title": "Rain Looms", "ISBN": "9781885736246"}),
        json!({"key": "INKED124", "itemType": "book", "title": "Cinder Bells", "ISBN": "9781885736246"}),
    ] {
        insert_item(&db, data, None, 0);
    }
    let result = detect_duplicates(&db, DetectOptions::default()).unwrap();
    assert_eq!(result.total, 1);
    assert_eq!(result.sets[0].reason, DuplicateReason::Isbn);
    assert_eq!(result.sets[0].keys, ["INKED121", "INKED122"]);
}

#[test]
fn resolver_and_extra_dois_link_related_editions_across_publication_types() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for data in [
        json!({"key": "FOGLM231", "itemType": "journalArticle", "title": "Nacre Relay", "DOI": " https://dx.doi.org/10.5555/NACRE-RELAY. "}),
        json!({"key": "FOGLM232", "itemType": "preprint", "title": "Nacre Relay over Tidal Glass", "extra": "Reviewed by panel B\n  DOI: 10.5555/nacre-relay draft"}),
        json!({"key": "FOGLM233", "itemType": "book", "title": "Nacre Relay", "DOI": "urn:doi:10.5555/nacre-relay"}),
        json!({"key": "FOGLM234", "itemType": "conferencePaper", "title": "Basalt Garden", "DOI": "doi: 10.5555/nacre-relay"}),
    ] {
        insert_item(&db, data, None, 0);
    }
    let result = detect_duplicates(&db, DetectOptions::default()).unwrap();
    assert_eq!(result.total, 1);
    assert_eq!(result.sets[0].reason, DuplicateReason::Doi);
    assert_eq!(result.sets[0].keys, ["FOGLM231", "FOGLM232"]);
    assert_eq!(
        normalize_doi(
            Some("doi:10.5555/FLOAT-GATE;"),
            Some("DOI: 10.5555/secondary")
        )
        .as_deref(),
        Some("10.5555/float-gate")
    );
}

#[test]
fn title_matching_uses_the_first_author_and_a_one_year_window() {
    for (suffix, author, year, expected) in [
        ("271", "Salven", Some("2030"), true),
        ("272", "Sálven", Some("2028"), true),
        ("273", "Salven", None, true),
        ("274", "Salven", Some("2031"), false),
        ("275", "Fenwickle", Some("2029"), false),
    ] {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            json!({
                "key": "LIMEN270",
                "itemType": "journalArticle",
                "title": "<i>Brûme’s</i>&nbsp;Folding–Lens",
                "date": "2029",
                "creators": [{"creatorType": "editor", "name": "Mica House"}, {"creatorType": "author", "lastName": "Sálven"}]
            }),
            None,
            0,
        );
        let candidate = format!("LIMEN{suffix}");
        insert_item(
            &db,
            json!({
                "key": candidate,
                "itemType": "journalArticle",
                "title": "Brumes Folding Lens",
                "date": year,
                "creators": [{"creatorType": "author", "lastName": author}, {"creatorType": "author", "lastName": "Averyne"}]
            }),
            None,
            0,
        );
        let result = detect_duplicates(&db, DetectOptions::default()).unwrap();
        assert_eq!(result.total, usize::from(expected), "{author}, {year:?}");
        if expected {
            assert_eq!(result.sets[0].reason, DuplicateReason::Title);
            assert_eq!(result.sets[0].keys, ["LIMEN270", candidate.as_str()]);
            mark_not_duplicates(&db, &result.sets[0].keys).unwrap();
            assert!(
                detect_duplicates(&db, DetectOptions::default())
                    .unwrap()
                    .sets
                    .is_empty()
            );
        }
    }
}
