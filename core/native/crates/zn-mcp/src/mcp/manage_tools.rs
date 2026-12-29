//! Management MCP tools: `manage_notes`, `manage_collections`, and `manage_tags`.
//!
//! Pure-Rust and `wasm32-unknown-unknown` compatible. Reuses `zn-notes`, `zn-db`,
//! `zn-ops`, and `zn-search` directly with no duplicated format or storage logic.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::{
    UpdateCollectionPatch, collection_exists, get_collection, update_collection,
};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail, patch_item_in_tx};
use zn_db::db::keys::in_tx;
use zn_db::db::libraries::{
    USER_LIBRARY, assert_item_writable, assert_writable, library_of_collection, library_of_item,
};
use zn_db::db::tags::{get_tag_colors, list_tags};
use zn_notes::{
    html_to_markdown, is_simple_note_html, markdown_to_html, note_plain_text_and_title,
    note_wrapper,
};
use zn_ops::changes::{BatchChange, BatchOptions, run_batch};
use zn_ops::maintenance::{automatic_tags, delete_automatic_tags, delete_tags, rename_tag};
use zn_search::search::fts::index_item;

use crate::mcp::tools::{
    McpOptions, ToolDef, ToolResult, opt_bool, opt_enum, opt_int_range, opt_library,
    opt_nonempty_str, opt_str, req_nonempty_str, write_hints,
};

/// Maximum Markdown character count allowed in a note create/update/append call.
pub const MAX_NOTE_CHARS: usize = 200_000;
/// Default page size for `manage_notes(op="get")`.
pub const DEFAULT_NOTE_GET_CHARS: usize = 20_000;
/// Default page size for `manage_tags(op="list")`.
pub const DEFAULT_TAG_LIMIT: i64 = 50;
/// Maximum page size for `manage_tags(op="list")`.
pub const MAX_TAG_LIMIT: i64 = 200;
/// Maximum sample names returned in confirmation previews.
const MAX_PREVIEW_SAMPLES: usize = 20;

const NOTE_SCHEMA_WRAPPER_OPEN: &str = r#"<div data-schema-version="9">"#;
const NOTE_SCHEMA_WRAPPER_CLOSE: &str = "</div>";

/// Tool definitions for `manage_notes`, `manage_collections`, and `manage_tags`.
pub fn tool_defs() -> Vec<ToolDef> {
    let library_schema = json!({
        "type": "integer",
        "minimum": 1,
        "description": "Library id from list_libraries; omit for My Library"
    });
    let key_schema = json!({
        "type": "string",
        "minLength": 1,
        "description": "8-character Zotero key"
    });

    vec![
        ToolDef {
            name: "manage_notes".into(),
            title: Some("Manage notes".into()),
            description: concat!(
                "Read or edit library notes as Markdown: get (paged), create (child via parentKey or standalone with optional collectionKey), ",
                "update (replaces text), or append (adds to the end). Limit 200,000 characters. ",
                "HTML in Markdown is cleaned automatically. Notes with images, colours, Zotero citations, or annotations are protected: ",
                "append inserts cleaned HTML directly after the existing HTML, and update refuses unless overwrite is true. ",
                "To delete a note, use trash_item."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["get", "create", "update", "append"],
                        "description": "Note operation to perform"
                    },
                    "key": key_schema,
                    "parentKey": { "type": "string", "minLength": 1, "description": "Parent item key when creating a child note" },
                    "collectionKey": { "type": "string", "minLength": 1, "description": "Collection key for a standalone note on op=create" },
                    "markdown": { "type": "string", "description": "Markdown note text (max 200,000 characters)" },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "maxItems": 100,
                        "description": "Optional tags when creating a note"
                    },
                    "maxChars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_NOTE_CHARS as i64,
                        "description": format!("Characters to return for op=get (default {DEFAULT_NOTE_GET_CHARS}, max {MAX_NOTE_CHARS})")
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Character offset to start from for op=get"
                    },
                    "expectedModified": {
                        "type": "string",
                        "description": "Optional dateModified from op=get; update/append refuse if the note changed"
                    },
                    "overwrite": {
                        "type": "boolean",
                        "description": "Allow op=update to replace a note that holds images, colours, citations, or annotations (default false)"
                    },
                    "library": library_schema
                },
                "required": ["op"]
            }),
            output_schema: None,
            annotations: write_hints(true, false),
        },
        ToolDef {
            name: "manage_collections".into(),
            title: Some("Manage collections".into()),
            description: concat!(
                "Rename, move, or delete a collection. op=update takes key plus name and/or parentKey (pass null to move to top level); ",
                "refuses cycles and moves to another library. op=delete removes the collection and its subcollections; items stay in the library ",
                "unless trashItems is true (which trashes only items in no other collection). Deleting requires confirm: true; without it, ",
                "nothing changes and affected counts and sample names are returned."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["update", "delete"],
                        "description": "Collection operation to perform"
                    },
                    "key": key_schema,
                    "name": { "type": "string", "minLength": 1, "description": "New collection name for op=update" },
                    "parentKey": {
                        "type": ["string", "null"],
                        "description": "New parent collection key for op=update, or null to move to top level"
                    },
                    "trashItems": {
                        "type": "boolean",
                        "description": "On op=delete, also move items that belong to no other collection to the trash (default false)"
                    },
                    "confirm": {
                        "type": "boolean",
                        "description": "Required (true) to execute op=delete; omit for a dry-run summary"
                    }
                },
                "required": ["op", "key"]
            }),
            output_schema: None,
            annotations: write_hints(true, false),
        },
        ToolDef {
            name: "manage_tags".into(),
            title: Some("Manage tags".into()),
            description: concat!(
                "List, rename (or merge), or delete tags across a library. op=list returns tags with item counts, optional substring query ",
                "and automaticOnly filter, paged (default limit 50, max 200). op=rename renames a tag across the library, merging if the ",
                "target exists and keeping tag colours. op=delete removes named tags (or all automatic tags when automaticOnly is true); ",
                "requires confirm: true, otherwise changes nothing and returns affected counts and sample names."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["list", "rename", "delete"],
                        "description": "Tag operation to perform"
                    },
                    "library": library_schema,
                    "query": { "type": "string", "description": "Case-insensitive substring filter for op=list" },
                    "automaticOnly": {
                        "type": "boolean",
                        "description": "Filter to automatic tags on op=list, or delete all automatic tags on op=delete (default false)"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TAG_LIMIT,
                        "description": format!("Page size for op=list, 1-{MAX_TAG_LIMIT} (default {DEFAULT_TAG_LIMIT})")
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Number of tags to skip for op=list"
                    },
                    "from": { "type": "string", "minLength": 1, "description": "Existing tag name for op=rename" },
                    "to": { "type": "string", "minLength": 1, "description": "New tag name for op=rename" },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "maxItems": 500,
                        "description": "Tag names to remove for op=delete"
                    },
                    "confirm": {
                        "type": "boolean",
                        "description": "Required (true) to execute op=delete; omit for a dry-run summary"
                    }
                },
                "required": ["op"]
            }),
            output_schema: None,
            annotations: write_hints(true, false),
        },
    ]
}

