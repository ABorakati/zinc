// Ported from core/test/zotero-compat/search.test.ts (the cases Rust had no assertion for).
// Included at the end of `eval::tests`, so it reuses `insert_item`, `run_eval`, `cond` and the imports there.
// The `test.todo` cases of the TS file (accent folding, isEmpty, nested groups, relative dates, ligatures, ...)
// are known gaps in both implementations and stay unported.

fn compat_add(db: &RusqliteBackend, key: &str, mut data: Value) {
    data["key"] = json!(key);
    if data.get("itemType").is_none() {
        data["itemType"] = json!("journalArticle");
    }
    insert_item(db, data, None, 0);
}

fn compat_fixture() -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    compat_add(&db, "ZC000001", json!({ "title": "T1", "publicationTitle": "Review of Finance" }));
    compat_add(&db, "ZC000002", json!({ "title": "zdia\u{398}\u{395}\u{39c}\u{391}" })); // greek capitals
    compat_add(&db, "ZC000003", json!({ "title": "zdia\u{304c}\u{3093}" })); // kana, voiced
    compat_add(&db, "ZC000004", json!({ "itemType": "patent", "title": "P1", "filingDate": "2019-06-08" }));
    compat_add(&db, "ZC000005", json!({ "itemType": "patent", "title": "P2", "filingDate": "2021-01-15" }));
    compat_add(&db, "ZC000006", json!({ "itemType": "patent", "title": "P3", "filingDate": "Foo" }));
    compat_add(&db, "ZC000007", json!({ "itemType": "audioRecording", "title": "A1", "label": "Some Label" }));
    compat_add(&db, "ZC000008", json!({ "itemType": "book", "title": "B1", "publisher": "Some Label" }));
    compat_add(&db, "ZC000009", json!({ "title": "In collection" }));
    compat_add(&db, "ZC000010", json!({ "title": "In subcollection" }));
    compat_add(&db, "ZC000011", json!({ "title": "Not in a collection" }));
    db.execute("INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Parent')", &[]).unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key) VALUES('COLLAAA2', 'Child', 'COLLAAA1')",
        &[],
    )
    .unwrap();
    db.execute("INSERT INTO collections(key, name) VALUES('COLLAAA3', 'Empty')", &[]).unwrap();
    db.execute("INSERT INTO collection_items VALUES('COLLAAA1', 'ZC000009')", &[]).unwrap();
    db.execute("INSERT INTO collection_items VALUES('COLLAAA2', 'ZC000010')", &[]).unwrap();
    rebuild_search_index(&db).unwrap();
    db
}

fn zc(nums: &[u32]) -> Vec<String> {
    let mut v: Vec<String> = nums.iter().map(|n| format!("ZC{n:06}")).collect();
    v.sort();
    v
}

#[test]
fn compat_collection_conditions_empty_recursive_and_unknown() {
    let db = compat_fixture();
    let recursive = SearchOptions { search_subcollections: true, ..DEFAULT_OPTIONS };
    assert_eq!(run_eval(&db, vec![cond("collection", Operator::Is, "COLLAAA1")], DEFAULT_OPTIONS), zc(&[9]));
    // a collection with no items matches nothing
    assert!(run_eval(&db, vec![cond("collection", Operator::Is, "COLLAAA3")], DEFAULT_OPTIONS).is_empty());
    // recursive mode includes the sub-collection's items
    assert_eq!(run_eval(&db, vec![cond("collection", Operator::Is, "COLLAAA1")], recursive), zc(&[9, 10]));
    // a collection that does not exist matches nothing, also in recursive mode
    assert!(run_eval(&db, vec![cond("collection", Operator::Is, "NOSUCHKY")], recursive).is_empty());
    // isNot keeps the loose item and the sub-collection item
    let not_in = run_eval(&db, vec![cond("collection", Operator::IsNot, "COLLAAA1")], DEFAULT_OPTIONS);
    assert!(!not_in.contains(&"ZC000009".to_owned()));
    assert!(not_in.contains(&"ZC000011".to_owned()));
    assert!(not_in.contains(&"ZC000010".to_owned()));
}

#[test]
fn compat_date_type_fields_resolve_as_dates_and_text_fields_do_not() {
    for f in ["date", "dateDecided", "originalDate", "priorityDate", "filingDate"] {
        let kind = resolve_field(f).unwrap().kind;
        assert!(matches!(kind, FieldKind::Date | FieldKind::Datetime), "{f} resolved as {kind:?}");
    }
    assert_eq!(resolve_field("title").unwrap().kind, FieldKind::Text);
}

#[test]
fn compat_date_type_item_field_compares_dates_and_still_accepts_text_operators() {
    let db = compat_fixture();
    let before = run_eval(&db, vec![cond("filingDate", Operator::IsBefore, "2020")], DEFAULT_OPTIONS);
    assert!(before.contains(&"ZC000004".to_owned()));
    assert!(!before.contains(&"ZC000005".to_owned()));
    assert!(!before.contains(&"ZC000006".to_owned()), "an unparseable stored date never compares as earlier");
    // a text operator, as in an existing saved search
    let contains = run_eval(&db, vec![cond("filingDate", Operator::Contains, "2021")], DEFAULT_OPTIONS);
    assert!(contains.contains(&"ZC000005".to_owned()));
    assert!(!contains.contains(&"ZC000004".to_owned()));
}

#[test]
fn compat_base_field_matches_through_the_type_specific_field() {
    // audioRecording.label maps onto the base field publisher; book has publisher itself
    let db = compat_fixture();
    assert_eq!(
        run_eval(&db, vec![cond("publisher", Operator::Is, "Some Label")], DEFAULT_OPTIONS),
        zc(&[7, 8])
    );
    // the type-specific name finds the same audio item
    assert_eq!(
        run_eval(&db, vec![cond("label", Operator::Is, "Some Label")], DEFAULT_OPTIONS),
        zc(&[7])
    );
}

#[test]
fn compat_non_ascii_terms_match_in_stored_case_and_kana_voicing_is_distinct() {
    let db = compat_fixture();
    assert_eq!(
        run_eval(&db, vec![cond("title", Operator::Contains, "zdia\u{398}\u{395}\u{39c}\u{391}")], DEFAULT_OPTIONS),
        zc(&[2])
    );
    assert_eq!(
        run_eval(&db, vec![cond("title", Operator::Contains, "zdia\u{304c}\u{3093}")], DEFAULT_OPTIONS),
        zc(&[3])
    );
    // the unvoiced kana (U+304B) is a different letter
    assert!(run_eval(&db, vec![cond("title", Operator::Contains, "zdia\u{304b}\u{3093}")], DEFAULT_OPTIONS).is_empty());
}
