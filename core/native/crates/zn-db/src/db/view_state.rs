//! Reader view state get/set (`core/src/db.ts`).

use serde_json::Value;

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

pub fn put_view_state(
    db: &dyn SqlBackend,
    attachment_key: &str,
    state: &Value,
) -> CoreResult<()> {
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
    }
}
