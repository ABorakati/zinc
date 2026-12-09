// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn personal_names_keep_initials_punctuation_and_unicode() {
    for (input, given, family) in [
        ("Iria Quartzell", "Iria", "Quartzell"),
        ("Quartzell, Iria", "Iria", "Quartzell"),
        ("Mera Lune Vindle", "Mera Lune", "Vindle"),
        ("Vindle, Mera Lune", "Mera Lune", "Vindle"),
        ("C. N. Q. Ivern", "C. N. Q.", "Ivern"),
        ("Ivern, C. N. Q.", "C. N. Q.", "Ivern"),
        ("Éla O’Vey", "Éla", "O’Vey"),
        ("D'Aven, Sio-Nell", "Sio-Nell", "D'Aven"),
        ("Sio-Nell D'Aven", "Sio-Nell", "D'Aven"),
        ("林 澄澈", "林", "澄澈"),
        ("\u{feff}Ivo\u{a0}\tReedwyn\n", "Ivo", "Reedwyn"),
    ] {
        assert_split_name(input, given, family);
    }
}

fn assert_split_name(input: &str, given: &str, family: &str) {
    let Some(CreatorEntry::Split {
        creator_type,
        first_name,
        last_name,
    }) = parse_name(input, "editor")
    else {
        panic!("expected a personal name for {input:?}");
    };
    assert_eq!(creator_type, "editor");
    assert_eq!(first_name.as_deref(), Some(given), "{input:?}");
    assert_eq!(last_name, family, "{input:?}");
}

#[test]
fn name_order_distinguishes_particles_suffixes_and_single_tokens() {
    for (input, given, family) in [
        ("Tavia del Río-Venn", "Tavia", "del Río-Venn"),
        ("del Río-Venn, Tavia", "Tavia", "del Río-Venn"),
        ("Ari von der Mire", "Ari", "von der Mire"),
        ("Milo à la Vey", "Milo", "à la Vey"),
        ("Sorrel of Westmere", "Sorrel", "of Westmere"),
        ("Della Venn", "Della", "Venn"),
        ("Iven Hollow III", "Iven Hollow", "III"),
        ("Hollow, III, Iven", "Iven", "Hollow III"),
        ("Hollow, IV, Iven, L.", "Iven, L.", "Hollow IV"),
        ("Nivalis", "", "Nivalis"),
    ] {
        assert_split_name(input, given, family);
    }
}

#[test]
fn delimiter_only_names_and_omission_markers_are_skipped() {
    for input in ["\u{feff}\t ", "oThErS", "  OTHERS ", ",", " ,  , ", ",,,,"] {
        assert!(parse_name(input, "author").is_none(), "{input:?}");
    }
    assert!(matches!(
        parse_name("Rill Archive, ", "editor"),
        Some(CreatorEntry::Single { creator_type, name })
            if creator_type == "editor" && name == "Rill Archive"
    ));
}

#[test]
fn ris_discards_trailing_creator_suffixes_and_keeps_roles() {
    let source = "\
TY  - BOOK
TI  - The Hushed Meridian
AU  - Veylan, Omi, IV
A1  - Nareth, Tavi A., Sr.
ED  - Sable Archive,
AU  - , ,
AU  - OTHERS
ER  -
";
    let out: serde_json::Value = serde_json::from_str(&crate::ris::parse_ris_json(source)).unwrap();
    assert_eq!(out["errors"], serde_json::json!([]));
    assert_eq!(
        out["items"][0]["data"]["creators"],
        serde_json::json!([
            {"creatorType": "author", "firstName": "Omi", "lastName": "Veylan"},
            {"creatorType": "author", "firstName": "Tavi A.", "lastName": "Nareth"},
            {"creatorType": "editor", "name": "Sable Archive"}
        ])
    );
}
