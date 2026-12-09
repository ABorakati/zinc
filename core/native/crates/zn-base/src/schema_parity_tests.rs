// SPDX-License-Identifier: MIT OR Apache-2.0

use serde_json::json;

#[test]
fn public_schema_exposes_labeled_types_fields_and_creator_roles() {
    let schema = get_schema();
    assert_eq!(schema.version, schema_version());
    assert!(schema.version > 0);
    assert!(schema.item_types.len() > 30);
    assert_eq!(schema.item_types.len(), item_type_schemas().len());
    assert!(!has_item_type("annotation"));
    assert!(!has_item_type("orbitalLog"));

    for item in &schema.item_types {
        assert!(has_item_type(&item.item_type));
        assert!(!item.label.is_empty());
        for field in &item.fields {
            assert!(has_field(&item.item_type, &field.field));
            assert_eq!(
                canonical_field(&field.field.to_ascii_uppercase()),
                Some(field.field.as_str())
            );
            assert!(!field.label.is_empty());
            if let Some(base) = &field.base_field {
                assert_eq!(
                    item_type_schemas()[&item.item_type]
                        .field_to_base
                        .get(&field.field),
                    Some(base)
                );
                assert!(
                    field_for(&item.item_type, base).is_some(),
                    "{}: {base}",
                    item.item_type
                );
            }
        }
        for role in &item.creator_types {
            assert!(!role.label.is_empty());
            assert_eq!(
                creator_type_for(&item.item_type, &role.creator_type, &[]),
                role.creator_type
            );
        }
        assert!(item.creator_types.iter().skip(1).all(|role| !role.primary));
    }
    let book = schema
        .item_types
        .iter()
        .find(|item| item.item_type == "book")
        .unwrap();
    assert_eq!(book.label, "Book");
    assert_eq!(book.creator_types[0].label, "Author");
    assert!(book.creator_types[0].primary);
    assert_eq!(schema.field_labels["publicationTitle"], "Publication");
}

#[test]
fn field_resolution_distinguishes_direct_mapped_and_unavailable_fields() {
    for (kind, base, field) in [
        ("book", "publisher", "publisher"),
        ("audioRecording", "publisher", "label"),
        ("hearing", "number", "documentNumber"),
        ("case", "title", "caseName"),
        ("case", "date", "dateDecided"),
        ("patent", "date", "issueDate"),
        ("patent", "originalDate", "priorityDate"),
        ("patent", "filingDate", "filingDate"),
    ] {
        assert_eq!(field_for(kind, base), Some(field), "{kind}.{base}");
        assert!(has_field(kind, field), "{kind}.{field}");
    }
    assert!(!has_field("audioRecording", "publisher"));
    assert!(has_field("audioRecording", "runningTime"));
    assert!(
        !item_type_schemas()["audioRecording"]
            .field_to_base
            .contains_key("runningTime")
    );
    assert_eq!(field_for("note", "runningTime"), None);
    assert_eq!(field_for("orbitalLog", "title"), None);
    assert_eq!(canonical_field("CASEname"), Some("caseName"));
    assert_eq!(canonical_field("dateADDED"), Some("dateAdded"));
    assert_eq!(canonical_field("calibrationHue"), None);
}

#[test]
fn creator_role_resolution_uses_requested_role_then_fallback_order_then_primary() {
    assert_eq!(
        creator_type_for("film", "producer", &["director"]),
        "producer"
    );
    assert_eq!(
        creator_type_for(
            "film",
            "editor",
            &["cartographer", "translator", "producer"]
        ),
        "translator"
    );
    assert_eq!(
        creator_type_for("film", "editor", &["cartographer"]),
        "director"
    );
    assert_eq!(
        creator_type_for("orbitalLog", "observer", &["author"]),
        "observer"
    );
}

#[test]
fn type_conversion_preserves_shared_metadata_and_maps_fields_by_meaning() {
    let source = json!({
        "itemType": "audioRecording",
        "title": "Antennae Above Briar Bay",
        "label": "Nacre Cylinder Works",
        "runningTime": "47:18",
        "audioRecordingFormat": "",
        "place": null,
        "key": "BRIAR278"
    });
    let (book, dropped) = convert_item_type(source.as_object().unwrap(), "book").unwrap();
    assert_eq!(
        Value::Object(book.clone()),
        json!({
            "itemType": "book",
            "title": "Antennae Above Briar Bay",
            "publisher": "Nacre Cylinder Works",
            "key": "BRIAR278"
        })
    );
    assert_eq!(dropped, ["runningTime"]);

    let (article, _) = convert_item_type(&book, "journalArticle").unwrap();
    assert_eq!(article["title"], "Antennae Above Briar Bay");
    assert_eq!(article["itemType"], "journalArticle");
    assert_eq!(source["label"], "Nacre Cylinder Works");
}

#[test]
fn type_conversion_retains_valid_roles_and_reassigns_other_roles_in_place() {
    let source = json!({
        "itemType": "book",
        "creators": [
            {"creatorType": "author", "name": "Ravel Glass Collective"},
            {"creatorType": "translator", "firstName": "Pia", "lastName": "Dovemere"},
            {"firstName": "Oren", "lastName": "Lanternby"},
            null
        ],
        "tags": [{"tag": "phosphors"}]
    });
    let (film, dropped) = convert_item_type(source.as_object().unwrap(), "film").unwrap();
    assert!(dropped.is_empty());
    assert_eq!(
        film["creators"],
        json!([
            {"creatorType": "director", "name": "Ravel Glass Collective"},
            {"creatorType": "translator", "firstName": "Pia", "lastName": "Dovemere"},
            {"creatorType": "director", "firstName": "Oren", "lastName": "Lanternby"},
            null
        ])
    );
    assert_eq!(film["tags"], source["tags"]);
}

#[test]
fn type_conversion_rejects_unknown_and_fixed_endpoints() {
    for (source, target) in [
        ("book", "attachment"),
        ("book", "note"),
        ("book", "annotation"),
        ("attachment", "book"),
        ("note", "book"),
        ("annotation", "book"),
        ("book", "orbitalLog"),
        ("orbitalLog", "book"),
        ("", "book"),
    ] {
        let item = json!({"itemType": source, "title": "Orbiting Pumice"});
        let error = convert_item_type(item.as_object().unwrap(), target).unwrap_err();
        assert!(
            matches!(error, CoreError::InvalidInput(_)),
            "{source:?} to {target}"
        );
    }
}
