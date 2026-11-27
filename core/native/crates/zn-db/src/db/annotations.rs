//! Reader annotations CRUD (`core/src/db.ts`).

use serde_json::Value;

use crate::db::attachments::require_attachment;
use crate::db::keys::{in_tx, resolve_now_iso};
use crate::db::libraries::assert_item_writable;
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
            let val: Value = serde_json::from_str(raw)?;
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

pub fn upsert_annotations_at(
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
            let encoded = serde_json::to_string(a)?;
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
}
