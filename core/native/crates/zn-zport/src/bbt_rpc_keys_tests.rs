//! Port of `core/test/bbt/keys.test.ts` onto the key engine in `bbt_rpc.rs`
//! (`ensure_keys`, `flush_dirty`, `refresh_keys`, `get_key_infos`, `items_for_citekey`).
//!
//! The SQL triggers of the schema put every changed regular item into `bbt_dirty`, so the tests write through the normal
//! item update path or through raw SQL (as the Zotero sync does) and then ask for the keys.

use serde_json::json;

use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_bbt::types::KeyInfo;
use zn_db::db::collections::add_items_to_collection;
use zn_db::db::items::{list_items, ListOptions};

use super::test_support::*;
use super::{
    FLUSH_CHUNK, TAKEN_SQL, ensure_key, ensure_keys, fill_stored_citation_keys, flush_dirty,
    flush_dirty_with_progress, formula_version,
    get_bbt_settings, items_for_citekey, refresh_keys,
};

const D1: &str = "2024-01-01T00:00:00Z";
const D2: &str = "2024-01-02T00:00:00Z";
const D3: &str = "2024-01-03T00:00:00Z";

fn text_param(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn pinned(key: &str) -> Option<KeyInfo> {
    Some(KeyInfo {
        key: key.to_owned(),
        pinned: true,
    })
}

fn generated(key: &str) -> Option<KeyInfo> {
    Some(KeyInfo {
        key: key.to_owned(),
        pinned: false,
    })
}

/// How many unpinned keys come from an older formula than the current settings (the `staleKeyCount` of the TS side).
fn stale_count(db: &dyn zn_base::traits::SqlBackend) -> i64 {
    let fv = formula_version(&get_bbt_settings(db).expect("settings"));
    count(
        db,
        "SELECT count(*) AS n FROM bbt_keys WHERE pinned = 0 AND formula <> ?",
        &[SqlValue::Text(fv)],
    )
}

// ---------------------------------------------------------------- generation

#[test]
fn each_regular_item_gets_a_key_from_the_default_formula_notes_and_attachments_do_not() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(
        &db,
        "NOTE0001",
        json!({ "itemType": "note", "note": "<p>x</p>", "parentItem": "ITM00001" }),
        D2,
    );
    add_item(
        &db,
        "ATT00001",
        json!({
            "itemType": "attachment",
            "title": "pdf",
            "linkMode": "linked_url",
            "url": "https://example.org/a.pdf",
            "parentItem": "ITM00001"
        }),
        D3,
    );

    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));
    assert_eq!(info_of(&db, "NOTE0001"), None);
    assert_eq!(info_of(&db, "ATT00001"), None);
    assert_eq!(info_of(&db, "ITM00001"), generated(KEY_A));
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_keys", &[]), 1);
}

#[test]
fn keys_are_stored_with_the_pinned_flag_and_the_formula_version() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    key_of(&db, "ITM00001");

    let rows = db
        .query_rows(
            "SELECT key, pinned, formula FROM bbt_keys WHERE item_key = ?",
            &[text_param("ITM00001")],
        )
        .expect("read key row");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get_str("key"), Some(KEY_A));
    assert_eq!(rows[0].get_i64("pinned"), Some(0));
    let version = formula_version(&get_bbt_settings(&db).expect("settings"));
    assert!(!version.is_empty());
    assert_eq!(rows[0].get_str("formula"), Some(version.as_str()));
}

#[test]
fn duplicates_are_disambiguated_a_b_c_in_the_order_the_items_were_added() {
    let db = mem();
    // Inserted in the opposite order of their `dateAdded`: the date decides, not the row order.
    add_item(&db, "ITM00001", smith(), "2024-01-04T00:00:00Z");
    add_item(&db, "ITM00002", smith(), "2024-01-03T00:00:00Z");
    add_item(&db, "ITM00003", smith(), "2024-01-02T00:00:00Z");
    add_item(&db, "ITM00004", smith(), "2024-01-01T00:00:00Z");

    let keys: Vec<String> = ["ITM00004", "ITM00003", "ITM00002", "ITM00001"]
        .iter()
        .map(|k| key_of(&db, k).expect("key"))
        .collect();
    assert_eq!(
        keys,
        vec![
            KEY_A.to_owned(),
            format!("{KEY_A}a"),
            format!("{KEY_A}b"),
            format!("{KEY_A}c"),
        ]
    );
}

