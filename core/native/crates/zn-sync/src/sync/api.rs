//! Two-way sync service, HTTP `/api/sync/*` routes, and native constructor
//! (`core/src/sync/engine.ts`, `core/src/sync/api.ts`, and `core/src/sync/index.ts`).

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use zn_base::error::{CoreError, CoreResult};
use zn_db::files::storage::own_storage_dir;
use zn_base::http::{error_response, json_response, read_json_body};
use crate::sync::apply::{READ_ALL, RemoteChanges, apply_changes_with};
use crate::sync::build::{build_push_with, complete_push, main_db_file, pending_count, note_writes};
use crate::sync::protocol::{
    EntityType, ZoteroAppState, ZoteroDelete, ZoteroReader, ZoteroWriter, is_zotero_locked_error,
};
use crate::websync::pull::{FOR_LOCAL_ZOTERO, SentNote};
use crate::sync::link::{check_account, drop_old_news, followed_version, link, shares_account, zotero_creates};
use crate::websync::state::ZOTERO_LOCAL_SOURCE_KEY;
use crate::zotero_db::reader::KnownKeys;
use zn_base::traits::{Clock, FsBackend, SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::platform_dirs::join_path;

/// In `sync_state`: the annotations that belong to a PDF file are marked here as in Zotero. Up to 0.10.3
/// Zinc did not store that.
const PDF_MARKS_READ: &str = "zotero_external_read";
/// `sync_state` key: `type:key` of baselines that the Zotero database in use may never have had. A
/// read that does not find them says nothing about a deletion.
const UNSEEN_KEY: &str = "zotero_local_unseen";

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub data_dir: String,
    /// `None` = auto (`<db dir>/storage`), `Some(None)` = none, `Some(Some(p))` = explicit.
    pub own_storage_dir: Option<Option<String>>,
    pub poll_ms: u64,
    pub debounce_ms: u64,
    pub push_min_interval_ms: u64,
    pub watch: bool,
}

