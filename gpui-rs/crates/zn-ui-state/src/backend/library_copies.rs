//! The backups of the library: listing them, and going back to one (`zn_db::library_copies`).

use std::path::PathBuf;

use gpui::Context;
use zn_base::error::CoreResult;
use zn_base::traits::SqlValue;
use zn_db::library_copies::{CopyKind, ask_restore, list_copies};

use super::AppState;
use crate::types::ToastKind;

/// One backup, in the words the person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryCopyRow {
    pub path: PathBuf,
    /// Local time, such as "2026-12-25 14:02".
    pub made: String,
    pub what: &'static str,
    pub size: String,
}

impl AppState {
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
                    CopyKind::FirstOpen => "Before Zinc first opened it",
                    CopyKind::BeforeUpgrade => "Before an upgrade",
                    CopyKind::BeforeSync => "Before a sync",
                    CopyKind::BeforeRestore => "Before you went back to a backup",
                },
                size: format!("{} MB", copy.bytes.div_ceil(1024 * 1024)),
                path: copy.path,
            })
            .collect()
    }

    /// Checks `copy`, then restarts Zinc, which puts it in place of `library` before opening it.
    pub fn restore_library_copy(&mut self, library: String, copy: PathBuf, cx: &mut Context<Self>) {
        self.toast("Checking the backup…", None, ToastKind::Info, cx);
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
                Err(e) => state.toast(
                    "This backup was not restored",
                    Some(format!("Your library is unchanged: {e}")),
                    ToastKind::Error,
                    cx,
                ),
            });
        })
        .detach();
    }

    /// Says how going back to a backup went, once the library is open. Stays until dismissed.
    pub(super) fn report_restore(&mut self, restored: Option<CoreResult<PathBuf>>) {
        let (title, detail, kind) = match restored {
            None => return,
            Some(Ok(_)) => (
                "Your backup is back",
                "The library you replaced is in the list of backups too. Syncing is off until you press Sync Now."
                    .to_owned(),
                ToastKind::Success,
            ),
            Some(Err(e)) => {
                zn_ui_theme::telemetry::trace_mark("library_restore", &format!("failed: {e}"));
                (
                    "This backup was not restored",
                    format!("Your library is unchanged: {e}"),
                    ToastKind::Error,
                )
            }
        };
        let id = self.notifications_rt.alloc_id();
        self.push_toast(id, title.to_owned(), Some(detail), kind);
    }
}
