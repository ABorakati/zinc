//! Full saved / advanced searches: every operator family runs through the compiled SQL
//! engine (collections, tags, notes, dates, attachment file types), the four options
//! round-trip when a saved search is edited, subcollections widen the results, the list
//! view and `compile_search` agree, and Zotero's saved-search rows keep their options.

use serde_json::json;
use zn_db::db::items::{list_items, ExtraFilter, ListOptions};
use zn_search::searches::eval::{convert_conditions, ZoteroRawCondition};
use zn_search::searches::store::{
    create_saved_search, get_saved_search, list_saved_searches, update_saved_search, SystemClock,
};
use zn_search::searches::types::{MatchMode, SavedSearch};
use zn_ui_state::backend::saved_search_full::{
    compile_def, editor_operator, extra_filter, preview, to_definition,
};
use zn_ui_state::{
    SavedSearchCondition, SavedSearchDef as Definition, SavedSearchOptions,
};
use zn_ui_tests::{seed_keys, EnvIsolationGuard, TempLibraryFixture};

fn condition(field: &str, operator: &str, value: &str) -> SavedSearchCondition {
    SavedSearchCondition {
        field: field.to_owned(),
        operator: operator.to_owned(),
        value: value.to_owned(),
    }
}

fn definition(
    conditions: &[(&str, &str, &str)],
    match_all: bool,
    options: SavedSearchOptions,
) -> Definition {
    Definition {
        key: "TEST0001".to_owned(),
        name: "Test search".to_owned(),
        match_all,
        conditions: conditions
            .iter()
            .map(|(field, operator, value)| condition(field, operator, value))
            .collect(),
        options,
    }
}

/// The keys the item list shows for a saved search: exactly what a saved-search view runs.
fn view_keys(db: &dyn zn_base::traits::SqlBackend, def: &Definition) -> Vec<String> {
    let opts = ListOptions {
        library: Some(1),
        limit: Some(1000),
        offset: Some(0),
        extra_filter: Some(extra_filter(db, def)),
        ..Default::default()
    };
    list_items(db, &opts)
        .expect("list the saved-search view")
        .items
        .into_iter()
        .map(|item| item.key)
        .collect()
}

#[test]
fn every_operator_family_runs_through_the_compiled_engine() {
    let fixture = TempLibraryFixture::seeded("ss-full-operators").expect("seed fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");

    let cases: Vec<(&str, &[(&str, &str, &str)], bool, usize)> = vec![
        (
            "title contains",
            &[("title", "contains", "foundation")],
            true,
            2,
        ),
        (
            "title begins with",
            &[("title", "beginsWith", "Diagnostic")],
            true,
            2,
        ),
        (
            "title is (exact, case-insensitive)",
            &[(
                "title",
                "is",
                "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
            )],
            true,
            2,
        ),
        (
            "title does not contain",
            &[("title", "doesNotContain", "foundation")],
            true,
            6,
        ),
        (
            "creator contains",
            &[("creator", "contains", "Borakati")],
            true,
            2,
        ),
        ("tag is", &[("tag", "is", "rtl")], true, 2),
        (
            "tag does not contain",
            &[("tag", "doesNotContain", "review")],
            true,
            4,
        ),
        (
            "collection is",
            &[("collection", "is", seed_keys::COL_RTL)],
            true,
            2,
        ),
        ("item type is", &[("itemType", "is", "book")], true, 3),
        (
            "publication contains",
            &[("publicationTitle", "contains", "Lancet")],
            true,
            2,
        ),
        ("year is after", &[("year", "isAfter", "2025")], true, 3),
        (
            "attachment file type is",
            &[("attachmentFileType", "is", "pdf")],
            true,
            2,
        ),
        (
            "date added in the last",
            &[("dateAdded", "isInTheLast", "7 days")],
            true,
            8,
        ),
        (
            "note words with parents",
            &[("note", "contains", "calibration")],
            true,
            1,
        ),
    ];

    for (label, conditions, match_all, expected) in cases {
        let def = definition(conditions, match_all, SavedSearchOptions::default());
        let keys = view_keys(&db, &def);
        assert_eq!(
            keys.len(),
            expected,
            "{label} listed {keys:?} for {conditions:?}"
        );
    }

    // Top-level only: the note lives under the Lancet item, so a note condition matches nothing.
    let top_level = definition(
        &[("note", "contains", "calibration")],
        true,
        SavedSearchOptions {
            top_level_only: true,
            ..Default::default()
        },
    );
    assert!(
        view_keys(&db, &top_level).is_empty(),
        "top-level only ignores child notes"
    );

    // All fields & tags looks at creator JSON, tags and every text field.
    let any_field = definition(
        &[("anyField", "contains", "Borakati")],
        true,
        SavedSearchOptions::default(),
    );
    assert_eq!(view_keys(&db, &any_field).len(), 2);

    // Any of two conditions is a union.
    let either = definition(
        &[("itemType", "is", "book"), ("tag", "is", "RTL")],
        false,
        SavedSearchOptions::default(),
    );
    assert_eq!(view_keys(&db, &either).len(), 4);
}

