// Ported from core/test/zotero-compat/date.test.ts "#sqlToDate()": Zotero stores SQL dates in UTC; `to_iso`,
// `parse_iso_ms` and `iso_to_sql` are the SQL <-> ISO converters (the epoch value comes from the TS test).

#[test]
fn sql_utc_date_converts_to_the_right_instant() {
    assert_eq!(parse_iso_ms(&to_iso(Some("2016-02-27 22:00:00"))), Some(1_456_610_400_000));
}

#[test]
fn sql_utc_date_without_seconds_converts_to_the_same_instant() {
    assert_eq!(parse_iso_ms(&to_iso(Some("2016-02-27 22:00"))), Some(1_456_610_400_000));
}

#[test]
fn iso_to_sql_is_the_inverse_of_to_iso() {
    assert_eq!(
        iso_to_sql(Some(&to_iso(Some("2016-02-27 22:00:00")))).as_deref(),
        Some("2016-02-27 22:00:00")
    );
}
