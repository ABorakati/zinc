//! Puts right, once, what Zinc up to 0.10.3 did to the tags of annotations that sync with zotero.org.
//!
//! zotero.org names a tag `tag`, and the library stored that as it came. The reader knew only `name`.
//! So an edit in the reader dropped the tags that came from zotero.org, and a tag given in the reader was
//! never sent. What can still be told from the library is mended here, before anything else is edited.

use serde_json::{Map, Value};
use zn_base::annotation::{stored_tag, tag_name};
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

use crate::db::keys::in_tx;
use crate::migrations::ANNOTATION_VERSION_SQL;

/// In `meta`: this was done.
const DONE: &str = "annotation_tags_mended";

fn tags(annotation: &Map<String, Value>) -> &[Value] {
    annotation.get("tags").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Written by zotero.org, and so never shown by the old reader.
fn is_from_web(tag: &Value) -> bool {
    tag.get("tag").is_some_and(Value::is_string)
}

/// Given in Zinc, and so never sent.
fn is_from_zinc(tag: &Value) -> bool {
    tag.get("name").is_some_and(Value::is_string) && !is_from_web(tag)
}

fn parse(json: Option<&str>) -> Option<Map<String, Value>> {
    serde_json::from_str(json?).ok()
}

pub(super) fn mend(db: &dyn SqlBackend) -> CoreResult<()> {
    if !db.query_rows("SELECT 1 FROM meta WHERE name = ?", &[SqlValue::Text(DONE.to_owned())])?.is_empty() {
        return Ok(());
    }
    in_tx(db, || {
        bring_back(db, "sync_pristine", "sync_outbox")?;
        let linked = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'zotero_pristine'";
        if !db.query_rows(linked, &[])?.is_empty() {
            bring_back(db, "zotero_pristine", "zotero_outbox")?;
        }
        send_again(db)?;
        db.execute("INSERT INTO meta(name, value) VALUES(?, '1')", &[SqlValue::Text(DONE.to_owned())])?;
        Ok(())
    })
}

/// Tags that an edit dropped are still in the last synced version, which is kept until the edit is sent.
/// Nobody took them away on purpose: the old reader did not show them.
fn bring_back(db: &dyn SqlBackend, pristine: &str, outbox: &str) -> CoreResult<()> {
    let sql = format!(
        "SELECT a.key, a.data, p.data AS synced FROM {pristine} p JOIN annotations a ON a.key = p.key
         WHERE p.type = 'annotation' AND EXISTS (SELECT 1 FROM {outbox} WHERE type = 'annotation' AND key = p.key)"
    );
    for row in db.query_rows(&sql, &[])? {
        let (Some(key), Some(mut now), Some(synced)) =
            (row.get_str("key"), parse(row.get_str("data")), parse(row.get_str("synced")))
        else {
            continue;
        };
        // Any other form is not from the reader, which wrote the whole list.
        if !tags(&now).iter().all(is_from_zinc) {
            continue;
        }
        let here: Vec<&str> = tags(&now).iter().filter_map(tag_name).collect();
        let lost: Vec<Value> = tags(&synced)
            .iter()
            .filter(|tag| is_from_web(tag))
            .filter_map(|tag| Some((tag_name(tag)?, tag.get("type").and_then(Value::as_i64) == Some(1))))
            .filter(|(name, _)| !here.contains(name))
            .map(|(name, automatic)| stored_tag(name, automatic))
            .collect();
        if lost.is_empty() {
            continue;
        }
        let all = tags(&now).iter().cloned().chain(lost).collect();
        now.insert("tags".to_owned(), Value::Array(all));
        db.execute(
            "UPDATE annotations SET data = ? WHERE key = ?",
            &[SqlValue::Text(serde_json::to_string(&now)?), SqlValue::Text(key.to_owned())],
        )?;
    }
    Ok(())
}

/// A tag given in the reader to an annotation that zotero.org has is not there. Queues it.
fn send_again(db: &dyn SqlBackend) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT a.key, a.data, i.library_id, p.data AS synced FROM websync_versions v
         JOIN annotations a ON a.key = v.key JOIN items i ON i.key = a.attachment_key
         JOIN libraries l ON l.id = i.library_id AND l.editable = 1
         LEFT JOIN sync_pristine p ON p.type = 'annotation' AND p.key = a.key
             AND EXISTS (SELECT 1 FROM sync_outbox WHERE type = 'annotation' AND key = a.key)
         WHERE v.type = 'annotation' AND instr(a.data, '\"name\"')",
        &[],
    )?;
    for row in &rows {
        let (Some(key), Some(now)) = (row.get_str("key"), parse(row.get_str("data"))) else { continue };
        // What came from Zotero on this computer has these names too, and Zotero sends its tags itself.
        // Only that has a date and no version.
        let made_here = now.contains_key("version") || !now.contains_key("dateModified");
        if !made_here || !tags(&now).iter().any(is_from_zinc) {
            continue;
        }
        let key = SqlValue::Text(key.to_owned());
        let synced = match parse(row.get_str("synced")) {
            Some(synced) => Some(synced),
            None => {
                let now = db.query_rows(&ANNOTATION_VERSION_SQL.replace("?key", "?"), std::slice::from_ref(&key))?;
                parse(now.first().and_then(|row| row.get_str("json")))
            }
        };
        let Some(mut synced) = synced else { continue };
        if let Some(Value::Array(tags)) = synced.get_mut("tags") {
            tags.retain(|tag| !is_from_zinc(tag));
        }
        db.execute(
            "INSERT INTO sync_outbox(type, key, op, library_id) VALUES('annotation', ?, 'upsert', ?)
             ON CONFLICT(type, key, op) DO NOTHING",
            &[key.clone(), SqlValue::Integer(row.get_i64("library_id").unwrap_or(1))],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO sync_pristine(type, key, data) VALUES('annotation', ?, ?)",
            &[key, SqlValue::Text(serde_json::to_string(&synced)?)],
        )?;
    }
    Ok(())
}
