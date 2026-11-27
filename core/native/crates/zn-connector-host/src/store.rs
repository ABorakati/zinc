//! Persistent host state and library path discovery (`connector-host/src/store.ts`).
//!
//! Stores `connector-host-state.json` beside the library database so `lastTarget` (the save target
//! the user last picked) and in-flight `sessions` survive host restarts between `saveItems`,
//! `saveAttachment`, and `updateSession`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_core::connector::session::SerializedSession;
use zn_core::util::library_location::{
    read_library_setting, resolve_library_with, save_library_setting, LibrarySource,
    ResolveOptions,
};
use zn_core::util::platform_dirs::DirInput;

/// 30-minute TTL matching `SessionManager` in `zn_core::connector::session`.
pub const SESSION_TTL_MS: i64 = 30 * 60_000;

/// Same rule as the apps (`zn_core::util::library_location`): `ZN_DB` / `ZN_LIBRARY`, the saved
/// library path, the legacy `<home>/zotero-next/data` library, or the default library.
/// Read-only: the host never adopts.
pub fn resolve_db_path() -> Option<String> {
    resolve_db_path_in(&DirInput::default())
}

pub fn resolve_db_path_in(dir: &DirInput) -> Option<String> {
    resolve_db_path_with(dir, &|p| Path::new(p).exists())
}

pub fn resolve_db_path_with(dir: &DirInput, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let opts = ResolveOptions {
        dir: dir.clone(),
        adopt: false,
        also_legacy: Vec::new(),
    };
    let r = resolve_library_with(&opts, exists, &read_library_setting, &save_library_setting);
    if let Some(path) = r.path
        && (r.exists || r.source == LibrarySource::Env)
    {
        return Some(path);
    }

    // Electrobun's userData for dev.zotero-next.app on Windows.
    let local = match &dir.env {
        Some(env) => env.get("LOCALAPPDATA").filter(|s| !s.is_empty()).cloned(),
        None => std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.is_empty()),
    };
    if let Some(local_dir) = local {
        let own = Path::new(&local_dir)
            .join("dev.zotero-next.app")
            .join("stable")
            .join("library.sqlite");
        let own_str = own.to_string_lossy().into_owned();
        if exists(&own_str) {
            return Some(own_str);
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostState {
    /// `"L1"` or `"C<collectionKey>"`: the target of the last `updateSession`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<SerializedSession>>,
}

pub fn state_file_path(db_path: &str) -> PathBuf {
    let p = Path::new(db_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join("connector-host-state.json")
        }
        _ => PathBuf::from("connector-host-state.json"),
    }
}

/// Read `connector-host-state.json` beside `db_path`.
///
/// Resilient to missing, truncated, or partially corrupt files: returns `HostState::default()`
/// on I/O or JSON syntax errors, and salvages valid fields/sessions when individual entries are malformed.
pub fn read_state(db_path: &str) -> HostState {
    let Ok(bytes) = fs::read(state_file_path(db_path)) else {
        return HostState::default();
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return HostState::default();
    };

    let last_target = map
        .get("lastTarget")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let sessions = map.get("sessions").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|el| serde_json::from_value::<SerializedSession>(el.clone()).ok())
            .collect()
    });

    HostState {
        last_target,
        sessions,
    }
}

fn state_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn next_tmp_path(file: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!(
        "{}.{}.{}.tmp",
        file.to_string_lossy(),
        std::process::id(),
        seq
    ))
}

