//! Reader annotations CRUD (`core/src/db.ts`).

use serde_json::Value;

use crate::db::attachments::require_attachment;
use crate::db::keys::{generate_key, in_tx, resolve_now_iso, KEY_CHARS};
use crate::db::libraries::assert_item_writable;
use zn_base::annotation::{PDF_MARK_LOCKED, is_pdf_mark, store_tags, with_stored_tags};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

pub fn get_annotations(db: &dyn SqlBackend, attachment_key: &str) -> CoreResult<Vec<Value>> {
    require_attachment(db, attachment_key)?;
    let rows = db.query_rows(
        "SELECT data FROM annotations WHERE attachment_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let mut anns = Vec::with_capacity(rows.len());
    for r in rows {
        if let Some(raw) = r.get_str("data") {
            let mut val: Value = serde_json::from_str(raw)?;
            if let Some(annotation) = val.as_object_mut() {
                store_tags(annotation);
            }
            anns.push(val);
        }
    }
    anns.sort_by(|a, b| {
        let sa = a.get("sortIndex").and_then(Value::as_str).unwrap_or("");
        let sb = b.get("sortIndex").and_then(Value::as_str).unwrap_or("");
        sa.cmp(sb)
    });
    Ok(anns)
}

/// The attachment that owns the annotation `key`. Keys are unique across the whole library.
pub fn annotation_owner(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT attachment_key FROM annotations WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .first()
        .and_then(|row| row.get_str("attachment_key"))
        .map(str::to_owned))
}

/// A random key for a new annotation that no stored annotation uses.
pub fn new_annotation_key(db: &dyn SqlBackend) -> CoreResult<String> {
    loop {
        let key = generate_key();
        if annotation_owner(db, &key)?.is_none() {
            return Ok(key);
        }
    }
}

/// The library key of an annotation found inside the PDF of `attachment_key` under `file_id`.
///
/// The file's id is kept unless another attachment already uses it (two copies of one PDF) or
/// `made_up` says the file gave the annotation no id of its own. Then a key derived from the
/// attachment and the file's id stands in; it is the same every time the file is opened.
pub fn embedded_annotation_key(
    db: &dyn SqlBackend,
    attachment_key: &str,
    file_id: &str,
    made_up: bool,
) -> CoreResult<String> {
    let owner = annotation_owner(db, file_id)?;
    if owner.as_deref() == Some(attachment_key) {
        return Ok(file_id.to_owned());
    }
    let scoped = scoped_annotation_key(attachment_key, file_id);
    if owner.is_none()
        && !made_up
        && annotation_owner(db, &scoped)?.as_deref() != Some(attachment_key)
    {
        return Ok(file_id.to_owned());
    }
    Ok(scoped)
}

/// FNV-1a of the attachment and the file's id, written as eight characters of the key alphabet.
fn scoped_annotation_key(attachment_key: &str, file_id: &str) -> String {
    let mut hash = attachment_key
        .bytes()
        .chain([0])
        .chain(file_id.bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let base = KEY_CHARS.len() as u64;
    (0..8)
        .map(|_| {
            let c = KEY_CHARS[(hash % base) as usize] as char;
            hash /= base;
            c
        })
        .collect()
}

/// Fails for an annotation of the PDF file itself: nobody changes or deletes those.
pub fn assert_annotation_writable(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    let rows = db.query_rows("SELECT data FROM annotations WHERE key = ?", &[SqlValue::Text(key.to_owned())])?;
    let data = rows.first().and_then(|row| row.get_str("data"));
    if let Some(Ok(Value::Object(annotation))) = data.map(serde_json::from_str)
        && is_pdf_mark(&annotation)
    {
        return Err(CoreError::http(403, PDF_MARK_LOCKED));
    }
    Ok(())
}

pub fn upsert_annotations_at(
    db: &dyn SqlBackend,
    attachment_key: &str,
    anns: &[Value],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    for id in anns.iter().filter_map(|a| a.get("id")?.as_str()) {
        assert_annotation_writable(db, id)?;
    }
    write_annotations(db, attachment_key, anns, now_iso)
}

/// Pages of the PDF were removed or moved, and its annotations with them. Those that belong to the file
/// move along.
pub fn move_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    moved: &[Value],
    removed: &[String],
) -> CoreResult<()> {
    write_annotations(db, attachment_key, moved, None)?;
    erase_annotations(db, attachment_key, removed)
}