impl SyncOptions {
    pub fn new(data_dir: impl Into<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
            own_storage_dir: None,
            poll_ms: 30_000,
            debounce_ms: 2_000,
            push_min_interval_ms: 300_000,
            watch: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusEx {
    pub enabled: bool,
    pub zotero: ZoteroAppState,
    pub data_dir: String,
    pub pending: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_push_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub conflicts: i64,
    pub change_count: u64,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncConflict {
    pub id: i64,
    #[serde(rename = "type")]
    pub entity_type: String,
    pub key: String,
    pub title: String,
    pub local: Option<Value>,
    pub remote: Option<Value>,
    pub resolved: String,
    pub at: String,
}

struct RuntimeState {
    running: Option<bool>,
    probe: bool,
    probe_at_ms: Option<i64>,
    last_push_attempt_ms: i64,
    change_count: u64,
    active: u32,
    stopped: bool,
}

pub struct SyncService {
    pub opts: SyncOptions,
    reader: Box<dyn ZoteroReader>,
    writer: Box<dyn ZoteroWriter>,
    is_running: Box<dyn Fn() -> bool>,
    fs: Option<Box<dyn FsBackend>>,
    clock: Option<Box<dyn Clock>>,
    own_storage: Option<String>,
    state: Mutex<RuntimeState>,
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn conflict_title(val: Option<&Value>, fallback_key: &str) -> String {
    let Some(obj) = val.and_then(Value::as_object) else {
        return fallback_key.to_owned();
    };
    for k in ["title", "name", "text", "comment"] {
        if let Some(v) = obj.get(k)
            && !v.is_null()
        {
            let s = match v {
                Value::String(st) => st.clone(),
                other => other.to_string(),
            };
            if !s.is_empty() {
                return s;
            }
        }
    }
    if let Some(Value::String(note)) = obj.get("note") {
        let cleaned = strip_html_tags(note).trim().chars().take(80).collect::<String>();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    fallback_key.to_owned()
}

impl SyncService {
    pub fn new(
        db: &dyn SqlBackend,
        opts: SyncOptions,
        reader: Box<dyn ZoteroReader>,
        writer: Box<dyn ZoteroWriter>,
        is_running: Option<Box<dyn Fn() -> bool>>,
        fs: Option<Box<dyn FsBackend>>,
        clock: Option<Box<dyn Clock>>,
    ) -> Self {
        // Without it every read and write below fails, and the status says so.
        let _ = link(db);
        let own_storage = match &opts.own_storage_dir {
            Some(explicit) => explicit.clone(),
            None => own_storage_dir(main_db_file(db).as_deref()),
        };
        let is_running_fn = is_running.unwrap_or_else(|| {
            Box::new(|| {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    crate::zotero_db::names::is_zotero_process_running()
                }
                #[cfg(target_arch = "wasm32")]
                {
                    false
                }
            })
        });
        Self {
            opts,
            reader,
            writer,
            is_running: is_running_fn,
            fs,
            clock,
            own_storage,
            state: Mutex::new(RuntimeState {
                running: None,
                probe: false,
                probe_at_ms: None,
                last_push_attempt_ms: 0,
                change_count: 0,
                active: 0,
                stopped: false,
            }),
        }
    }

    fn now_ms(&self) -> i64 {
        if let Some(c) = &self.clock {
            return c.now_ms();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    fn now_iso(&self, db: &dyn SqlBackend) -> String {
        if let Some(c) = &self.clock {
            return c.now_iso();
        }
        zn_db::db::keys::resolve_now_iso(db, None)
    }

    fn zotero_db_exists(&self) -> bool {
        let p = join_path(&self.opts.data_dir, &["zotero.sqlite"]);
        if let Some(fs) = &self.fs {
            return fs.exists(&p);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::path::Path::new(&p).exists()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    fn get_state(&self, db: &dyn SqlBackend, name: &str) -> CoreResult<Option<String>> {
        let rows = db.query_rows(
            "SELECT value FROM sync_state WHERE name = ?",
            &[SqlValue::Text(name.to_owned())],
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get_str("value").map(str::to_owned)))
    }

    fn set_state(&self, db: &dyn SqlBackend, name: &str, value: Option<&str>) -> CoreResult<()> {
        match value {
            None => {
                db.execute(
                    "DELETE FROM sync_state WHERE name = ?",
                    &[SqlValue::Text(name.to_owned())],
                )?;
            }
            Some(v) => {
                db.execute(
                    "INSERT INTO sync_state(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                    &[
                        SqlValue::Text(name.to_owned()),
                        SqlValue::Text(v.to_owned()),
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub fn enabled(&self, db: &dyn SqlBackend) -> CoreResult<bool> {
        Ok(self.get_state(db, "enabled")?.as_deref() == Some("1"))
    }

    fn enter_active(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.active += 1;
        }
    }

    fn leave_active(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.active = st.active.saturating_sub(1);
        }
    }

    /// My Library's objects that `zotero_base` says were once the same here and in Zotero.
    fn known_keys(&self, db: &dyn SqlBackend) -> CoreResult<KnownKeys> {
        let unseen = self.get_state(db, UNSEEN_KEY)?;
        let rows = db.query_rows(
            "SELECT b.type, b.key FROM zotero_base b
             WHERE b.type || ':' || b.key NOT IN (SELECT value FROM json_each(?))
               AND CASE b.type
                 WHEN 'item' THEN EXISTS (SELECT 1 FROM items WHERE key = b.key AND library_id = 1)
                 WHEN 'collection' THEN EXISTS (SELECT 1 FROM collections WHERE key = b.key AND library_id = 1)
                 ELSE EXISTS (SELECT 1 FROM annotations a JOIN items i ON i.key = a.attachment_key
                              WHERE a.key = b.key AND i.library_id = 1)
               END",
            &[SqlValue::Text(unseen.unwrap_or_else(|| "[]".to_owned()))],
        )?;
        let mut known = KnownKeys {
            read_pdf_marks: self.get_state(db, PDF_MARKS_READ)?.is_none(),
            ..KnownKeys::default()
        };
        for row in &rows {
            let (Some(kind), Some(key)) = (row.get_str("type"), row.get_str("key")) else {
                continue;
            };
            let set = match kind {
                "item" => &mut known.item,
                "collection" => &mut known.collection,
                _ => &mut known.annotation,
            };
            set.insert(key.to_owned());
        }
        Ok(known)
    }

    /// The part of `missing` that Zotero erased. That is so only while the reads stay with one
    /// database: after another data folder, a new database or a zotero.org sync, what is missing
    /// may never have been there, so it is set aside for good.
    fn erased_in_zotero(
        &self,
        db: &dyn SqlBackend,
        database: &str,
        missing: Option<Vec<ZoteroDelete>>,
    ) -> CoreResult<Vec<ZoteroDelete>> {
        let source = format!("{}\n{database}", self.opts.data_dir);
        let same = self.get_state(db, ZOTERO_LOCAL_SOURCE_KEY)?.as_deref() == Some(source.as_str());
        match missing {
            Some(missing) if same => return Ok(missing),
            Some(missing) => {
                if !missing.is_empty() {
                    let mut unseen: Vec<String> = match self.get_state(db, UNSEEN_KEY)? {
                        Some(raw) => serde_json::from_str(&raw)?,
                        None => Vec::new(),
                    };
                    unseen.extend(
                        missing
                            .iter()
                            .map(|d| format!("{}:{}", d.entity_type.as_str(), d.key)),
                    );
                    self.set_state(db, UNSEEN_KEY, Some(&serde_json::to_string(&unseen)?))?;
                }
                self.set_state(db, ZOTERO_LOCAL_SOURCE_KEY, Some(&source))?;
            }
            // A copy of another database: baselines from now on no longer all come from one.
            None if !same => self.set_state(db, ZOTERO_LOCAL_SOURCE_KEY, None)?,
            None => {}
        }
        Ok(Vec::new())
    }

    /// Read Zotero's changes into Zinc. Reader/apply failures land in `pull_error`.
    pub fn pull(&self, db: &dyn SqlBackend) -> CoreResult<()> {
        self.enter_active();
        let res = (|| -> CoreResult<()> {
            let read_all = self.get_state(db, READ_ALL)?.is_some();
            let since = if read_all { None } else { self.get_state(db, "last_pull_at")? };
            let known = self.known_keys(db)?;
            let ch = self
                .reader
                .changes_since_with_known(since.as_deref(), Some(&known))?;
            check_account(db, ch.account)?;
            drop_old_news(db)?;
            let mut deletes = ch.deletes;
            // Zotero does not mark the papers of a folder that it deletes as changed. When it had put one
            // there and that is shown here, only a full read shows that it is gone.
            let folders = ch.upserts.iter().map(|u| u.entity_type).chain(deletes.iter().map(|d| d.entity_type))
                .any(|kind| kind == EntityType::Collection);
            let look_again = !read_all && folders && shares_account(db)?
                && !db.query_rows("SELECT 1 FROM zotero_shown LIMIT 1", &[])?.is_empty();
            let missing = self.erased_in_zotero(db, &ch.database, ch.missing)?;
            // zotero.org says itself what was deleted there. An older copy of Zotero's database
            // also lacks objects, and must not erase them everywhere.
            if shares_account(db)? {
                deletes.extend(missing);
                let mut never_sent = Vec::new();
                for d in deletes {
                    if zotero_creates(db, d.entity_type.as_str(), &d.key)? {
                        never_sent.push(d);
                    }
                }
                deletes = never_sent;
            } else if followed_version(db)?.is_none() {
                deletes.extend(missing);
            }
            let remote = RemoteChanges {
                upserts: ch.upserts,
                deletes,
            };
            let now = self.now_iso(db);
            let report = {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    use zn_db::files::storage::{NativeFs, read_config, zotero_base_pref};
                    let db_file = main_db_file(db);
                    let cfg = read_config(db_file.as_deref());
                    let zbase = zotero_base_pref(None);
                    let fs_ref: &dyn FsBackend = self
                        .fs
                        .as_deref()
                        .unwrap_or(&NativeFs);
                    apply_changes_with(
                        db,
                        &remote,
                        &self.opts.data_dir,
                        1,
                        Some(fs_ref),
                        &cfg,
                        zbase.as_deref(),
                        &now,
                    )?
                }
                #[cfg(target_arch = "wasm32")]
                {
                    use zn_db::files::storage::FilesConfig;
                    apply_changes_with(
                        db,
                        &remote,
                        &self.opts.data_dir,
                        1,
                        self.fs.as_deref(),
                        &FilesConfig::default(),
                        None,
                        &now,
                    )?
                }
            };

            if let Some(failed) = &report.failed
                && !failed.is_empty()
            {
                let msg = format!(
                    "{} object(s) not applied yet; first: {} {}",
                    failed.len(),
                    failed[0].entity_type.as_str(),
                    failed[0].key
                );
                self.set_state(db, "pull_incomplete", Some(&msg))?;
            } else {
                self.set_state(db, "last_pull_at", Some(&ch.at))?;
                if known.read_pdf_marks {
                    self.set_state(db, PDF_MARKS_READ, Some("1"))?;
                }
                if read_all {
                    self.set_state(db, READ_ALL, None)?;
                } else if look_again {
                    self.set_state(db, READ_ALL, Some("1"))?;
                }
                self.set_state(db, "pull_incomplete", None)?;
            }
            drop_old_news(db)?;
            self.set_state(db, "last_pull_ok_at", Some(&now))?;
            self.set_state(db, "pull_error", None)?;
            if report.applied + report.deleted > 0
                && let Ok(mut st) = self.state.lock()
            {
                st.change_count += 1;
            }
            Ok(())
        })();
        self.leave_active();

        if let Err(e) = res {
            self.set_state(db, "pull_error", Some(&e.to_string()))?;
        }
        Ok(())
    }

    /// Write queued changes into Zotero (needs writing enabled and Zotero closed).
    pub fn push(&self, db: &dyn SqlBackend) -> CoreResult<()> {
        self.enter_active();
        if let Ok(mut st) = self.state.lock() {
            st.last_push_attempt_ms = self.now_ms();
        }
        let res = (|| -> CoreResult<()> {
            if !self.enabled(db)? || self.get_state(db, "paused")?.as_deref() == Some("1") || shares_account(db)? {
                return Ok(());
            }
            if pending_count(db, 1)? == 0 {
                return Ok(());
            }
            if self.get_state(db, "pull_error")?.is_some() {
                return Ok(());
            }
            if !self.writer.can_write()? {
                return Ok(());
            }
            let now = self.now_iso(db);
            let plan = {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    use zn_db::files::storage::{NativeFs, read_config, zotero_base_pref};
                    let db_file = main_db_file(db);
                    let cfg = read_config(db_file.as_deref());
                    let zbase = zotero_base_pref(None);
                    let fs_ref: &dyn FsBackend = self.fs.as_deref().unwrap_or(&NativeFs);
                    build_push_with(
                        db,
                        &self.opts.data_dir,
                        1,
                        Some(fs_ref),
                        &cfg,
                        zbase.as_deref(),
                        &now,
                    )?
                }
                #[cfg(target_arch = "wasm32")]
                {
                    use zn_db::files::storage::FilesConfig;
                    build_push_with(
                        db,
                        &self.opts.data_dir,
                        1,
                        self.fs.as_deref(),
                        &FilesConfig::default(),
                        None,
                        &now,
                    )?
                }
            };
            if plan.writes.is_empty() {
                complete_push(db, &plan, &[], self.own_storage.as_deref())?;
                return Ok(());
            }
            let notes = note_writes(db, &plan)?;
            let out = self.writer.apply(&plan.writes)?;
            let refused = |note: &&SentNote| out.results.iter().any(|r| !r.ok && r.key == note.key);
            FOR_LOCAL_ZOTERO.forget_sent(db, notes.iter().filter(refused))?;
            let done = complete_push(db, &plan, &out.results, self.own_storage.as_deref())?;
            self.set_state(db, "last_backup", Some(&out.backup_path))?;
            let pushed_at = self.now_iso(db);
            self.set_state(db, "last_push_at", Some(&pushed_at))?;
            if let Some(f) = done.failed.first() {
                let msg = format!(
                    "{} change(s) not written; {}: {}",
                    done.failed.len(),
                    f.key,
                    f.error
                );
                self.set_state(db, "push_error", Some(&msg))?;
            } else {
                self.set_state(db, "push_error", None)?;
            }
            Ok(())
        })();
        self.leave_active();

        if let Err(e) = res {
            if is_zotero_locked_error(&e) {
                return Ok(());
            }
            self.set_state(db, "push_error", Some(&e.to_string()))?;
            self.set_state(db, "paused", Some("1"))?;
        }
        Ok(())
    }

    pub fn sync_now(&self, db: &dyn SqlBackend) -> CoreResult<SyncStatusEx> {
        self.set_state(db, "paused", None)?;
        let running = (self.is_running)();
        if let Ok(mut st) = self.state.lock() {
            st.running = Some(running);
        }
        self.pull(db)?;
        if self.enabled(db)? && !running {
            self.push(db)?;
        }
        self.status(db)
    }

    pub fn set_enabled(&self, db: &dyn SqlBackend, enabled: bool) -> CoreResult<SyncStatusEx> {
        self.set_state(db, "enabled", Some(if enabled { "1" } else { "0" }))?;
        if enabled {
            self.set_state(db, "paused", None)?;
            let running = (self.is_running)();
            if let Ok(mut st) = self.state.lock() {
                st.running = Some(running);
            }
            if !running {
                self.pull(db)?;
                self.push(db)?;
            }
        }
        self.status(db)
    }

    pub fn status(&self, db: &dyn SqlBackend) -> CoreResult<SyncStatusEx> {
        let zotero = if !self.zotero_db_exists() {
            ZoteroAppState::Missing
        } else if self.get_state(db, "pull_error")?.is_some() {
            ZoteroAppState::Error
        } else {
            let now_ms = self.now_ms();
            let need_probe = self
                .state
                .lock()
                .ok()
                .is_none_or(|st| st.probe_at_ms.is_none_or(|t| now_ms - t > 5000));
            let probe = if need_probe {
                let p = (self.is_running)();
                if let Ok(mut st) = self.state.lock() {
                    st.probe = p;
                    st.probe_at_ms = Some(now_ms);
                }
                p
            } else {
                self.state.lock().map(|st| st.probe).unwrap_or(false)
            };
            if probe {
                ZoteroAppState::Running
            } else {
                ZoteroAppState::Closed
            }
        };

        let conflicts = db
            .query_rows("SELECT count(*) AS n FROM sync_conflicts", &[])?
            .first()
            .and_then(|r| r.get_i64("n"))
            .unwrap_or(0);
        let (change_count, busy) = self
            .state
            .lock()
            .map(|st| (st.change_count, st.active > 0))
            .unwrap_or((0, false));
        let last_error = self
            .get_state(db, "push_error")?
            .or(self.get_state(db, "pull_error")?);

        Ok(SyncStatusEx {
            enabled: self.enabled(db)?,
            zotero,
            data_dir: self.opts.data_dir.clone(),
            // With a shared account nothing is written into Zotero: it hears of it from zotero.org.
            pending: if shares_account(db)? { 0 } else { pending_count(db, 1)? },
            last_pull_at: self.get_state(db, "last_pull_ok_at")?,
            last_push_at: self.get_state(db, "last_push_at")?,
            last_backup: self.get_state(db, "last_backup")?,
            last_error,
            conflicts,
            change_count,
            busy,
        })
    }

    pub fn conflicts(&self, db: &dyn SqlBackend) -> CoreResult<Vec<SyncConflict>> {
        let rows = db.query_rows(
            "SELECT id, type, key, local, remote, resolved, at FROM sync_conflicts ORDER BY id DESC LIMIT 500",
            &[],
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let id = r.get_i64("id").unwrap_or(0);
            let entity_type = r.get_str("type").unwrap_or("").to_owned();
            let key = r.get_str("key").unwrap_or("").to_owned();
            let local: Option<Value> = r
                .get_str("local")
                .and_then(|s| serde_json::from_str(s).ok());
            let remote: Option<Value> = r
                .get_str("remote")
                .and_then(|s| serde_json::from_str(s).ok());
            let title = conflict_title(local.as_ref().or(remote.as_ref()), &key);
            out.push(SyncConflict {
                id,
                entity_type,
                key,
                title,
                local,
                remote,
                resolved: r.get_str("resolved").unwrap_or("").to_owned(),
                at: r.get_str("at").unwrap_or("").to_owned(),
            });
        }
        Ok(out)
    }

    pub fn dismiss_conflicts(&self, db: &dyn SqlBackend, id: Option<i64>) -> CoreResult<()> {
        match id {
            None => {
                db.execute("DELETE FROM sync_conflicts", &[])?;
            }
            Some(cid) => {
                db.execute(
                    "DELETE FROM sync_conflicts WHERE id = ?",
                    &[SqlValue::Integer(cid)],
                )?;
            }
        }
        Ok(())
    }

    pub fn tick(&self, db: &dyn SqlBackend) -> CoreResult<()> {
        let (stopped, was) = self
            .state
            .lock()
            .map(|st| (st.stopped, st.running))
            .unwrap_or((false, None));
        if stopped {
            return Ok(());
        }
        let now_running = (self.is_running)();
        let now_ms = self.now_ms();
        if let Ok(mut st) = self.state.lock() {
            st.running = Some(now_running);
            st.probe = now_running;
            st.probe_at_ms = Some(now_ms);
        }
        self.pull(db)?;
        let stopped_now = self.state.lock().map(|st| st.stopped).unwrap_or(false);
        if stopped_now || now_running || !self.enabled(db)? || pending_count(db, 1)? == 0 {
            return Ok(());
        }
        let transitioned = was == Some(true);
        let last_push = self
            .state
            .lock()
            .map(|st| st.last_push_attempt_ms)
            .unwrap_or(0);
        if transitioned || (now_ms - last_push) >= self.opts.push_min_interval_ms as i64 {
            self.push(db)?;
        }
        Ok(())
    }

    pub fn stop(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.stopped = true;
        }
    }
}

pub fn default_zotero_data_dir() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(v) = std::env::var("ZOTERO_DATA_DIR")
            && !v.is_empty()
        {
            return v;
        }
        let home = zn_base::util::platform_dirs::home_dir(
            &zn_base::util::platform_dirs::DirInput::default(),
        );
        join_path(&home, &["Zotero"])
    }
    #[cfg(target_arch = "wasm32")]
    {
        "Zotero".to_owned()
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn create_sync_service(
    db: &dyn SqlBackend,
    data_dir: Option<&str>,
    is_running: Option<fn() -> bool>,
) -> SyncService {
    use zn_db::files::storage::NativeFs;
    use crate::zotero_db::names::ZoteroDbOptions;
    use crate::zotero_db::reader::ZoteroDbReader;
    use crate::zotero_db::writer::ZoteroDbWriter;

    let resolved_dir = data_dir
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(default_zotero_data_dir);
    let db_opts = ZoteroDbOptions {
        data_dir: Some(resolved_dir.clone()),
        is_running,
        ..Default::default()
    };
    let reader = ZoteroDbReader::new(db_opts.clone());
    let writer = ZoteroDbWriter::new(db_opts);
    let running_box: Option<Box<dyn Fn() -> bool>> =
        is_running.map(|f| Box::new(f) as Box<dyn Fn() -> bool>);
    SyncService::new(
        db,
        SyncOptions::new(resolved_dir),
        Box::new(reader),
        Box::new(writer),
        running_box,
        Some(Box::new(NativeFs)),
        None,
    )
}

/// HTTP handler for `/api/sync/*` (`core/src/sync/api.ts`).
pub fn handle_sync_api(
    db: &dyn SqlBackend,
    req: &ApiRequest,
    svc: Option<&SyncService>,
) -> Option<ApiResponse> {
    if !req.path.starts_with("/api/sync/") {
        return None;
    }
    let route = req.path["/api/sync/".len()..].trim_end_matches('/');
    let m = req.method.as_str();

    let res = (|| -> CoreResult<ApiResponse> {
        let Some(svc) = svc else {
            if route == "status" && m == "GET" {
                return Ok(json_response(
                    200,
                    &SyncStatusEx {
                        enabled: false,
                        zotero: ZoteroAppState::Missing,
                        data_dir: default_zotero_data_dir(),
                        pending: 0,
                        last_pull_at: None,
                        last_push_at: None,
                        last_backup: None,
                        last_error: None,
                        conflicts: 0,
                        change_count: 0,
                        busy: false,
                    },
                ));
            }
            return Err(CoreError::http(503, "sync service is not running"));
        };

        match route {
            "status" => {
                if m != "GET" {
                    return Err(CoreError::http(405, "method not allowed"));
                }
                Ok(json_response(200, &svc.status(db)?))
            }
            "now" => {
                if m != "POST" {
                    return Err(CoreError::http(405, "method not allowed"));
                }
                Ok(json_response(200, &svc.sync_now(db)?))
            }
            "enable" => {
                if m != "POST" {
                    return Err(CoreError::http(405, "method not allowed"));
                }
                let body = read_json_body(req)?;
                let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
                    return Err(CoreError::http(400, "enabled must be a boolean"));
                };
                Ok(json_response(200, &svc.set_enabled(db, enabled)?))
            }
            "conflicts" => match m {
                "GET" => Ok(json_response(200, &json!({ "conflicts": svc.conflicts(db)? }))),
                "DELETE" => {
                    let id = match req.query.get("id") {
                        None => None,
                        Some(raw) => {
                            if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                                return Err(CoreError::http(400, "invalid id"));
                            }
                            Some(
                                raw.parse::<i64>()
                                    .map_err(|_| CoreError::http(400, "invalid id"))?,
                            )
                        }
                    };
                    svc.dismiss_conflicts(db, id)?;
                    Ok(json_response(200, &json!({ "ok": true })))
                }
                _ => Err(CoreError::http(405, "method not allowed")),
            },
            _ => Ok(json_response(404, &json!({ "error": "not found" }))),
        }
    })();

    Some(match res {
        Ok(r) => r,
        Err(e) => error_response(&e),
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::{Map, json};

    use super::*;
    use zn_db::db::collections::create_collection;
    use zn_db::db::items::{CreateItemOptions, create_item_value, patch_item_value};
    use zn_db::db::libraries::upsert_group_library;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::db::tags::add_tags;
    use zn_db::files::storage::NativeFs;
    use zn_search::search::fts::{SearchOpts, search_items};
    use crate::sync::apply::apply_changes;
    use crate::sync::build::build_push;
    use crate::sync::protocol::{
        BASELINE_CHANGED, EntityType, WriteOp, ZoteroApplyOutput, ZoteroChanges, ZoteroDelete,
        ZoteroUpsert, ZoteroWrite, ZoteroWriteResult, zotero_locked_error,
    };

    static RIG_SEQ: AtomicU64 = AtomicU64::new(1);

    struct FakeState {
        upserts: Vec<ZoteroUpsert>,
        deletes: Vec<ZoteroDelete>,
        since: Vec<Option<String>>,
        fail: Option<String>,
        seq: u64,
        can_write: bool,
        writer_mode: &'static str,
        fail_key: Option<String>,
        batches: Vec<Vec<ZoteroWrite>>,
        running: bool,
        zotero_dir: String,
        /// Item keys the next reads no longer find in Zotero.
        gone: Vec<String>,
        database: &'static str,
        account: Option<i64>,
    }

    struct FakeReader(Rc<RefCell<FakeState>>);
    impl ZoteroReader for FakeReader {
        fn changes_since_with_known(
            &self,
            since: Option<&str>,
            known: Option<&KnownKeys>,
        ) -> CoreResult<ZoteroChanges> {
            let mut st = self.0.borrow_mut();
            st.since.push(since.map(str::to_owned));
            if let Some(err) = &st.fail {
                return Err(CoreError::Io(err.clone()));
            }
            st.seq += 1;
            let at = format!("at-{}", st.seq);
            let upserts = std::mem::take(&mut st.upserts);
            let deletes = std::mem::take(&mut st.deletes);
            let missing: Option<Vec<ZoteroDelete>> = known.map(|k| {
                st.gone
                    .iter()
                    .filter(|key| k.item.contains(*key))
                    .map(|key| ZoteroDelete {
                        entity_type: EntityType::Item,
                        key: key.clone(),
                    })
                    .collect()
            });
            Ok(ZoteroChanges {
                at,
                upserts,
                deletes,
                missing,
                database: st.database.to_owned(),
                account: st.account,
            })
        }
    }

    struct FakeWriter(Rc<RefCell<FakeState>>);
    impl ZoteroWriter for FakeWriter {
        fn can_write(&self) -> CoreResult<bool> {
            Ok(self.0.borrow().can_write)
        }

        fn apply(&self, writes: &[ZoteroWrite]) -> CoreResult<ZoteroApplyOutput> {
            let mut st = self.0.borrow_mut();
            if st.writer_mode == "locked" {
                return Err(zotero_locked_error());
            }
            if st.writer_mode == "throw" {
                return Err(CoreError::Io("disk full".into()));
            }
            st.batches.push(writes.to_vec());
            let mut results = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for w in writes {
                if !seen.insert(w.key.clone()) {
                    continue;
                }
                if st.writer_mode == "partial" && st.fail_key.as_deref() == Some(&w.key) {
                    results.push(ZoteroWriteResult {
                        key: w.key.clone(),
                        ok: false,
                        error: Some("constraint failed".into()),
                        path: None,
                        changed: None,
                        date_modified: None,
                    });
                    continue;
                }
                let mut path = None;
                if let Some(f) = &w.file {
                    let dir = PathBuf::from(&st.zotero_dir).join("storage").join(&w.key);
                    std::fs::create_dir_all(&dir).unwrap();
                    let dest = dir.join(&f.filename);
                    std::fs::copy(&f.path, &dest).unwrap();
                    path = Some(dest.to_string_lossy().into_owned());
                }
                results.push(ZoteroWriteResult {
                    key: w.key.clone(),
                    ok: true,
                    error: None,
                    path,
                    changed: Some(true),
                    date_modified: None,
                });
            }
            Ok(ZoteroApplyOutput {
                backup_path: join_path(&st.zotero_dir, &["zotero-next-backups", "b.sqlite"]),
                results,
            })
        }
    }

    struct TestClock(Rc<RefCell<i64>>);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            *self.0.borrow()
        }
        fn now_iso(&self) -> String {
            zn_db::db::keys::format_iso_utc(*self.0.borrow() / 1000)
        }
    }

    struct Rig {
        db: RusqliteBackend,
        dir: PathBuf,
        zotero_dir: String,
        fake: Rc<RefCell<FakeState>>,
        svc: SyncService,
        clock_ms: Rc<RefCell<i64>>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Rig {
        fn fake_write(&self, writes: &[ZoteroWrite]) -> Vec<ZoteroWriteResult> {
            FakeWriter(self.fake.clone()).apply(writes).unwrap().results
        }
    }

    fn make_rig() -> Rig {
        let seq = RIG_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-sync-rs-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zdir = dir.join("Zotero");
        std::fs::create_dir_all(zdir.join("storage")).unwrap();
        std::fs::write(zdir.join("zotero.sqlite"), b"").unwrap();
        let db_path = dir.join("lib.sqlite");
        let db = RusqliteBackend::open_library(db_path.to_str().unwrap()).unwrap();
        let zotero_dir = zdir.to_string_lossy().into_owned();

        let fake = Rc::new(RefCell::new(FakeState {
            upserts: Vec::new(),
            deletes: Vec::new(),
            since: Vec::new(),
            fail: None,
            seq: 0,
            can_write: true,
            writer_mode: "ok",
            fail_key: None,
            batches: Vec::new(),
            running: false,
            zotero_dir: zotero_dir.clone(),
            gone: Vec::new(),
            database: "first",
            account: None,
        }));
        let clock_ms = Rc::new(RefCell::new(1_780_308_000_000)); // 2026-06-01T10:00:00Z approx

        let fake_run = fake.clone();
        let svc = SyncService::new(
            &db,
            SyncOptions {
                poll_ms: 0,
                watch: false,
                ..SyncOptions::new(zotero_dir.clone())
            },
            Box::new(FakeReader(fake.clone())),
            Box::new(FakeWriter(fake.clone())),
            Some(Box::new(move || fake_run.borrow().running)),
            Some(Box::new(NativeFs)),
            Some(Box::new(TestClock(clock_ms.clone()))),
        );
        Rig {
            db,
            dir,
            zotero_dir,
            fake,
            svc,
            clock_ms,
        }
    }

    fn push_item(fake: &Rc<RefCell<FakeState>>, key: &str, extra: Value, dm: &str) {
        let mut map = Map::new();
        map.insert("key".into(), json!(key));
        map.insert("dateAdded".into(), json!("2026-01-01T00:00:00Z"));
        map.insert("dateModified".into(), json!(dm));
        map.insert("tags".into(), json!([]));
        map.insert("collections".into(), json!([]));
        map.insert("relations".into(), json!({}));
        for (k, v) in extra.as_object().unwrap() {
            map.insert(k.clone(), v.clone());
        }
        fake.borrow_mut().upserts.push(ZoteroUpsert {
            entity_type: EntityType::Item,
            key: key.into(),
            data: map,
            date_modified: dm.into(),
            cached: None,
        });
    }

    fn push_coll(fake: &Rc<RefCell<FakeState>>, key: &str, name: &str, parent: Option<&str>, dm: &str) {
        let mut map = Map::new();
        map.insert("key".into(), json!(key));
        map.insert("name".into(), json!(name));
        map.insert(
            "parentCollection".into(),
            parent.map(|p| json!(p)).unwrap_or(json!(false)),
        );
        fake.borrow_mut().upserts.push(ZoteroUpsert {
            entity_type: EntityType::Collection,
            key: key.into(),
            data: map,
            date_modified: dm.into(),
            cached: None,
        });
    }

    fn outbox(db: &dyn SqlBackend) -> Vec<String> {
        db.query_rows("SELECT type, key, op FROM zotero_outbox ORDER BY seq", &[])
            .unwrap()
            .into_iter()
            .map(|r| {
                format!(
                    "{}:{}:{}",
                    r.get_str("type").unwrap(),
                    r.get_str("key").unwrap(),
                    r.get_str("op").unwrap()
                )
            })
            .collect()
    }

    fn new_article(db: &dyn SqlBackend, title: &str) -> String {
        let res = create_item_value(
            db,
            &json!({ "itemType": "journalArticle", "title": title }),
            Some(1),
            CreateItemOptions::default(),
        )
        .unwrap();
        res.data["key"].as_str().unwrap().to_owned()
    }

    #[test]
    fn pull_applies_items_collections_attachments_and_search_index() {
        let r = make_rig();
        std::fs::create_dir_all(PathBuf::from(&r.zotero_dir).join("storage").join("ATT00001")).unwrap();
        std::fs::write(
            PathBuf::from(&r.zotero_dir)
                .join("storage")
                .join("ATT00001")
                .join("paper.pdf"),
            b"pdf",
        )
        .unwrap();

        push_coll(&r.fake, "COLL0001", "Parent", None, "2026-06-01T10:00:00Z");
        push_coll(&r.fake, "COLL0002", "Child", Some("COLL0001"), "2026-06-01T10:00:00Z");
        push_item(
            &r.fake,
            "ITEM0001",
            json!({
                "itemType": "journalArticle",
                "title": "Remote paper",
                "date": "2021-03-04",
                "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                "tags": [{ "tag": "red" }, { "tag": "auto", "type": 1 }],
                "collections": ["COLL0002"],
                "publicationTitle": "J Test"
            }),
            "2026-06-01T10:00:00Z",
        );
        push_item(
            &r.fake,
            "NOTE0001",
            json!({ "itemType": "note", "parentItem": "ITEM0001", "note": "<p>remote note</p>" }),
            "2026-06-01T10:00:00Z",
        );
        push_item(
            &r.fake,
            "ATT00001",
            json!({
                "itemType": "attachment",
                "parentItem": "ITEM0001",
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "filename": "paper.pdf",
                "title": "paper.pdf"
            }),
            "2026-06-01T10:00:00Z",
        );

        r.svc.pull(&r.db).unwrap();
        assert!(outbox(&r.db).is_empty());
        let hits = search_items(&r.db, "remote", SearchOpts::default()).unwrap();
        assert_eq!(hits.hits.len(), 1);
        assert_eq!(hits.hits[0].key, "ITEM0001");
        assert_eq!(r.svc.status(&r.db).unwrap().change_count, 1);

        r.svc.pull(&r.db).unwrap();
        assert_eq!(
            r.fake.borrow().since,
            vec![None, Some("at-1".to_owned())]
        );
    }

    #[test]
    fn conflict_resolution_and_push_safety() {
        let r = make_rig();
        push_item(
            &r.fake,
            "ITEM0001",
            json!({ "itemType": "journalArticle", "title": "Base" }),
            "2026-06-01T10:00:00Z",
        );
        r.svc.pull(&r.db).unwrap();

        // Local edit vs newer remote edit -> remote wins
        patch_item_value(&r.db, "ITEM0001", &json!({ "title": "Local edit" })).unwrap();
        r.db.execute(
            "UPDATE items SET date_modified = '2026-06-02T00:00:00Z' WHERE key = 'ITEM0001'",
            &[],
        )
        .unwrap();
        push_item(
            &r.fake,
            "ITEM0001",
            json!({ "itemType": "journalArticle", "title": "Zotero edit" }),
            "2026-06-03T00:00:00Z",
        );
        r.svc.pull(&r.db).unwrap();
        let title = r
            .db
            .query_rows("SELECT title FROM items WHERE key = 'ITEM0001'", &[])
            .unwrap()[0]
            .get_str("title")
            .unwrap()
            .to_owned();
        assert_eq!(title, "Zotero edit");
        assert!(outbox(&r.db).is_empty());
        let conflicts = r.svc.conflicts(&r.db).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].resolved, "remote");

        // Failed pull blocks push
        let qk = new_article(&r.db, "Queued");
        r.fake.borrow_mut().fail = Some("snapshot failed".into());
        r.svc.set_enabled(&r.db, true).unwrap();
        assert!(r.fake.borrow().batches.is_empty());
        assert_eq!(r.svc.status(&r.db).unwrap().zotero, ZoteroAppState::Error);

        r.fake.borrow_mut().fail = None;
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        assert_eq!(r.fake.borrow().batches.len(), 1);
        assert!(r.fake.borrow().batches[0].iter().any(|w| w.key == qk));
    }

    #[test]
    fn push_ordering_baseline_and_attachment_handoff() {
        let r = make_rig();
        r.svc.set_enabled(&r.db, true).unwrap();
        r.fake.borrow_mut().batches.clear();

        let c1 = create_collection(&r.db, "Top", None, None, Default::default()).unwrap();
        let c2 = create_collection(&r.db, "Sub", Some(&c1.key), None, Default::default()).unwrap();
        let art = new_article(&r.db, "Pushed");
        add_tags(&r.db, &art, &["t1".into()]).unwrap();
        let note = create_item_value(
            &r.db,
            &json!({ "itemType": "note", "parentItem": art, "note": "<p>n</p>" }),
            Some(1),
            CreateItemOptions::default(),
        )
        .unwrap()
        .data["key"]
            .as_str()
            .unwrap()
            .to_owned();

        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        {
            let borrowed = r.fake.borrow();
            let batch = &borrowed.batches[0];
            let pos = |k: &str| batch.iter().position(|w| w.key == k).unwrap();
            assert!(pos(&c1.key) < pos(&c2.key));
            assert!(pos(&c2.key) < pos(&art));
            assert!(pos(&art) < pos(&note));
        }

        // Attachment handoff removes Zinc's own copy
        let att = create_item_value(
            &r.db,
            &json!({
                "itemType": "attachment",
                "parentItem": art,
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "title": "p.pdf"
            }),
            Some(1),
            CreateItemOptions::default(),
        )
        .unwrap()
        .data["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let own_dir = r.dir.join("storage").join(&att);
        std::fs::create_dir_all(&own_dir).unwrap();
        let mine = own_dir.join("p.pdf");
        std::fs::write(&mine, b"%PDF-1.4 mine").unwrap();
        r.db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[
                SqlValue::Text(mine.to_string_lossy().into_owned()),
                SqlValue::Text(att.clone()),
            ],
        )
        .unwrap();

        r.svc.sync_now(&r.db).unwrap();
        assert!(!mine.exists());
        assert!(
            PathBuf::from(&r.zotero_dir)
                .join("storage")
                .join(&att)
                .join("p.pdf")
                .exists()
        );
        assert!(outbox(&r.db).is_empty());
    }

    #[test]
    fn an_item_gone_from_zotero_without_a_log_entry_is_erased_here() {
        let r = make_rig();
        for key in ["ERASED01", "KEPT0001", "OTHER001"] {
            push_item(
                &r.fake,
                key,
                json!({ "itemType": "journalArticle", "title": key }),
                "2026-06-01T10:00:00Z",
            );
        }
        r.svc.pull(&r.db).unwrap();
        let here = |key: &str| {
            !r.db
                .query_rows("SELECT 1 FROM items WHERE key = ?", &[SqlValue::Text(key.into())])
                .unwrap()
                .is_empty()
        };

        r.fake.borrow_mut().gone = vec!["ERASED01".into()];
        r.svc.pull(&r.db).unwrap();
        assert!(!here("ERASED01"));
        assert!(here("KEPT0001"));

        // another Zotero database never had it: that is not a deletion, then or later
        r.fake.borrow_mut().database = "second";
        r.fake.borrow_mut().gone = vec!["OTHER001".into()];
        r.svc.pull(&r.db).unwrap();
        r.svc.pull(&r.db).unwrap();
        assert!(here("OTHER001"));
    }

    /// The item as it is here, and what waits for Zotero.
    fn item_here(r: &Rig, key: &str) -> Value {
        let rows = r.db.query_rows("SELECT data FROM items WHERE key = ?", &[SqlValue::Text(key.into())]);
        let mut data: Value = serde_json::from_str(rows.unwrap()[0].get_str("data").unwrap()).unwrap();
        let tags = r.db.query_rows(
            "SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag",
            &[SqlValue::Text(key.into())],
        );
        data["tags"] = tags.unwrap().iter().map(|t| json!(t.get_str("tag"))).collect();
        data
    }

    #[test]
    fn edits_here_and_in_zotero_are_combined_field_by_field() {
        let r = make_rig();
        let base = json!({
            "itemType": "journalArticle", "title": "Base", "volume": "1", "pages": "1-2", "tags": [{ "tag": "old" }]
        });
        push_item(&r.fake, "ITEM0001", base.clone(), "2026-06-01T10:00:00Z");
        r.svc.pull(&r.db).unwrap();
        patch_item_value(&r.db, "ITEM0001", &json!({ "title": "Edited here", "pages": "" })).unwrap();

        // Zotero's version is newer, and would have replaced the whole item before.
        let mut theirs = base;
        theirs["volume"] = json!("99");
        theirs["tags"] = json!([{ "tag": "from Zotero" }]);
        push_item(&r.fake, "ITEM0001", theirs, "2099-01-01T00:00:00Z");
        r.svc.sync_now(&r.db).unwrap();
        let here = item_here(&r, "ITEM0001");
        assert_eq!((&here["title"], &here["volume"]), (&json!("Edited here"), &json!("99")));
        assert!(here.get("pages").is_none(), "cleared here, unchanged there");
        assert_eq!(here["tags"], json!(["from Zotero"]));
        assert!(r.svc.conflicts(&r.db).unwrap().is_empty());
        assert_eq!(outbox(&r.db), ["item:ITEM0001:upsert"], "our title still has to be written");

        r.svc.set_enabled(&r.db, true).unwrap();
        let fake = r.fake.borrow();
        let write = &fake.batches[0][0];
        let sent = write.data.as_ref().unwrap();
        assert_eq!((&sent["title"], &sent["volume"]), (&json!("Edited here"), &json!("99")));
        assert_eq!(write.baseline.as_deref(), Some("2099-01-01T00:00:00Z"), "Zotero's date, not ours");
        assert!(outbox(&r.db).is_empty());
    }

    #[test]
    fn an_edit_made_during_a_write_is_compared_with_what_was_written() {
        let r = make_rig();
        let base = json!({ "itemType": "journalArticle", "title": "Base" });
        push_item(&r.fake, "ITEM0001", base, "2026-06-01T10:00:00Z");
        r.svc.pull(&r.db).unwrap();
        patch_item_value(&r.db, "ITEM0001", &json!({ "title": "First" })).unwrap();
        let plan = build_push(&r.db, &r.zotero_dir, 1).unwrap();
        patch_item_value(&r.db, "ITEM0001", &json!({ "title": "Second" })).unwrap();
        let results = r.fake_write(&plan.writes);
        complete_push(&r.db, &plan, &results, None).unwrap();
        assert_eq!(outbox(&r.db), ["item:ITEM0001:upsert"]);

        // Zotero reports what was just written to it.
        let written = json!({ "itemType": "journalArticle", "title": "First" });
        push_item(&r.fake, "ITEM0001", written, "2099-01-01T00:00:00Z");
        r.svc.pull(&r.db).unwrap();
        assert_eq!(item_here(&r, "ITEM0001")["title"], "Second");
        assert!(r.svc.conflicts(&r.db).unwrap().is_empty());
    }

    #[test]
    fn a_write_that_zotero_overtook_stays_queued() {
        let r = make_rig();
        push_item(
            &r.fake,
            "BASE0001",
            json!({ "itemType": "journalArticle", "title": "Remote" }),
            "2026-06-01T10:00:00Z",
        );
        r.svc.pull(&r.db).unwrap();
        patch_item_value(&r.db, "BASE0001", &json!({ "title": "Edited here" })).unwrap();
        let plan = build_push(&r.db, &r.zotero_dir, 1).unwrap();
        let w = plan
            .writes
            .iter()
            .find(|x| x.key == "BASE0001" && x.op == WriteOp::Upsert)
            .unwrap();
        assert_eq!(w.baseline.as_deref(), Some("2026-06-01T10:00:00Z"));
        let done = complete_push(
            &r.db,
            &plan,
            &[ZoteroWriteResult {
                key: "BASE0001".into(),
                ok: false,
                error: Some(format!("{BASELINE_CHANGED} (BASE0001); not overwritten")),
                path: None,
                changed: None,
                date_modified: None,
            }],
            None,
        )
        .unwrap();
        assert_eq!(done.failed.len(), 1);
        assert!(outbox(&r.db).contains(&"item:BASE0001:upsert".to_owned()));
        assert!(r.svc.conflicts(&r.db).unwrap().is_empty(), "the next read combines them");
    }

    #[test]
    fn apply_scope_collisions_and_orphan_failures() {
        let r = make_rig();
        let g = upsert_group_library(
            &r.db,
            &zn_db::db::libraries::GroupInfo {
                group_id: 7,
                name: "Group 7".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap()
        .id;

        let mine = new_article(&r.db, "Mine");
        r.db.execute(
            "UPDATE items SET key = 'PARENT01' WHERE key = ?",
            &[SqlValue::Text(mine)],
        )
        .unwrap();

        let rep = apply_changes(
            &r.db,
            &RemoteChanges {
                upserts: vec![
                    ZoteroUpsert {
                        entity_type: EntityType::Item,
                        key: "PARENT01".into(),
                        data: json!({ "key": "PARENT01", "itemType": "journalArticle", "title": "Theirs" })
                            .as_object()
                            .unwrap()
                            .clone(),
                        date_modified: "2026-06-01T10:00:00Z".into(),
                        cached: None,
                    },
                    ZoteroUpsert {
                        entity_type: EntityType::Item,
                        key: "CHILD001".into(),
                        data: json!({ "key": "CHILD001", "itemType": "note", "parentItem": "PARENT01", "note": "<p>inj</p>" })
                            .as_object()
                            .unwrap()
                            .clone(),
                        date_modified: "2026-06-01T10:00:00Z".into(),
                        cached: None,
                    },
                ],
                deletes: vec![],
            },
            &r.zotero_dir,
            g,
        )
        .unwrap();
        assert_eq!(rep.collisions, Some(1));
        assert!(
            r.db.query_rows("SELECT 1 FROM items WHERE key = 'CHILD001'", &[])
                .unwrap()
                .is_empty()
        );

        // Orphan keeps checkpoint put until parent arrives
        push_item(
            &r.fake,
            "ORPHAN01",
            json!({ "itemType": "note", "parentItem": "LATER001", "note": "<p>child first</p>" }),
            "2026-06-01T10:00:00Z",
        );
        r.svc.pull(&r.db).unwrap();
        assert_eq!(
            r.svc.get_state(&r.db, "last_pull_at").unwrap(),
            None
        );
        push_item(
            &r.fake,
            "LATER001",
            json!({ "itemType": "journalArticle", "title": "Parent" }),
            "2026-06-01T10:00:00Z",
        );
        push_item(
            &r.fake,
            "ORPHAN01",
            json!({ "itemType": "note", "parentItem": "LATER001", "note": "<p>child first</p>" }),
            "2026-06-01T10:00:00Z",
        );
        r.svc.pull(&r.db).unwrap();
        assert_eq!(
            r.svc.get_state(&r.db, "last_pull_at").unwrap().as_deref(),
            Some("at-2")
        );
    }

    #[test]
    fn http_api_routes_parity() {
        let r = make_rig();
        let req = |method: &str, path: &str, body: Option<&[u8]>, q: &[(&str, &str)]| ApiRequest {
            method: method.into(),
            path: path.into(),
            query: q
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            headers: BTreeMap::new(),
            body: body.map(|b| b.to_vec()),
        };

        // Without service: GET status returns 200 disabled, others return 503
        let res = handle_sync_api(&r.db, &req("GET", "/api/sync/status", None, &[]), None).unwrap();
        assert_eq!(res.status, 200);
        let res503 = handle_sync_api(&r.db, &req("POST", "/api/sync/now", None, &[]), None).unwrap();
        assert_eq!(res503.status, 503);

        // With service
        let res = handle_sync_api(&r.db, &req("GET", "/api/sync/status", None, &[]), Some(&r.svc)).unwrap();
        assert_eq!(res.status, 200);
        let st: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(st["enabled"], false);
        assert_eq!(st["zotero"], "closed");

        let res_en = handle_sync_api(
            &r.db,
            &req("POST", "/api/sync/enable", Some(br#"{"enabled":true}"#), &[]),
            Some(&r.svc),
        )
        .unwrap();
        assert_eq!(res_en.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&res_en.body).unwrap()["enabled"],
            true
        );
        let res_bad = handle_sync_api(
            &r.db,
            &req("POST", "/api/sync/enable", Some(b"{}"), &[]),
            Some(&r.svc),
        )
        .unwrap();
        assert_eq!(res_bad.status, 400);

        let _k = new_article(&r.db, "via api");
        let res_now = handle_sync_api(&r.db, &req("POST", "/api/sync/now", None, &[]), Some(&r.svc)).unwrap();
        assert_eq!(res_now.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&res_now.body).unwrap()["pending"],
            0
        );

        r.db.execute(
            "INSERT INTO sync_conflicts(type, key, local, remote, resolved) VALUES('item','K',?,?,'local')",
            &[
                SqlValue::Text(json!({ "title": "L" }).to_string()),
                SqlValue::Text(json!({ "title": "R" }).to_string()),
            ],
        )
        .unwrap();
        let res_c = handle_sync_api(&r.db, &req("GET", "/api/sync/conflicts", None, &[]), Some(&r.svc)).unwrap();
        let cs: Value = serde_json::from_slice(&res_c.body).unwrap();
        let cid = cs["conflicts"][0]["id"].as_i64().unwrap().to_string();
        let res_del = handle_sync_api(
            &r.db,
            &req("DELETE", "/api/sync/conflicts", None, &[("id", &cid)]),
            Some(&r.svc),
        )
        .unwrap();
        assert_eq!(res_del.status, 200);
        assert!(r.svc.conflicts(&r.db).unwrap().is_empty());

        let res_404 = handle_sync_api(&r.db, &req("GET", "/api/sync/bogus", None, &[]), Some(&r.svc)).unwrap();
        assert_eq!(res_404.status, 404);
    }

    #[test]
    fn tick_pushes_when_zotero_transitions_from_running_to_closed() {
        let r = make_rig();
        r.svc.set_enabled(&r.db, true).unwrap();
        r.fake.borrow_mut().running = true;
        new_article(&r.db, "During running");
        r.svc.tick(&r.db).unwrap();
        assert!(r.fake.borrow().batches.is_empty());
        assert_eq!(pending_count(&r.db, 1).unwrap(), 1);

        r.fake.borrow_mut().running = false;
        *r.clock_ms.borrow_mut() += 1000;
        r.svc.tick(&r.db).unwrap();
        assert_eq!(r.fake.borrow().batches.len(), 1);
        assert_eq!(pending_count(&r.db, 1).unwrap(), 0);
    }

    #[test]
    fn writing_into_zotero_starts_off_and_waits_for_the_opt_in() {
        let r = make_rig();
        let _key = new_article(&r.db, "Local only");
        let st = r.svc.sync_now(&r.db).unwrap();
        assert!(!st.enabled);
        assert_eq!(st.pending, 1);
        assert!(r.fake.borrow().batches.is_empty());

        let st = r.svc.set_enabled(&r.db, true).unwrap();
        assert!(st.enabled);
        assert_eq!(st.pending, 0);
        assert_eq!(r.fake.borrow().batches.len(), 1);
    }

    #[test]
    fn a_writer_that_cannot_write_or_finds_zotero_locked_keeps_the_queue_without_an_error() {
        let r = make_rig();
        r.svc.set_enabled(&r.db, true).unwrap();
        let key = new_article(&r.db, "Waits");

        r.fake.borrow_mut().can_write = false;
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 1);
        assert!(st.last_error.is_none());
        assert!(r.fake.borrow().batches.is_empty());

        r.fake.borrow_mut().can_write = true;
        r.fake.borrow_mut().writer_mode = "locked";
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 1);
        assert!(st.last_error.is_none(), "{:?}", st.last_error);
        assert_eq!(r.svc.get_state(&r.db, "paused").unwrap(), None, "Zotero opening again is not a failure");

        r.fake.borrow_mut().writer_mode = "ok";
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        assert!(r.fake.borrow().batches[0].iter().any(|w| w.key == key));
    }

    #[test]
    fn an_unexpected_write_error_pauses_sync_until_sync_now_retries() {
        let r = make_rig();
        r.svc.set_enabled(&r.db, true).unwrap();
        r.fake.borrow_mut().writer_mode = "throw";
        let _key = new_article(&r.db, "Will fail");

        let st = r.svc.sync_now(&r.db).unwrap();
        assert!(st.last_error.as_deref().unwrap_or("").contains("disk full"), "{:?}", st.last_error);
        assert_eq!(st.pending, 1);
        assert_eq!(r.svc.get_state(&r.db, "paused").unwrap().as_deref(), Some("1"));

        // automatic attempts stay quiet while paused, even when the cause is gone
        r.fake.borrow_mut().writer_mode = "ok";
        r.svc.push(&r.db).unwrap();
        assert!(r.fake.borrow().batches.is_empty());

        // "Sync now" is the retry
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        assert!(st.last_error.is_none());
        assert_eq!(r.fake.borrow().batches.len(), 1);
    }

    #[test]
    fn objects_the_writer_refuses_stay_queued_while_the_rest_is_committed() {
        let r = make_rig();
        r.svc.set_enabled(&r.db, true).unwrap();
        let good = new_article(&r.db, "Good");
        let bad = new_article(&r.db, "Bad");
        {
            let mut st = r.fake.borrow_mut();
            st.writer_mode = "partial";
            st.fail_key = Some(bad.clone());
        }

        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 1);
        assert!(st.last_error.as_deref().unwrap_or("").contains(&bad), "{:?}", st.last_error);
        let queue = outbox(&r.db);
        assert!(queue.contains(&format!("item:{bad}:upsert")), "{queue:?}");
        assert!(!queue.contains(&format!("item:{good}:upsert")), "{queue:?}");

        r.fake.borrow_mut().writer_mode = "ok";
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        assert!(st.last_error.is_none());
    }

    #[test]
    fn group_edits_never_reach_the_local_zotero_library() {
        let r = make_rig();
        let group = upsert_group_library(
            &r.db,
            &zn_db::db::libraries::GroupInfo {
                group_id: 7,
                name: "Read-only group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap()
        .id;
        r.db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES('GROUPIT1', 'journalArticle', 'Group item',
                    '{\"key\":\"GROUPIT1\",\"itemType\":\"journalArticle\",\"title\":\"Group item\"}',
                    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?)",
            &[SqlValue::Integer(group)],
        )
        .unwrap();
        let mine = new_article(&r.db, "Mine");

        r.svc.set_enabled(&r.db, true).unwrap();
        let st = r.svc.sync_now(&r.db).unwrap();
        assert_eq!(st.pending, 0);
        let sent: Vec<String> = r
            .fake
            .borrow()
            .batches
            .iter()
            .flatten()
            .map(|w| w.key.clone())
            .collect();
        assert_eq!(sent, vec![mine]);
        assert_eq!(pending_count(&r.db, group).unwrap(), 1, "the group's change is still only here");
    }
}