/// Merge `patch` into `connector-host-state.json` atomically via temp file + rename.
///
/// Retries rename up to 5 times (20 ms apart) for transient file locks on Windows.
pub fn try_write_state(
    db_path: &str,
    patch: impl FnOnce(HostState) -> HostState,
) -> io::Result<()> {
    let _guard = state_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let file = state_file_path(db_path);
    let next = patch(read_state(db_path));
    if let Some(parent) = file.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_vec(&next).map_err(io::Error::other)?;
    let tmp = next_tmp_path(&file);
    if let Err(e) = fs::write(&tmp, &payload) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    for attempt in 0u8.. {
        match fs::rename(&tmp, &file) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if attempt >= 5 {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    unreachable!()
}

/// Merge `patch` into the state file atomically, logging any error rather than panicking.
pub fn write_state(db_path: &str, patch: impl FnOnce(HostState) -> HostState) {
    if let Err(e) = try_write_state(db_path, patch) {
        eprintln!("[host] could not write state: {e}");
    }
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Merge sessions by `id` (`b` wins), dropping entries older than 30 minutes relative to `now_ms`.
pub fn merge_sessions_at(
    a: Option<&[SerializedSession]>,
    b: &[SerializedSession],
    now_ms: i64,
) -> Vec<SerializedSession> {
    let mut out: Vec<SerializedSession> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    for s in a.unwrap_or(&[]).iter().chain(b.iter()) {
        if let Some(&idx) = index_by_id.get(&s.id) {
            out[idx] = s.clone();
        } else {
            index_by_id.insert(s.id.clone(), out.len());
            out.push(s.clone());
        }
    }

    let cutoff = now_ms - SESSION_TTL_MS;
    out.into_iter().filter(|s| s.created >= cutoff).collect()
}

/// Merge sessions by `id` (`b` wins), dropping entries older than 30 minutes.
pub fn merge_sessions(
    a: Option<&[SerializedSession]>,
    b: &[SerializedSession],
) -> Vec<SerializedSession> {
    merge_sessions_at(a, b, current_epoch_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use zn_core::connector::session::SessionAction;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("zn-host-store-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_session(id: &str, created: i64, target_id: &str) -> SerializedSession {
        SerializedSession {
            id: id.to_owned(),
            action: SessionAction::SaveItems,
            created,
            items: vec![("k1".into(), "ITEM0001".into())],
            target_id: target_id.to_owned(),
            tags: vec![],
            note: String::new(),
            user_notes: vec![],
            proxy: None,
        }
    }

    #[test]
    fn state_file_path_sits_beside_db() {
        let p = state_file_path("/tmp/lib/library.sqlite");
        assert_eq!(p, PathBuf::from("/tmp/lib").join("connector-host-state.json"));
        assert_eq!(state_file_path("library.sqlite"), PathBuf::from("connector-host-state.json"));
    }

    #[test]
    fn read_write_state_atomic_and_merges_patches() {
        let tmp = TempDir::new("rw");
        let db = tmp.0.join("sub").join("library.sqlite");
        let db_str = db.to_string_lossy().into_owned();

        // Missing file -> default
        assert_eq!(read_state(&db_str), HostState::default());

        write_state(&db_str, |mut cur| {
            cur.last_target = Some("C1234567".into());
            cur
        });
        assert_eq!(read_state(&db_str).last_target.as_deref(), Some("C1234567"));

        let s1 = sample_session("S1", 1_000_000, "L1");
        write_state(&db_str, |mut cur| {
            cur.sessions = Some(vec![s1.clone()]);
            cur
        });

        let st = read_state(&db_str);
        assert_eq!(st.last_target.as_deref(), Some("C1234567"));
        assert_eq!(st.sessions, Some(vec![s1]));

        // No stray .tmp files left behind
        let entries: Vec<_> = fs::read_dir(tmp.0.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["connector-host-state.json".to_string()]);
    }

    #[test]
    fn read_state_resilient_to_corrupt_files() {
        let tmp = TempDir::new("corrupt");
        let db = tmp.0.join("library.sqlite");
        let db_str = db.to_string_lossy().into_owned();
        let sf = state_file_path(&db_str);

        for bad in [
            b"{not json" as &[u8],
            b"null",
            b"[1, 2, 3]",
            b"42",
            b"\xff\xfe\x00",
        ] {
            fs::write(&sf, bad).unwrap();
            assert_eq!(read_state(&db_str), HostState::default());
        }

        // Partial corruption: wrong-type lastTarget + one invalid session alongside one valid session
        let good = sample_session("GOOD", 5_000, "L1");
        fs::write(
            &sf,
            serde_json::json!({
                "lastTarget": 999,
                "sessions": [
                    { "id": "BAD_MISSING_FIELDS" },
                    good
                ]
            })
            .to_string(),
        )
        .unwrap();
        let st = read_state(&db_str);
        assert_eq!(st.last_target, None);
        assert_eq!(st.sessions.as_ref().map(|v| v.len()), Some(1));
        assert_eq!(st.sessions.unwrap()[0].id, "GOOD");
    }

    #[test]
    fn merge_sessions_prefers_second_and_drops_expired() {
        let now = 10_000_000i64;
        let old = sample_session("OLD", now - SESSION_TTL_MS - 1, "L1");
        let boundary = sample_session("EDGE", now - SESSION_TTL_MS, "L1");
        let a_s1 = sample_session("S1", now - 1000, "L1");
        let b_s1 = sample_session("S1", now - 500, "CNEW");
        let b_s2 = sample_session("S2", now, "L1");

        let merged = merge_sessions_at(Some(&[old, boundary.clone(), a_s1]), &[b_s1.clone(), b_s2.clone()], now);
        assert_eq!(merged, vec![boundary, b_s1, b_s2]);
    }

    #[test]
    fn resolve_db_path_checks_env_and_electrobun_fallback() {
        let mut env = BTreeMap::new();
        env.insert("ZN_DB".to_owned(), "/custom/lib.sqlite".to_owned());
        let dir = DirInput {
            platform: Some("linux".into()),
            env: Some(env),
            home: Some("/h".into()),
            app_data: Some("/a".into()),
        };
        // Env source returns even if file doesn't exist yet
        assert_eq!(
            resolve_db_path_with(&dir, &|_| false).as_deref(),
            Some("/custom/lib.sqlite")
        );

        // Electrobun Windows LOCALAPPDATA fallback when nothing else exists
        let mut win_env = BTreeMap::new();
        win_env.insert("LOCALAPPDATA".to_owned(), "C:/Local".to_owned());
        let win_dir = DirInput {
            platform: Some("win32".into()),
            env: Some(win_env),
            home: Some("C:/Users/u".into()),
            app_data: Some("C:/Roaming".into()),
        };
        let expected_own = Path::new("C:/Local")
            .join("dev.zotero-next.app")
            .join("stable")
            .join("library.sqlite")
            .to_string_lossy()
            .into_owned();
        let got = resolve_db_path_with(&win_dir, &|p| p == expected_own);
        assert_eq!(got.as_deref(), Some(expected_own.as_str()));
    }
}