fn write_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    anns: &[Value],
    now_iso: Option<&str>,
) -> CoreResult<()> {
    require_attachment(db, attachment_key)?;
    assert_item_writable(db, attachment_key)?;
    for a in anns {
        let id = a
            .as_object()
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if id.is_empty() {
            return Err(CoreError::http(400, "annotation id is required"));
        }
    }
    let now = resolve_now_iso(db, now_iso);
    in_tx(db, || {
        for a in anns {
            let id = a["id"].as_str().unwrap_or("");
            let date_modified = a
                .get("dateModified")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&now);
            let encoded = serde_json::to_string(&with_stored_tags(a))?;
            let changes = db.execute(
                "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET data = excluded.data, date_modified = excluded.date_modified
                 WHERE annotations.attachment_key = excluded.attachment_key",
                &[
                    SqlValue::Text(id.to_owned()),
                    SqlValue::Text(attachment_key.to_owned()),
                    SqlValue::Text(encoded),
                    SqlValue::Text(date_modified.to_owned()),
                ],
            )?;
            if changes == 0 {
                return Err(CoreError::http(
                    409,
                    "annotation id is already used by another attachment",
                ));
            }
        }
        Ok(())
    })
}

pub fn upsert_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    anns: &[Value],
) -> CoreResult<()> {
    upsert_annotations_at(db, attachment_key, anns, None)
}

/// JSON-body wrapper validating that `body` is an array before upserting.
pub fn upsert_annotations_value(
    db: &dyn SqlBackend,
    attachment_key: &str,
    body: &Value,
) -> CoreResult<()> {
    let Some(arr) = body.as_array() else {
        return Err(CoreError::http(400, "body must be an array of annotations"));
    };
    upsert_annotations(db, attachment_key, arr)
}

pub fn delete_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    ids: &[String],
) -> CoreResult<()> {
    for id in ids {
        assert_annotation_writable(db, id)?;
    }
    erase_annotations(db, attachment_key, ids)
}

