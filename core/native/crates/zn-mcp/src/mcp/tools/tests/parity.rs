//! Parity tests for `core/test/mcp/mcp.test.ts`: the tool list, pagination and group-library rows.

use super::*;

fn names_of(v: &Value, key: &str, field: &str) -> Vec<String> {
    v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i[field].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn tool_list_is_exactly_the_documented_names_with_the_right_annotations() {
    let defs = builtin_tool_defs();
    let mut names: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
    names.sort();
    let mut expected: Vec<String> = [
        "add_items",
        "add_tags",
        "add_to_collection",
        "agent_file_changed",
        "apply_reference_updates",
        "backup_library",
        "cite_cluster",
        "create_agent_file",
        "create_collection",
        "export_items",
        "find_reference_updates",
        "format_bibliography",
        "format_document",
        "get_annotations",
        "get_file_path",
        "get_fulltext",
        "get_item",
        "import_items",
        "join_backup_files",
        "list_collections",
        "list_items",
        "list_libraries",
        "manage_agent_file",
        "manage_collections",
        "manage_notes",
        "manage_tags",
        "pdf_annotate",
        "pdf_edit",
        "pdf_inspect",
        "pdf_render_page",
        "refresh_rich_citations",
        "remove_from_collection",
        "remove_tags",
        "restore_item",
        "scan_document_citations",
        "search_library",
        "trash_item",
        "update_item",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    expected.sort();
    assert_eq!(names, expected);

    let by: HashMap<&str, &ToolDef> = defs.iter().map(|d| (d.name.as_str(), d)).collect();
    assert!(by["search_library"].annotations.read_only_hint);
    assert!(by["trash_item"].annotations.destructive_hint);
    assert!(!by["add_tags"].annotations.read_only_hint);
    for backup in ["backup_library", "join_backup_files"] {
        assert!(by[backup].annotations.destructive_hint);
        assert!(!by[backup].annotations.read_only_hint);
    }
    // every read tool is read-only and never destructive
    for read in [
        "list_libraries",
        "search_library",
        "list_items",
        "get_item",
        "get_fulltext",
        "get_annotations",
        "list_collections",
        "get_file_path",
        "cite_cluster",
        "refresh_rich_citations",
        "pdf_inspect",
        "pdf_render_page",
    ] {
        assert!(by[read].annotations.read_only_hint, "{read}");
        assert!(!by[read].annotations.destructive_hint, "{read}");
    }
    assert!(!by["scan_document_citations"].annotations.destructive_hint);
    assert!(!by["pdf_annotate"].annotations.read_only_hint);
    assert!(by["pdf_annotate"].annotations.destructive_hint);
    assert!(!by["pdf_edit"].annotations.read_only_hint);
    assert!(by["pdf_edit"].annotations.destructive_hint);
    assert!(!by["add_items"].annotations.read_only_hint);
    assert!(!by["add_items"].annotations.destructive_hint);
    assert!(by["add_items"].annotations.idempotent_hint);
    assert!(by["add_items"].annotations.open_world_hint);
    assert!(by["find_reference_updates"].annotations.read_only_hint);
    assert!(!by["find_reference_updates"].annotations.destructive_hint);
    assert!(by["find_reference_updates"].annotations.idempotent_hint);
    assert!(by["find_reference_updates"].annotations.open_world_hint);
    assert!(!by["apply_reference_updates"].annotations.read_only_hint);
    assert!(by["apply_reference_updates"].annotations.destructive_hint);
    assert!(by["apply_reference_updates"].annotations.idempotent_hint);
    assert!(!by["apply_reference_updates"].annotations.open_world_hint);
    for mgmt in ["manage_notes", "manage_collections", "manage_tags"] {
        assert!(!by[mgmt].annotations.read_only_hint, "{mgmt}");
        assert!(by[mgmt].annotations.destructive_hint, "{mgmt}");
        assert!(!by[mgmt].annotations.open_world_hint, "{mgmt}");
    }
}

#[test]
fn search_library_paginates_and_reports_how_many_it_returned() {
    let fx = build_fixture();
    let (_, first, err) = call(&fx, "search_library", json!({ "query": "imaging", "limit": 1 }));
    assert!(!err);
    let first = first.unwrap();
    assert!(first["total"].as_i64().unwrap() >= 2);
    assert_eq!(first["returned"], 1);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["hits"].as_array().unwrap().len(), 1);

    let (_, second, _) = call(
        &fx,
        "search_library",
        json!({ "query": "imaging", "limit": 1, "offset": 1 }),
    );
    let second = second.unwrap();
    assert_eq!(second["offset"], 1);
    assert_eq!(second["returned"], 1);
    assert_ne!(first["hits"][0]["key"], second["hits"][0]["key"]);
    assert_eq!(first["total"], second["total"]);
}

#[test]
fn list_items_filters_by_collection_and_pages_with_limit_and_offset() {
    let fx = build_fixture();
    let (_, col, _) = call(&fx, "list_items", json!({ "collection": "COLLAAA1" }));
    let col = col.unwrap();
    assert_eq!(col["total"], 1);
    assert_eq!(col["items"][0]["key"], "AAAAAAA1");

    let (_, page, _) = call(&fx, "list_items", json!({ "limit": 1, "offset": 1 }));
    let page = page.unwrap();
    assert_eq!(page["returned"], 1);
    assert_eq!(page["offset"], 1);
    // the trashed item is not part of the three live ones
    assert_eq!(page["total"], 3);
}

#[test]
fn group_libraries_reach_list_items_search_collections_and_refuse_writes_when_read_only() {
    let fx = build_fixture();
    let g = upsert_group_library(
        &fx.db,
        &GroupInfo {
            group_id: 100,
            name: "Lab".into(),
            editable: true,
            files_editable: true,
            version: 1,
        },
    )
    .unwrap();
    let ro = upsert_group_library(
        &fx.db,
        &GroupInfo {
            group_id: 200,
            name: "Journal club".into(),
            editable: true,
            files_editable: true,
            version: 1,
        },
    )
    .unwrap();
    let mut gm = Map::new();
    gm.insert("itemType".into(), json!("journalArticle"));
    gm.insert("title".into(), json!("Pancreatic group paper"));
    let made = create_item(&fx.db, &gm, Some(g.id), Default::default()).unwrap();
    let mut rm = Map::new();
    rm.insert("itemType".into(), json!("journalArticle"));
    rm.insert("title".into(), json!("Pancreatic read-only paper"));
    create_item(&fx.db, &rm, Some(ro.id), Default::default()).unwrap();
    // the group stops letting this user edit
    upsert_group_library(
        &fx.db,
        &GroupInfo {
            group_id: 200,
            name: "Journal club".into(),
            editable: false,
            files_editable: false,
            version: 2,
        },
    )
    .unwrap();
    rebuild_search_index(&fx.db).unwrap();

    // list_items: the group library on request, never in My Library's list
    let (_, in_group, _) = call(&fx, "list_items", json!({ "library": g.id }));
    assert_eq!(
        names_of(&in_group.unwrap(), "items", "title"),
        vec!["Pancreatic group paper"]
    );
    let (_, mine, _) = call(&fx, "list_items", json!({}));
    assert!(!names_of(&mine.unwrap(), "items", "title")
        .contains(&"Pancreatic group paper".to_owned()));

    // search_library: only the group's hit
    let (_, hits, _) = call(
        &fx,
        "search_library",
        json!({ "query": "pancreatic", "library": g.id }),
    );
    assert_eq!(
        names_of(&hits.unwrap(), "hits", "key"),
        vec![made.data["key"].as_str().unwrap().to_owned()]
    );

    // create_collection and list_collections work inside the group and report its library id
    let (_, created, err) = call(
        &fx,
        "create_collection",
        json!({ "name": "In the group", "library": g.id }),
    );
    assert!(!err);
    assert_eq!(created.unwrap()["libraryId"], g.id);
    let (_, cols, _) = call(&fx, "list_collections", json!({ "library": g.id }));
    assert_eq!(
        names_of(&cols.unwrap(), "collections", "name"),
        vec!["In the group"]
    );

    // a read-only group refuses writes and says why
    let (denied_text, _, denied_err) = call(
        &fx,
        "create_collection",
        json!({ "name": "Nope", "library": ro.id }),
    );
    assert!(denied_err);
    assert!(denied_text.contains("read-only"), "{denied_text}");
}