#[test]
fn options_round_trip_when_a_saved_search_is_edited() {
    let fixture = TempLibraryFixture::seeded("ss-full-options").expect("seed fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");

    let all_options = json!({
        "match": "any",
        "includeParentsAndChildren": true,
        "searchSubcollections": true,
        "topLevelOnly": false,
        "includeTrash": true,
    });
    let created = create_saved_search(
        &db,
        &json!({
            "name": "Every option",
            "conditions": [{ "field": "tag", "operator": "is", "value": "RTL" }],
            "options": all_options,
        }),
        &SystemClock,
    )
    .expect("create the saved search");
    assert_eq!(created.options.match_mode, MatchMode::Any);
    assert!(created.options.include_parents_and_children);
    assert!(created.options.search_subcollections);
    assert!(created.options.include_trash);

    // Editing only the name (what a rename patch does) keeps every option.
    let renamed = update_saved_search(
        &db,
        &created.key,
        &json!({ "name": "Renamed search" }),
        &SystemClock,
    )
    .expect("rename the saved search");
    assert_eq!(renamed.name, "Renamed search");
    assert_eq!(renamed.options, created.options);

    // Editing the rows keeps the options unless the patch replaces them.
    let edited = update_saved_search(
        &db,
        &created.key,
        &json!({
            "conditions": [{ "field": "title", "operator": "contains", "value": "foundation" }],
        }),
        &SystemClock,
    )
    .expect("edit the conditions");
    assert_eq!(edited.conditions.len(), 1);
    assert_eq!(edited.options, created.options, "options survive an edit");

    // The editor reads them back and converts them to the engine untouched.
    let reloaded = get_saved_search(&db, &created.key)
        .expect("read the saved search")
        .expect("the saved search exists");
    let editor = Definition {
        key: reloaded.key.clone(),
        name: reloaded.name.clone(),
        match_all: reloaded.options.match_mode == MatchMode::All,
        conditions: reloaded
            .conditions
            .iter()
            .map(|c| SavedSearchCondition {
                field: c.field.clone(),
                operator: editor_operator(c.operator).to_owned(),
                value: c.value.clone(),
            })
            .collect(),
        options: SavedSearchOptions {
            include_parents_and_children: reloaded.options.include_parents_and_children,
            search_subcollections: reloaded.options.search_subcollections,
            top_level_only: reloaded.options.top_level_only,
            include_trash: reloaded.options.include_trash,
        },
    };
    let engine = to_definition(&editor).expect("convert the editor rows");
    assert_eq!(engine.options.match_mode, MatchMode::Any);
    assert!(engine.options.include_parents_and_children);
    assert!(engine.options.search_subcollections);
    assert!(engine.options.include_trash);
    assert_eq!(engine.conditions.len(), 1);
}

#[test]
fn the_subcollections_option_widens_the_results() {
    let fixture = TempLibraryFixture::seeded("ss-full-subcollections").expect("seed fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");

    // COL_META is a child of COL_CLINICAL; the NEJM item is only in COL_META.
    let without = definition(
        &[("collection", "is", seed_keys::COL_CLINICAL)],
        true,
        SavedSearchOptions::default(),
    );
    let keys = view_keys(&db, &without);
    assert_eq!(keys.len(), 3, "the parent collection alone: {keys:?}");
    assert!(!keys.contains(&seed_keys::ITEM_NEJM.to_owned()));

    let with = definition(
        &[("collection", "is", seed_keys::COL_CLINICAL)],
        true,
        SavedSearchOptions {
            search_subcollections: true,
            ..Default::default()
        },
    );
    let keys = view_keys(&db, &with);
    assert_eq!(keys.len(), 4, "subcollections add NEJM: {keys:?}");
    assert!(keys.contains(&seed_keys::ITEM_NEJM.to_owned()));
}

#[test]
fn the_view_and_compile_search_agree_and_the_preview_matches() {
    let fixture = TempLibraryFixture::seeded("ss-full-agree").expect("seed fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");

    let conditions = vec![
        condition("title", "contains", "foundation"),
        condition("tag", "isNot", "Methodology"),
    ];
    let def = Definition {
        key: "TEST0002".to_owned(),
        name: "Agree".to_owned(),
        match_all: true,
        conditions: conditions.clone(),
        options: SavedSearchOptions::default(),
    };

    let compiled = compile_def(&db, &def).expect("compile the definition");
    assert!(!compiled.empty);
    let engine_keys: Vec<String> = list_items(
        &db,
        &ListOptions {
            library: Some(1),
            limit: Some(1000),
            offset: Some(0),
            extra_filter: Some(ExtraFilter {
                sql: compiled.sql,
                params: compiled.params,
                include_trash: compiled.include_trash,
            }),
            ..Default::default()
        },
    )
    .expect("list through compile_search")
    .items
    .into_iter()
    .map(|item| item.key)
    .collect();

    let view = view_keys(&db, &def);
    assert_eq!(view, engine_keys, "the view runs the compiled search");

    let live = preview(
        &db,
        1,
        true,
        &conditions,
        SavedSearchOptions::default(),
        100,
    );
    assert!(live.error.is_none());
    assert_eq!(live.total as usize, view.len());
    assert_eq!(
        live.items
            .iter()
            .map(|i| i.key.clone())
            .collect::<Vec<_>>()
            .len(),
        view.len()
    );

    // A search that cannot compile matches nothing instead of the whole library.
    let broken = Definition {
        key: "TEST0003".to_owned(),
        name: "Broken".to_owned(),
        match_all: true,
        conditions: vec![condition("noSuchField", "contains", "x")],
        options: SavedSearchOptions::default(),
    };
    assert!(compile_def(&db, &broken).is_err());
    assert_eq!(extra_filter(&db, &broken).sql, "0");
    assert_eq!(view_keys(&db, &broken).len(), 0);

    // Blank values are skipped, and a search with none left matches nothing.
    let blank = Definition {
        key: "TEST0004".to_owned(),
        name: "Blank".to_owned(),
        match_all: true,
        conditions: vec![condition("title", "contains", "  ")],
        options: SavedSearchOptions::default(),
    };
    assert!(compile_def(&db, &blank).expect("compiles").empty);
}