fn erase_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    ids: &[String],
) -> CoreResult<()> {
    require_attachment(db, attachment_key)?;
    assert_item_writable(db, attachment_key)?;
    in_tx(db, || {
        for id in ids {
            db.execute(
                "DELETE FROM annotations WHERE key = ? AND attachment_key = ?",
                &[
                    SqlValue::Text(id.clone()),
                    SqlValue::Text(attachment_key.to_owned()),
                ],
            )?;
        }
        Ok(())
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::attachments::insert_attachment_row;
    use crate::db::libraries::{upsert_group_library, GroupInfo};
    use crate::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;

    fn http_status<T>(res: CoreResult<T>) -> Option<u16> {
        match res {
            Err(CoreError::Http { status, .. }) => Some(status),
            _ => None,
        }
    }

    fn make_attachment(db: &RusqliteBackend, key: &str, lib: i64) {
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES(?, 'attachment', 'p.pdf', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', ?)",
            &[SqlValue::Text(key.to_owned()), SqlValue::Integer(lib)],
        )
        .unwrap();
        insert_attachment_row(db, key, "imported_file", Some("application/pdf"), None, None).unwrap();
    }

    fn ann(id: &str, comment: &str) -> Value {
        json!({
            "id": id,
            "type": "highlight",
            "sortIndex": "00000|000000|00000",
            "comment": comment,
            "position": { "pageIndex": 0 },
            "dateModified": "2024-01-01T00:00:00Z"
        })
    }

    #[test]
    fn annotation_id_on_another_attachment_refused_atomically() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        make_attachment(&db, "ATT00001", 1);
        make_attachment(&db, "ATT00002", 1);

        upsert_annotations(&db, "ATT00001", &[ann("VICTIM01", "original")]).unwrap();
        assert_eq!(
            http_status(upsert_annotations(
                &db,
                "ATT00002",
                &[ann("OWN00001", "c"), ann("VICTIM01", "taken")]
            )),
            Some(409)
        );
        let a1 = get_annotations(&db, "ATT00001").unwrap();
        assert_eq!(a1.len(), 1);
        assert_eq!(a1[0]["comment"], "original");
        assert!(get_annotations(&db, "ATT00002").unwrap().is_empty());

        // Re-save and update on own attachment succeeds
        upsert_annotations(&db, "ATT00001", &[ann("VICTIM01", "original")]).unwrap();
        upsert_annotations(&db, "ATT00001", &[ann("VICTIM01", "two")]).unwrap();
        let updated = get_annotations(&db, "ATT00001").unwrap();
        assert_eq!(updated[0]["comment"], "two");
    }

    #[test]
    fn embedded_annotation_of_a_second_copy_gets_its_own_key_and_saves() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        make_attachment(&db, "ATT00001", 1);
        make_attachment(&db, "ATT00002", 1);

        // The first copy of the PDF keeps the file's id.
        let first = embedded_annotation_key(&db, "ATT00001", "ZOTKEY01", false).unwrap();
        assert_eq!(first, "ZOTKEY01");
        upsert_annotations(&db, "ATT00001", &[ann(&first, "one")]).unwrap();

        // The second copy must not be refused for using it too.
        let second = embedded_annotation_key(&db, "ATT00002", "ZOTKEY01", false).unwrap();
        assert_ne!(second, first);
        upsert_annotations(&db, "ATT00002", &[ann(&second, "two")]).unwrap();
        assert_eq!(
            embedded_annotation_key(&db, "ATT00002", "ZOTKEY01", false).unwrap(),
            second
        );
        assert_eq!(
            embedded_annotation_key(&db, "ATT00001", "ZOTKEY01", false).unwrap(),
            first
        );
        assert_ne!(
            embedded_annotation_key(&db, "ATT00001", "made-up", true).unwrap(),
            embedded_annotation_key(&db, "ATT00002", "made-up", true).unwrap()
        );
    }

    #[test]
    fn readonly_group_annotation_cannot_be_stolen_or_modified() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 9,
                name: "G".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        make_attachment(&db, "THEIRS01", g.id);
        upsert_annotations(&db, "THEIRS01", &[ann("GROUPANN", "group")]).unwrap();

        upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 9,
                name: "G".into(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .unwrap();

        make_attachment(&db, "MINE0001", 1);
        assert_eq!(
            http_status(upsert_annotations(&db, "MINE0001", &[ann("GROUPANN", "mine")])),
            Some(409)
        );
        assert_eq!(
            http_status(upsert_annotations(&db, "THEIRS01", &[ann("ANOTHR01", "x")])),
            Some(403)
        );
        assert_eq!(
            http_status(delete_annotations(&db, "THEIRS01", &["GROUPANN".into()])),
            Some(403)
        );
        assert_eq!(get_annotations(&db, "THEIRS01").unwrap()[0]["comment"], "group");
    }

    #[test]
    fn tags_are_stored_in_one_form_and_read_in_it_from_old_rows() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        make_attachment(&db, "ATT00001", 1);
        let mut mark = ann("MARK0001", "");
        mark["tags"] = json!(["plain", { "tag": "auto", "type": 1 }, { "tag": "web", "type": 0 }, { "name": "here", "color": "#ff0000" }]);
        let stored = json!([{ "name": "plain" }, { "name": "auto", "type": 1 }, { "name": "web" }, { "name": "here", "color": "#ff0000" }]);
        upsert_annotations(&db, "ATT00001", std::slice::from_ref(&mark)).unwrap();
        let row = db.query_rows("SELECT data FROM annotations", &[]).unwrap();
        assert_eq!(serde_json::from_str::<Value>(row[0].get_str("data").unwrap()).unwrap()["tags"], stored);

        db.execute("UPDATE annotations SET data = ?", &[SqlValue::Text(mark.to_string())]).unwrap();
        assert_eq!(get_annotations(&db, "ATT00001").unwrap()[0]["tags"], stored);
    }

    #[test]
    fn annotations_of_the_pdf_change_only_with_its_pages() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        make_attachment(&db, "ATT00001", 1);
        let mut mark = ann("PDFMARK1", "theirs");
        mark["isExternal"] = json!(true);
        upsert_annotations(&db, "ATT00001", &[mark.clone(), ann("MARK0001", "mine")]).unwrap();

        let edits = [ann("MARK0001", "changed"), ann("PDFMARK1", "changed")];
        assert_eq!(http_status(upsert_annotations(&db, "ATT00001", &edits)), Some(403));
        let ids = ["MARK0001".to_owned(), "PDFMARK1".to_owned()];
        assert_eq!(http_status(delete_annotations(&db, "ATT00001", &ids)), Some(403));
        let comments: Vec<Value> = get_annotations(&db, "ATT00001").unwrap().iter().map(|a| a["comment"].clone()).collect();
        assert_eq!(comments.len(), 2, "nothing of a refused change is done");
        assert!(comments.contains(&json!("mine")) && comments.contains(&json!("theirs")));

        mark["position"]["pageIndex"] = json!(4);
        move_annotations(&db, "ATT00001", &[mark], &["MARK0001".to_owned()]).unwrap();
        let left = get_annotations(&db, "ATT00001").unwrap();
        assert_eq!((left.len(), &left[0]["position"]["pageIndex"]), (1, &json!(4)));
    }
}