/// Dispatch `manage_notes`, `manage_collections`, or `manage_tags`. Returns `None` for other tools.
pub fn call(
    db: &dyn SqlBackend,
    name: &str,
    args: &Map<String, Value>,
    _opts: &McpOptions<'_>,
) -> Option<CoreResult<ToolResult>> {
    match name {
        "manage_notes" => Some(dispatch_notes(db, args)),
        "manage_collections" => Some(dispatch_collections(db, args)),
        "manage_tags" => Some(dispatch_tags(db, args)),
        _ => None,
    }
}

// ---------------------------------------------------------------- manage_notes

fn detect_lost_note_features(html: &str) -> Vec<&'static str> {
    let lower = html.to_ascii_lowercase();
    let mut lost = Vec::new();
    if lower.contains("<img") {
        lost.push("images");
    }
    if lower.contains("data-citation") {
        lost.push("Zotero citations");
    }
    if lower.contains("data-annotation") {
        lost.push("annotations");
    }
    if lower.contains("color:")
        || lower.contains("background-color:")
        || lower.contains("<font")
        || lower.contains("<mark")
    {
        lost.push("coloured or highlighted text");
    }
    if lower.contains("<table") {
        lost.push("tables");
    }
    if lower.contains("<span") && lower.contains("math") {
        lost.push("math");
    }
    if lost.is_empty() && !is_simple_note_html(html) {
        lost.push("rich HTML formatting");
    }
    lost
}

fn wrap_note_html(inner_html: &str, existing_html: Option<&str>) -> String {
    if let Some(existing) = existing_html {
        let (open, close) = note_wrapper(existing);
        if !open.is_empty() {
            return format!("{open}{inner_html}{close}");
        }
    }
    format!("{NOTE_SCHEMA_WRAPPER_OPEN}{inner_html}{NOTE_SCHEMA_WRAPPER_CLOSE}")
}

fn append_note_html(existing_html: &str, appended_html: &str) -> String {
    let trimmed = existing_html.trim();
    let (open, close) = note_wrapper(trimmed);
    if !open.is_empty() {
        let inner = &trimmed[open.len()..trimmed.len() - close.len()];
        format!("{open}{inner}{appended_html}{close}")
    } else {
        format!("{existing_html}{appended_html}")
    }
}

fn load_note_row(
    db: &dyn SqlBackend,
    key: &str,
) -> CoreResult<(String, Option<String>, String, i64, i64)> {
    let rows = db.query_rows(
        "SELECT item_type, parent_key, data, date_modified, library_id, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, format!("note not found: {key}")));
    };
    let item_type = row.get_str("item_type").unwrap_or("");
    if item_type != "note" {
        return Err(CoreError::InvalidInput(format!(
            "{key} is a {item_type}, not a note"
        )));
    }
    let deleted = row.get_i64("deleted").unwrap_or(0);
    let lib = row.get_i64("library_id").unwrap_or(USER_LIBRARY);
    let parent_key = row.get_str("parent_key").map(str::to_owned);
    let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
    let raw_data = row.get_str("data").unwrap_or("{}");
    let html = serde_json::from_str::<Value>(raw_data)
        .ok()
        .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    Ok((html, parent_key, date_modified, lib, deleted))
}

fn opt_tags_array(obj: &Map<String, Value>) -> CoreResult<Vec<String>> {
    match obj.get("tags") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > 100 {
                return Err(CoreError::InvalidInput(
                    "tags must have at most 100 entries".into(),
                ));
            }
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_owned()),
                    _ => {
                        return Err(CoreError::InvalidInput(
                            "tags entries must be non-empty strings".into(),
                        ));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(CoreError::InvalidInput(
            "tags must be an array of strings".into(),
        )),
    }
}