#[test]
fn duplicate_checking_ignores_case_by_default() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "title": "alpha beta gamma", "citationKey": "Smith2020" })),
        D1,
    );
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "title": "zeta", "citationKey": "smith2020" })),
        D2,
    );
    // Two pinned keys that differ only in case both stay as pinned.
    assert_eq!(info_of(&db, "ITM00001"), pinned("Smith2020"));
    assert_eq!(info_of(&db, "ITM00002"), pinned("smith2020"));

    set_setting(&db, "citekeyFormat", json!("'smith2020'"));
    add_item(
        &db,
        "ITM00003",
        smith_with(json!({ "title": "other" })),
        "2024-01-04T00:00:00Z",
    );
    // Ignoring case, both smith2020 and Smith2020 are taken.
    assert_eq!(key_of(&db, "ITM00003").as_deref(), Some("smith2020a"));

    // Case sensitive: the exact key smith2020 is still held by the second pinned item.
    set_setting(&db, "keyCaseInsensitive", json!(false));
    assert_eq!(
        refresh_keys(&db, Some(&["ITM00003".to_owned()])).expect("refresh"),
        1
    );
    assert_eq!(key_of(&db, "ITM00003").as_deref(), Some("smith2020a"));
}

#[test]
fn case_sensitive_duplicate_checking_lets_a_key_differ_from_a_pin_only_in_case() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "citationKey": "Smith2020" })),
        D1,
    );
    set_setting(&db, "citekeyFormat", json!("'smith2020'"));
    add_item(&db, "ITM00002", smith_with(json!({ "title": "other" })), D2);
    assert_eq!(key_of(&db, "ITM00002").as_deref(), Some("smith2020a"));

    set_setting(&db, "keyCaseInsensitive", json!(false));
    refresh_keys(&db, Some(&["ITM00002".to_owned()])).expect("refresh");
    assert_eq!(key_of(&db, "ITM00002").as_deref(), Some("smith2020"));
    assert_eq!(info_of(&db, "ITM00001"), pinned("Smith2020"));
}

#[test]
fn the_postfix_setting_changes_the_duplicate_suffix_numeric_and_uppercase() {
    for (postfix, suffix) in [("-%(n)s", "-1"), ("%(A)s", "A")] {
        let db = mem();
        set_setting(&db, "postfix", json!(postfix));
        add_item(&db, "ITM00001", smith(), D1);
        add_item(&db, "ITM00002", smith(), "2030-01-01T00:00:00Z");
        assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A), "{postfix}");
        assert_eq!(
            key_of(&db, "ITM00002"),
            Some(format!("{KEY_A}{suffix}")),
            "{postfix}"
        );
    }
}

#[test]
fn a_formula_with_an_alternative_falls_back_when_the_first_part_is_empty() {
    let db = mem();
    set_setting(
        &db,
        "citekeyFormat",
        json!("auth.len + year; title.lower.select(1,1) + year"),
    );
    add_item(
        &db,
        "ITM00001",
        json!({ "itemType": "book", "title": "Anonymous Works", "date": "1999" }),
        D1,
    );
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some("anonymous1999"));
}

#[test]
fn an_item_that_yields_no_text_gets_its_lower_case_item_key() {
    let db = mem();
    set_setting(&db, "citekeyFormat", json!("auth"));
    add_item(
        &db,
        "ITM00007",
        json!({ "itemType": "book", "title": "x" }),
        D1,
    );
    assert_eq!(key_of(&db, "ITM00007").as_deref(), Some("itm00007"));
}

// ---------------------------------------------------------------- pins

#[test]
fn the_citation_key_field_pins_a_key_and_overrides_generation() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "citationKey": "my-key" })),
        D1,
    );
    assert_eq!(info_of(&db, "ITM00001"), pinned("my-key"));
}

