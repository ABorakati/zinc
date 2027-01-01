//! In-memory state shared by the Connector endpoints and the UI (`core/src/connector/state.ts`).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectionKind {
    Library,
    Unfiled,
    Trash,
    Collection,
    Search,
}

impl SelectionKind {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "library" => Some(Self::Library),
            "unfiled" => Some(Self::Unfiled),
            "trash" => Some(Self::Trash),
            "collection" => Some(Self::Collection),
            "search" => Some(Self::Search),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSelection {
    pub kind: SelectionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The library that is open. `None`: My Library, or the library of the collection.
    #[serde(rename = "libraryId", default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<i64>,
}

impl Default for UiSelection {
    fn default() -> Self {
        Self {
            kind: SelectionKind::Library,
            key: None,
            library_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealOpen {
    pub key: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealRequest {
    pub key: String,
    pub title: String,
    pub seq: u64,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<RevealOpen>,
}

#[derive(Debug, Clone)]
struct RecentEntry {
    id: String,
    session_id: String,
}

#[derive(Debug)]
struct StateInner {
    selection: UiSelection,
    rev: u64,
    recents: Vec<RecentEntry>,
    reveal: Option<RevealRequest>,
    reveal_seq: u64,
}

impl Default for StateInner {
    fn default() -> Self {
        Self {
            selection: UiSelection::default(),
            rev: 0,
            recents: Vec::new(),
            reveal: None,
            reveal_seq: 0,
        }
    }
}

/// Validates `/^[A-Za-z0-9]{1,32}$/`.
pub fn is_valid_key_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The wall clock on `wasm32` (which has no `SystemTime`): the host sets it before each request.
#[cfg(target_arch = "wasm32")]
static WASM_NOW_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Tell the connector what time it is (epoch milliseconds). Only `wasm32` builds read it; elsewhere the system clock is used.
pub fn set_wasm_clock_ms(ms: i64) {
    #[cfg(target_arch = "wasm32")]
    WASM_NOW_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = ms;
}

pub(crate) fn current_epoch_ms() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        WASM_NOW_MS.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Thread-safe, wasm32-compatible connector UI state container.
#[derive(Debug, Default)]
pub struct ConnectorState {
    inner: Mutex<StateInner>,
}

impl ConnectorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_selection(&self) -> UiSelection {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selection
            .clone()
    }

    /// Validate and store the UI's current view. Returns `false` for a malformed value.
    pub fn set_selection(&self, v: &Value) -> bool {
        let Some(obj) = v.as_object() else {
            return false;
        };
        let Some(kind_str) = obj.get("kind").and_then(Value::as_str) else {
            return false;
        };
        let Some(kind) = SelectionKind::from_str(kind_str) else {
            return false;
        };
        let library_id = obj.get("libraryId").and_then(Value::as_i64);
        let next = if matches!(kind, SelectionKind::Collection | SelectionKind::Search) {
            let Some(key) = obj.get("key").and_then(Value::as_str) else {
                return false;
            };
            if !is_valid_key_token(key) {
                return false;
            }
            UiSelection {
                kind,
                key: Some(key.to_owned()),
                library_id,
            }
        } else {
            UiSelection { kind, key: None, library_id }
        };
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selection = next;
        true
    }

    pub fn set_selection_typed(&self, sel: UiSelection) -> bool {
        if matches!(sel.kind, SelectionKind::Collection | SelectionKind::Search) {
            match sel.key.as_deref() {
                Some(k) if is_valid_key_token(k) => {}
                _ => return false,
            }
        }
        let next = if matches!(sel.kind, SelectionKind::Collection | SelectionKind::Search) {
            sel
        } else {
            UiSelection {
                kind: sel.kind,
                key: None,
                library_id: sel.library_id,
            }
        };
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selection = next;
        true
    }

    pub fn get_rev(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).rev
    }

    /// Something in the library changed because of the Connector; the polling UI reloads when this moves.
    pub fn bump_rev(&self) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.rev += 1;
        guard.rev
    }

    /// Recently used save targets (Zotero keeps 7), marked `recent: true` in `getSelectedCollection`.
    pub fn update_recents(&self, target_id: &str, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for r in &mut guard.recents {
            if r.session_id == session_id {
                r.id = target_id.to_owned();
                break;
            }
        }
        if let Some(pos) = guard.recents.iter().position(|r| r.id == target_id) {
            let item = guard.recents.remove(pos);
            guard.recents.push(item);
        } else {
            guard.recents.push(RecentEntry {
                id: target_id.to_owned(),
                session_id: session_id.to_owned(),
            });
        }
        if guard.recents.len() > 7 {
            let drop_count = guard.recents.len() - 7;
            guard.recents.drain(0..drop_count);
        }
    }

    pub fn recent_target_ids(&self) -> HashSet<String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.recents.iter().map(|r| r.id.clone()).collect()
    }

    pub fn reset_connector_state(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.selection = UiSelection::default();
        guard.recents.clear();
        guard.reveal = None;
        guard.reveal_seq = 0;
    }