fn dispatch_notes(db: &dyn SqlBackend, obj: &Map<String, Value>) -> CoreResult<ToolResult> {
    let op = opt_enum(obj, "op", &["get", "create", "update", "append"])?
        .ok_or_else(|| CoreError::InvalidInput("op is required".into()))?;

    match op {
        "get" => {
            let key = req_nonempty_str(obj, "key")?;
            let max_chars = opt_int_range(obj, "maxChars", 1, Some(MAX_NOTE_CHARS as i64))?
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_NOTE_GET_CHARS);
            let offset = opt_int_range(obj, "offset", 0, None)?
                .map(|n| n as usize)
                .unwrap_or(0);
            let (html, parent_key, date_modified, _lib, _deleted) = load_note_row(db, key)?;
            let md = html_to_markdown(&html);
            let (_, title) = note_plain_text_and_title(&html);
            let total_chars = md.chars().count();
            let start = offset.min(total_chars);
            let end = (start + max_chars).min(total_chars);
            let slice: String = md.chars().skip(start).take(end - start).collect();
            Ok(ToolResult::json_value(&json!({
                "key": key,
                "title": title,
                "parentKey": parent_key,
                "dateModified": date_modified,
                "markdown": slice,
                "offset": start,
                "returnedChars": end - start,
                "totalChars": total_chars,
                "truncated": end < total_chars,
                "hasRichContent": !is_simple_note_html(&html),
            })))
        }
        "create" => {
            let markdown = opt_str(obj, "markdown")?
                .ok_or_else(|| CoreError::InvalidInput("markdown is required".into()))?;
            if markdown.chars().count() > MAX_NOTE_CHARS {
                return Err(CoreError::InvalidInput(format!(
                    "markdown exceeds the {MAX_NOTE_CHARS} character limit"
                )));
            }
            let parent_key = opt_nonempty_str(obj, "parentKey")?;
            let collection_key = opt_nonempty_str(obj, "collectionKey")?;
            if parent_key.is_some() && collection_key.is_some() {
                return Err(CoreError::InvalidInput(
                    "collectionKey is only valid for standalone notes (omit parentKey)".into(),
                ));
            }
            let tags = opt_tags_array(obj)?;
            let explicit_lib = opt_library(db, obj)?;

            let lib = if let Some(ref pk) = parent_key {
                let Some(parent) = get_item_detail(db, pk)? else {
                    return Err(CoreError::http(404, format!("parent item not found: {pk}")));
                };
                let p_type = parent
                    .data
                    .get("itemType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(p_type, "note" | "attachment" | "annotation") {
                    return Err(CoreError::InvalidInput(format!(
                        "{pk} is a {p_type}; cannot attach a child note to it"
                    )));
                }
                let p_del = parent
                    .data
                    .get("deleted")
                    .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64().unwrap_or(0) != 0);
                if p_del {
                    return Err(CoreError::InvalidInput(format!(
                        "parent item {pk} is in the trash"
                    )));
                }
                let p_lib = library_of_item(db, pk)?
                    .ok_or_else(|| CoreError::http(404, format!("parent item not found: {pk}")))?;
                if explicit_lib.is_some_and(|l| l != p_lib) {
                    return Err(CoreError::InvalidInput(
                        "parentKey is in a different library than library".into(),
                    ));
                }
                p_lib
            } else if let Some(ref ck) = collection_key {
                if !collection_exists(db, ck)? {
                    return Err(CoreError::http(404, format!("collection not found: {ck}")));
                }
                let c_lib = library_of_collection(db, ck)?
                    .ok_or_else(|| CoreError::http(404, format!("collection not found: {ck}")))?;
                if explicit_lib.is_some_and(|l| l != c_lib) {
                    return Err(CoreError::InvalidInput(
                        "collectionKey is in a different library than library".into(),
                    ));
                }
                c_lib
            } else {
                explicit_lib.unwrap_or(USER_LIBRARY)
            };

            assert_writable(db, lib)?;

            let cleaned_html = markdown_to_html(markdown);
            let wrapped = wrap_note_html(&cleaned_html, None);
            let (_, title) = note_plain_text_and_title(&wrapped);
            let mut map = Map::new();
            map.insert("itemType".into(), Value::String("note".into()));
            map.insert("note".into(), Value::String(wrapped.clone()));
            if let Some(ref pk) = parent_key {
                map.insert("parentItem".into(), Value::String(pk.clone()));
            }
            if let Some(ref ck) = collection_key {
                map.insert("collections".into(), json!([ck]));
            }
            if !tags.is_empty() {
                map.insert(
                    "tags".into(),
                    Value::Array(tags.into_iter().map(|t| json!({ "tag": t })).collect()),
                );
            }
            let detail = create_item(db, &map, Some(lib), CreateItemOptions::default())?;
            let note_key = detail
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let date_modified = detail
                .data
                .get("dateModified")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            index_item(db, &note_key)?;
            if let Some(ref pk) = parent_key {
                index_item(db, pk)?;
            }
            Ok(ToolResult::json_value(&json!({
                "key": note_key,
                "title": title,
                "parentKey": parent_key,
                "libraryId": lib,
                "dateModified": date_modified,
                "totalChars": html_to_markdown(&wrapped).chars().count(),
            })))
        }
        "update" | "append" => {
            let key = req_nonempty_str(obj, "key")?;
            let markdown = opt_str(obj, "markdown")?
                .ok_or_else(|| CoreError::InvalidInput("markdown is required".into()))?;
            if markdown.chars().count() > MAX_NOTE_CHARS {
                return Err(CoreError::InvalidInput(format!(
                    "markdown exceeds the {MAX_NOTE_CHARS} character limit"
                )));
            }
            let expected_modified = opt_nonempty_str(obj, "expectedModified")?;
            let overwrite = opt_bool(obj, "overwrite")?.unwrap_or(false);
            let is_append = op == "append";

            let (parent_key, title, total_chars, preserved_rich) = in_tx(db, || {
                let (existing_html, parent_key, date_modified, lib, deleted) =
                    load_note_row(db, key)?;
                assert_writable(db, lib)?;
                assert_item_writable(db, key)?;
                if deleted != 0 {
                    return Err(CoreError::InvalidInput(format!(
                        "note {key} is in the trash; restore it first"
                    )));
                }
                if let Some(ref expected) = expected_modified
                    && &date_modified != expected
                {
                    return Err(CoreError::http(
                        409,
                        "note changed since it was read; call manage_notes with op=get again",
                    ));
                }

                let has_rich = !is_simple_note_html(&existing_html);
                let new_html_part = markdown_to_html(markdown);
                let next_html = if is_append {
                    let (old_plain, _) = note_plain_text_and_title(&existing_html);
                    let (add_plain, _) = note_plain_text_and_title(&new_html_part);
                    if old_plain.chars().count() + add_plain.chars().count() > MAX_NOTE_CHARS {
                        return Err(CoreError::InvalidInput(format!(
                            "note would exceed the {MAX_NOTE_CHARS} character limit"
                        )));
                    }
                    append_note_html(&existing_html, &new_html_part)
                } else {
                    if has_rich && !overwrite {
                        let lost = detect_lost_note_features(&existing_html);
                        return Err(CoreError::InvalidInput(format!(
                            "note contains content that Markdown cannot preserve ({}); pass overwrite: true to replace it, or use op: \"append\"",
                            lost.join(", ")
                        )));
                    }
                    wrap_note_html(&new_html_part, Some(&existing_html))
                };

                let mut patch = Map::new();
                patch.insert("note".into(), Value::String(next_html.clone()));
                patch_item_in_tx(db, key, &patch, None)?;
                let (_, title) = note_plain_text_and_title(&next_html);
                let total_chars = html_to_markdown(&next_html).chars().count();
                Ok((parent_key, title, total_chars, is_append && has_rich))
            })?;

            index_item(db, key)?;
            if let Some(ref pk) = parent_key {
                index_item(db, pk)?;
            }
            let (_, _, new_modified, _, _) = load_note_row(db, key)?;
            Ok(ToolResult::json_value(&json!({
                "key": key,
                "title": title,
                "parentKey": parent_key,
                "dateModified": new_modified,
                "totalChars": total_chars,
                "preservedRichContent": preserved_rich,
            })))
        }
        _ => Ok(ToolResult::fail(format!("unknown manage_notes op: {op}"))),
    }
}