#[test]
fn a_citation_key_line_in_extra_pins_too_and_the_field_wins_when_both_exist() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "extra": "Citation Key: fromExtra\nother: line" })),
        D1,
    );
    assert_eq!(info_of(&db, "ITM00001"), pinned("fromExtra"));

    patch(&db, "ITM00001", json!({ "citationKey": "fromField" }));
    assert_eq!(flush_dirty(&db).expect("flush"), 1);
    assert_eq!(info_of(&db, "ITM00001"), pinned("fromField"));
}

#[test]
fn a_pinned_key_survives_edits_of_the_item() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    let key = key_of(&db, "ITM00001").expect("generated key");
    // What the pin route does: the current key moves into the Citation Key field.
    patch(&db, "ITM00001", json!({ "citationKey": key }));
    assert_eq!(info_of(&db, "ITM00001"), pinned(KEY_A));

    patch(
        &db,
        "ITM00001",
        json!({ "title": "A completely different title" }),
    );
    assert_eq!(info_of(&db, "ITM00001"), pinned(KEY_A));
}

#[test]
fn clearing_the_citation_key_field_generates_a_fresh_key() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "citationKey": "pinned1" })),
        D1,
    );
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some("pinned1"));

    patch(&db, "ITM00001", json!({ "citationKey": "" }));
    assert_eq!(info_of(&db, "ITM00001"), generated(KEY_A));
}

#[test]
fn a_generated_key_that_collides_with_a_pinned_key_moves_aside() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "citationKey": KEY_A })),
        D1,
    );
    add_item(&db, "ITM00002", smith(), D2);
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));
    assert_eq!(key_of(&db, "ITM00002"), Some(format!("{KEY_A}a")));
}

// ---------------------------------------------------------------- regeneration

#[test]
fn editing_a_field_that_matters_regenerates_an_unpinned_key() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));

    patch(&db, "ITM00001", json!({ "date": "2021" }));
    assert_eq!(
        key_of(&db, "ITM00001").as_deref(),
        Some("smithDeepLearningRadiology2021")
    );
    patch(&db, "ITM00001", json!({ "title": "Neural networks" }));
    assert_eq!(
        key_of(&db, "ITM00001").as_deref(),
        Some("smithNeuralNetworks2021")
    );
}

#[test]
fn changes_that_do_not_touch_the_key_inputs_keep_the_key_even_if_a_later_item_would_have_the_plain_key(
) {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(&db, "ITM00002", smith(), "2030-01-01T00:00:00Z");
    assert_eq!(key_of(&db, "ITM00002"), Some(format!("{KEY_A}a")));

    patch(&db, "ITM00002", json!({ "tags": [{ "tag": "x" }] }));
    assert_eq!(key_of(&db, "ITM00002"), Some(format!("{KEY_A}a")));
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));
}

#[test]
fn writes_that_bypass_the_api_are_picked_up_too() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));

    db.execute(
        "UPDATE items SET data = json_set(data, '$.date', '2019') WHERE key = ?",
        &[text_param("ITM00001")],
    )
    .expect("raw update");
    assert_eq!(
        key_of(&db, "ITM00001").as_deref(),
        Some("smithDeepLearningRadiology2019")
    );

    // A row inserted by raw SQL, as the Zotero sync does.
    let data = json!({
        "key": "SYNCED01",
        "itemType": "book",
        "title": "Synced Book",
        "creators": [{ "creatorType": "author", "lastName": "Wu" }],
        "date": "2001"
    })
    .to_string();
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES('SYNCED01', 'book', NULL, 'Synced Book', 'Wu', 2001, NULL, ?, '2024-02-01T00:00:00Z', '2024-02-01T00:00:00Z', 0, 1)",
        &[SqlValue::Text(data)],
    )
    .expect("raw insert");
    assert_eq!(key_of(&db, "SYNCED01").as_deref(), Some("wuSyncedBook2001"));

    // And a pinned key arriving through sync.
    db.execute(
        "UPDATE items SET data = json_set(data, '$.citationKey', 'synced-pin') WHERE key = 'SYNCED01'",
        &[],
    )
    .expect("raw pin");
    assert_eq!(info_of(&db, "SYNCED01"), pinned("synced-pin"));
}

