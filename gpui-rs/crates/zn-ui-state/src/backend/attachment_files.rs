//! Attachment and library file actions: rename, move, copy, convert, attach the newest
//! file, and the Files & Storage settings that drive them (ZotMoov's behaviour).
//!
//! The planning and applying live in the shared core (`zn-db`: `files/zotmoov.rs` and
//! `files/storage.rs`); this module only moves work off the UI thread and reports it.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashMap;
    use std::path::Path;

    use gpui::SharedString;

    use super::{AttachmentFilesJob, AttachmentFilesOutcome};

    use gpui::{AsyncApp, Context, WeakEntity};
    use serde_json::{Map, Value};
    use zn_base::error::CoreResult;
    use zn_base::traits::{SqlBackend, SqlValue};
    use zn_db::db::items::{RelatedItem, patch_item};
    use zn_db::db::libraries::USER_LIBRARY;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::name_template::DEFAULT_FILE_NAME;
    use zn_db::files::storage::{
        BaseDirInfo, BaseDirMode, FilesConfig, MovePlan, MoveReport, StoragePatch, StorageView,
        base_dir_info, read_config, set_base_dir, set_storage, storage_view, storage_view_with,
        zotero_base_pref,
    };
    use zn_db::files::zotmoov::{
        AttachNewestRequest, OrganizeAction, OrganizeRequest, PatternMeta, PatternOptions, RenamedFile, attach_newest,
        expand_pattern, file_name_of, meta_of_item, plan_organize, run_organize, run_rename,
    };

    use crate::types::{ActiveDialog, ToastKind};

    use super::super::AppState;

    /// The names that the files of one paper get. It was read once, so trying a pattern asks the library nothing.
    #[derive(Debug, Clone)]
    pub struct PaperNames {
        key: String,
        meta: PatternMeta,
        undefined_str: String,
        strip_diacritics: bool,
    }

    impl PaperNames {
        /// A paper that exists only to show names before the library has one.
        pub fn sample() -> Self {
            const TITLE: &str = "Quiet rooms";
            let author = |last: &str| serde_json::json!({ "creatorType": "author", "firstName": "Ann", "lastName": last });
            let meta = PatternMeta {
                item_type: "journalArticle".to_owned(),
                author: "Smith".to_owned(),
                creators_summary: "Smith et al.".to_owned(),
                year: "2026".to_owned(),
                title: TITLE.to_owned(),
                citekey: Some("smith2026quiet".to_owned()),
                collection_path: Some(vec!["Physics".to_owned()]),
                data: serde_json::json!({
                    "title": TITLE,
                    "creators": [author("Smith"), author("Lee"), author("Jones")],
                    "journalAbbreviation": "Phys. Rev. A",
                    "volume": "114",
                }),
                ..Default::default()
            };
            Self { key: "SMITH026".to_owned(), meta, undefined_str: String::new(), strip_diacritics: false }
        }

        /// `None`: the paper has nothing to make a name from, and the file keeps its own.
        pub fn file_name(&self, pattern: &str) -> Option<String> {
            let name = |pattern: &str| file_name_of(pattern, &self.meta, &self.undefined_str, self.strip_diacritics);
            name(pattern).or_else(|| name(DEFAULT_FILE_NAME)).map(|name| format!("{name}.pdf"))
        }

        /// Empty without a folder.
        pub fn folders(&self, pattern: &str) -> String {
            let options = PatternOptions {
                undefined_str: Some(self.undefined_str.clone()),
                strip_diacritics: self.strip_diacritics,
            };
            expand_pattern(pattern, &self.meta, &options).join("/")
        }

        /// The folder for the AI notes, which every paper has.
        pub fn ai_notes(&self, pattern: &str) -> String {
            let folders = self.folders(pattern);
            if folders.is_empty() { self.key.clone() } else { folders }
        }

        /// What one part of a template gives.
        pub fn preview(&self, template: &str) -> String {
            zn_db::files::name_template::preview(template, &self.meta)
        }
    }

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
        renamed: Vec<RenamedFile>,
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
                renamed: Vec::new(),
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

    /// Build the human-readable confirmation summary shown in the cross-platform
    /// GPUI modal before moving, copying, or converting attachment files.
    fn format_organize_confirm_summary(action: OrganizeAction, plan: &MovePlan) -> String {
        let count = plan.count as i64;
        let size = human_bytes(plan.total_bytes);
        let msg_id = match action {
            OrganizeAction::Copy => zn_i18n::MsgId::DialogOrganizeCopySummary,
            OrganizeAction::Move => zn_i18n::MsgId::DialogOrganizeMoveSummary,
            OrganizeAction::ToStored => zn_i18n::MsgId::DialogOrganizeToStoredSummary,
        };
        let mut message = zn_i18n::tp(
            msg_id,
            count,
            &[
                ("count", zn_i18n::Arg::Int(count)),
                ("size", zn_i18n::Arg::Ltr(&size)),
                ("dir", zn_i18n::Arg::Ltr(&plan.target.dir)),
            ],
        );
        if !plan.skipped.is_empty() {
            message.push('\n');
            message.push_str(&zn_i18n::tf(
                zn_i18n::MsgId::DialogOrganizeSkippedNote,
                &[
                    ("count", zn_i18n::Arg::Int(plan.skipped.len() as i64)),
                    ("reason", zn_i18n::Arg::Text(&plan.skipped[0].reason)),
                ],
            ));
        }
        message
    }

    fn open_file_folder(path: &str) -> Result<(), String> {
        zn_ui_theme::platform::reveal_in_file_manager(Path::new(path))
    }

    /// Renames files. Their titles can change too, so the search learns about them.
    fn rename_and_index(
        db: &RusqliteBackend,
        db_path: &str,
        keys: &[String],
        new_name: Option<&str>,
    ) -> CoreResult<(MovePlan, MoveReport)> {
        let (plan, report) = run_rename(db, Some(db_path), None, keys, new_name)?;
        let renamed: Vec<&str> = plan.items.iter().map(|item| item.key.as_str()).collect();
        zn_search::search::fts::index_items(db, &renamed)?;
        Ok((plan, report))
    }

    fn job_rename(
        db_path: String,
        keys: Vec<String>,
        new_name: Option<String>,
    ) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let titles: HashMap<String, String> = attachment_keys(&db, &keys)
            .into_iter()
            .filter_map(|key| {
                let rows = db.query_rows("SELECT title FROM items WHERE key = ?", &[SqlValue::Text(key.clone())]).ok()?;
                Some((key, rows.first()?.get_str("title")?.to_owned()))
            })
            .collect();
        let (plan, report) = rename_and_index(&db, &db_path, &keys, new_name.as_deref())?;
        let mut summary = FilesSummary::from_report(&report, false);
        let extra: Vec<String> = plan
            .skipped
            .iter()
            .map(|s| s.reason.clone())
            .filter(|reason| !summary.skipped.contains(reason))
            .collect();
        summary.skipped.extend(extra);
        let name = zn_db::files::storage::path_basename;
        summary.renamed = plan
            .items
            .iter()
            .filter(|item| {
                !report.failed.iter().any(|f| f.key == item.key) && !report.skipped.iter().any(|s| s.key == item.key)
            })
            .map(|item| RenamedFile {
                key: item.key.clone(),
                name: (name(&item.from).to_owned(), name(&item.to).to_owned()),
                title: titles.get(&item.key).cloned().zip(item.title.clone()),
            })
            .collect();
        Ok(summary)
    }

    fn job_organize(db_path: String, req: OrganizeRequest) -> CoreResult<FilesSummary> {
        let db = RusqliteBackend::open_existing(&db_path)?;
        let plan = plan_organize(&db, Some(&db_path), None, &req)?;
        if plan.items.is_empty() {
            return Ok(FilesSummary {
                skipped: plan.skipped.iter().map(|s| s.reason.clone()).collect(),
                online_only: plan.online_only,
                ..Default::default()
            });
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
            let (_, report) = rename_and_index(&db, &db_path, &keys, None)?;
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
                Ok(_) => cx.notify(),
                Err(e) => {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSaveFileSettingsErr).to_string(),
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
                Ok(_) => {
                    self.follow_linked_base_dir(cx);
                    cx.notify();
                }
                Err(e) => {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastSaveBaseDirErr).to_string(),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }

        /// Uses the base folder that the settings name now, and looks for the linked files again.
        fn follow_linked_base_dir(&mut self, cx: &mut Context<Self>) {
            let Some(db_file) = self.attachment_db_file().filter(|_| !self.is_demo) else {
                return;
            };
            let base = super::super::linked_files_base_dir(db_file);
            if self.attachments_base_dir == base {
                return;
            }
            self.attachments_base_dir = base;
            self.sync_linked_base_dir_to_plugins();
            self.attachment_files_revision += 1;
            let parents: Vec<String> = self.item_children.keys().cloned().collect();
            let children = super::super::load_children_for_parents(
                &*self.db,
                &self.db_path,
                &parents,
                self.attachments_base_dir.as_deref(),
            );
            for (parent, children) in children {
                self.set_item_children(&parent, children);
            }
            self.reload_all_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }

        /// Zinc's own folder for the files it stores, `None` for a library that is not a file.
        pub fn stored_files_dir(&self) -> Option<String> {
            let dir = zn_db::files::storage::own_storage_dir(self.attachment_db_file())?;
            // With the separators of this system: Windows Explorer does not open `C:/a\b`.
            let dir: std::path::PathBuf = std::path::Path::new(&dir).components().collect();
            Some(dir.to_string_lossy().into_owned())
        }

        /// Apply ZotMoov's settings preset to `dir` (linked files, auto-move, rename, tag).
        pub fn apply_zotmoov_files_preset(&mut self, dir: String, cx: &mut Context<Self>) {
            let db_file = self.attachment_db_file().map(str::to_owned);
            match zn_db::files::storage::apply_zotmoov_preset(db_file.as_deref(), &dir) {
                Ok(_) => {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastZotmoovApplied).to_string(),
                        Some(zn_i18n::tf(zn_i18n::MsgId::ToastZotmoovMoveDetail, &[("dir", zn_i18n::Arg::Ltr(&dir))])),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastZotmoovApplyErr).to_string(),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }

        /// The names that the files of a paper get with the settings in `view`.
        pub fn paper_names(&self, paper: &str, view: &StorageView) -> Option<PaperNames> {
            // Brings the citation key up to date, as the item pane does.
            self.bbt_key_info(paper);
            Some(PaperNames {
                key: paper.to_owned(),
                meta: meta_of_item(&*self.db, Some(paper), None).ok()?,
                undefined_str: view.undefined_str.clone(),
                strip_diacritics: view.strip_diacritics,
            })
        }

        /// The selected paper, or the paper of the selected note or file.
        pub fn selected_paper_key(&self) -> Option<&str> {
            let data = &self.selected_detail.as_ref()?.data;
            ["parentItem", "key"]
                .iter()
                .find_map(|field| data.get(*field).and_then(Value::as_str))
        }

        /// A paper of the open library by its key. A note, a file and a paper in the Trash give none.
        pub fn paper_by_key(&self, key: &str) -> Option<RelatedItem> {
            self.one_paper("AND key = ?2", &[SqlValue::Integer(self.library_id), SqlValue::Text(key.to_owned())])
        }

        /// The paper that was added last to the open library.
        pub fn newest_paper(&self) -> Option<RelatedItem> {
            self.one_paper("ORDER BY date_added DESC LIMIT 1", &[SqlValue::Integer(self.library_id)])
        }

        fn one_paper(&self, which: &str, values: &[SqlValue]) -> Option<RelatedItem> {
            let sql = format!(
                "SELECT key, item_type, title, creators_summary, year FROM items
                 WHERE library_id = ?1 AND deleted = 0
                   AND item_type NOT IN ('attachment', 'note', 'annotation') {which}"
            );
            let rows = self.db.query_rows(&sql, values).ok()?;
            let row = rows.first()?;
            let text = |name: &str| row.get_str(name).unwrap_or_default().to_owned();
            Some(RelatedItem {
                key: text("key"),
                item_type: text("item_type"),
                title: text("title"),
                creators_summary: text("creators_summary"),
                year: row.get_i64("year"),
            })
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
            // For a change that cannot be undone. A copy leaves the library as it is; a rename is recorded below.
            cannot_undo: Option<(zn_i18n::MsgId, Vec<String>)>,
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
                                state.attachment_files_revision += 1;
                                if let Some((label, keys)) = cannot_undo {
                                    state.record_cannot_undo(label, &keys);
                                }
                                state.record_file_renames(&summary.renamed);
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

        /// Undo gives the files their old names back.
        fn record_file_renames(&mut self, files: &[RenamedFile]) {
            let (Some(db_file), Some(RenamedFile { name: (before, after), .. })) =
                (self.attachment_db_file().map(str::to_owned), files.first())
            else {
                return;
            };
            let label = if files.len() == 1 {
                format!("Rename \"{before}\" to \"{after}\"")
            } else {
                format!("Rename {} files", files.len())
            };
            self.undo_stack.push(label, crate::undo::UndoAction::FileRename { db_file, files: files.to_vec() });
        }

        /// Ask for the linked files folder, then use it for new linked files.
        pub fn choose_linked_files_folder(&mut self, cx: &mut Context<Self>) {
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::StatePromptChooseLinkedFolder)),
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match rx.await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    _ => None,
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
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
                        Ok(_) => cx.notify(),
                        Err(e) => state.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastSaveFolderErr).to_string(),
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
                prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::StatePromptChooseBaseDir)),
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match rx.await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    _ => None,
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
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

        /// "Rename File from Metadata": the configured pattern, else creator, year, title. Of a paper, only the main file:
        /// its supplements would get the same name.
        pub fn rename_attachments_from_metadata(
            &mut self,
            keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToRenameFiles).to_string(), None, ToastKind::Error, cx);
                return;
            };
            let keys: Vec<String> = keys.iter().filter_map(|key| self.file_to_rename(key)).collect();
            self.run_attachment_job(
                "Renamed files".to_owned(),
                None,
                move || job_rename(db_path, keys, None),
                cx,
            );
        }

        /// "Rename File…": open the cross-platform in-app modal to ask for a new name.
        pub fn rename_attachment_file(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            if self.attachment_db_file().is_none() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToRenameFiles).to_string(), None, ToastKind::Error, cx);
                return;
            }
            let current_name = self
                .attachment_current_path(&keys)
                .unwrap_or_else(|| "file".to_owned());
            self.open_dialog = Some(ActiveDialog::RenameAttachmentFile { keys, current_name });
            cx.notify();
        }

        /// Execute a confirmed rename of one attachment file in place (called by the GPUI modal).
        pub fn execute_rename_attachment_file(
            &mut self,
            keys: Vec<String>,
            new_name: String,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let trimmed = new_name.trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToRenameFiles).to_string(), None, ToastKind::Error, cx);
                return;
            };
            self.run_attachment_job(
                "Renamed files".to_owned(),
                None,
                move || job_rename(db_path, keys, Some(trimmed)),
                cx,
            );
        }

        /// These keys, and the agent files of the papers among them.
        fn with_agent_files(&self, keys: &[String]) -> Vec<String> {
            let left_out = zn_db::files::zotmoov::agent_files_left_out(&*self.db, keys).unwrap_or_default();
            keys.iter().cloned().chain(left_out).collect()
        }

        fn open_move_confirm_dialog(
            &mut self,
            mut keys: Vec<String>,
            copy: bool,
            dir: String,
            include_agent_files: bool,
            cx: &mut Context<Self>,
        ) {
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToMoveFiles).to_string(), None, ToastKind::Error, cx);
                return;
            };
            let action = if copy {
                OrganizeAction::Copy
            } else {
                OrganizeAction::Move
            };
            let mut agent_files = None;
            let mut chosen = keys.clone();
            let all = self.with_agent_files(&keys);
            if attachment_keys(&*self.db, &keys).is_empty() {
                // The papers have no other files, so there is nothing to choose.
                keys.clone_from(&all);
                chosen = all;
            } else if all.len() > keys.len() {
                agent_files = Some(include_agent_files);
                if include_agent_files {
                    chosen = all;
                }
            }
            let request = OrganizeRequest {
                action,
                keys: chosen,
                dir: Some(dir),
                collection_key: None,
            };
            let title = if copy { "Copied files" } else { "Moved files" };
            match plan_organize(&*self.db, Some(&db_path), None, &request) {
                Ok(plan) => {
                    if plan.items.is_empty() && agent_files.is_none() {
                        let summary = FilesSummary {
                            skipped: plan.skipped.iter().map(|s| s.reason.clone()).collect(),
                            online_only: plan.online_only,
                            ..Default::default()
                        };
                        let notes = summary.notes();
                        let reason = if notes.is_empty() {
                            "nothing to do".to_owned()
                        } else {
                            notes.join(" ")
                        };
                        self.toast(title, Some(reason), ToastKind::Info, cx);
                        return;
                    }
                    let summary = format_organize_confirm_summary(action, &plan);
                    self.open_dialog = Some(ActiveDialog::ConfirmMoveAttachments {
                        keys,
                        target_dir: plan.target.dir,
                        is_copy: copy,
                        agent_files,
                        summary,
                    });
                    cx.notify();
                }
                Err(e) => {
                    self.toast(title, Some(e.to_string()), ToastKind::Error, cx);
                }
            }
        }

        /// The checkbox for the agent files in the dialogs of "Copy Files to Folder…" and "Move Files to Folder…".
        pub fn toggle_agent_files(&mut self, cx: &mut Context<Self>) {
            if let Some(ActiveDialog::ConfirmMoveAttachments {
                keys,
                target_dir,
                is_copy,
                agent_files: Some(ticked),
                ..
            }) = self.open_dialog.clone()
            {
                self.open_move_confirm_dialog(keys, is_copy, target_dir, !ticked, cx);
            }
        }

        /// Moves or copies the files as the open dialog says, and closes it.
        pub fn confirm_move_attachments(&mut self, cx: &mut Context<Self>) {
            if let Some(ActiveDialog::ConfirmMoveAttachments {
                keys,
                target_dir,
                is_copy,
                agent_files,
                ..
            }) = self.open_dialog.take()
            {
                let keys = if agent_files == Some(true) { self.with_agent_files(&keys) } else { keys };
                self.execute_move_attachment_files(keys, target_dir, is_copy, cx);
            }
        }

        /// "Move Files to Folder…" (or "Copy Files to Folder…"): choose folder if needed, then
        /// open the cross-platform in-app confirmation modal.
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
            if self.attachment_db_file().is_none() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToMoveFiles).to_string(), None, ToastKind::Error, cx);
                return;
            }
            if let Some(target_dir) = dir {
                self.open_move_confirm_dialog(keys, copy, target_dir, !copy, cx);
                return;
            }
            let start = self.attachment_storage().dir;
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(SharedString::from(
                    start
                        .as_deref()
                        .map(|d| format!("Choose the folder for the files (now {d})"))
                        .unwrap_or_else(|| "Choose the folder for the files".to_owned()),
                )),
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let chosen = match rx.await {
                    Ok(Ok(Some(paths))) => paths
                        .into_iter()
                        .next()
                        .map(|p| p.to_string_lossy().into_owned()),
                    _ => None,
                };
                let _ = this.update(cx, |state, cx| {
                    let Some(dir) = chosen else {
                        state.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastChooseFolderFirst).to_string(),
                            Some(zn_i18n::t(zn_i18n::MsgId::ToastFilesStorageSetsDefault).to_string().to_owned()),
                            ToastKind::Info,
                            cx,
                        );
                        return;
                    };
                    state.open_move_confirm_dialog(keys, copy, dir, !copy, cx);
                });
            })
            .detach();
        }

        fn execute_move_attachment_files(
            &mut self,
            keys: Vec<String>,
            target_dir: String,
            is_copy: bool,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToMoveFiles).to_string(), None, ToastKind::Error, cx);
                return;
            };
            let request = OrganizeRequest {
                action: if is_copy {
                    OrganizeAction::Copy
                } else {
                    OrganizeAction::Move
                },
                keys,
                dir: Some(target_dir),
                collection_key: None,
            };
            self.run_attachment_job(
                if is_copy {
                    "Copied files".into()
                } else {
                    "Moved files".into()
                },
                (!is_copy).then(|| (zn_i18n::MsgId::DialogA11yMoveFiles, request.keys.clone())),
                move || job_organize(db_path, request),
                cx,
            );
        }

        /// "Convert Linked Files to Stored Files": plan and open the cross-platform confirmation modal.
        pub fn convert_attachments_to_stored(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToConvertFiles).to_string(),
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            };
            let request = OrganizeRequest {
                action: OrganizeAction::ToStored,
                keys: keys.clone(),
                dir: None,
                collection_key: None,
            };
            match plan_organize(&*self.db, Some(&db_path), None, &request) {
                Ok(plan) => {
                    if plan.items.is_empty() {
                        let summary = FilesSummary {
                            skipped: plan.skipped.iter().map(|s| s.reason.clone()).collect(),
                            online_only: plan.online_only,
                            ..Default::default()
                        };
                        let notes = summary.notes();
                        let reason = if notes.is_empty() {
                            "nothing to do".to_owned()
                        } else {
                            notes.join(" ")
                        };
                        self.toast(zn_i18n::t(zn_i18n::MsgId::ToastConvertedFiles).to_string(), Some(reason), ToastKind::Info, cx);
                        return;
                    }
                    let summary = format_organize_confirm_summary(OrganizeAction::ToStored, &plan);
                    self.open_dialog = Some(ActiveDialog::ConfirmConvertToStored { keys, summary });
                    cx.notify();
                }
                Err(e) => {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastConvertedFiles).to_string(), Some(e.to_string()), ToastKind::Error, cx);
                }
            }
        }

        /// Execute a confirmed conversion of linked files to stored files (called by the GPUI modal).
        pub fn execute_convert_attachments_to_stored(
            &mut self,
            keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToConvertFiles).to_string(),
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
                Some((zn_i18n::MsgId::ItemMenuConvertLinkedToStored, request.keys.clone())),
                move || job_organize(db_path, request),
                cx,
            );
        }

        /// "Attach Newest File from Folder": add the newest file in the chosen folder.
        pub fn attach_newest_file(&mut self, parent_keys: Vec<String>, cx: &mut Context<Self>) {
            if !self.guard_writable(cx) {
                return;
            }
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToAttachFiles).to_string(), None, ToastKind::Error, cx);
                return;
            };
            self.run_attachment_job(
                "Attached files".to_owned(),
                Some((zn_i18n::MsgId::ItemPaneBtnAttachFile, parent_keys.clone())),
                move || job_attach_newest(db_path, parent_keys),
                cx,
            );
        }

        /// The file that "Show File" shows for `keys`: the first one that is on this computer.
        pub fn file_to_show(&self, keys: &[String]) -> Option<String> {
            let cfg = read_config(self.attachment_db_file());
            let z_base = zotero_base_pref(None);
            keys.iter().find_map(|key| {
                self.db
                    .query_rows(
                        "SELECT path FROM attachments WHERE item_key = ?",
                        &[zn_base::traits::SqlValue::Text(key.clone())],
                    )
                    .unwrap_or_default()
                    .first()
                    .and_then(|r| r.get_str("path"))
                    .and_then(|raw| zn_db::files::storage::resolve_stored_path(&cfg, z_base.as_deref(), Some(raw)))
                    .filter(|path| Path::new(path).exists())
                    .or_else(|| self.resolve_attachment_path_and_url(key).0)
                    .filter(|path| Path::new(path).exists())
            })
        }

        /// "Show File": open the folder that holds the attachment.
        pub fn show_attachment_file(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
            let keys = attachment_keys(&*self.db, &keys);
            if keys.is_empty() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastNoFileToShow).to_string(), None, ToastKind::Info, cx);
                return;
            }
            let Some(path) = self.file_to_show(&keys) else {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastAttachmentNoLocalFile).to_string(),
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            };
            match open_file_folder(&path) {
                Ok(()) => {}
                Err(e) => self.toast(zn_i18n::t(zn_i18n::MsgId::SettingsFilesOpenFolderErr).to_string(), Some(e), ToastKind::Error, cx),
            }
        }

        /// Rename or move files just added to `parent_keys`, when the settings ask for it.
        pub(crate) fn auto_organize_new_attachments(
            &mut self,
            parent_keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            self.auto_organize_keeping_title(parent_keys, None, cx);
        }

        /// The same for one attachment whose title the person typed: `typed` is its key and that title,
        /// which stays when the file gets another name.
        pub(crate) fn auto_organize_keeping_title(
            &mut self,
            parent_keys: Vec<String>,
            typed: Option<(String, String)>,
            cx: &mut Context<Self>,
        ) {
            let Some(db_path) = self.attachment_db_file().map(str::to_owned) else {
                return;
            };
            let view = self.attachment_storage();
            if !(view.rename || (view.auto && view.dir.is_some())) {
                return;
            }
            let job = cx.background_executor().spawn(async move {
                let summary = job_auto_organize(db_path.clone(), parent_keys)?;
                if let Some((key, title)) = typed {
                    let db = RusqliteBackend::open_existing(&db_path)?;
                    let patch = Map::from_iter([("title".to_owned(), Value::String(title))]);
                    patch_item(&db, &key, &patch)?;
                }
                CoreResult::Ok(summary)
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let _ = this.update(cx, |state, cx| {
                    let Ok(summary) = result else {
                        return;
                    };
                    if summary.done == 0 {
                        return;
                    }
                    state.attachment_files_revision += 1;
                    state.services.acknowledge_db_self_write();
                    state.reload_all_sync();
                    state.load_selected_detail_sync();
                    let notes = summary.notes();
                    state.toast(
                        zn_i18n::tf(zn_i18n::MsgId::ToastOrganizedFiles, &[("files", zn_i18n::Arg::Text(&files_label(summary.done)))]),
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
pub use native::{PaperNames, attachment_files_job, attachment_files_writable, attachment_storage_view};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use zn_base::traits::{SqlBackend as _, SqlValue};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::zotmoov::{OrganizeAction, OrganizeRequest, plan_organize};

    use super::{AttachmentFilesJob, attachment_files_job};

    fn make_temp_library(label: &str) -> (std::path::PathBuf, String) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zinc-att-parity-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let db_path = dir.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).expect("create temp sqlite db");
        let parent_json = serde_json::json!({
            "key": "PAR00001",
            "itemType": "journalArticle",
            "title": "Cross-platform attachment dialogs",
            "creators": [{"creatorType": "author", "firstName": "Grace", "lastName": "Hopper"}],
            "date": "2026-01-01"
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
             VALUES('PAR00001', 'journalArticle', 'Cross-platform attachment dialogs', 'Hopper', 2026, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            &[SqlValue::Text(parent_json.to_string())],
        )
        .expect("insert parent item");
        (dir, db_str)
    }

    fn seed_stored_attachment(dir: &Path, db_str: &str, key: &str, name: &str) -> std::path::PathBuf {
        let storage_dir = dir.join("storage").join(key);
        fs::create_dir_all(&storage_dir).expect("create storage dir");
        let file_path = storage_dir.join(name);
        fs::write(&file_path, b"%PDF-1.4 parity test payload").expect("write pdf");
        let db = RusqliteBackend::open_existing(db_str).expect("reopen db");
        let att_json = serde_json::json!({
            "key": key,
            "itemType": "attachment",
            "linkMode": "imported_file",
            "title": name
        });
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES(?, 'attachment', 'PAR00001', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(name.to_owned()),
                SqlValue::Text(att_json.to_string()),
            ],
        )
        .expect("insert attachment item");
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path)
             VALUES(?, 'imported_file', 'application/pdf', ?)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(file_path.to_string_lossy().into_owned()),
            ],
        )
        .expect("insert attachment row");
        file_path
    }

    #[test]
    fn the_search_finds_a_renamed_file_by_its_new_title() {
        let (dir, db_str) = make_temp_library("search");
        seed_stored_attachment(&dir, &db_str, "ATT00001", "download.pdf");
        let db = RusqliteBackend::open_existing(&db_str).expect("reopen db");
        // Only a file that lies directly in a collection is found by its own title.
        for sql in [
            "UPDATE items SET parent_key = NULL WHERE key = 'ATT00001'",
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00001', 'text', 'pdf', '2026-01-01')",
        ] {
            db.execute(sql, &[]).expect("prepare the file");
        }
        zn_search::search::fts::index_item(&db, "ATT00001").expect("index");
        let found = |word: &str| {
            let sql = "SELECT 1 FROM search WHERE search MATCH ?";
            db.query_rows(sql, &[SqlValue::Text(format!("title : {word}"))]).expect("search").len()
        };
        assert_eq!((found("download"), found("Smith")), (1, 0));

        let rename =
            AttachmentFilesJob::Rename { keys: vec!["ATT00001".to_owned()], new_name: Some("Smith 2020.pdf".to_owned()) };
        assert_eq!(attachment_files_job(&db_str, rename).expect("rename").done, 1);
        assert_eq!((found("download"), found("Smith")), (0, 1));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_move_and_convert_work_cross_platform_without_os_shell_dialogs() {
        let (dir, db_str) = make_temp_library("ops");
        let orig = seed_stored_attachment(&dir, &db_str, "ATT00001", "draft.pdf");

        // 1. Custom rename (previously blocked on non-Windows by PowerShell InputBox).
        let renamed_outcome = attachment_files_job(
            &db_str,
            AttachmentFilesJob::Rename {
                keys: vec!["PAR00001".to_owned()],
                new_name: Some("Hopper-2026-final.pdf".to_owned()),
            },
        )
        .expect("cross-platform rename must succeed");
        assert_eq!(renamed_outcome.done, 1);
        let renamed_path = orig.with_file_name("Hopper-2026-final.pdf");
        assert!(renamed_path.exists());
        assert!(!orig.exists());

        // 2. Plan & move to linked folder (previously blocked on non-Windows by PowerShell MessageBox).
        let linked_dir = dir.join("linked");
        fs::create_dir_all(&linked_dir).expect("create linked dir");
        let db = RusqliteBackend::open_existing(&db_str).expect("open db for plan");
        let move_req = OrganizeRequest {
            action: OrganizeAction::Move,
            keys: vec!["PAR00001".to_owned()],
            dir: Some(linked_dir.to_string_lossy().into_owned()),
            collection_key: None,
        };
        let move_plan = plan_organize(&db, Some(&db_str), None, &move_req).expect("plan move");
        assert_eq!(move_plan.count, 1);

        let move_outcome = attachment_files_job(
            &db_str,
            AttachmentFilesJob::Move {
                keys: vec!["PAR00001".to_owned()],
                copy: false,
                dir: Some(linked_dir.to_string_lossy().into_owned()),
                collection_key: None,
            },
        )
        .expect("cross-platform move must succeed");
        assert_eq!(move_outcome.done, 1);
        assert!(linked_dir.join("Hopper-2026-final.pdf").exists());
        assert!(!renamed_path.exists());

        // 3. Convert linked file back to stored file.
        let convert_outcome = attachment_files_job(
            &db_str,
            AttachmentFilesJob::ToStored {
                keys: vec!["PAR00001".to_owned()],
                collection_key: None,
            },
        )
        .expect("cross-platform convert to stored must succeed");
        assert_eq!(convert_outcome.done, 1);
        assert!(!linked_dir.join("Hopper-2026-final.pdf").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_stubs {
    use gpui::Context;

    use crate::types::ToastKind;

    use super::super::AppState;

    impl AppState {
        pub fn rename_attachments_from_metadata(
            &mut self,
            _keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastRenameLocalNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }

        pub fn execute_rename_attachment_file(
            &mut self,
            _keys: Vec<String>,
            _new_name: String,
            cx: &mut Context<Self>,
        ) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastRenameLocalNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }

        pub fn toggle_agent_files(&mut self, _: &mut Context<Self>) {}

        pub fn confirm_move_attachments(&mut self, cx: &mut Context<Self>) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastMoveLocalNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }

        pub fn convert_attachments_to_stored(
            &mut self,
            _keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastConvertLocalNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }

        pub fn execute_convert_attachments_to_stored(
            &mut self,
            _keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastConvertLocalNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
    }
}