// ---------------------------------------------------------------- manage_collections

fn dispatch_collections(db: &dyn SqlBackend, obj: &Map<String, Value>) -> CoreResult<ToolResult> {
    let op = opt_enum(obj, "op", &["update", "delete"])?
        .ok_or_else(|| CoreError::InvalidInput("op is required".into()))?;
    let key = req_nonempty_str(obj, "key")?;

    match op {
        "update" => {
            let name = match obj.get("name") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err(CoreError::InvalidInput("name must be a string".into()));
                }
            };
            let parent_key = match obj.get("parentKey") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => {
                    return Err(CoreError::InvalidInput(
                        "parentKey must be a string or null".into(),
                    ));
                }
            };
            if name.is_none() && parent_key.is_none() {
                return Err(CoreError::InvalidInput(
                    "pass name and/or parentKey to update a collection".into(),
                ));
            }
            let updated = update_collection(db, key, UpdateCollectionPatch { name, parent_key })?;
            Ok(ToolResult::json_value(&serde_json::to_value(updated)?))
        }
        "delete" => {
            if !collection_exists(db, key)? {
                return Err(CoreError::http(404, format!("collection not found: {key}")));
            }
            let lib = library_of_collection(db, key)?
                .ok_or_else(|| CoreError::http(404, format!("collection not found: {key}")))?;
            assert_writable(db, lib)?;
            let name = get_collection(db, key)?.map(|c| c.name).unwrap_or_default();
            let trash_items = opt_bool(obj, "trashItems")?.unwrap_or(false);
            let confirm = opt_bool(obj, "confirm")?.unwrap_or(false);

            let sub_rows = db.query_rows(
                "WITH RECURSIVE d(key, name) AS (
                    SELECT key, name FROM collections WHERE key = ?
                    UNION
                    SELECT c.key, c.name FROM collections c JOIN d ON c.parent_key = d.key
                 )
                 SELECT key, name FROM d WHERE key <> ? ORDER BY name COLLATE NOCASE",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(key.to_owned()),
                ],
            )?;
            let subcollection_count = sub_rows.len();
            let sample_subcollections: Vec<String> = sub_rows
                .iter()
                .take(MAX_PREVIEW_SAMPLES)
                .filter_map(|r| r.get_str("name").map(str::to_owned))
                .collect();

            let member_rows = db.query_rows(
                "WITH RECURSIVE d(key) AS (
                    SELECT ? UNION SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key
                 )
                 SELECT DISTINCT i.key, i.title FROM collection_items ci
                 JOIN d ON ci.collection_key = d.key
                 JOIN items i ON i.key = ci.item_key
                 WHERE i.deleted = 0",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let member_item_count = member_rows.len();

            let exclusive_rows = db.query_rows(
                "WITH RECURSIVE d(key) AS (
                    SELECT ? UNION SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key
                 )
                 SELECT DISTINCT i.key, i.title FROM collection_items ci
                 JOIN d ON ci.collection_key = d.key
                 JOIN items i ON i.key = ci.item_key
                 WHERE i.deleted = 0
                   AND NOT EXISTS (
                       SELECT 1 FROM collection_items o
                       WHERE o.item_key = ci.item_key AND o.collection_key NOT IN (SELECT key FROM d)
                   )
                 ORDER BY i.title COLLATE NOCASE",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let exclusive_item_count = exclusive_rows.len();
            let sample_titles: Vec<String> = exclusive_rows
                .iter()
                .take(MAX_PREVIEW_SAMPLES)
                .filter_map(|r| r.get_str("title").map(str::to_owned))
                .collect();

            if !confirm {
                return Ok(ToolResult::json_value(&json!({
                    "deleted": false,
                    "requiresConfirm": true,
                    "key": key,
                    "name": name,
                    "subcollectionCount": subcollection_count,
                    "subcollections": sample_subcollections,
                    "memberItemCount": member_item_count,
                    "exclusiveItemCount": exclusive_item_count,
                    "wouldTrashItemCount": if trash_items { exclusive_item_count } else { 0 },
                    "sampleTitles": sample_titles,
                })));
            }

            run_batch(
                db,
                &[BatchChange {
                    tag: "erase-collection".to_owned(),
                    val: json!({ "key": key, "trashItems": trash_items }),
                }],
                &BatchOptions {
                    origin: Some("mcp".to_owned()),
                    ..Default::default()
                },
            )
            .map_err(|e| CoreError::http(400, e.to_string()))?;

            Ok(ToolResult::json_value(&json!({
                "deleted": true,
                "key": key,
                "name": name,
                "subcollectionCount": subcollection_count,
                "trashedItemCount": if trash_items { exclusive_item_count } else { 0 },
            })))
        }
        _ => Ok(ToolResult::fail(format!(
            "unknown manage_collections op: {op}"
        ))),
    }
}

