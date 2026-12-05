// Ported from core/test/zotero-compat/names.test.ts (parseName and the RIS creator reader).
// Included into `common::parity_names_tests`; `parse_name` and `CreatorEntry` come from `super::*`.

fn clean(s: &str) -> (String, String) {
    match parse_name(s, "author") {
        Some(CreatorEntry::Split { last_name, first_name, .. }) => (first_name.unwrap_or_default(), last_name),
        Some(CreatorEntry::Single { name, .. }) => (String::new(), name),
        None => panic!("parse_name returned nothing for {s:?}"),
    }
}

#[test]
fn parses_given_family_and_comma_order_names_as_typed() {
    // pairs that Zotero keeps as typed (initials stay "F. R. S.")
    for use_comma in [false, true] {
        for first in ["First", "First Middle", "F. R. S."] {
            let s = if use_comma { format!("Last, {first}") } else { format!("{first} Last") };
            let (given, family) = clean(&s);
            assert_eq!(given, first, "given name of {s:?}");
            assert_eq!(family, "Last", "family name of {s:?}");
        }
    }
}

#[test]
fn parses_names_starting_with_unicode_letters() {
    let (given, family) = clean("\u{104}\u{17e}uolas \u{17d}olynas");
    assert_eq!(given, "\u{104}\u{17e}uolas");
    assert_eq!(family, "\u{17d}olynas");
}

#[test]
fn plain_names_split_the_way_zotero_clean_author_splits_them() {
    // The TS test compares these 14 names with Zotero's cleanAuthor through a live oracle; the answers below
    // are what Zotero returns for them (plain names: given/family order, comma order, initials, single word).
    let cases: [(&str, &str, &str); 14] = [
        ("First Last", "First", "Last"),
        ("First Middle Last", "First Middle", "Last"),
        ("F. R. S. Last", "F. R. S.", "Last"),
        ("Last, First", "First", "Last"),
        ("Last, First Middle", "First Middle", "Last"),
        ("Last, F. R. S.", "F. R. S.", "Last"),
        ("\u{104}\u{17e}uolas \u{17d}olynas", "\u{104}\u{17e}uolas", "\u{17d}olynas"),
        ("Madonna", "", "Madonna"),
        ("de la Fontaine, Jean", "Jean", "de la Fontaine"),
        ("O'Brien, Pat", "Pat", "O'Brien"),
        ("Mary-Jane Smith", "Mary-Jane", "Smith"),
        ("Smith, Mary-Jane", "Mary-Jane", "Smith"),
        ("J. R. R. Tolkien", "J. R. R.", "Tolkien"),
        ("Tolkien, J. R. R.", "J. R. R.", "Tolkien"),
    ];
    let mut problems = Vec::new();
    for (name, given, family) in cases {
        let got = clean(name);
        if got != (given.to_owned(), family.to_owned()) {
            problems.push(format!("{name}: expected {given}|{family}, got {}|{}", got.0, got.1));
        }
    }
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn blank_and_et_al_names_produce_no_creator() {
    assert!(parse_name("   ", "author").is_none());
    assert!(parse_name("others", "author").is_none());
    assert!(parse_name("Others", "author").is_none());
}

#[test]
fn ris_last_first_suffix_reads_as_last_and_first() {
    let out = crate::ris::parse_ris_json(
        "TY  - JOUR\nAU  - Smith, John, Jr.\nAU  - King, Martin Luther, Jr.\nTI  - T\nER  - \n",
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["errors"].as_array().map(Vec::len), Some(0), "{out}");
    let creators = &v["items"][0]["data"]["creators"];
    assert_eq!(
        *creators,
        serde_json::json!([
            { "creatorType": "author", "lastName": "Smith", "firstName": "John" },
            { "creatorType": "author", "lastName": "King", "firstName": "Martin Luther" },
        ])
    );
}

#[test]
fn a_name_of_only_commas_is_no_creator() {
    // A fuzzed RIS line "AU  - ," once became an author with an empty name, which is not valid Zotero data.
    for s in [",", " , ", ", ,", ",,,"] {
        assert!(parse_name(s, "author").is_none(), "{s:?}");
    }
    // A family name with nothing after the comma stays one name.
    assert!(matches!(
        parse_name("Smith,", "author"),
        Some(CreatorEntry::Single { name, .. }) if name == "Smith"
    ));
}
