//! Save sessions: everything one Connector save created (`core/src/connector/session.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::connector::items::{resolve_iso_now, user_note_to_html};
use crate::connector::proxy::ProxyInfo;
use crate::connector::state::{current_epoch_ms, ConnectorState};
use crate::connector::targets::{resolve_target, ResolvedTarget};
use zn_db::db::items::{create_item, get_item_detail, patch_item_at, CreateItemOptions};
use crate::additems::api::AddFileEnv;
use crate::additems::copy_to_library::move_item_with_fs;
use zn_base::error::CoreResult;
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_db::db::libraries::library_of_item;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionAction {
    SaveItems,
    SaveSnapshot,
    SaveStandaloneAttachment,
    Import,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerializedSession {
    pub id: String,
    pub action: SessionAction,
    pub created: i64,
    pub items: Vec<(String, String)>,
    pub target_id: String,
    pub tags: Vec<String>,
    pub note: String,
    pub user_notes: Vec<(String, String)>,
    #[serde(default)]
    pub proxy: Option<ProxyInfo>,
}

#[derive(Debug, Clone)]
pub struct SaveSession {
    pub id: String,
    pub action: SessionAction,
    pub created: i64,
    /// Insertion-ordered pairs of `(connectorKey, libraryKey)`.
    pub items: Vec<(String, String)>,
    pub target_id: String,
    pub tags: Vec<String>,
    pub note: String,
    /// Top-level item key -> the note the user typed in the progress window.
    user_notes: Vec<(String, String)>,
    /// The proxy the saved page came through.
    pub proxy: Option<ProxyInfo>,
}

impl SaveSession {
    pub fn new(id: impl Into<String>, action: SessionAction, created_ms: i64) -> Self {
        Self {
            id: id.into(),
            action,
            created: created_ms,
            items: Vec::new(),
            target_id: "L1".to_owned(),
            tags: Vec::new(),
            note: String::new(),
            user_notes: Vec::new(),
            proxy: None,
        }
    }

    pub fn to_json(&self) -> SerializedSession {
        SerializedSession {
            id: self.id.clone(),
            action: self.action,
            created: self.created,
            items: self.items.clone(),
            target_id: self.target_id.clone(),
            tags: self.tags.clone(),
            note: self.note.clone(),
            user_notes: self.user_notes.clone(),
            proxy: self.proxy.clone(),
        }
    }

    pub fn from_json(d: SerializedSession) -> Self {
        Self {
            id: d.id,
            action: d.action,
            created: d.created,
            items: d.items,
            target_id: d.target_id,
            tags: d.tags,
            note: d.note,
            user_notes: d.user_notes,
            proxy: d.proxy,
        }
    }

    pub fn set_item(&mut self, connector_key: &str, key: &str) {
        if let Some((_, existing)) = self.items.iter_mut().find(|(k, _)| k == connector_key) {
            *existing = key.to_owned();
        } else {
            self.items.push((connector_key.to_owned(), key.to_owned()));
        }
    }

    pub fn get_item(&self, connector_key: &str) -> Option<&str> {
        self.items
            .iter()
            .rev()
            .find(|(k, _)| k == connector_key)
            .map(|(_, v)| v.as_str())
    }

    pub fn first_item_value(&self) -> Option<&str> {
        self.items.first().map(|(_, v)| v.as_str())
    }

    pub fn add_item(
        &mut self,
        db: &dyn SqlBackend,
        state: &ConnectorState,
        connector_key: &str,
        key: &str,
    ) -> CoreResult<()> {
        self.set_item(connector_key, key);
        let now = resolve_iso_now(db, None);
        self.apply_to(db, state, &[key.to_owned()], &now)
    }

    /// Change target / tags / note and re-apply them to everything saved so far.
    pub fn update_at(
        &mut self,
        db: &dyn SqlBackend,
        state: &ConnectorState,
        target_id: &str,
        tags: Option<&[String]>,
        note: Option<&str>,
        now_iso: &str,
    ) -> CoreResult<()> {
        self.target_id = target_id.to_owned();
        self.tags = tags
            .unwrap_or(&[])
            .iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        self.note = note.unwrap_or("").to_owned();
        let keys: Vec<String> = self.items.iter().map(|(_, v)| v.clone()).collect();
        self.apply_to(db, state, &keys, now_iso)?;
        state.update_recents(target_id, &self.id);
        Ok(())
    }

    /// Moves what was saved so far into another library. Later files of these items then go there too.
    pub fn move_to_library(
        &mut self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        env: &AddFileEnv,
        library_id: i64,
    ) -> CoreResult<()> {
        for key in self.top_level_keys(db)? {
            if library_of_item(db, &key)? == Some(library_id) {
                continue;
            }
            let moved: HashMap<String, String> = move_item_with_fs(db, fs, &key, library_id, env)?.into_iter().collect();
            let known = self.items.iter_mut().map(|(_, key)| key);
            for key in known.chain(self.user_notes.iter_mut().flat_map(|(item, note)| [item, note])) {
                if let Some(copy) = moved.get(key) {
                    key.clone_from(copy);
                }
            }
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        db: &dyn SqlBackend,
        state: &ConnectorState,
        target_id: &str,
        tags: Option<&[String]>,
        note: Option<&str>,
    ) -> CoreResult<()> {
        let now = resolve_iso_now(db, None);
        self.update_at(db, state, target_id, tags, note, &now)
    }

    /// Item keys that stand for the saved items: the parent when "retrieve metadata" gave an attachment one.
    pub fn top_level_keys(&self, db: &dyn SqlBackend) -> CoreResult<Vec<String>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (_, key) in &self.items {
            let rows = db.query_rows(
                "SELECT parent_key, deleted FROM items WHERE key = ?",
                &[SqlValue::Text(key.clone())],
            )?;
            let Some(row) = rows.first() else {
                continue;
            };
            let parent_key = row.get_str("parent_key").filter(|s| !s.is_empty());
            let (top, deleted) = if let Some(pk) = parent_key {
                let p_rows = db.query_rows(
                    "SELECT deleted FROM items WHERE key = ?",
                    &[SqlValue::Text(pk.to_owned())],
                )?;
                let Some(pr) = p_rows.first() else {
                    continue;
                };
                (pk.to_owned(), pr.get_i64("deleted").unwrap_or(0))
            } else {
                (key.clone(), row.get_i64("deleted").unwrap_or(0))
            };
            if deleted == 0 && seen.insert(top.clone()) {
                out.push(top);
            }
        }
        Ok(out)
    }

    fn apply_to(
        &mut self,
        db: &dyn SqlBackend,
        state: &ConnectorState,
        keys: &[String],
        now_iso: &str,
    ) -> CoreResult<()> {
        let target = resolve_target(db, Some(&self.target_id))?;
        let collection_key = match target {
            ResolvedTarget::Ok { collection_key, .. } => collection_key,
            ResolvedTarget::Err(_) => None,
        };

        let mut wanted = Vec::new();
        let mut seen_wanted = HashSet::new();
        for k in keys {
            let rows = db.query_rows(
                "SELECT parent_key FROM items WHERE key = ?",
                &[SqlValue::Text(k.clone())],
            )?;
            if let Some(row) = rows.first() {
                let top = row
                    .get_str("parent_key")
                    .filter(|s| !s.is_empty())
                    .unwrap_or(k.as_str())
                    .to_owned();
                if seen_wanted.insert(top.clone()) {
                    wanted.push(top);
                }
            }
        }

        for key in wanted {
            let Some(d) = get_item_detail(db, &key)? else {
                continue;
            };
            let is_deleted = match d.data.get("deleted") {
                Some(Value::Bool(b)) => *b,
                Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
                _ => false,
            };
            if is_deleted {
                continue;
            }

            let tag_names: HashSet<&str> = self.tags.iter().map(String::as_str).collect();
            let mut desired_tags: Vec<(String, i64)> = Vec::new();
            for t in &d.tags {
                if t.tag_type == 1 && !tag_names.contains(t.tag.as_str()) {
                    desired_tags.push((t.tag.clone(), 1));
                }
            }
            let mut seen_user_tags = HashSet::new();
            for t in &self.tags {
                if seen_user_tags.insert(t.as_str()) {
                    desired_tags.push((t.clone(), 0));
                }
            }

            let same_tags = desired_tags.len() == d.tags.len()
                && desired_tags.iter().all(|(tag, ty)| {
                    d.tags
                        .iter()
                        .any(|x| x.tag == *tag && x.tag_type == *ty)
                });
            let wanted_collections: Vec<String> = match collection_key {
                Some(ref ck) => vec![ck.clone()],
                None => Vec::new(),
            };
            let same_coll = d.collections == wanted_collections;

            if !same_tags || !same_coll {
                let mut patch = Map::new();
                let tags_json: Vec<Value> = desired_tags
                    .iter()
                    .map(|(tag, ty)| {
                        if *ty == 1 {
                            serde_json::json!({ "tag": tag, "type": 1 })
                        } else {
                            serde_json::json!({ "tag": tag })
                        }
                    })
                    .collect();
                patch.insert("tags".into(), Value::Array(tags_json));
                patch.insert(
                    "collections".into(),
                    Value::Array(
                        wanted_collections
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
                patch_item_at(db, &key, &patch, Some(now_iso))?;
            }

            self.apply_note(db, &key, now_iso)?;
            index_item(db, &key)?;
        }

        state.bump_rev();
        Ok(())
    }

    fn get_user_note(&self, item_key: &str) -> Option<&str> {
        self.user_notes
            .iter()
            .rev()
            .find(|(k, _)| k == item_key)
            .map(|(_, v)| v.as_str())
    }

    fn set_user_note(&mut self, item_key: &str, note_key: &str) {
        if let Some((_, v)) = self.user_notes.iter_mut().find(|(k, _)| k == item_key) {
            *v = note_key.to_owned();
        } else {
            self.user_notes
                .push((item_key.to_owned(), note_key.to_owned()));
        }
    }

    fn remove_user_note(&mut self, item_key: &str) {
        self.user_notes.retain(|(k, _)| k != item_key);
    }

    /// Create, update or remove the user's note child (typed-and-erased notes are deleted).
    fn apply_note(&mut self, db: &dyn SqlBackend, item_key: &str, now_iso: &str) -> CoreResult<()> {
        let html = user_note_to_html(&self.note);
        let existing = self.get_user_note(item_key).map(str::to_owned);
        let existing_deleted = if let Some(ref ek) = existing {
            let rows = db.query_rows(
                "SELECT deleted FROM items WHERE key = ?",
                &[SqlValue::Text(ek.clone())],
            )?;
            rows.first().map(|r| r.get_i64("deleted").unwrap_or(0))
        } else {
            None
        };

        if !html.is_empty() {
            if let (Some(ek), Some(0)) = (existing.as_deref(), existing_deleted) {
                let mut patch = Map::new();
                patch.insert("note".into(), Value::String(html));
                patch_item_at(db, ek, &patch, Some(now_iso))?;
            } else {
                let mut note_data = Map::new();
                note_data.insert("itemType".into(), Value::String("note".into()));
                note_data.insert("note".into(), Value::String(html));
                note_data.insert("parentItem".into(), Value::String(item_key.to_owned()));
                let created = create_item(
                    db,
                    &note_data,
                    None,
                    CreateItemOptions {
                        key: None,
                        now_iso: Some(now_iso.to_owned()),
                    },
                )?;
                if let Some(nk) = created.data.get("key").and_then(Value::as_str) {
                    self.set_user_note(item_key, nk);
                }
            }
        } else if let Some(ek) = existing {
            if existing_deleted == Some(0) {
                let mut patch = Map::new();
                patch.insert("deleted".into(), Value::from(1));
                patch_item_at(db, &ek, &patch, Some(now_iso))?;
            }
            self.remove_user_note(item_key);
        }
        Ok(())
    }
}

fn generate_session_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut z = (current_epoch_ms() as u64)
        .wrapping_add(n.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        ^ 0x517c_c1b7_2722_0a95;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    format!("{:08x}", (z & 0xFFFF_FFFF) as u32)
}

#[derive(Debug, Default)]
pub struct SessionManager {
    sessions: Mutex<HashMap<String, Arc<Mutex<SaveSession>>>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn gc_locked(map: &mut HashMap<String, Arc<Mutex<SaveSession>>>, now_ms: i64) {
        let ttl = if map.len() >= 50 {
            10 * 60_000
        } else {
            30 * 60_000
        };
        let before = now_ms - ttl;
        map.retain(|_, s| s.lock().unwrap_or_else(|e| e.into_inner()).created >= before);
    }

    pub fn get(&self, id: &str) -> Option<Arc<Mutex<SaveSession>>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Creates a new session. Returns `Err(())` when the ID is already taken (409 `SESSION_EXISTS`).
    pub fn create_at(
        &self,
        id: Option<&str>,
        action: SessionAction,
        now_ms: i64,
    ) -> Result<Arc<Mutex<SaveSession>>, ()> {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let sid = match id.filter(|s| !s.is_empty()) {
            Some(s) => s.to_owned(),
            None => {
                let mut candidate = generate_session_id();
                while map.contains_key(&candidate) {
                    candidate = generate_session_id();
                }
                candidate
            }
        };
        if map.contains_key(&sid) {
            return Err(());
        }
        let s = Arc::new(Mutex::new(SaveSession::new(sid.clone(), action, now_ms)));
        map.insert(sid, Arc::clone(&s));
        Self::gc_locked(&mut map, now_ms);
        Ok(s)
    }

    pub fn create(
        &self,
        id: Option<&str>,
        action: SessionAction,
    ) -> Result<Arc<Mutex<SaveSession>>, ()> {
        self.create_at(id, action, current_epoch_ms())
    }

    pub fn remove(&self, id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    /// Every live session as plain data.
    pub fn export_all_at(&self, now_ms: i64) -> Vec<SerializedSession> {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        Self::gc_locked(&mut map, now_ms);
        map.values()
            .map(|s| s.lock().unwrap_or_else(|e| e.into_inner()).to_json())
            .collect()
    }

    pub fn export_all(&self) -> Vec<SerializedSession> {
        self.export_all_at(current_epoch_ms())
    }

    /// Adopt sessions saved by another process; sessions already here win (their state is newer).
    pub fn import_all_at(&self, list: Vec<SerializedSession>, now_ms: i64) {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        for d in list {
            map.entry(d.id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(SaveSession::from_json(d))));
        }
        Self::gc_locked(&mut map, now_ms);
    }

    pub fn import_all(&self, list: Vec<SerializedSession>) {
        self.import_all_at(list, current_epoch_ms());
    }

    pub fn clear(&self) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

static GLOBAL_SESSIONS: OnceLock<SessionManager> = OnceLock::new();

pub fn global_sessions() -> &'static SessionManager {
    GLOBAL_SESSIONS.get_or_init(SessionManager::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_export_import_round_trip() {
        let mgr = SessionManager::new();
        let s_arc = mgr.create_at(Some("S1"), SessionAction::SaveItems, 1_000_000).unwrap();
        {
            let mut s = s_arc.lock().unwrap();
            s.set_item("item1", "ABCD1234");
            s.target_id = "CXYZ".into();
            s.tags = vec!["a".into(), "b".into()];
            s.note = "hello".into();
        }
        let exported = serde_json::to_string(&mgr.export_all_at(1_000_000)).unwrap();
        mgr.clear();
        assert!(mgr.get("S1").is_none());

        let parsed: Vec<SerializedSession> = serde_json::from_str(&exported).unwrap();
        mgr.import_all_at(parsed, 1_000_000);
        let r_arc = mgr.get("S1").unwrap();
        let r = r_arc.lock().unwrap();
        assert_eq!(r.action, SessionAction::SaveItems);
        assert_eq!(r.get_item("item1"), Some("ABCD1234"));
        assert_eq!(r.target_id, "CXYZ");
        assert_eq!(r.tags, vec!["a", "b"]);
        assert_eq!(r.note, "hello");
        assert_eq!(r.created, 1_000_000);
    }

    #[test]
    fn live_session_wins_and_expired_sessions_are_not_imported() {
        let mgr = SessionManager::new();
        let s_arc = mgr.create_at(Some("S2"), SessionAction::SaveItems, 1_000_000).unwrap();
        s_arc.lock().unwrap().set_item("x", "LIVE");

        let mut stale = s_arc.lock().unwrap().to_json();
        stale.items = vec![("x".into(), "STALE".into())];
        mgr.import_all_at(vec![stale], 1_000_000);
        assert_eq!(mgr.get("S2").unwrap().lock().unwrap().get_item("x"), Some("LIVE"));

        let old = SaveSession::new("S3", SessionAction::Import, 1_000_000 - 31 * 60_000).to_json();
        mgr.import_all_at(vec![old], 1_000_000);
        assert!(mgr.get("S3").is_none());
    }
}