#[test]
fn pinning_a_key_another_item_generated_gives_that_item_a_new_one() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "title": "Unrelated" })),
        D2,
    );
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));

    patch(&db, "ITM00002", json!({ "citationKey": KEY_A }));
    flush_dirty(&db).expect("one flush is enough");

    assert_eq!(info_of(&db, "ITM00002"), pinned(KEY_A));
    let other = key_of(&db, "ITM00001").expect("key");
    assert_ne!(other, KEY_A);
}

#[test]
fn stored_keys_fill_item_objects_that_have_none() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(&db, "ITM00002", smith(), D2);
    let mut items = [
        json!({ "key": "ITM00002" }),
        json!({ "key": "ITM00001", "citationKey": "keptAsIs" }),
    ];

    fill_stored_citation_keys(&db, &mut items).expect("fill");

    assert_eq!(items[0]["citationKey"], format!("{KEY_A}a"));
    assert_eq!(items[1]["citationKey"], "keptAsIs");
}

#[test]
fn flush_dirty_drains_the_dirty_list_and_reports_how_many_items_it_visited() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "title": "Second" })),
        D2,
    );
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_dirty", &[]), 2);
    assert_eq!(flush_dirty(&db).expect("flush"), 2);
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_dirty", &[]), 0);
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_keys", &[]), 2);
    assert_eq!(flush_dirty(&db).expect("flush again"), 0);
}

/// Looking up one key must not read the whole library: with 12,000 items that took 46 ms per
/// key tried, so every saved paper froze the window.
#[test]
fn looking_up_a_taken_key_starts_from_the_key_index() {
    let db = mem();
    let plan: Vec<String> = db
        .query_rows(
            &format!("EXPLAIN QUERY PLAN {TAKEN_SQL}"),
            &[text_param("smith2020"), text_param("ITM00001")],
        )
        .expect("plan")
        .iter()
        .filter_map(|r| r.get_str("detail").map(str::to_owned))
        .collect();
    assert!(
        plan[0].starts_with("SEARCH k USING INDEX bbt_keys_key"),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.contains("items_by_library")),
        "{plan:?}"
    );
}

#[test]
fn keys_stay_unique_when_a_flush_takes_several_chunks() {
    let db = mem();
    let total = FLUSH_CHUNK * 2 + 1;
    for n in 0..total {
        add_item(&db, &format!("ITM{n:05}"), smith(), D1);
    }
    assert_eq!(flush_dirty(&db).expect("flush"), total);
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_dirty", &[]), 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(DISTINCT lower(key)) AS n FROM bbt_keys",
            &[]
        ),
        total as i64
    );
}

#[test]
fn a_flush_reports_its_progress_between_its_transactions() {
    let db = mem();
    let total = FLUSH_CHUNK * 2 + 1;
    for n in 0..total {
        add_item(&db, &format!("ITM{n:05}"), smith(), D1);
    }
    let mut seen = Vec::new();
    let made = flush_dirty_with_progress(&db, |done, of| {
        let waiting = count(&db, "SELECT count(*) AS n FROM bbt_dirty", &[]);
        // Fails inside a transaction: other writers get their turn here.
        db.execute_batch("BEGIN IMMEDIATE; COMMIT;").expect("between transactions");
        seen.push((done, of, waiting as usize));
    })
    .expect("flush");
    assert_eq!(made, total);
    assert_eq!(
        seen,
        [0, FLUSH_CHUNK, FLUSH_CHUNK * 2, total].map(|done| (done, total, total - done))
    );
}

