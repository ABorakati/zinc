//! Save popup session actions (`connector-host/src/sessions.ts`): `sessionItems`,
//! `trashSession`, `cancelSession`, and `isCancelled`.
//!
//! A save session (`crate::connector::session`) records every item it created, keyed by the
//! extension's own IDs, so the popup can list them, move them to the Trash ("Remove"), or cancel
//! an in-flight save ("Cancel").
//!
//! The only write here is a soft delete (`deleted = 1` via `patch_item`), touching only the
//! top-level items created by the session itself and added at or after `session.created - 60_000`
//! (a guard against a session ever pointing at an older item).
//!
//! Portable: shared by the native messaging host and the browser library's database worker.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::connector::session::{global_sessions, SessionManager};
use crate::connector::state::{global_state, ConnectorState};
use crate::references::sources::parse_iso_ms;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{get_item_detail, patch_item};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionResult {
    pub status: u16,
    pub body: Value,
}

fn global_cancelled() -> &'static Mutex<HashSet<String>> {
    static CANCELLED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CANCELLED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// True when the user cancelled `id` in the save popup: later save calls are refused.
pub fn is_cancelled(id: Option<&str>) -> bool {
    is_cancelled_in(id, global_cancelled())
}

pub fn is_cancelled_in(id: Option<&str>, cancelled: &Mutex<HashSet<String>>) -> bool {
    let Some(sid) = id.filter(|s| !s.is_empty()) else {
        return false;
    };
    cancelled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(sid)
}

