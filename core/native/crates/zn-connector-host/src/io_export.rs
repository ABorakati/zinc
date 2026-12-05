//! What a Zotero RDF export carries besides the items: the links of each item and the collection tree
//! (`exportCollections` and the `RdfAttachment` links in `core/src/io/export.ts`).

use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Value};
use zn_core::error::CoreResult;
use zn_core::traits::{SqlBackend, SqlValue};

/// Every item that has linked URLs gets them as RDF attachments.
pub(crate) fn link_attachments(items: &mut [Value]) {
    for item in items {
        let links: Vec<Value> = item["links"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_str)
            .map(|url| json!({ "url": url }))
            .collect();
        if !links.is_empty() {
            item["attachments"] = Value::Array(links);
        }
    }
}

/// The collection tree of the exported scope: the subtree of `collection_key`, or every collection of
/// `library` for a whole-library export. A collection lists the exported items it holds. The parent
/// of a collection outside the scope is left out.
pub(crate) fn rdf_collections(
    db: &dyn SqlBackend,
    collection_key: Option<&str>,
    keys: &[String],
    library: i64,
) -> CoreResult<Vec<Value>> {
    let rows = db.query_rows(
        "SELECT key, name, parent_key, library_id FROM collections",
        &[],
    )?;
    let in_scope: HashSet<String> = match collection_key {
        Some(root) => db
            .query_rows(
                "WITH RECURSIVE c(key) AS (SELECT key FROM collections WHERE key = ?1 UNION SELECT k.key FROM collections k JOIN c ON k.parent_key = c.key) SELECT key FROM c",
                &[SqlValue::Text(root.to_owned())],
            )?
            .iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect(),
        None => rows
            .iter()
            .filter(|r| r.get_i64("library_id") == Some(library))
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect(),
    };
    let exported: HashSet<&str> = keys.iter().map(String::as_str).collect();
    let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in db.query_rows("SELECT collection_key, item_key FROM collection_items", &[])? {
        if let (Some(collection), Some(item)) = (r.get_str("collection_key"), r.get_str("item_key"))
            && exported.contains(item)
        {
            members
                .entry(collection.to_owned())
                .or_default()
                .push(item.to_owned());
        }
    }
    let mut out = Vec::new();
    for r in &rows {
        let Some(key) = r.get_str("key") else {
            continue;
        };
        if !in_scope.contains(key) {
            continue;
        }
        let parent = r
            .get_str("parent_key")
            .filter(|p| in_scope.contains(*p))
            .map(str::to_owned);
        out.push(json!({
            "key": key,
            "name": r.get_str("name").unwrap_or(""),
            "parentKey": parent,
            "itemKeys": members.remove(key).unwrap_or_default(),
        }));
    }
    Ok(out)
}