#[test]
fn raw_sql_writes_and_collection_changes_advance_the_change_counter() {
    let db = mem();
    let counter = |db: &dyn zn_base::traits::SqlBackend| {
        count(
            db,
            "SELECT value AS n FROM bbt_state WHERE name = 'changes'",
            &[],
        )
    };
    let start = counter(&db);

    add_item(&db, "ITM00001", smith(), D1);
    let after_insert = counter(&db);
    assert!(after_insert > start, "an inserted item counts as a change");

    db.execute(
        "UPDATE items SET data = json_set(data, '$.title', 'Synced title') WHERE key = ?",
        &[text_param("ITM00001")],
    )
    .expect("raw update");
    let after_update = counter(&db);
    assert!(
        after_update > after_insert,
        "a raw SQL edit counts as a change"
    );

    let collection = zn_db::db::collections::create_collection(
        &db,
        "Coll",
        None,
        None,
        zn_db::db::collections::CreateCollectionOptions::default(),
    )
    .expect("create collection")
    .key;
    add_items_to_collection(&db, &collection, &["ITM00001".to_owned()]).expect("add to collection");
    let after_collection = counter(&db);
    assert!(
        after_collection > after_update,
        "adding to a collection counts as a change"
    );

    db.execute(
        "DELETE FROM collection_items WHERE item_key = ?",
        &[text_param("ITM00001")],
    )
    .expect("raw remove from collection");
    let after_removal = counter(&db);
    assert!(
        after_removal > after_collection,
        "removing from a collection counts as a change"
    );

    db.execute("DELETE FROM items WHERE key = ?", &[text_param("ITM00001")])
        .expect("raw delete");
    assert!(
        counter(&db) > after_removal,
        "deleting an item counts as a change"
    );
}

#[test]
fn changing_the_formula_leaves_keys_alone_until_refresh_and_the_stale_count_says_how_many_are_old()
{
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "title": "Other thing", "citationKey": "pinnedB" })),
        D2,
    );
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A));
    assert_eq!(stale_count(&db), 0);

    set_setting(&db, "citekeyFormat", json!("auth.lower + year"));
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some(KEY_A), "untouched");
    assert_eq!(stale_count(&db), 1, "the pinned key is never stale");

    assert!(refresh_keys(&db, None).expect("refresh") > 0);
    assert_eq!(key_of(&db, "ITM00001").as_deref(), Some("smith2020"));
    assert_eq!(
        info_of(&db, "ITM00002"),
        pinned("pinnedB"),
        "pinned keys are never touched"
    );
    assert_eq!(stale_count(&db), 0);
}

#[test]
fn bulk_refresh_is_deterministic_the_earliest_item_keeps_the_plain_key() {
    let db = mem();
    // The later item is created first, so row order and date order disagree.
    add_item(&db, "ITM00001", smith(), "2021-01-01T00:00:00Z");
    add_item(&db, "ITM00002", smith(), "2020-01-01T00:00:00Z");
    ensure_keys(&db, &["ITM00001".to_owned(), "ITM00002".to_owned()]).expect("ensure keys");
    // Scramble the stored keys, then refresh.
    db.execute(
        "UPDATE bbt_keys SET key = ? WHERE item_key = 'ITM00002'",
        &[text_param(&format!("{KEY_A}a"))],
    )
    .expect("scramble");
    db.execute(
        "UPDATE bbt_keys SET key = ? WHERE item_key = 'ITM00001'",
        &[text_param(KEY_A)],
    )
    .expect("scramble");

    refresh_keys(&db, None).expect("refresh");
    assert_eq!(key_of(&db, "ITM00002").as_deref(), Some(KEY_A));
    assert_eq!(key_of(&db, "ITM00001"), Some(format!("{KEY_A}a")));
}

#[test]
fn trashing_a_duplicate_frees_its_key_and_restoring_it_does_not_create_a_clash() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), "2020-01-01T00:00:00Z");
    add_item(&db, "ITM00002", smith(), "2021-01-01T00:00:00Z");
    assert_eq!(key_of(&db, "ITM00002"), Some(format!("{KEY_A}a")));

    patch(&db, "ITM00001", json!({ "deleted": 1 }));
    add_item(&db, "ITM00003", smith(), "2022-01-01T00:00:00Z");
    assert_eq!(
        key_of(&db, "ITM00003").as_deref(),
        Some(KEY_A),
        "the first item is in the trash: its key is free"
    );

    patch(&db, "ITM00001", json!({ "deleted": 0 }));
    let restored = key_of(&db, "ITM00001").expect("restored key");
    assert_ne!(Some(restored), key_of(&db, "ITM00003"));
}