// ---------------------------------------------------------------- manage_tags

fn dispatch_tags(db: &dyn SqlBackend, obj: &Map<String, Value>) -> CoreResult<ToolResult> {
    let op = opt_enum(obj, "op", &["list", "rename", "delete"])?
        .ok_or_else(|| CoreError::InvalidInput("op is required".into()))?;
    let lib = opt_library(db, obj)?.unwrap_or(USER_LIBRARY);

    match op {
        "list" => {
            let query = opt_str(obj, "query")?
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
            let automatic_only = opt_bool(obj, "automaticOnly")?.unwrap_or(false);
            let limit = opt_int_range(obj, "limit", 1, Some(MAX_TAG_LIMIT))?
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_TAG_LIMIT as usize);
            let offset = opt_int_range(obj, "offset", 0, None)?
                .map(|n| n as usize)
                .unwrap_or(0);

            let color_map: HashMap<String, String> = get_tag_colors(db)?
                .into_iter()
                .map(|c| (c.name, c.color))
                .collect();

            let mut entries: Vec<(String, usize)> = if automatic_only {
                automatic_tags(db, lib)?
                    .into_iter()
                    .map(|t| (t.tag, t.count))
                    .collect()
            } else {
                list_tags(db, lib)?
                    .into_iter()
                    .map(|t| (t.tag, t.count as usize))
                    .collect()
            };

            if let Some(ref q) = query {
                entries.retain(|(tag, _)| tag.to_lowercase().contains(q));
            }
            let total = entries.len();
            let page: Vec<Value> = entries
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(tag, count)| {
                    let mut m = Map::new();
                    m.insert("tag".into(), Value::String(tag.clone()));
                    m.insert("count".into(), json!(count));
                    if let Some(color) = color_map.get(&tag) {
                        m.insert("color".into(), Value::String(color.clone()));
                    }
                    Value::Object(m)
                })
                .collect();

            Ok(ToolResult::json_value(&json!({
                "total": total,
                "offset": offset,
                "returned": page.len(),
                "tags": page,
            })))
        }
        "rename" => {
            let from = req_nonempty_str(obj, "from")?;
            let to = req_nonempty_str(obj, "to")?;
            let report = rename_tag(db, from, to, lib)?;
            Ok(ToolResult::json_value(&json!({
                "from": from,
                "to": to.trim(),
                "items": report.items,
                "merged": report.merged,
            })))
        }
        "delete" => {
            let automatic_only = opt_bool(obj, "automaticOnly")?.unwrap_or(false);
            let confirm = opt_bool(obj, "confirm")?.unwrap_or(false);
            let has_tags = matches!(obj.get("tags"), Some(v) if !v.is_null());
            if automatic_only && has_tags {
                return Err(CoreError::InvalidInput(
                    "pass either tags or automaticOnly: true, not both".into(),
                ));
            }
            if !automatic_only && !has_tags {
                return Err(CoreError::InvalidInput(
                    "pass tags or automaticOnly: true for op=delete".into(),
                ));
            }

            let tags: Vec<String> = if automatic_only {
                Vec::new()
            } else {
                let Some(Value::Array(arr)) = obj.get("tags") else {
                    return Err(CoreError::InvalidInput("tags must be an array".into()));
                };
                if arr.is_empty() || arr.len() > 500 {
                    return Err(CoreError::InvalidInput(
                        "tags must have between 1 and 500 items".into(),
                    ));
                }
                let mut seen = HashSet::new();
                let mut out = Vec::new();
                for v in arr {
                    match v {
                        Value::String(s) if !s.is_empty() => {
                            if seen.insert(s.clone()) {
                                out.push(s.clone());
                            }
                        }
                        _ => {
                            return Err(CoreError::InvalidInput(
                                "tags entries must be non-empty strings".into(),
                            ));
                        }
                    }
                }
                out
            };

            // Refuse read-only libraries immediately, even before confirm.
            assert_writable(db, lib)?;

            if !confirm {
                let (matching_tags, item_count): (Vec<String>, usize) = if automatic_only {
                    let auto = automatic_tags(db, lib)?;
                    let names: Vec<String> = auto.into_iter().map(|t| t.tag).collect();
                    let rows = db.query_rows(
                        "SELECT count(DISTINCT t.item_key) AS n FROM item_tags t
                         JOIN items i ON i.key = t.item_key
                         WHERE t.type = 1 AND i.library_id = ?",
                        &[SqlValue::Integer(lib)],
                    )?;
                    let count = rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0) as usize;
                    (names, count)
                } else {
                    let mut matched = Vec::new();
                    let mut items = HashSet::new();
                    for tag in &tags {
                        let rows = db.query_rows(
                            "SELECT t.item_key FROM item_tags t JOIN items i ON i.key = t.item_key
                             WHERE t.tag = ? AND i.library_id = ?",
                            &[SqlValue::Text(tag.clone()), SqlValue::Integer(lib)],
                        )?;
                        if !rows.is_empty() {
                            matched.push(tag.clone());
                            for r in rows {
                                if let Some(k) = r.get_str("item_key") {
                                    items.insert(k.to_owned());
                                }
                            }
                        }
                    }
                    (matched, items.len())
                };
                let tag_count = matching_tags.len();
                let sample_tags: Vec<String> = matching_tags
                    .into_iter()
                    .take(MAX_PREVIEW_SAMPLES)
                    .collect();
                return Ok(ToolResult::json_value(&json!({
                    "deleted": false,
                    "requiresConfirm": true,
                    "automaticOnly": automatic_only,
                    "tagCount": tag_count,
                    "itemCount": item_count,
                    "sampleTags": sample_tags,
                })));
            }

            let report = if automatic_only {
                delete_automatic_tags(db, lib)?
            } else {
                delete_tags(db, &tags, lib)?
            };
            Ok(ToolResult::json_value(&json!({
                "deleted": true,
                "automaticOnly": automatic_only,
                "tags": report.tags,
                "items": report.items,
            })))
        }
        _ => Ok(ToolResult::fail(format!("unknown manage_tags op: {op}"))),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::mcp::tools::call_builtin_tool;
    use zn_db::db::collections::{
        CreateCollectionOptions, add_items_to_collection, create_collection,
    };
    use zn_db::db::libraries::{GroupInfo, upsert_group_library};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::db::tags::set_tag_colors;
    use zn_search::search::fts::{SearchOpts, search_items};

    fn make_db() -> RusqliteBackend {
        RusqliteBackend::open_library(":memory:").expect("in-memory db")
    }

    fn make_paper(db: &RusqliteBackend, title: &str, lib: i64) -> String {
        let mut m = Map::new();
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!(title));
        let d = create_item(db, &m, Some(lib), CreateItemOptions::default()).unwrap();
        d.data["key"].as_str().unwrap().to_owned()
    }

    fn make_ro_group(db: &RusqliteBackend) -> i64 {
        upsert_group_library(
            db,
            &GroupInfo {
                group_id: 7771,
                name: "RO Group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap()
        .id
    }

    fn call_tool(db: &RusqliteBackend, name: &str, args: Value) -> (Value, bool) {
        let res = call_builtin_tool(db, name, &args, &McpOptions::default());
        let is_err = res.is_error.unwrap_or(false);
        let text = &res.content[0].text;
        let parsed =
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({ "error": text }));
        (parsed, is_err)
    }

    #[test]
    fn notes_crud_unicode_paging_conflict_and_rich_protection() {
        let db = make_db();
        let parent = make_paper(&db, "Hepatology Study", USER_LIBRARY);

        // Create child note with non-ASCII text and unsafe HTML inside Markdown.
        let (created, err) = call_tool(
            &db,
            "manage_notes",
            json!({
                "op": "create",
                "parentKey": parent,
                "markdown": "## Résumé 中文\n\nCafé <script>alert(1)</script> alpha",
                "tags": ["summary"]
            }),
        );
        assert!(!err, "{created}");
        let note_key = created["key"].as_str().unwrap().to_owned();
        assert_eq!(created["parentKey"], parent);
        let mod1 = created["dateModified"].as_str().unwrap().to_owned();

        // Both note and parent are re-indexed for search.
        let s = search_items(&db, "Café", SearchOpts::default()).unwrap();
        assert!(s.hits.iter().any(|h| h.key == parent));

        // Paged get over non-ASCII text never splits UTF-8 code points.
        let (p1, err) = call_tool(
            &db,
            "manage_notes",
            json!({ "op": "get", "key": note_key, "maxChars": 8, "offset": 0 }),
        );
        assert!(!err, "{p1}");
        assert_eq!(p1["truncated"], true);
        assert_eq!(p1["markdown"].as_str().unwrap().chars().count(), 8);
        assert!(!p1["markdown"].as_str().unwrap().contains("alert"));

        let (p2, err) = call_tool(
            &db,
            "manage_notes",
            json!({ "op": "get", "key": note_key, "maxChars": 200, "offset": 8 }),
        );
        assert!(!err, "{p2}");
        assert_eq!(p2["truncated"], false);
        assert_eq!(
            format!(
                "{}{}",
                p1["markdown"].as_str().unwrap(),
                p2["markdown"].as_str().unwrap()
            )
            .chars()
            .count(),
            p1["totalChars"].as_u64().unwrap() as usize
        );

        // Update with wrong expectedModified fails and writes nothing.
        let (conflict, err) = call_tool(
            &db,
            "manage_notes",
            json!({
                "op": "update",
                "key": note_key,
                "markdown": "Should not write",
                "expectedModified": "1999-01-01T00:00:00Z"
            }),
        );
        assert!(err, "{conflict}");
        let (still, _) = call_tool(&db, "manage_notes", json!({ "op": "get", "key": note_key }));
        assert!(still["markdown"].as_str().unwrap().contains("Café"));

        // Over-limit note (> 200,000 chars) is refused.
        let huge = "é".repeat(MAX_NOTE_CHARS + 1);
        let (_, err) = call_tool(
            &db,
            "manage_notes",
            json!({ "op": "create", "markdown": huge }),
        );
        assert!(err);

        // Rich note with an image and a Zotero citation is protected.
        let rich_html = r#"<div data-schema-version="9"><p><img src="data:image/png;base64,AAAA" alt="fig"> <span class="citation" data-citation="%7B%7D">(Smith, 2024)</span></p></div>"#;
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES('RICHNT01', 'note', 'Rich note', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 1)",
            &[SqlValue::Text(json!({ "key": "RICHNT01", "itemType": "note", "note": rich_html }).to_string())],
        )
        .unwrap();

        let (refused, err) = call_tool(
            &db,
            "manage_notes",
            json!({ "op": "update", "key": "RICHNT01", "markdown": "Plain replacement" }),
        );
        assert!(err);
        let msg = refused["error"].as_str().unwrap();
        assert!(
            msg.contains("images") && msg.contains("Zotero citations"),
            "{msg}"
        );

        // Append keeps the original image and citation HTML intact!
        let (appended, err) = call_tool(
            &db,
            "manage_notes",
            json!({
                "op": "append",
                "key": "RICHNT01",
                "markdown": "\nAppended takeaway"
            }),
        );
        assert!(!err, "{appended}");
        assert_eq!(appended["preservedRichContent"], true);
        let (raw_after, _, _, _, _) = load_note_row(&db, "RICHNT01").unwrap();
        assert!(raw_after.contains("data:image/png;base64,AAAA"));
        assert!(raw_after.contains("data-citation="));
        assert!(raw_after.contains("Appended takeaway"));

        // Explicit overwrite: true replaces the rich note.
        let (over, err) = call_tool(
            &db,
            "manage_notes",
            json!({
                "op": "update",
                "key": "RICHNT01",
                "markdown": "Replaced intentionally",
                "overwrite": true
            }),
        );
        assert!(!err, "{over}");
        let (raw_over, _, _, _, _) = load_note_row(&db, "RICHNT01").unwrap();
        assert!(!raw_over.contains("data-citation="));
        assert!(raw_over.contains("Replaced intentionally"));

        // Read-only group note is refused.
        let ro_lib = make_ro_group(&db);
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES('RONOTE01', 'note', 'RO', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', ?)",
            &[
                SqlValue::Text(json!({ "key": "RONOTE01", "itemType": "note", "note": "<p>x</p>" }).to_string()),
                SqlValue::Integer(ro_lib),
            ],
        )
        .unwrap();
        let (_, err) = call_tool(
            &db,
            "manage_notes",
            json!({ "op": "update", "key": "RONOTE01", "markdown": "nope" }),
        );
        assert!(err);

        // Verify expectedModified exact match succeeds on normal note.
        let (ok_mod, err) = call_tool(
            &db,
            "manage_notes",
            json!({
                "op": "append",
                "key": note_key,
                "markdown": "beta",
                "expectedModified": mod1
            }),
        );
        assert!(!err, "{ok_mod}");
    }

    #[test]
    fn collections_update_cycle_cross_library_confirm_and_trash_items() {
        let db = make_db();
        let c1 = create_collection(
            &db,
            "Root",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let c2 = create_collection(
            &db,
            "Child",
            Some(&c1.key),
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let c_other = create_collection(
            &db,
            "Other",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let i_exclusive = make_paper(&db, "Exclusive Paper", USER_LIBRARY);
        let i_shared = make_paper(&db, "Shared Paper", USER_LIBRARY);
        add_items_to_collection(&db, &c2.key, &[i_exclusive.clone(), i_shared.clone()]).unwrap();
        add_items_to_collection(&db, &c_other.key, &[i_shared.clone()]).unwrap();

        // Cycle refused.
        let (_, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "update", "key": c1.key, "parentKey": c2.key }),
        );
        assert!(err);

        // Cross-library move refused.
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 8881,
                name: "Group".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let gc = create_collection(
            &db,
            "Group Col",
            None,
            Some(g.id),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let (_, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "update", "key": c2.key, "parentKey": gc.key }),
        );
        assert!(err);

        // Rename + move to top level (parentKey: null).
        let (moved, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "update", "key": c2.key, "name": "Promoted", "parentKey": null }),
        );
        assert!(!err, "{moved}");
        assert_eq!(moved["name"], "Promoted");
        assert!(moved["parentKey"].is_null());

        // Move back under c1 for recursive delete preview.
        call_tool(
            &db,
            "manage_collections",
            json!({ "op": "update", "key": c2.key, "parentKey": c1.key }),
        );

        // Without confirm: true, nothing is deleted and preview reports counts + titles.
        let (preview, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "delete", "key": c1.key, "trashItems": true }),
        );
        assert!(!err, "{preview}");
        assert_eq!(preview["deleted"], false);
        assert_eq!(preview["requiresConfirm"], true);
        assert_eq!(preview["subcollectionCount"], 1);
        assert_eq!(preview["exclusiveItemCount"], 1);
        assert_eq!(preview["wouldTrashItemCount"], 1);
        assert!(collection_exists(&db, &c1.key).unwrap());

        // With confirm: true + trashItems: true, exclusive item is trashed and shared stays live.
        let (del, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "delete", "key": c1.key, "trashItems": true, "confirm": true }),
        );
        assert!(!err, "{del}");
        assert_eq!(del["deleted"], true);
        assert_eq!(del["trashedItemCount"], 1);
        assert!(!collection_exists(&db, &c1.key).unwrap());
        assert!(!collection_exists(&db, &c2.key).unwrap());
        let ex_del = db
            .query_rows(
                "SELECT deleted FROM items WHERE key = ?",
                &[SqlValue::Text(i_exclusive)],
            )
            .unwrap();
        let sh_del = db
            .query_rows(
                "SELECT deleted FROM items WHERE key = ?",
                &[SqlValue::Text(i_shared)],
            )
            .unwrap();
        assert_eq!(ex_del[0].get_i64("deleted"), Some(1));
        assert_eq!(sh_del[0].get_i64("deleted"), Some(0));

        // Read-only group collection refused.
        let ro_lib = make_ro_group(&db);
        db.execute(
            "INSERT INTO collections(key, name, library_id) VALUES('ROCOLL01', 'RO', ?)",
            &[SqlValue::Integer(ro_lib)],
        )
        .unwrap();
        let (_, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "update", "key": "ROCOLL01", "name": "Nope" }),
        );
        assert!(err);
        let (_, err) = call_tool(
            &db,
            "manage_collections",
            json!({ "op": "delete", "key": "ROCOLL01", "confirm": true }),
        );
        assert!(err);
    }

    #[test]
    fn tags_list_paging_merge_with_color_and_confirm_delete() {
        let db = make_db();
        let k1 = make_paper(&db, "Paper One", USER_LIBRARY);
        let k2 = make_paper(&db, "Paper Two", USER_LIBRARY);
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES(?, 'ML', 0), (?, 'machine-learning', 0), (?, 'AutoPub', 1), (?, '中文标签', 0)",
            &[
                SqlValue::Text(k1.clone()),
                SqlValue::Text(k2.clone()),
                SqlValue::Text(k1.clone()),
                SqlValue::Text(k2.clone()),
            ],
        )
        .unwrap();
        set_tag_colors(&db, &json!([{ "name": "ML", "color": "#ff0000" }])).unwrap();

        // List paged + query + automaticOnly.
        let (list, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "list", "limit": 2, "offset": 0 }),
        );
        assert!(!err, "{list}");
        assert_eq!(list["total"], 4);
        assert_eq!(list["returned"], 2);

        let (auto_list, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "list", "automaticOnly": true }),
        );
        assert!(!err, "{auto_list}");
        assert_eq!(auto_list["total"], 1);
        assert_eq!(auto_list["tags"][0]["tag"], "AutoPub");

        let (q_list, err) = call_tool(&db, "manage_tags", json!({ "op": "list", "query": "中文" }));
        assert!(!err, "{q_list}");
        assert_eq!(q_list["total"], 1);

        // Rename merges ML into machine-learning and preserves the red tag color!
        let (merged, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "rename", "from": "ML", "to": "machine-learning" }),
        );
        assert!(!err, "{merged}");
        assert_eq!(merged["merged"], true);
        let colors = get_tag_colors(&db).unwrap();
        assert!(
            colors
                .iter()
                .any(|c| c.name == "machine-learning" && c.color == "#ff0000")
        );
        assert!(!colors.iter().any(|c| c.name == "ML"));

        // Delete without confirm changes nothing and previews affected counts.
        let (prev, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "delete", "automaticOnly": true }),
        );
        assert!(!err, "{prev}");
        assert_eq!(prev["deleted"], false);
        assert_eq!(prev["requiresConfirm"], true);
        assert_eq!(prev["tagCount"], 1);
        assert_eq!(prev["sampleTags"], json!(["AutoPub"]));
        assert_eq!(automatic_tags(&db, USER_LIBRARY).unwrap().len(), 1);

        // Delete with confirm removes automatic tag.
        let (del_auto, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "delete", "automaticOnly": true, "confirm": true }),
        );
        assert!(!err, "{del_auto}");
        assert_eq!(del_auto["deleted"], true);
        assert_eq!(automatic_tags(&db, USER_LIBRARY).unwrap().len(), 0);

        // Passing both tags and automaticOnly is refused.
        let (_, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "delete", "tags": ["machine-learning"], "automaticOnly": true, "confirm": true }),
        );
        assert!(err);

        // Read-only group refused.
        let ro_lib = make_ro_group(&db);
        let (_, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "rename", "from": "a", "to": "b", "library": ro_lib }),
        );
        assert!(err);
        let (_, err) = call_tool(
            &db,
            "manage_tags",
            json!({ "op": "delete", "automaticOnly": true, "library": ro_lib, "confirm": true }),
        );
        assert!(err);
    }
}
