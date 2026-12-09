// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn isbn_forms_validate_and_converge_on_the_same_edition_key() {
    for (isbn, expected) in [
        ("1976403219", "9781976403217"),
        ("9781976403217", "9781976403217"),
        ("1-739-84620-6", "9781739846206"),
        ("978-1-739-84620-6", "9781739846206"),
        ("197640326X", "9781976403262"),
        ("1-976\u{a0}40326-x", "9781976403262"),
        ("979-1-986-24610-0", "9791986246100"),
        ("1986246108", "9781986246101"),
        ("1947286315", "9781947286313"),
    ] {
        let digits: String = isbn
            .chars()
            .filter(|ch| *ch != '-' && !ch.is_whitespace())
            .collect();
        assert!(isbn_valid(&digits), "{isbn:?}");
        assert_eq!(normalize_isbn(isbn).as_deref(), Some(expected), "{isbn:?}");
    }
}

#[test]
fn isbn_validation_rejects_bad_checksums_and_invalid_alphabet() {
    for input in [
        "1976403218",
        "9781976403218",
        "19764032X6",
        "978197640326X",
        "１９７６４０３２１９",
        "197640321",
        "",
    ] {
        assert!(!isbn_valid(input), "{input:?}");
        assert_eq!(normalize_isbn(input), None, "{input:?}");
    }
    let parsed = parse_identifiers("ISBN-13: 978-1-976-40321-8");
    assert!(parsed.ids.is_empty());
    assert_eq!(parsed.unknown, ["isbn-13:978-1-976-40321-8"]);
}

fn identifier_pairs(text: &str) -> Vec<(IdKind, String)> {
    parse_identifiers(text)
        .ids
        .into_iter()
        .map(|entry| (entry.kind, entry.id))
        .collect()
}

#[test]
fn mixed_paste_keeps_first_occurrence_and_reports_unrecognized_tokens() {
    let text = "DOI: 10.5555/QUARTZ-LOOM,\r\nhttps://doi.org/10.5555/quartz-loom; \
        PMID:\u{a0}814206731 000842731 https://pubmed.ncbi.nlm.nih.gov/814206731/?view=abstract\n\
        ISBN-10 1-976-40326-x; ISBN-13:9781976403262 pmcid:pmc84271903 \
        shelf-code 8456392107";
    let result = parse_identifiers(text);
    assert_eq!(
        identifier_pairs(text),
        [
            (IdKind::Doi, "10.5555/quartz-loom".into()),
            (IdKind::Pmid, "814206731".into()),
            (IdKind::Pmid, "842731".into()),
            (IdKind::Isbn, "9781976403262".into()),
            (IdKind::Pmcid, "PMC84271903".into()),
        ]
    );
    assert_eq!(result.ids[0].raw, "10.5555/QUARTZ-LOOM");
    assert_eq!(result.unknown, ["shelf-code", "8456392107"]);
    assert_eq!(
        serde_json::from_str::<ParsedIdentifiers>(&parse_identifiers_json(text)).unwrap(),
        result
    );
}

#[test]
fn doi_cleanup_handles_resolver_urls_escaping_and_surrounding_punctuation() {
    for (input, expected) in [
        (
            "<http://dx.doi.org/10.5555/RIME-LENS.>",
            "10.5555/rime-lens",
        ),
        ("(10.5555/BRASS(42)).", "10.5555/brass(42)"),
        ("https://doi.org/10.5555/FOG%5B7%5D", "10.5555/fog[7]"),
    ] {
        assert_eq!(
            identifier_pairs(input),
            [(IdKind::Doi, expected.into())],
            "{input}"
        );
    }
    for input in [
        "doi:10.555/short-prefix",
        "doi:10.5555/",
        "xpmc84271903",
        "PMID:814206731a",
    ] {
        let result = parse_identifiers(input);
        assert!(result.ids.is_empty(), "{input}");
        assert_eq!(result.unknown, [input]);
    }
}

#[test]
fn arxiv_forms_drop_versions_from_current_and_legacy_identifiers() {
    assert_eq!(
        identifier_pairs(
            "arXiv: 3104.08276v8 https://arxiv.org/pdf/3104.08276v9.pdf \
            2909.6428v3 arXiv:astro-ph.CO/0612748V12 https://arxiv.org/abs/math/0506721v2"
        ),
        [
            (IdKind::Arxiv, "3104.08276".into()),
            (IdKind::Arxiv, "2909.6428".into()),
            (IdKind::Arxiv, "astro-ph.CO/0612748".into()),
            (IdKind::Arxiv, "math/0506721".into()),
        ]
    );
    assert_eq!(
        find_arxiv_id("See ArXiv \t : 3104.08276v8 [cs.DL]").as_deref(),
        Some("3104.08276")
    );
    assert_eq!(find_arxiv_id("see 3104.08276v8 without a label"), None);
    assert!(
        parse_identifiers("arXiv:3104.827 math/050672")
            .ids
            .is_empty()
    );
}
