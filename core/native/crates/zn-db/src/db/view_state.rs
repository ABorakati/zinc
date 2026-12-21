//! Reader view state get/set (`core/src/db.ts`).

use serde_json::{json, Value};

use crate::db::attachments::require_attachment;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

pub fn get_view_state(db: &dyn SqlBackend, attachment_key: &str) -> CoreResult<Option<Value>> {
    require_attachment(db, attachment_key)?;
    let rows = db.query_rows(
        "SELECT data FROM view_state WHERE attachment_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("data")) else {
        return Ok(None);
    };
    let val: Value = serde_json::from_str(raw)?;
    Ok(Some(val))
}

/// Where the view state keeps the ids of [`get_hidden_annotations`].
const HIDDEN_ANNOTATIONS: &str = "hiddenPdfAnnotations";

/// The ids of annotations the user removed in the reader that the attachment's PDF file may
/// still carry, so they must not be shown again.
pub fn get_hidden_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
) -> CoreResult<Vec<String>> {
    let state = get_view_state(db, attachment_key)?;
    Ok(state
        .as_ref()
        .and_then(|state| state.get(HIDDEN_ANNOTATIONS))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// Replace the ids of [`get_hidden_annotations`], keeping the rest of the view state.
pub fn set_hidden_annotations(
    db: &dyn SqlBackend,
    attachment_key: &str,
    ids: &[String],
) -> CoreResult<()> {
    let mut state = get_view_state(db, attachment_key)?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(object) = state.as_object_mut() {
        if ids.is_empty() {
            object.remove(HIDDEN_ANNOTATIONS);
        } else {
            object.insert(HIDDEN_ANNOTATIONS.to_owned(), json!(ids));
        }
    }
    write_view_state(db, attachment_key, &state)
}

/// Replace the view state. The hidden annotation ids are not the caller's to drop: they stay
/// unless `state` brings its own.
pub fn put_view_state(
    db: &dyn SqlBackend,
    attachment_key: &str,
    state: &Value,
) -> CoreResult<()> {
    let kept = get_view_state(db, attachment_key)?
        .and_then(|old| old.get(HIDDEN_ANNOTATIONS).cloned())
        .filter(|_| state.get(HIDDEN_ANNOTATIONS).is_none());
    let (Some(kept), Some(object)) = (kept, state.as_object()) else {
        return write_view_state(db, attachment_key, state);
    };
    let mut merged = object.clone();
    merged.insert(HIDDEN_ANNOTATIONS.to_owned(), kept);
    write_view_state(db, attachment_key, &Value::Object(merged))
}

fn write_view_state(db: &dyn SqlBackend, attachment_key: &str, state: &Value) -> CoreResult<()> {
    require_attachment(db, attachment_key)?;
    let encoded = serde_json::to_string(state)?;
    db.execute(
        "INSERT INTO view_state(attachment_key, data) VALUES(?, ?) ON CONFLICT(attachment_key) DO UPDATE SET data = excluded.data",
        &[SqlValue::Text(attachment_key.to_owned()), SqlValue::Text(encoded)],
    )?;
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;
    use zn_base::error::CoreError;
    use serde_json::json;

    #[test]
    fn view_state_roundtrip_and_missing_attachment() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(matches!(
            get_view_state(&db, "NOPE0001"),
            Err(CoreError::Http { status: 404, .. })
        ));
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ATT00001', 'attachment', 'p.pdf', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();

        assert_eq!(get_view_state(&db, "ATT00001").unwrap(), None);
        let state = json!({ "page": 3, "zoom": 1.25, "spreadMode": 0 });
        put_view_state(&db, "ATT00001", &state).unwrap();
        assert_eq!(get_view_state(&db, "ATT00001").unwrap(), Some(state));
        let updated = json!({ "page": 5, "zoom": "page-width" });
        put_view_state(&db, "ATT00001", &updated).unwrap();
        assert_eq!(get_view_state(&db, "ATT00001").unwrap(), Some(updated));

        // A view state written by a reader keeps the hidden annotations.
        set_hidden_annotations(&db, "ATT00001", &["HIDDEN01".to_owned()]).unwrap();
        put_view_state(&db, "ATT00001", &json!({ "page": 7 })).unwrap();
        assert_eq!(get_hidden_annotations(&db, "ATT00001").unwrap(), ["HIDDEN01"]);
        set_hidden_annotations(&db, "ATT00001", &[]).unwrap();
        assert_eq!(
            get_view_state(&db, "ATT00001").unwrap(),
            Some(json!({ "page": 7 }))
        );
    }
}