#[test]
fn deleting_an_item_removes_its_key_row() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    key_of(&db, "ITM00001");
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_keys", &[]), 1);

    db.execute("DELETE FROM items WHERE key = ?", &[text_param("ITM00001")])
        .expect("delete item");
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_keys", &[]), 0);
}

// ---------------------------------------------------------------- lookups, listing and search

#[test]
fn items_for_citekey_finds_by_key_case_insensitively() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    assert_eq!(
        items_for_citekey(&db, "SMITHdeeplearningradiology2020", 1).expect("lookup"),
        vec!["ITM00001".to_owned()]
    );
    assert!(items_for_citekey(&db, "nope", 1)
        .expect("lookup")
        .is_empty());
    assert!(
        items_for_citekey(&db, KEY_A, 2).expect("lookup").is_empty(),
        "another library has no such item"
    );
}

#[test]
fn items_for_citekey_skips_trashed_items_and_lists_pinned_ones_first() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "citationKey": "dup" })),
        D1,
    );
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "citationKey": "dup" })),
        D2,
    );
    add_item(
        &db,
        "ITM00003",
        smith_with(json!({ "citationKey": "dup" })),
        D3,
    );
    patch(&db, "ITM00002", json!({ "deleted": 1 }));

    assert_eq!(
        items_for_citekey(&db, "dup", 1).expect("lookup"),
        vec!["ITM00001".to_owned(), "ITM00003".to_owned()]
    );
}

#[test]
fn the_citation_key_column_and_sort_see_generated_and_pinned_keys() {
    let db = mem();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({ "title": "Zebras", "citationKey": "pinned-b" })),
        D2,
    );
    add_item(
        &db,
        "ITM00003",
        smith_with(json!({ "title": "Quagga", "citationKey": "Zeta-c" })),
        D3,
    );
    ensure_keys(
        &db,
        &[
            "ITM00001".to_owned(),
            "ITM00002".to_owned(),
            "ITM00003".to_owned(),
        ],
    )
    .expect("ensure keys");

    let list = list_items(
        &db,
        &ListOptions {
            fields: vec!["citationKey".to_owned()],
            sort: Some("citationKey".to_owned()),
            dir: Some("asc".to_owned()),
            limit: Some(10),
            ..Default::default()
        },
    )
    .expect("list items");

    let shown: Vec<(String, String)> = list
        .items
        .iter()
        .map(|i| {
            let key = i
                .fields
                .as_ref()
                .and_then(|f| f.get("citationKey"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            (i.key.clone(), key)
        })
        .collect();
    // Case-insensitive order: pinned-b, smithDeep..., Zeta-c.
    assert_eq!(
        shown,
        vec![
            ("ITM00002".to_owned(), "pinned-b".to_owned()),
            ("ITM00001".to_owned(), KEY_A.to_owned()),
            ("ITM00003".to_owned(), "Zeta-c".to_owned()),
        ]
    );
}

#[test]
fn quick_search_matches_citation_keys_after_the_keys_are_flushed() {
    let db = mem();
    add_item(
        &db,
        "ITM00001",
        smith_with(json!({ "title": "Quiet topic", "date": "1999" })),
        D1,
    );
    add_item(
        &db,
        "ITM00002",
        smith_with(json!({
            "title": "Another",
            "creators": [{ "creatorType": "author", "lastName": "Other" }]
        })),
        D2,
    );
    patch(&db, "ITM00001", json!({ "citationKey": "zzmarker2" }));
    // The app's scheduler flushes every second; the search itself never pays for it.
    flush_dirty(&db).expect("flush");

    let found = list_items(
        &db,
        &ListOptions {
            q: Some("zzmarker".to_owned()),
            ..Default::default()
        },
    )
    .expect("quick search");
    let keys: Vec<&str> = found.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, vec!["ITM00001"]);
}

