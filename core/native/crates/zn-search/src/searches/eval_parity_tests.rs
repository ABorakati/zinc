// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn collection_filter_respects_tree_boundaries_and_negation() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for key in ["GLASS271", "GLASS272", "GLASS273"] {
        insert_item(
            &db,
            json!({"key": key, "itemType": "report", "title": "Opaline rain ledger"}),
            None,
            0,
        );
    }
    db.execute_batch("
        INSERT INTO collections(key, name) VALUES ('OBSERV21', 'Observatory'), ('VACANT29', 'Unsorted cabinet');
        INSERT INTO collections(key, name, parent_key) VALUES ('CABINET7', 'Field logs', 'OBSERV21');
        INSERT INTO collection_items(collection_key, item_key) VALUES ('OBSERV21', 'GLASS271'), ('CABINET7', 'GLASS272');
    ").unwrap();

    let recursive = SearchOptions {
        search_subcollections: true,
        ..DEFAULT_OPTIONS
    };
    for (operator, collection, options, expected) in [
        (Operator::Is, "OBSERV21", DEFAULT_OPTIONS, &["GLASS271"][..]),
        (
            Operator::Is,
            "OBSERV21",
            recursive,
            &["GLASS271", "GLASS272"],
        ),
        (Operator::Is, "VACANT29", DEFAULT_OPTIONS, &[]),
        (Operator::Is, "MISSING4", recursive, &[]),
        (
            Operator::IsNot,
            "OBSERV21",
            DEFAULT_OPTIONS,
            &["GLASS272", "GLASS273"],
        ),
        (Operator::IsNot, "OBSERV21", recursive, &["GLASS273"]),
    ] {
        assert_eq!(
            run_eval(&db, vec![cond("collection", operator, collection)], options),
            expected
        );
    }
}

#[test]
fn date_fields_offer_calendar_and_text_operators() {
    for field in [
        "date",
        "dateDecided",
        "originalDate",
        "priorityDate",
        "filingDate",
    ] {
        assert!(
            matches!(
                resolve_field(field).unwrap().kind,
                FieldKind::Date | FieldKind::Datetime
            ),
            "{field}"
        );
        assert!(
            operators_for(field).unwrap().contains(&Operator::IsBefore),
            "{field}"
        );
    }
    assert_eq!(resolve_field("title").unwrap().kind, FieldKind::Text);
    assert!(
        !operators_for("title")
            .unwrap()
            .contains(&Operator::IsBefore)
    );

    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for (key, date) in [
        ("GIZMO531", "2031-08-14"),
        ("GIZMO532", "2033-02-26"),
        ("GIZMO533", "pending examination"),
        ("GIZMO534", "2032-01-01"),
    ] {
        insert_item(
            &db,
            json!({
                "key": key, "itemType": "patent", "title": "Ceramic Moth Gauge", "filingDate": date
            }),
            None,
            0,
        );
    }
    rebuild_search_index(&db).unwrap();
    for (op, value, expected) in [
        (Operator::IsBefore, "2032-01-01", &["GIZMO531"][..]),
        (Operator::IsAfter, "2032-01-01", &["GIZMO532"]),
        (Operator::Contains, "2033", &["GIZMO532"]),
        (Operator::Contains, "examination", &["GIZMO533"]),
    ] {
        assert_eq!(
            run_eval(&db, vec![cond("filingDate", op, value)], DEFAULT_OPTIONS),
            expected
        );
    }
}

#[test]
fn base_field_search_includes_direct_and_type_specific_publishers() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for data in [
        json!({"key": "MICA4018", "itemType": "audioRecording", "title": "Copper Wing Duet", "label": "Lumen Weir Press"}),
        json!({"key": "MICA4028", "itemType": "book", "title": "Weir Dispatches", "publisher": "Lumen Weir Press"}),
        json!({"key": "MICA4038", "itemType": "book", "title": "Manual of Gel Lamps", "publisher": "Cinnabar Dock Press"}),
    ] {
        insert_item(&db, data, None, 0);
    }
    rebuild_search_index(&db).unwrap();

    for (field, expected) in [
        ("publisher", &["MICA4018", "MICA4028"][..]),
        ("label", &["MICA4018"]),
    ] {
        assert_eq!(
            run_eval(
                &db,
                vec![cond(field, Operator::Is, "Lumen Weir Press")],
                DEFAULT_OPTIONS
            ),
            expected
        );
    }
}

#[test]
fn title_matching_keeps_non_ascii_text_and_distinguishes_kana_voicing() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for (key, title) in [
        ("AURAL561", "Signal ΚΥΜΑ on the Sable Wire"),
        ("AURAL562", "Signal ばね on the Sable Wire"),
        ("AURAL563", "Signal はね on the Sable Wire"),
    ] {
        insert_item(
            &db,
            json!({"key": key, "itemType": "journalArticle", "title": title}),
            None,
            0,
        );
    }
    rebuild_search_index(&db).unwrap();
    for (needle, key) in [
        ("ΚΥΜΑ", "AURAL561"),
        ("ばね", "AURAL562"),
        ("はね", "AURAL563"),
    ] {
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Contains, needle)],
                DEFAULT_OPTIONS
            ),
            [key]
        );
    }
}

#[test]
fn boolean_tag_conditions_treat_wildcards_literally_and_include_untagged_items_when_negated() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for (key, title, tag) in [
        ("KILN4811", "Porcelain tides", "kiln_7"),
        ("KILN4812", "Porcelain currents", "kilnA7"),
        ("KILN4813", "Garnet tides", "kiln_7"),
        ("KILN4814", "Porcelain flares", ""),
    ] {
        let tags = if tag.is_empty() {
            json!([])
        } else {
            json!([{"tag": tag}])
        };
        insert_item(
            &db,
            json!({"key": key, "itemType": "report", "title": title, "tags": tags}),
            None,
            0,
        );
    }
    rebuild_search_index(&db).unwrap();
    let conditions = vec![
        cond("title", Operator::BeginsWith, "Porcelain"),
        cond("tag", Operator::Contains, "kiln_"),
    ];
    let any = SearchOptions {
        match_mode: MatchMode::Any,
        ..DEFAULT_OPTIONS
    };
    assert_eq!(
        run_eval(&db, conditions.clone(), DEFAULT_OPTIONS),
        ["KILN4811"]
    );
    assert_eq!(
        run_eval(&db, conditions, any),
        ["KILN4811", "KILN4812", "KILN4813", "KILN4814"]
    );
    assert_eq!(
        run_eval(
            &db,
            vec![cond("tag", Operator::DoesNotContain, "kiln_")],
            DEFAULT_OPTIONS
        ),
        ["KILN4812", "KILN4814"]
    );
}