#[test]
fn zotero_saved_search_rows_keep_their_options() {
    let rows = vec![
        ZoteroRawCondition {
            condition: "joinMode".to_owned(),
            operator: "any".to_owned(),
            value: String::new(),
        },
        ZoteroRawCondition {
            condition: "noChildren".to_owned(),
            operator: "true".to_owned(),
            value: String::new(),
        },
        ZoteroRawCondition {
            condition: "recursive".to_owned(),
            operator: "true".to_owned(),
            value: String::new(),
        },
        ZoteroRawCondition {
            condition: "deleted".to_owned(),
            operator: "1".to_owned(),
            value: String::new(),
        },
        ZoteroRawCondition {
            condition: "quicksearch-titleAndCreator".to_owned(),
            operator: "contains".to_owned(),
            value: "foundation".to_owned(),
        },
    ];
    let converted = convert_conditions("From Zotero", &rows);
    assert!(converted.skipped.is_empty(), "{:?}", converted.skipped);
    assert_eq!(converted.options.match_mode, MatchMode::Any);
    assert!(converted.options.top_level_only);
    assert!(converted.options.search_subcollections);
    assert!(converted.options.include_trash);
    // Zotero's quick search row becomes "title contains X" or "creator contains X".
    assert_eq!(converted.conditions.len(), 2);
    assert!(converted
        .conditions
        .iter()
        .any(|c| c.field == "title" && c.value == "foundation"));
    assert!(converted
        .conditions
        .iter()
        .any(|c| c.field == "creator" && c.value == "foundation"));

    // Unsupported operators are reported, not silently dropped from the list count.
    let unsupported = convert_conditions(
        "Bad row",
        &[ZoteroRawCondition {
            condition: "title".to_owned(),
            operator: "matchesRegex".to_owned(),
            value: "^a".to_owned(),
        }],
    );
    assert!(unsupported.conditions.is_empty());
    assert_eq!(unsupported.skipped.len(), 1);
}

#[test]
fn saving_a_full_search_keeps_it_after_a_reload() {
    let fixture = TempLibraryFixture::seeded("ss-full-save").expect("seed fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let db = fixture.open_db().expect("open fixture");

    let key = create_saved_search(
        &db,
        &json!({
            "name": "Subcollection review",
            "conditions": [
                { "field": "collection", "operator": "is", "value": seed_keys::COL_CLINICAL },
                { "field": "tag", "operator": "is", "value": "Review" },
            ],
            "options": {
                "match": "all",
                "includeParentsAndChildren": true,
                "searchSubcollections": true,
                "topLevelOnly": false,
                "includeTrash": false,
            },
        }),
        &SystemClock,
    )
    .expect("save the search")
    .key;

    let reloaded: Vec<SavedSearch> = list_saved_searches(&db)
        .expect("list saved searches")
        .into_iter()
        .filter(|s| s.key == key)
        .collect();
    assert_eq!(reloaded.len(), 1);
    let saved = &reloaded[0];
    assert!(saved.options.search_subcollections);
    assert!(saved.options.include_parents_and_children);
    assert!(!saved.options.include_trash);

    let def = Definition {
        key: saved.key.clone(),
        name: saved.name.clone(),
        match_all: saved.options.match_mode == MatchMode::All,
        conditions: saved
            .conditions
            .iter()
            .map(|c| SavedSearchCondition {
                field: c.field.clone(),
                operator: editor_operator(c.operator).to_owned(),
                value: c.value.clone(),
            })
            .collect(),
        options: SavedSearchOptions {
            include_parents_and_children: saved.options.include_parents_and_children,
            search_subcollections: saved.options.search_subcollections,
            top_level_only: saved.options.top_level_only,
            include_trash: saved.options.include_trash,
        },
    };
    assert_eq!(
        view_keys(&db, &def).len(),
        3,
        "Lancet, NEJM (subcollection) and the duplicate carry the Review tag"
    );

    // `now` only matters for isInTheLast; a fixed clock keeps that family deterministic.
}