#[test]
fn items_that_never_had_a_key_get_one_when_asked() {
    let db = mem();
    let data = json!({
        "key": "OLDITEM1",
        "itemType": "book",
        "title": "Old Book",
        "creators": [{ "creatorType": "author", "lastName": "Li" }],
        "date": "1990"
    })
    .to_string();
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES('OLDITEM1', 'book', NULL, 'Old Book', 'Li', 1990, NULL, ?, '2024-02-01T00:00:00Z', '2024-02-01T00:00:00Z', 0, 1)",
        &[SqlValue::Text(data)],
    )
    .expect("raw insert");
    db.execute("DELETE FROM bbt_dirty", &[])
        .expect("clear dirty");
    db.execute("DELETE FROM bbt_keys", &[]).expect("clear keys");
    assert_eq!(flush_dirty(&db).expect("flush"), 0);

    assert_eq!(key_of(&db, "OLDITEM1").as_deref(), Some("liOldBook1990"));
}

// ---------------------------------------------------------------- file names

/// A file is named with the key that Zinc shows, also in the moment when its paper is added.
#[test]
fn a_file_name_has_the_citation_key_of_its_paper() {
    use zn_db::files::zotmoov::{make_citation_keys_with, name_from_paper, pattern_file_name};

    make_citation_keys_with(ensure_key);
    let db = mem();
    let name = |key: &str| pattern_file_name(&db, "{{ citationKey }}", Some(key), "undefined", false).unwrap();
    add_item(&db, "ITM00001", smith(), D1);
    add_item(&db, "ITM00002", smith(), D2);
    assert_eq!(name("ITM00001").as_deref(), Some(KEY_A));
    assert_eq!(count(&db, "SELECT count(*) AS n FROM bbt_keys", &[]), 1, "the other papers can wait");
    assert_eq!(name("ITM00001"), key_of(&db, "ITM00001"));
    assert_eq!(name("ITM00002"), key_of(&db, "ITM00002"), "two papers that would get the same key");
    assert_ne!(name("ITM00001"), name("ITM00002"));

    let pinned_in = |field: &str, text: &str| {
        let mut data = smith();
        data[field] = json!(text);
        data
    };
    add_item(&db, "ITM00003", pinned_in("extra", "note\nCitation Key: inExtra2026\nmore"), D3);
    add_item(&db, "ITM00004", pinned_in("extra", "citation-key: other2026"), D3);
    add_item(&db, "ITM00005", pinned_in("citationKey", "own:2026"), D3);
    assert_eq!(name("ITM00003").as_deref(), Some("inExtra2026"));
    assert_eq!(name("ITM00004"), key_of(&db, "ITM00004"));
    assert_eq!(key_of(&db, "ITM00005").as_deref(), Some("own:2026"));
    assert_eq!(name("ITM00005").as_deref(), Some("own2026"), "a file name cannot have a colon");

    // A new pin is used at once, and a paper without anything for the formula still has a key.
    db.execute(
        "UPDATE items SET data = json_set(data, '$.citationKey', 'pinnedNow') WHERE key = 'ITM00001'",
        &[],
    )
    .unwrap();
    assert_eq!(name("ITM00001").as_deref(), Some("pinnedNow"));
    add_item(&db, "ITM00006", json!({ "itemType": "document" }), D3);
    assert!(name("ITM00006").is_some_and(|name| Some(name) == key_of(&db, "ITM00006")));

    // Without any key, as with a formula that cannot run, the file gets the usual name.
    db.execute_batch("DELETE FROM bbt_keys; PRAGMA query_only = 1").unwrap();
    assert_eq!(name("ITM00002"), None);
    let settings = zn_db::files::storage::storage_view(&Default::default(), None, None);
    let settings = zn_db::files::storage::StorageView { file_pattern: "{{ citationKey }}".to_owned(), ..settings };
    let usual = pattern_file_name(&db, zn_db::files::name_template::DEFAULT_FILE_NAME, Some("ITM00002"), "", false).unwrap();
    assert!(usual.is_some());
    assert_eq!(name_from_paper(&db, &settings, Some("ITM00002")).unwrap(), usual);
}