/// Tests only: clear the global cancelled-session set.
pub fn reset_cancelled() {
    global_cancelled()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn not_found(id: &str) -> SessionResult {
    SessionResult {
        status: 404,
        body: json!({ "error": "SESSION_NOT_FOUND", "sessionID": id }),
    }
}

/// List the top-level items (not in the Trash) created by `id`, with their attachments.
pub fn session_items(db: &dyn SqlBackend, id: &str) -> CoreResult<SessionResult> {
    session_items_with(db, id, global_sessions(), global_cancelled())
}

pub fn session_items_with(
    db: &dyn SqlBackend,
    id: &str,
    sessions: &SessionManager,
    cancelled: &Mutex<HashSet<String>>,
) -> CoreResult<SessionResult> {
    let Some(s_arc) = sessions.get(id) else {
        return Ok(not_found(id));
    };
    let (target_id, keys) = {
        let s = s_arc.lock().unwrap_or_else(|e| e.into_inner());
        (s.target_id.clone(), s.top_level_keys(db)?)
    };

    let mut items = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(d) = get_item_detail(db, &key)? else {
            continue;
        };
        let item_type = d.data.get("itemType").cloned().unwrap_or(Value::Null);
        let title = match d.data.get("title") {
            Some(Value::String(t)) => t.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let attachments: Vec<Value> = d
            .children
            .iter()
            .filter(|c| c.item_type == "attachment")
            .map(|c| {
                json!({
                    "key": c.key,
                    "title": c.title,
                    "contentType": c.content_type,
                    "linkMode": c.link_mode,
                })
            })
            .collect();
        items.push(json!({
            "key": key,
            "itemType": item_type,
            "title": title,
            "collections": d.collections,
            "attachments": attachments,
        }));
    }

    Ok(SessionResult {
        status: 200,
        body: json!({
            "sessionID": id,
            "targetId": target_id,
            "cancelled": is_cancelled_in(Some(id), cancelled),
            "items": items,
        }),
    })
}

/// Move the items created by session `id` to the Trash (soft delete).
pub fn trash_session(db: &dyn SqlBackend, id: &str) -> CoreResult<SessionResult> {
    trash_session_with(db, id, global_sessions(), global_state())
}

pub fn trash_session_with(
    db: &dyn SqlBackend,
    id: &str,
    sessions: &SessionManager,
    state: &ConnectorState,
) -> CoreResult<SessionResult> {
    let Some(s_arc) = sessions.get(id) else {
        return Ok(not_found(id));
    };
    let (since, keys) = {
        let s = s_arc.lock().unwrap_or_else(|e| e.into_inner());
        (s.created - 60_000, s.top_level_keys(db)?)
    };

    let mut trashed = Vec::new();
    let mut skipped = Vec::new();
    let mut patch = Map::new();
    patch.insert("deleted".into(), Value::from(1));

    for key in keys {
        let rows = db.query_rows(
            "SELECT date_added FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?;
        let added = rows
            .first()
            .and_then(|r| r.get_str("date_added"))
            .and_then(parse_iso_ms);
        if !added.is_some_and(|ms| ms >= since) {
            skipped.push(key);
            continue;
        }
        patch_item(db, &key, &patch)?;
        trashed.push(key);
    }

    if !trashed.is_empty() {
        state.bump_rev();
    }

    Ok(SessionResult {
        status: 200,
        body: json!({
            "ok": true,
            "trashed": trashed,
            "skipped": skipped,
        }),
    })
}

/// Stop a save: refuse its later calls and move what it created so far to the Trash.
pub fn cancel_session(db: &dyn SqlBackend, id: &str) -> CoreResult<SessionResult> {
    cancel_session_with(
        db,
        id,
        global_sessions(),
        global_state(),
        global_cancelled(),
    )
}

pub fn cancel_session_with(
    db: &dyn SqlBackend,
    id: &str,
    sessions: &SessionManager,
    state: &ConnectorState,
    cancelled: &Mutex<HashSet<String>>,
) -> CoreResult<SessionResult> {
    cancelled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_owned());

    let mut body = if sessions.get(id).is_some() {
        trash_session_with(db, id, sessions, state)?.body
    } else {
        json!({ "ok": true, "trashed": [], "skipped": [] })
    };
    if let Value::Object(ref mut map) = body {
        map.insert("cancelled".into(), Value::Bool(true));
    }
    Ok(SessionResult { status: 200, body })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::connector::session::SessionAction;
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    fn insert_article(db: &dyn SqlBackend, title: &str) -> String {
        let mut data = Map::new();
        data.insert("itemType".into(), Value::String("journalArticle".into()));
        data.insert("title".into(), Value::String(title.to_owned()));
        let created = create_item(db, &data, None, CreateItemOptions::default()).unwrap();
        created.data["key"].as_str().unwrap().to_owned()
    }

    fn insert_pdf(db: &dyn SqlBackend, parent_key: &str, title: &str) -> String {
        let mut data = Map::new();
        data.insert("itemType".into(), Value::String("attachment".into()));
        data.insert("title".into(), Value::String(title.to_owned()));
        data.insert("parentItem".into(), Value::String(parent_key.to_owned()));
        data.insert("linkMode".into(), Value::String("imported_file".into()));
        data.insert(
            "contentType".into(),
            Value::String("application/pdf".into()),
        );
        let created = create_item(db, &data, None, CreateItemOptions::default()).unwrap();
        created.data["key"].as_str().unwrap().to_owned()
    }

    fn deleted_flag(db: &dyn SqlBackend, key: &str) -> Option<i64> {
        db.query_rows(
            "SELECT deleted FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()
        .first()
        .and_then(|r| r.get_i64("deleted"))
    }

    #[test]
    fn session_items_lists_created_items_with_attachments() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mgr = SessionManager::new();
        let cancelled = Mutex::new(HashSet::new());

        let k1 = insert_article(&db, "Popup fixture a1");
        let _att = insert_pdf(&db, &k1, "Full Text PDF");
        let k2 = insert_article(&db, "Popup fixture a2");

        let s = mgr
            .create_at(Some("P1"), SessionAction::SaveItems, now_ms())
            .unwrap();
        {
            let mut guard = s.lock().unwrap();
            guard.set_item("a1", &k1);
            guard.set_item("a2", &k2);
        }

        let res = session_items_with(&db, "P1", &mgr, &cancelled).unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.body["sessionID"], "P1");
        assert_eq!(res.body["cancelled"], false);
        let items = res.body["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["title"], "Popup fixture a1");
        let atts = items[0]["attachments"].as_array().unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["title"], "Full Text PDF");
        assert_eq!(atts[0]["contentType"], "application/pdf");

        let missing = session_items_with(&db, "NOPE", &mgr, &cancelled).unwrap();
        assert_eq!(missing.status, 404);
        assert_eq!(missing.body["error"], "SESSION_NOT_FOUND");
    }

    #[test]
    fn trash_session_soft_deletes_session_items_and_skips_older_items() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mgr = SessionManager::new();
        let state = ConnectorState::new();
        let cancelled = Mutex::new(HashSet::new());

        // Pre-existing older item (not in session)
        let untouched = insert_article(&db, "Already in the library");

        // Item with old date_added even if referenced by session
        let mut old_data = Map::new();
        old_data.insert("itemType".into(), Value::String("book".into()));
        old_data.insert("title".into(), Value::String("Ancient item".into()));
        let old_key = create_item(
            &db,
            &old_data,
            None,
            CreateItemOptions {
                key: None,
                now_iso: Some("2020-01-01T00:00:00Z".into()),
            },
        )
        .unwrap()
        .data["key"]
            .as_str()
            .unwrap()
            .to_owned();

        let fresh_key = insert_article(&db, "Fresh item");
        let s = mgr
            .create_at(Some("P2"), SessionAction::SaveItems, now_ms())
            .unwrap();
        {
            let mut guard = s.lock().unwrap();
            guard.set_item("old", &old_key);
            guard.set_item("fresh", &fresh_key);
        }

        let r = trash_session_with(&db, "P2", &mgr, &state).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body["ok"], true);
        assert_eq!(r.body["trashed"], json!([fresh_key]));
        assert_eq!(r.body["skipped"], json!([old_key]));
        assert_eq!(deleted_flag(&db, &fresh_key), Some(1));
        assert_eq!(deleted_flag(&db, &old_key), Some(0));
        assert_eq!(deleted_flag(&db, &untouched), Some(0));
        assert_eq!(state.get_rev(), 1);

        // Once trashed, sessionItems omits the trashed item
        let after = session_items_with(&db, "P2", &mgr, &cancelled).unwrap();
        let remaining_keys: Vec<_> = after.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["key"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(remaining_keys, vec![old_key]);

        assert_eq!(
            trash_session_with(&db, "NOPE", &mgr, &state)
                .unwrap()
                .status,
            404
        );
    }

    #[test]
    fn cancel_session_marks_cancelled_even_for_unknown_session_and_trashes_known() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mgr = SessionManager::new();
        let state = ConnectorState::new();
        let cancelled = Mutex::new(HashSet::new());

        let k1 = insert_article(&db, "C1 article");
        let s = mgr
            .create_at(Some("C1"), SessionAction::SaveItems, now_ms())
            .unwrap();
        s.lock().unwrap().set_item("c1", &k1);

        let res = cancel_session_with(&db, "C1", &mgr, &state, &cancelled).unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.body["cancelled"], true);
        assert_eq!(res.body["trashed"], json!([k1]));
        assert_eq!(deleted_flag(&db, &k1), Some(1));
        assert!(is_cancelled_in(Some("C1"), &cancelled));

        // Cancelling a session before it reached the host still records cancellation
        let pre = cancel_session_with(&db, "C2", &mgr, &state, &cancelled).unwrap();
        assert_eq!(pre.status, 200);
        assert_eq!(pre.body["cancelled"], true);
        assert_eq!(pre.body["trashed"], json!([]));
        assert!(is_cancelled_in(Some("C2"), &cancelled));
        assert!(!is_cancelled_in(None, &cancelled));
        assert!(!is_cancelled_in(Some(""), &cancelled));
    }
}