    pub fn get_reveal(&self) -> Option<RevealRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reveal
            .clone()
    }

    /// Ask the UI to show an item at an explicit timestamp (any change moves `rev` too).
    pub fn request_reveal_at(
        &self,
        key: &str,
        title: &str,
        open: Option<RevealOpen>,
        now_ms: i64,
    ) -> RevealRequest {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.reveal_seq += 1;
        guard.rev += 1;
        let req = RevealRequest {
            key: key.to_owned(),
            title: title.to_owned(),
            seq: guard.reveal_seq,
            at: now_ms,
            open,
        };
        guard.reveal = Some(req.clone());
        req
    }

    pub fn request_reveal(
        &self,
        key: &str,
        title: &str,
        open: Option<RevealOpen>,
    ) -> RevealRequest {
        self.request_reveal_at(key, title, open, current_epoch_ms())
    }

    pub fn reset_reveal(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.reveal = None;
        guard.reveal_seq = 0;
    }
}

static GLOBAL_STATE: OnceLock<ConnectorState> = OnceLock::new();

pub fn global_state() -> &'static ConnectorState {
    GLOBAL_STATE.get_or_init(ConnectorState::new)
}

pub fn get_selection() -> UiSelection {
    global_state().get_selection()
}

pub fn set_selection(v: &Value) -> bool {
    global_state().set_selection(v)
}

pub fn get_rev() -> u64 {
    global_state().get_rev()
}

pub fn bump_rev() -> u64 {
    global_state().bump_rev()
}

pub fn update_recents(target_id: &str, session_id: &str) {
    global_state().update_recents(target_id, session_id);
}

pub fn recent_target_ids() -> HashSet<String> {
    global_state().recent_target_ids()
}

pub fn reset_connector_state() {
    global_state().reset_connector_state();
}

pub fn get_reveal() -> Option<RevealRequest> {
    global_state().get_reveal()
}

pub fn request_reveal(key: &str, title: &str, open: Option<RevealOpen>) -> RevealRequest {
    global_state().request_reveal(key, title, open)
}

pub fn reset_reveal() {
    global_state().reset_reveal();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selection_validation_and_normalization() {
        let st = ConnectorState::new();
        assert_eq!(st.get_selection(), UiSelection::default());

        assert!(st.set_selection(&json!({ "kind": "collection", "key": "COLLAAA2" })));
        assert_eq!(
            st.get_selection(),
            UiSelection {
                kind: SelectionKind::Collection,
                key: Some("COLLAAA2".into()),
                library_id: None,
            }
        );

        // Missing or invalid key for collection/search is rejected
        assert!(!st.set_selection(&json!({ "kind": "collection" })));
        assert!(!st.set_selection(&json!({ "kind": "search", "key": "../bad" })));
        assert!(!st.set_selection(&json!({ "kind": "collection", "key": "" })));
        assert!(!st.set_selection(&json!({ "kind": "bogus" })));
        assert!(!st.set_selection(&json!(null)));

        // Switching to trash drops any extra key
        assert!(st.set_selection(&json!({ "kind": "trash", "key": "IGNORED1" })));
        assert_eq!(
            st.get_selection(),
            UiSelection {
                kind: SelectionKind::Trash,
                key: None,
                library_id: None,
            }
        );

        assert!(st.set_selection(&json!({ "kind": "library", "libraryId": 2 })));
        assert_eq!(st.get_selection().library_id, Some(2));
    }

    #[test]
    fn recents_update_and_cap_at_seven() {
        let st = ConnectorState::new();
        for i in 1..=9 {
            st.update_recents(&format!("C{i}"), &format!("S{i}"));
        }
        let ids = st.recent_target_ids();
        assert_eq!(ids.len(), 7);
        assert!(!ids.contains("C1"));
        assert!(!ids.contains("C2"));
        assert!(ids.contains("C3"));
        assert!(ids.contains("C9"));

        // Updating session S9 moves its target
        st.update_recents("L1", "S9");
        let ids2 = st.recent_target_ids();
        assert!(ids2.contains("L1"));
        assert!(!ids2.contains("C9"));
    }

    #[test]
    fn reveal_bumps_rev_and_seq() {
        let st = ConnectorState::new();
        assert_eq!(st.get_rev(), 0);
        let r1 = st.request_reveal_at("ITEM0001", "Paper", None, 1000);
        assert_eq!(r1.seq, 1);
        assert_eq!(r1.at, 1000);
        assert_eq!(st.get_rev(), 1);
        let r2 = st.request_reveal_at(
            "ITEM0001",
            "Paper",
            Some(RevealOpen {
                key: "ATT00001".into(),
                title: "PDF".into(),
            }),
            2000,
        );
        assert_eq!(r2.seq, 2);
        assert_eq!(st.get_rev(), 2);
        st.reset_connector_state();
        assert!(st.get_reveal().is_none());
        // reset_connector_state does not reset rev (matching TS)
        assert_eq!(st.get_rev(), 2);
    }
}
