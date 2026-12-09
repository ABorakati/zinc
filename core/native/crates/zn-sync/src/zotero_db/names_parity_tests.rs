// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn utc_sql_datetimes_survive_iso_round_trips_across_calendar_boundaries() {
    for (sql, iso, epoch_ms) in [
        ("1969-12-31 23:59:43", "1969-12-31T23:59:43Z", -17_000),
        ("1970-01-02 01:03:00", "1970-01-02T01:03:00Z", 90_180_000),
        (
            "2004-02-29 06:07:08",
            "2004-02-29T06:07:08Z",
            1_078_034_828_000,
        ),
    ] {
        assert!(is_sql_datetime(sql));
        assert_eq!(to_iso(Some(sql)), iso);
        assert_eq!(parse_iso_ms(sql), Some(epoch_ms));
        assert_eq!(parse_iso_ms(iso), Some(epoch_ms));
        assert_eq!(iso_to_sql(Some(iso)).as_deref(), Some(sql));
        assert_eq!(iso_to_sql(Some(sql)).as_deref(), Some(sql));
    }
    let minute = "1970-01-02 01:03";
    assert_eq!(parse_iso_ms(&to_iso(Some(minute))), Some(90_180_000));
    assert_eq!(
        iso_to_sql(Some(minute)).as_deref(),
        Some("1970-01-02 01:03:00")
    );
    assert_eq!(to_iso(None), "1970-01-01T00:00:00Z");
    assert_eq!(iso_to_sql(Some("")), None);
}

#[test]
fn utc_conversion_applies_offsets_and_discards_fractional_seconds() {
    for (source, sql) in [
        ("2036-03-01T00:19:24.98765+02:30", "2036-02-29 21:49:24"),
        ("2041-12-31T23:40:17-0330", "2042-01-01 03:10:17"),
        ("2042-01-01T01:10:17+02", "2041-12-31 23:10:17"),
        ("1969-12-31T23:59:59.876Z", "1969-12-31 23:59:59"),
    ] {
        assert_eq!(iso_to_sql(Some(source)).as_deref(), Some(sql), "{source}");
    }
    for invalid in [
        "2042-19-01T01:10Z",
        "2042-01-01T01:73Z",
        "2042-01-01T01:10+05:92",
        "late winter",
    ] {
        assert_eq!(parse_iso_ms(invalid), None, "{invalid}");
    }
}

#[test]
fn multipart_dates_keep_sortable_precision_and_the_original_display_text() {
    for (raw, prefix, year) in [
        ("2036-02-29", "2036-02-29", Some(2036)),
        ("2037-11", "2037-11-00", Some(2037)),
        ("2041", "2041-00-00", Some(2041)),
        ("2038-05/2038-09", "2038-05-00", Some(2038)),
        ("  March 9, 2039  ", "2039-03-09", Some(2039)),
        ("winter at the saltworks", "0000-00-00", None),
    ] {
        let stored = date_to_multipart(raw, 2043);
        assert_eq!(stored, format!("{prefix} {raw}"));
        assert_eq!(date_for_api(&stored), raw);
        assert_eq!(parse_year(Some(&stored)), year);
    }
    assert_eq!(date_to_multipart("", 2043), "");
    assert_eq!(date_for_api("2036-02-29"), "2036-02-29");
    assert_eq!(
        parse_year(Some("accession 73419, repaired 2041")),
        Some(2041)
    );
}

#[test]
fn creator_summary_prioritizes_authors_and_handles_institutional_names() {
    let names: Vec<Creator> = serde_json::from_value(serde_json::json!([
        {"creatorType": "editor", "lastName": "Brindle"},
        {"creatorType": "author", "name": "Zephyr Gauge Workshop"},
        {"creatorType": "author", "firstName": "Nela", "lastName": "Orchenn"},
        {"creatorType": "author", "lastName": "Duskell"}
    ]))
    .unwrap();
    assert_eq!(creators_summary(&names[..0]), "");
    assert_eq!(creators_summary(&names[..1]), "Brindle");
    assert_eq!(creators_summary(&names[..2]), "Zephyr Gauge Workshop");
    assert_eq!(
        creators_summary(&names[..3]),
        "Zephyr Gauge Workshop and Orchenn"
    );
    assert_eq!(creators_summary(&names), "Zephyr Gauge Workshop et al.");
    assert_eq!(
        normalize_for_search("<i>Ælïa</i> D’Orchenn—Brønd"),
        "aelia d'orchenn-brond"
    );
    assert_eq!(normalize_for_search_storage(Some("ZEFor")), None);
    assert_eq!(
        normalize_for_search_storage(Some("D’Orchenn")).as_deref(),
        Some("d'orchenn")
    );
}

#[test]
fn linked_attachment_paths_preserve_base_boundaries_and_file_names() {
    let base = "/vault/Calico";
    let raw = "attachments:facsimiles/Łuma.pdf";
    assert_eq!(
        to_relative_attachment_path("/VAULT/calico/facsimiles/Łuma.pdf", Some(base)),
        raw
    );
    assert_eq!(
        from_relative_attachment_path(raw, Some(base)).as_deref(),
        Some("/vault/Calico/facsimiles/Łuma.pdf")
    );
    assert_eq!(from_relative_attachment_path(raw, None), None);
    assert_eq!(to_relative_attachment_path(raw, Some(base)), raw);
    let outside = "/vault/Calico-East/facsimiles/Łuma.pdf";
    assert_eq!(to_relative_attachment_path(outside, Some(base)), outside);
    assert_eq!(
        from_relative_attachment_path(outside, None).as_deref(),
        Some(outside)
    );
    assert_eq!(
        to_relative_attachment_path(r"R:\Cairn\folios\ember.pdf", Some(r"r:\cairn\")),
        "attachments:folios/ember.pdf"
    );
    assert_eq!(
        valid_file_name(".<Ce\u{301}ra>:\r\n\t#9?.pdf"),
        "Céra #9.pdf"
    );
    assert_eq!(valid_file_name(".*?"), "_");
}
