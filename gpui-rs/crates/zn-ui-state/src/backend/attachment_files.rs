//! Attachment and library file actions: rename, move, copy, convert, attach the newest
//! file, and the Files & Storage settings that drive them (ZotMoov's behaviour).
//!
//! The planning and applying live in the shared core (`zn-db`: `files/zotmoov.rs` and
//! `files/storage.rs`); this module only moves work off the UI thread and reports it.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::Path;
    use std::process::{Command, Stdio};

    use gpui::SharedString;

    use super::{AttachmentFilesJob, AttachmentFilesOutcome};

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::error::{CoreError, CoreResult};
    use zn_db::db::libraries::USER_LIBRARY;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::{
        BaseDirInfo, BaseDirMode, FilesConfig, MoveReport, StoragePatch, StorageView, base_dir_info,
        read_config, set_base_dir, set_storage, storage_view, storage_view_with, zotero_base_pref,
    };
    use zn_db::files::zotmoov::{
        AttachNewestRequest, OrganizeAction, OrganizeRequest, attach_newest, plan_organize,
        run_organize, run_rename,
    };

    use crate::types::ToastKind;

    use super::super::AppState;

    /// One background job's outcome, flattened to the numbers the toast needs.
    #[derive(Debug, Default)]
    struct FilesSummary {
        done: usize,
        bytes: u64,
        skipped: Vec<String>,
        failed: Vec<String>,
        left_behind: Vec<String>,
        online_only: usize,
        locked: usize,
    }

    impl FilesSummary {
        fn from_report(report: &MoveReport, copied: bool) -> Self {
            let done = if copied { report.copied } else { report.moved };
            Self {
                done,
                bytes: if done > 0 { report.bytes } else { 0 },
                skipped: report.skipped.iter().map(|s| s.reason.clone()).collect(),
                failed: report.failed.iter().map(|f| f.error.clone()).collect(),
                left_behind: report.left_behind.iter().map(|l| l.error.clone()).collect(),
                online_only: report.online_only,
                locked: report.locked,
            }
        }

        fn notes(&self) -> Vec<String> {
            let mut notes = Vec::new();
            let skipped = self.skipped.len();
            if skipped > 0 {
                let mut note = format!(
                    "{skipped} skipped: {}",
                    self.skipped.first().cloned().unwrap_or_default()
                );
                if self.online_only > 0 {
                    note.push_str(&format!(" ({} online-only)", self.online_only));
                } else if self.locked > 0 {
                    note.push_str(&format!(" ({} open elsewhere)", self.locked));
                }
                notes.push(note);
            }
            if !self.failed.is_empty() {
                notes.push(format!(
                    "{} failed: {}",
                    self.failed.len(),
                    self.failed.first().cloned().unwrap_or_default()
                ));
            }
            if !self.left_behind.is_empty() {
                notes.push(format!(
                    "{} originals kept: {}",
                    self.left_behind.len(),
                    self.left_behind.first().cloned().unwrap_or_default()
                ));
            }
            notes
        }
    }

    fn human_bytes(bytes: u64) -> String {
        const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
        let mut value = bytes as f64;
        let mut unit = 0;
        while value >= 1024.0 && unit + 1 < UNITS.len() {
            value /= 1024.0;
            unit += 1;
        }
        if unit == 0 {
            format!("{bytes} B")
        } else {
            format!("{value:.1} {}", UNITS[unit])
        }
    }

    fn files_label(count: usize) -> String {
        if count == 1 {
            "1 file".to_owned()
        } else {
            format!("{count} files")
        }
    }

    /// A yes/no question listing what is about to change. `false` when it failed.
    fn confirm_move(title: &str, message: &str) -> bool {
        if !cfg!(target_os = "windows") {
            return false;
        }
        let message = message.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             [System.Windows.Forms.MessageBox]::Show('{message}', '{title}', 'OKCancel', 'Question')"
        );
        powershell(&script).as_deref() == Some("OK")
    }

    /// Ask for a new file name, starting from `current`. `None` when cancelled.
    fn prompt_for_name(current: &str) -> Option<String> {
        if !cfg!(target_os = "windows") {
            return None;
        }
        let current = current.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName Microsoft.VisualBasic; \
             [Microsoft.VisualBasic.Interaction]::InputBox('New file name', 'Rename File', '{current}')"
        );
        powershell(&script).filter(|s| !s.trim().is_empty())
    }

    /// Run one PowerShell script and return its trimmed output.
    fn powershell(script: &str) -> Option<String> {
        let output = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn open_file_folder(path: &str) -> Result<(), String> {
        zn_ui_theme::platform::reveal_in_file_manager(Path::new(path))
    }

    fn job_rename(
        db_path: String,
        keys: Vec<String>,
        new_name: Option<String>,
    ) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let (plan, report) = run_rename(&db, Some(&db_path), None, &keys, new_name.as_deref())?;
        let mut summary = FilesSummary::from_report(&report, false);
        let extra: Vec<String> = plan
            .skipped
            .iter()
            .map(|s| s.reason.clone())
            .filter(|reason| !summary.skipped.contains(reason))
            .collect();
        summary.skipped.extend(extra);
        Ok(summary)
    }

    fn job_organize(
        db_path: String,
        req: OrganizeRequest,
        confirm: bool,
    ) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let plan = plan_organize(&db, Some(&db_path), None, &req)?;
        if plan.items.is_empty() {
            return Ok(FilesSummary {
                skipped: plan.skipped.iter().map(|s| s.reason.clone()).collect(),
                online_only: plan.online_only,
                ..Default::default()
            });
        }
        if confirm {
            let verb = if req.action == OrganizeAction::Copy {
                "Copy"
            } else {
                "Move"
            };
            let mut message = format!(
                "{verb} {} ({}) to\n{}\n\n",
                files_label(plan.count),
                human_bytes(plan.total_bytes),
                plan.target.dir
            );
            if !plan.skipped.is_empty() {
                message.push_str(&format!(
                    "{} skipped: {}\n",
                    plan.skipped.len(),
                    plan.skipped[0].reason
                ));
            }
            message.push_str("\nContinue?");
            if !confirm_move(&format!("{verb} files"), &message) {
                return Err(CoreError::http(400, "the file action was cancelled"));
            }
        }
        let report = run_organize(&db, Some(&db_path), None, &req)?;
        Ok(FilesSummary::from_report(
            &report,
            req.action == OrganizeAction::Copy,
        ))
    }

    fn job_attach_newest(db_path: String, parent_keys: Vec<String>) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let mut summary = FilesSummary::default();
        for parent_key in parent_keys {
            let request = AttachNewestRequest {
                parent_key,
                name: None,
                preview: false,
            };
            match attach_newest(&db, Some(&db_path), None, &request) {
                Ok(result) => {
                    super::super::fulltext_index::index_attachment(&db, &db_path, &result.attachment_key);
                    summary.done += 1;
                    summary.bytes += result.size;
                    if !result.source_removed {
                        if let Some(note) = result.note {
                            summary.left_behind.push(note);
                        }
                    }
                }
                Err(e) => summary.failed.push(e.to_string()),
            }
        }
        Ok(summary)
    }

    /// Rename, move, or copy every attachment that needs it for these new parents,
    /// quietly, when the Files & Storage settings ask for it.
    fn job_auto_organize(db_path: String, parent_keys: Vec<String>) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let cfg = read_config(Some(&db_path));
        let view = storage_view(&cfg, Some(&db_path), None);
        let mut keys = Vec::new();
        for parent_key in parent_keys {
            let attachment_keys = zn_db::files::zotmoov::attachment_keys_of(&db, &[parent_key])?;
            keys.extend(attachment_keys);
        }
        if keys.is_empty() {
            return Ok(FilesSummary::default());
        }
        let mut summary = FilesSummary::default();
        if view.auto && view.dir.is_some() {
            let request = OrganizeRequest {
                action: OrganizeAction::Move,
                keys,
                dir: view.dir.clone(),
                collection_key: None,
            };
            let report = run_organize(&db, Some(&db_path), None, &request)?;
            let moved = FilesSummary::from_report(&report, false);
            summary.done += moved.done;
            summary.bytes += moved.bytes;
            summary.skipped.extend(moved.skipped);
            summary.failed.extend(moved.failed);
        } else if view.rename {
            let (_, report) = run_rename(&db, Some(&db_path), None, &keys, None)?;
            let renamed = FilesSummary::from_report(&report, false);
            summary.done += renamed.done;
            summary.bytes += renamed.bytes;
            summary.failed.extend(renamed.failed);
        }
        Ok(summary)
    }

    fn attachment_keys(db: &dyn zn_base::traits::SqlBackend, keys: &[String]) -> Vec<String> {
        zn_db::files::zotmoov::attachment_keys_of(db, keys).unwrap_or_default()
    }

    impl AppState {
        fn attachment_db_file(&self) -> Option<&str> {
            Some(self.db_path.as_str()).filter(|p| !p.is_empty() && *p != ":memory:")
        }

        /// Where attachments are stored and how new files are named (Files & Storage).
        pub fn attachment_storage(&self) -> StorageView {
            let cfg = read_config(self.attachment_db_file());
            storage_view(&cfg, self.attachment_db_file(), None)
        }

        /// The linked file base directory: Zotero's, a custom folder, or none.
        pub fn attachment_base_dir(&self) -> BaseDirInfo {
            let cfg = read_config(self.attachment_db_file());
            let z_base = zotero_base_pref(None);
            base_dir_info(&cfg, z_base.as_deref())
        }

        /// Save the Files & Storage settings (ZotMoov's folder, patterns, and switches).
        pub fn save_attachment_storage(&mut self, patch: StoragePatch, cx: &mut Context<Self>) {
            let db_file = self.attachment_db_file().map(str::to_owned);
            match set_storage(db_file.as_deref(), &patch) {
                Ok(_) => {
                    self.toast(
                        "Saved Files & Storage settings",
                        None,
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    self.toast(
                        "Could not save the file settings",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }

        /// Save the linked file base directory (Zotero's, a custom folder, or none).
        pub fn save_attachment_base_dir(
            &mut self,
            mode: BaseDirMode,
            path: Option<String>,
            cx: &mut Context<Self>,
        ) {
            let db_file = self.attachment_db_file().map(str::to_owned);
            match set_base_dir(db_file.as_deref(), None, mode, path.as_deref()) {
                Ok(info) => {
                    let description = info
                        .effective
                        .map(|d| format!("Relative link files resolve under {d}"));
                    self.toast(
                        "Saved the linked file base directory",
                        description,
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    self.toast(
                        "Could not save the base directory",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }

        /// Apply ZotMoov's settings preset to `dir` (linked files, auto-move, rename, tag).
        pub fn apply_zotmoov_files_preset(&mut self, dir: String, cx: &mut Context<Self>) {
            let db_file = self.attachment_db_file().map(str::to_owned);
            match zn_db::files::storage::apply_zotmoov_preset(db_file.as_deref(), &dir) {
                Ok(_) => {
                    self.toast(
                        "Applied the ZotMoov settings",
                        Some(format!("New files move to {dir} and are renamed")),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    self.toast(
                        "Could not apply the ZotMoov settings",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }

        /// A live example of a file name pattern for the selected item.
        pub fn attachment_name_example(&self, pattern: &str) -> String {
            let Some(detail) = &self.selected_detail else {
                return String::new();
            };
            let mut key = detail
                .data
                .get("key")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if let Some(parent) = detail
                .data
                .get("parentItem")
                .and_then(serde_json::Value::as_str)
            {
                key = parent;
            }
            if key.is_empty() {
                return String::new();
            }
            let Ok(meta) = zn_db::files::zotmoov::meta_of_item(&*self.db, Some(key), None) else {
                return String::new();
            };
            let segs = zn_db::files::zotmoov::expand_pattern(
                pattern,
                &meta,
                &zn_db::files::zotmoov::PatternOptions::default(),
            );
            zn_db::files::zotmoov::sanitize_file_name(&segs.join(" "), false)
        }

        /// The current path of the first selected attachment, for "Rename File…".
        pub fn attachment_current_path(&self, keys: &[String]) -> Option<String> {
            let keys = attachment_keys(&*self.db, keys);
            let key = keys.first()?;
            let cfg = read_config(self.attachment_db_file());
            let z_base = zotero_base_pref(None);
            let rows = self
                .db
                .query_rows(
                    "SELECT path FROM attachments WHERE item_key = ?",
                    &[zn_base::traits::SqlValue::Text(key.clone())],
                )
                .ok()?;
            let raw = rows.first()?.get_str("path")?;
            zn_db::files::storage::resolve_stored_path(&cfg, z_base.as_deref(), Some(raw))
                .map(|p| zn_db::files::storage::path_basename(&p).to_owned())
        }

        /// Run one file job off the UI thread, then report it in one toast.
        fn run_attachment_job(
            &mut self,
            title: String,
            job: impl FnOnce() -> CoreResult<FilesSummary> + Send + 'static,
            cx: &mut Context<Self>,
        ) {
            let job = cx.background_executor().spawn(async move { job() });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let _ = this.update(cx, |state, cx| {
                    let (heading, description, kind) = match result {
                        Ok(summary) => {
                            if summary.done > 0 {
                                state.services.acknowledge_db_self_write();
                                state.reload_all_sync();
                                state.load_selected_detail_sync();
                            }
                            let notes = summary.notes();
                            let description = (!notes.is_empty()).then(|| notes.join(" "));
                            if summary.done == 0 {
                                let reason =
                                    description.unwrap_or_else(|| "nothing to do".to_owned());
                                (title.clone(), Some(reason), ToastKind::Info)
                            } else {
                                let mut heading =
                                    format!("{}: {}", title, files_label(summary.done));
                                if summary.bytes > 0 {
                                    heading.push_str(&format!(" ({})", human_bytes(summary.bytes)));
                                }
                                let kind = if summary.failed.is_empty() {
                                    ToastKind::Success
                                } else {
                                    ToastKind::Success
                                };
                                (heading, description, kind)
                            }
                        }
                        Err(e) => (title.clone(), Some(e.to_string()), ToastKind::Error),
                    };
                    state.toast(heading, description, kind, cx);
                });
            })
            .detach();
        }

        /// Ask for the linked files folder, then use it for new linked files.
        pub fn choose_linked_files_folder(&mut self, cx: &mut Context<Self>) {
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(SharedString::from("Choose the linked files folder")),
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match rx.await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    _ => None,
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
                        state.toast("Folder not changed", None, ToastKind::Info, cx);
                        return;
                    };
                    let dir = dir.to_string_lossy().into_owned();
                    let db_file = state.attachment_db_file().map(str::to_owned);
                    match set_storage(
                        db_file.as_deref(),
                        &StoragePatch {
                            dir: Some(Some(dir.clone())),
                            ..Default::default()
                        },
                    ) {
                        Ok(_) => state.toast(
                            "Linked files folder changed",
                            Some(dir),
                            ToastKind::Success,
                            cx,
                        ),
                        Err(e) => state.toast(
                            "Could not save the folder",
                            Some(e.to_string()),
                            ToastKind::Error,
                            cx,
                        ),
                    }
                });
            })
            .detach();
        }

        /// Ask for the folder relative linked paths resolve against.
        pub fn choose_linked_base_dir(&mut self, cx: &mut Context<Self>) {
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(SharedString::from("Choose the linked attachment base directory")),
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match rx.await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    _ => None,
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
                        state.toast("Base directory not changed", None, ToastKind::Info, cx);
                        return;
                    };
                    state.save_attachment_base_dir(
                        BaseDirMode::Custom,
                        Some(dir.to_string_lossy().into_owned()),
                        cx,
                    );
                });
            })
            .detach();
        }

        /// "Rename File from Parent Metadata": the configured pattern, else creator, year, title.
        pub fn rename_attachments_from_metadata(
            &mut self,
            keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast("Open a library to rename files", None, ToastKind::Error, cx);
                return;
            };
            self.run_attachment_job(
                "Renamed files".to_owned(),
                move || job_rename(db_path, keys, None),
                cx,
            );
        }

        /// "Rename File…": ask for a new name, then rename one file in place.
        pub fn rename_attachment_file(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast("Open a library to rename files", None, ToastKind::Error, cx);
                return;
            };
            let current = self
                .attachment_current_path(&keys)
                .unwrap_or_else(|| "file".to_owned());
            let ask = cx
                .background_executor()
                .spawn(async move { prompt_for_name(&current) });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let name = ask.await;
                let _ = this.update(cx, |state, cx| {
                    let Some(name) = name else {
                        state.toast("Rename cancelled", None, ToastKind::Info, cx);
                        return;
                    };
                    state.run_attachment_job(
                        "Renamed files".to_owned(),
                        move || job_rename(db_path, keys, Some(name)),
                        cx,
                    );
                });
            })
            .detach();
        }

        /// "Move Files to Folder…" (or "Copy Files to Folder…"): confirm, then act.
        pub fn move_attachment_files(
            &mut self,
            keys: Vec<String>,
            copy: bool,
            dir: Option<String>,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast("Open a library to move files", None, ToastKind::Error, cx);
                return;
            };
            let start = dir.clone().or_else(|| self.attachment_storage().dir);
            let asking = if dir.is_some() {
                None
            } else {
                Some(
                    cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: Some(SharedString::from(
                            start
                                .as_deref()
                                .map(|d| format!("Choose the folder for the files (now {d})"))
                                .unwrap_or_else(|| "Choose the folder for the files".to_owned()),
                        )),
                    }),
                )
            };
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match dir {
                    Some(dir) => Some(dir),
                    None => match asking {
                        Some(rx) => match rx.await {
                            Ok(Ok(Some(paths))) => paths
                                .into_iter()
                                .next()
                                .map(|p| p.to_string_lossy().into_owned()),
                            _ => None,
                        },
                        None => None,
                    },
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
                        state.toast(
                            "Choose a folder first",
                            Some("Files & Storage sets the default folder".to_owned()),
                            ToastKind::Info,
                            cx,
                        );
                        return;
                    };
                    let request = OrganizeRequest {
                        action: if copy {
                            OrganizeAction::Copy
                        } else {
                            OrganizeAction::Move
                        },
                        keys,
                        dir: Some(dir),
                        collection_key: None,
                    };
                    state.run_attachment_job(
                        if copy {
                            "Copied files".into()
                        } else {
                            "Moved files".into()
                        },
                        move || job_organize(db_path, request, true),
                        cx,
                    );
                });
            })
            .detach();
        }

        /// "Convert Linked Files to Stored Files": copy them into the library's own storage.
        pub fn convert_attachments_to_stored(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(
                    "Open a library to convert files",
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            };
            let request = OrganizeRequest {
                action: OrganizeAction::ToStored,
                keys,
                dir: None,
                collection_key: None,
            };
            self.run_attachment_job(
                "Converted files".to_owned(),
                move || job_organize(db_path, request, true),
                cx,
            );
        }

        /// "Attach Newest File from Folder": add the newest file in the chosen folder.
        pub fn attach_newest_file(&mut self, parent_keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast("Open a library to attach files", None, ToastKind::Error, cx);
                return;
            };
            self.run_attachment_job(
                "Attached files".to_owned(),
                move || job_attach_newest(db_path, parent_keys),
                cx,
            );
        }

        /// "Show File": open the folder that holds the attachment.
        pub fn show_attachment_file(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            let keys = attachment_keys(&*self.db, &keys);
            let Some(key) = keys.first() else {
                self.toast("This item has no file to show", None, ToastKind::Info, cx);
                return;
            };
            let cfg = read_config(self.attachment_db_file());
            let z_base = zotero_base_pref(None);
            let rows = self
                .db
                .query_rows(
                    "SELECT path FROM attachments WHERE item_key = ?",
                    &[zn_base::traits::SqlValue::Text(key.clone())],
                )
                .unwrap_or_default();
            let Some(path) = rows
                .first()
                .and_then(|r| r.get_str("path"))
                .and_then(|raw| {
                    zn_db::files::storage::resolve_stored_path(&cfg, z_base.as_deref(), Some(raw))
                })
            else {
                self.toast(
                    "This attachment has no file on this computer",
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            };
            match open_file_folder(&path) {
                Ok(()) => self.toast("Opened the file's folder", Some(path), ToastKind::Info, cx),
                Err(e) => self.toast("Could not open the folder", Some(e), ToastKind::Error, cx),
            }
        }

        /// Rename or move files just added to `parent_keys`, when the settings ask for it.
        pub(crate) fn auto_organize_new_attachments(
            &mut self,
            parent_keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                return;
            };
            let view = self.attachment_storage();
            if !(view.rename || (view.auto && view.dir.is_some())) {
                return;
            }
            let job = cx
                .background_executor()
                .spawn(async move { job_auto_organize(db_path, parent_keys) });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let _ = this.update(cx, |state, cx| {
                    let Ok(summary) = result else {
                        return;
                    };
                    if summary.done == 0 {
                        return;
                    }
                    state.services.acknowledge_db_self_write();
                    state.reload_all_sync();
                    state.load_selected_detail_sync();
                    let notes = summary.notes();
                    state.toast(
                        format!("Organized {}", files_label(summary.done)),
                        (!notes.is_empty()).then(|| notes.join(" ")),
                        if summary.failed.is_empty() {
                            ToastKind::Success
                        } else {
                            ToastKind::Success
                        },
                        cx,
                    );
                });
            })
            .detach();
        }
    }

    /// Only `My Library` files are touched; group libraries keep Zotero's paths.
    pub fn attachment_files_writable(library_id: i64) -> bool {
        library_id == USER_LIBRARY
    }

    /// The storage view a caller outside this crate can render (tests use it too).
    pub fn attachment_storage_view(cfg: &FilesConfig, db_file: Option<&str>) -> StorageView {
        storage_view_with(cfg, db_file, None)
    }

    /// Run one file job synchronously (no UI thread, no confirmation), for tests.
    #[doc(hidden)]
    pub fn attachment_files_job(
        db_path: &str,
        action: AttachmentFilesJob,
    ) -> CoreResult<AttachmentFilesOutcome> {
        let summary = match action {
            AttachmentFilesJob::Rename { keys, new_name } => {
                job_rename(db_path.to_owned(), keys, new_name)?
            }
            AttachmentFilesJob::Move {
                keys,
                copy,
                dir,
                collection_key,
            } => job_organize(
                db_path.to_owned(),
                OrganizeRequest {
                    action: if copy {
                        OrganizeAction::Copy
                    } else {
                        OrganizeAction::Move
                    },
                    keys,
                    dir,
                    collection_key,
                },
                false,
            )?,
            AttachmentFilesJob::ToStored {
                keys,
                collection_key,
            } => job_organize(
                db_path.to_owned(),
                OrganizeRequest {
                    action: OrganizeAction::ToStored,
                    keys,
                    dir: None,
                    collection_key,
                },
                false,
            )?,
            AttachmentFilesJob::AttachNewest { parent_keys } => {
                job_attach_newest(db_path.to_owned(), parent_keys)?
            }
            AttachmentFilesJob::AutoOrganize { parent_keys } => {
                job_auto_organize(db_path.to_owned(), parent_keys)?
            }
        };
        Ok(AttachmentFilesOutcome {
            done: summary.done,
            bytes: summary.bytes,
            skipped: summary.skipped,
            failed: summary.failed,
            left_behind: summary.left_behind,
        })
    }
}

/// One attachment file job, for `attachment_files_job`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub enum AttachmentFilesJob {
    Rename {
        keys: Vec<String>,
        new_name: Option<String>,
    },
    Move {
        keys: Vec<String>,
        copy: bool,
        dir: Option<String>,
        collection_key: Option<String>,
    },
    ToStored {
        keys: Vec<String>,
        collection_key: Option<String>,
    },
    AttachNewest {
        parent_keys: Vec<String>,
    },
    AutoOrganize {
        parent_keys: Vec<String>,
    },
}

/// What one attachment file job did, for `attachment_files_job`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Default)]
pub struct AttachmentFilesOutcome {
    pub done: usize,
    pub bytes: u64,
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
    pub left_behind: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{attachment_files_job, attachment_files_writable, attachment_storage_view};
