//! The backups of the library: listing them, and going back to one (`zn_db::library_copies`).

use std::path::PathBuf;

use gpui::Context;
use zn_base::error::CoreResult;
use zn_base::traits::SqlValue;
use zn_db::library_copies::{
    CopyKind, ask_restore, copies_before_sync, delete_sync_copies, list_copies, set_copies_before_sync,
    set_sync_copies_exclude_cache_data, sync_copies_exclude_cache_data,
};

use super::AppState;
use crate::types::ToastKind;

/// One backup, in the words the person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryCopyRow {
    pub path: PathBuf,
    /// Local time, such as "2026-12-25 14:02".
    pub made: String,
    pub what: String,
    pub size: String,
    pub bytes: u64,
    /// Made before a sync, so turning these backups off can delete it.
    pub before_sync: bool,
}

pub fn size_in_mb(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1024 * 1024))
}

impl AppState {
    /// Whether Zinc backs up the open library before it syncs.
    pub fn backs_up_before_sync(&self) -> bool {
        copies_before_sync(&*self.db).unwrap_or(true)
    }

    /// Whether these backups leave out what Zinc can make again.
    pub fn backups_exclude_cache_data(&self) -> bool {
        sync_copies_exclude_cache_data(&*self.db).unwrap_or(false)
    }

    pub fn set_backups_exclude_cache_data(&mut self, on: bool, cx: &mut Context<Self>) {
        self.backup_setting_saved(set_sync_copies_exclude_cache_data(&*self.db, on), cx);
    }

    /// Says so when a setting of the backups could not be saved.
    fn backup_setting_saved(&mut self, saved: CoreResult<()>, cx: &mut Context<Self>) -> bool {
        if let Err(e) = &saved {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::StateBackupSettingNotSaved).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
        }
        cx.notify();
        saved.is_ok()
    }

    /// Turns the backups before a sync on or off for the open library. `delete` removes those
    /// that are there.
    pub fn set_backup_before_sync(&mut self, on: bool, delete: bool, cx: &mut Context<Self>) {
        let saved = self.backup_setting_saved(set_copies_before_sync(&*self.db, on), cx);
        if !saved || !delete {
            return;
        }
        let library = self.db_path.clone();
        let deleted = cx
            .background_executor()
            .spawn(async move { delete_sync_copies(&library) });
        cx.spawn(async move |this, cx| {
            let deleted = deleted.await;
            let _ = this.update(cx, |state, cx| {
                if let Err(e) = deleted {
                    state.toast(
                        zn_i18n::t(zn_i18n::MsgId::StateBackupNotDeleted).to_string(),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The backups beside `library`, the newest first.
    pub fn library_copies(&self, library: &str) -> Vec<LibraryCopyRow> {
        if library.is_empty() || library == ":memory:" {
            return Vec::new();
        }
        let local_time = |at: std::time::SystemTime| {
            let seconds = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            let rows = self
                .db
                .query_rows(
                    "SELECT strftime('%Y-%m-%d %H:%M', ?, 'unixepoch', 'localtime') AS at",
                    &[SqlValue::Integer(i64::try_from(seconds).ok()?)],
                )
                .ok()?;
            rows.first()?.get_str("at").map(str::to_owned)
        };
        list_copies(library)
            .into_iter()
            .map(|copy| LibraryCopyRow {
                made: local_time(copy.made).unwrap_or_default(),
                what: match copy.kind {
                    CopyKind::FirstOpen => zn_i18n::t(zn_i18n::MsgId::StateBackupFirstOpen).to_string(),
                    CopyKind::BeforeUpgrade => zn_i18n::t(zn_i18n::MsgId::StateBackupBeforeUpgrade).to_string(),
                    CopyKind::BeforeSync => zn_i18n::t(zn_i18n::MsgId::StateBackupBeforeSync).to_string(),
                    CopyKind::BeforeRestore => zn_i18n::t(zn_i18n::MsgId::StateBackupBeforeRestore).to_string(),
                },
                size: size_in_mb(copy.bytes),
                bytes: copy.bytes,
                before_sync: copy.kind == CopyKind::BeforeSync,
                path: copy.path,
            })
            .collect()
    }

    /// Checks `copy`, then restarts Zinc, which puts it in place of `library` before opening it.
    pub fn restore_library_copy(&mut self, library: String, copy: PathBuf, cx: &mut Context<Self>) {
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::StateBackupChecking).to_string(),
            None,
            ToastKind::Info,
            cx,
        );
        let asked = cx
            .background_executor()
            .spawn(async move { ask_restore(&library, &copy) });
        cx.spawn(async move |this, cx| {
            let asked = asked.await;
            let _ = this.update(cx, |state, cx| match asked {
                Ok(()) => {
                    // An AppImage runs from a folder that is gone once it closes.
                    if let Some(image) = std::env::var_os("APPIMAGE").filter(|p| !p.is_empty()) {
                        cx.set_restart_path(image.into());
                    }
                    cx.set_restart_arguments(std::env::args_os().skip(1).collect());
                    zn_ui_theme::telemetry::mark_clean_exit();
                    cx.restart();
                }
                Err(e) => {
                    let err_s = e.to_string();
                    state.toast(
                        zn_i18n::t(zn_i18n::MsgId::StateBackupNotRestored).to_string(),
                        Some(zn_i18n::tf(
                            zn_i18n::MsgId::StateBackupUnchangedErr,
                            &[("err", zn_i18n::Arg::Text(&err_s))],
                        )),
                        ToastKind::Error,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Says how going back to a backup went, once the library is open. Stays until dismissed.
    pub(super) fn report_restore(&mut self, restored: Option<CoreResult<PathBuf>>) {
        let (title, detail, kind) = match restored {
            None => return,
            Some(Ok(_)) => (
                zn_i18n::t(zn_i18n::MsgId::StateBackupRestored).to_string(),
                zn_i18n::t(zn_i18n::MsgId::StateBackupRestoredDetail).to_string(),
                ToastKind::Success,
            ),
            Some(Err(e)) => {
                zn_ui_theme::telemetry::trace_mark("library_restore", &format!("failed: {e}"));
                let err_s = e.to_string();
                (
                    zn_i18n::t(zn_i18n::MsgId::StateBackupNotRestored).to_string(),
                    zn_i18n::tf(
                        zn_i18n::MsgId::StateBackupUnchangedErr,
                        &[("err", zn_i18n::Arg::Text(&err_s))],
                    ),
                    ToastKind::Error,
                )
            }
        };
        let id = self.notifications_rt.alloc_id();
        self.push_toast(id, title, Some(detail), kind);
    }
}
