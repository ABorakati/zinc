//! Copying items into another library: the drop on a library in the sidebar and the "Copy to…" dialog.

use gpui::Context;
use zn_connector::additems::copy_to_library::existing::{Keep, PartKind, Update};
use zn_connector::additems::copy_to_library::{CopyOptions, CopyTarget, options_for};
use zn_db::db::collections::{Collection, list_collections_without_counts};
use zn_db::db::libraries::USER_LIBRARY;
use zn_i18n::MsgId;

use super::add_items_full::{AddItemsDialog, AddItemsPrompt};
use super::{ActiveDialog, AppState};

/// "Copy to…": the items, the places they can go to, and what comes along.
#[derive(Debug, Clone)]
pub struct CopyToPrompt {
    pub keys: Vec<String>,
    pub places: Vec<CopyPlace>,
    pub selected: Option<usize>,
    pub options: CopyOptions,
    /// The choices to show: only for what the items have.
    pub offered: CopyOptions,
}

/// A library, or one of its collections `depth` levels down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPlace {
    pub target: CopyTarget,
    pub name: String,
    pub depth: usize,
}

/// Asked when copies exist already: merge or overwrite, and after "Merge" what to keep where the two differ.
#[derive(Debug, Clone)]
pub struct CopyExistsPrompt {
    pub keys: Vec<String>,
    pub target: CopyTarget,
    pub options: CopyOptions,
    /// The choices to show: only for what the items have.
    pub offered: CopyOptions,
    /// The names of the library with the copies and of the one with the originals.
    pub library: String,
    pub source: String,
    /// Filled in after "Merge".
    pub differences: Vec<CopyDifference>,
}

/// The paper, note or file on one side, with what it says and when it was changed last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySide {
    pub key: String,
    pub text: String,
    pub changed: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDifference {
    pub item: String,
    pub part: String,
    pub kind: PartKind,
    /// The title of the paper, when several papers are merged.
    pub paper: Option<String>,
    /// The name of the field or file. A note has none.
    pub label: String,
    /// The two sides: the copy and the original.
    pub existing: CopySide,
    pub new: CopySide,
    pub keep: Keep,
}

fn add_collections(places: &mut Vec<CopyPlace>, all: &[Collection], library_id: i64, parent: Option<&str>, depth: usize) {
    for collection in all.iter().filter(|c| c.parent_key.as_deref() == parent) {
        places.push(CopyPlace {
            target: CopyTarget { library_id, collection: Some(collection.key.clone()) },
            name: collection.name.clone(),
            depth,
        });
        add_collections(places, all, library_id, Some(&collection.key), depth + 1);
    }
}

impl AppState {
    /// Whether items of the open library can be copied into this one.
    pub fn can_copy_to(&self, library_id: i64) -> bool {
        // The browser edition cannot copy files.
        cfg!(not(target_arch = "wasm32"))
            && library_id != self.library_id
            && self.libraries.iter().any(|library| library.id == library_id && !library.removed)
            && !self.is_library_readonly(library_id)
    }

    fn library_name(&self, library_id: i64) -> String {
        if library_id == USER_LIBRARY {
            return zn_i18n::t(MsgId::SidebarMyLibrary).to_string();
        }
        self.libraries.iter().find(|library| library.id == library_id).map(|library| library.name.clone()).unwrap_or_default()
    }

    /// The libraries in the sidebar that items can be copied into.
    pub fn copy_targets(&self) -> Vec<i64> {
        let shown = std::iter::once(USER_LIBRARY).chain(self.shown_groups().map(|group| group.id));
        shown.filter(|&id| self.can_copy_to(id)).collect()
    }

    fn offered_options(&self, keys: &[String]) -> CopyOptions {
        options_for(&*self.db, keys).unwrap_or(CopyOptions { notes: true, agent_files: true })
    }

    pub fn open_copy_dialog(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        let mut places = Vec::new();
        for library_id in self.copy_targets() {
            let target = CopyTarget { library_id, collection: None };
            places.push(CopyPlace { target, name: self.library_name(library_id), depth: 0 });
            let collections = list_collections_without_counts(&*self.db, library_id).unwrap_or_default();
            add_collections(&mut places, &collections, library_id, None, 1);
        }
        let prompt = CopyToPrompt { offered: self.offered_options(&keys), keys, places, selected: None, options: CopyOptions::default() };
        self.open_dialog =
            Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyTo(prompt), rest: Vec::new() }));
        cx.notify();
    }

    /// Change what the "Copy to…" dialog shows.
    pub fn update_copy_dialog(&mut self, change: impl FnOnce(&mut CopyToPrompt), cx: &mut Context<Self>) {
        if let Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyTo(prompt), .. })) =
            &mut self.open_dialog
        {
            change(prompt);
            cx.notify();
        }
    }

    /// "Copy" in the dialog.
    pub fn confirm_copy_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyTo(prompt), .. })) =
            &self.open_dialog
        else {
            return;
        };
        let Some(place) = prompt.selected.and_then(|index| prompt.places.get(index)) else {
            return;
        };
        let (keys, target, options) = (prompt.keys.clone(), place.target.clone(), prompt.options);
        self.open_dialog = None;
        self.copy_items_to_library(keys, target, options, cx);
        cx.notify();
    }

    pub fn update_copy_exists_dialog(&mut self, change: impl FnOnce(&mut CopyExistsPrompt), cx: &mut Context<Self>) {
        if let Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyExists(prompt), .. })) =
            &mut self.open_dialog
        {
            change(prompt);
            cx.notify();
        }
    }

    /// The same side for every difference in the panel.
    pub fn keep_all_copies(&mut self, keep: Keep, cx: &mut Context<Self>) {
        self.update_copy_exists_dialog(|prompt| prompt.differences.iter_mut().for_each(|row| row.keep = keep), cx);
    }

    /// "Overwrite" and "Merge" in the dialog. "Merge" asks what to keep where the two differ.
    pub fn answer_copy_exists(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyExists(prompt), .. })) =
            &self.open_dialog
        else {
            return;
        };
        let prompt = prompt.clone();
        self.open_dialog = None;
        if overwrite {
            self.update_copies(prompt, Update::Overwrite, cx);
        } else {
            self.look_for_differences(prompt, false, cx);
        }
        cx.notify();
    }

    /// Show the paper, note or file of one side in its library. The panel waits meanwhile.
    pub fn show_copy_side(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(ActiveDialog::AddItems(AddItemsDialog { prompt: AddItemsPrompt::CopyExists(prompt), .. })) =
            &self.open_dialog
        else {
            return;
        };
        self.extra.waiting_copy_panel = Some((self.db_path.clone(), prompt.clone()));
        self.open_dialog = None;
        self.right_open = true;
        self.show_item(key, cx);
    }

    /// The panel that waits while the user looks at an entry. It belongs to one library file.
    pub fn waiting_copy_panel(&self) -> Option<&CopyExistsPrompt> {
        self.extra.waiting_copy_panel.as_ref().filter(|(path, _)| *path == self.db_path).map(|(_, prompt)| prompt)
    }

    /// Open the waiting panel again, with what differs now, or forget it.
    pub fn leave_copy_panel(&mut self, reopen: bool, cx: &mut Context<Self>) {
        let waiting = self.waiting_copy_panel().cloned();
        self.extra.waiting_copy_panel = None;
        if let Some(prompt) = waiting.filter(|_| reopen) {
            self.look_for_differences(prompt, true, cx);
        }
        cx.notify();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn copy_items_to_library(&mut self, _: Vec<String>, _: CopyTarget, _: CopyOptions, _: &mut Context<Self>) {}

    #[cfg(target_arch = "wasm32")]
    fn look_for_differences(&mut self, _: CopyExistsPrompt, _: bool, _: &mut Context<Self>) {}

    #[cfg(target_arch = "wasm32")]
    fn update_copies(&mut self, _: CopyExistsPrompt, _: Update, _: &mut Context<Self>) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod job {
    use std::collections::HashMap;
    use std::sync::PoisonError;

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::error::CoreResult;
    use zn_connector::additems::api::AddFileEnv;
    use zn_connector::additems::copy_to_library::existing::{
        Choice, Difference, Keep, PartKind, Side, Update, find_differences,
    };
    use zn_connector::additems::copy_to_library::{CopyOptions, CopyReport, CopyTarget, copy_items_with_fs};
    use zn_db::db::items::get_item_detail;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::{NativeFs, ms_to_iso_utc};
    use zn_i18n::{Arg, MsgId};

    use super::{AddItemsDialog, AddItemsPrompt, AppState, CopyDifference, CopyExistsPrompt, CopySide};
    use crate::backend::duplicates_merge::{field_label, value_text};
    use crate::backend::{drop_files::IMPORT_LOCK, fulltext_index};
    use crate::types::{ActiveDialog, ToastKind};

    /// Both texts from shortly before the first place where they differ.
    fn from_the_difference(one: &str, other: &str) -> (String, String) {
        let same = one.chars().zip(other.chars()).take_while(|(a, b)| a == b).count();
        let cut = |text: &str| match same.checked_sub(40) {
            Some(start) if start > 0 => format!("…{}", text.chars().skip(start).collect::<String>()),
            _ => text.to_owned(),
        };
        (cut(one), cut(other))
    }

    /// The text of one side, and when it was changed last. A file shows its size too.
    fn side(kind: PartKind, field: &str, side: &Side) -> (String, String) {
        let short = |iso: &str| iso.replace('T', " ").chars().take(16).collect::<String>();
        let text = match kind {
            PartKind::Note => zn_notes::note_plain_text_and_title(side.value.as_str().unwrap_or_default()).0,
            PartKind::Field | PartKind::File => value_text(field, Some(&side.value)),
        };
        let Some(file) = side.file.as_ref().and_then(|path| std::fs::metadata(path).ok()) else {
            return (text, short(&side.date_modified));
        };
        let changed = file.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        let changed = changed.map_or_else(|| side.date_modified.clone(), |time| ms_to_iso_utc(time.as_millis() as i64));
        (format!("{text} · {} KB", file.len().div_ceil(1024)), short(&changed))
    }

    fn row(found: &Difference, paper: Option<String>) -> CopyDifference {
        let (existing, new) = (side(found.kind, &found.part, &found.existing), side(found.kind, &found.part, &found.new));
        let texts = from_the_difference(&existing.0, &new.0);
        CopyDifference {
            item: found.item.clone(),
            part: found.part.clone(),
            kind: found.kind,
            paper,
            label: match found.kind {
                PartKind::Field => field_label(&found.part),
                PartKind::File => found.new.value.as_str().unwrap_or_default().to_owned(),
                PartKind::Note => String::new(),
            },
            existing: CopySide { key: found.existing.key.clone(), text: texts.0, changed: existing.1 },
            new: CopySide { key: found.new.key.clone(), text: texts.1, changed: new.1 },
            keep: Keep::Existing,
        }
    }

    fn differences(db_path: &str, prompt: &CopyExistsPrompt) -> CoreResult<Vec<CopyDifference>> {
        let db = RusqliteBackend::open_existing(db_path)?;
        let env = AddFileEnv::native(Some(db_path));
        let found = find_differences(&db, &NativeFs, &prompt.keys, prompt.target.library_id, prompt.options, &env)?;
        let mut rows = Vec::with_capacity(found.len());
        for difference in &found {
            let paper = if prompt.keys.len() > 1 { get_item_detail(&db, &difference.item)? } else { None };
            let title = paper.map(|paper| value_text("title", paper.data.get("title")));
            rows.push(row(difference, title.filter(|title| !title.is_empty())));
        }
        Ok(rows)
    }

    fn copy(
        db_path: &str,
        keys: &[String],
        target: &CopyTarget,
        options: CopyOptions,
        update: Option<&Update>,
    ) -> CoreResult<CopyReport> {
        let _import = IMPORT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let db = RusqliteBackend::open_existing(db_path)?;
        copy_items_with_fs(&db, &NativeFs, keys, target, options, update, &AddFileEnv::native(Some(db_path)))
    }

    /// What the message says besides the number of copies.
    fn details(report: &CopyReport, options: CopyOptions) -> Vec<String> {
        let mut lines: Vec<String> = [
            (MsgId::CopyPartsLeftOut, report.parts_left_out),
            (MsgId::CopyNotesLeftOut, report.notes_left_out),
            (MsgId::CopyAiNotesLeftOut, report.agent_files_left_out),
            (MsgId::CopyFilesNotAllowed, report.files_not_allowed),
            (MsgId::CopyFilesMissing, report.files_missing),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(text, count)| zn_i18n::tf(text, &[("count", Arg::Int(count as i64))]))
        .collect();
        if options == CopyOptions::default() && report.notes_left_out + report.agent_files_left_out > 0 {
            lines.push(zn_i18n::t(MsgId::CopyNotesHint).to_string());
        }
        lines.extend(report.problems.iter().cloned());
        lines
    }

    impl AppState {
        /// Copies items into another library. The originals stay where they are.
        pub fn copy_items_to_library(
            &mut self,
            keys: Vec<String>,
            target: CopyTarget,
            options: CopyOptions,
            cx: &mut Context<Self>,
        ) {
            if !keys.is_empty() && self.can_copy_to(target.library_id) {
                self.run_copy(keys, target, options, None, cx);
            }
        }

        pub(super) fn update_copies(&mut self, prompt: CopyExistsPrompt, update: Update, cx: &mut Context<Self>) {
            self.run_copy(prompt.keys, prompt.target, prompt.options, Some(update), cx);
        }

        /// Merges when the user has seen every difference, otherwise asks. With `only_ask` it never merges. A sync or another program may change
        /// something while the question is open, so they are compared again after each answer.
        pub(super) fn look_for_differences(&mut self, prompt: CopyExistsPrompt, only_ask: bool, cx: &mut Context<Self>) {
            let library_path = self.db_path.clone();
            let db_path = library_path.clone();
            let asked = prompt.clone();
            let job = cx.background_executor().spawn(async move { differences(&db_path, &asked) });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                this.update(cx, |state, cx| {
                    if state.db_path != library_path {
                        return;
                    }
                    match result {
                        Ok(mut found) => {
                            let seen: HashMap<_, _> =
                                prompt.differences.iter().map(|old| ((old.item.as_str(), old.part.as_str()), old)).collect();
                            let mut all_seen = true;
                            for row in &mut found {
                                let old = seen.get(&(row.item.as_str(), row.part.as_str())).copied();
                                row.keep = old.map_or(Keep::Existing, |old| old.keep);
                                if old != Some(&*row) {
                                    row.keep = Keep::Existing;
                                    all_seen = false;
                                }
                            }
                            if all_seen && !only_ask {
                                let choices = found.into_iter().map(|row| Choice { item: row.item, part: row.part, keep: row.keep });
                                state.update_copies(prompt, Update::Merge(choices.collect()), cx);
                                return;
                            }
                            if !seen.is_empty() && !only_ask {
                                state.toast(zn_i18n::t(MsgId::CopyChangedMeanwhile).to_string(), None, ToastKind::Info, cx);
                            }
                            state.ask_about_copies(CopyExistsPrompt { differences: found, ..prompt }, cx);
                        }
                        Err(error) => {
                            let title = zn_i18n::tf(MsgId::CopyFailed, &[("library", Arg::Text(&prompt.library))]);
                            state.toast(title, Some(crate::backend::core_error_message(&error)), ToastKind::Error, cx);
                        }
                    }
                })
                .ok();
            })
            .detach();
        }

        fn ask_about_copies(&mut self, prompt: CopyExistsPrompt, cx: &mut Context<Self>) {
            self.extra.waiting_copy_panel = None;
            let dialog = AddItemsDialog { prompt: AddItemsPrompt::CopyExists(prompt), rest: Vec::new() };
            self.open_dialog = Some(ActiveDialog::AddItems(dialog));
            cx.notify();
        }

        fn run_copy(
            &mut self,
            keys: Vec<String>,
            target: CopyTarget,
            options: CopyOptions,
            update: Option<Update>,
            cx: &mut Context<Self>,
        ) {
            let library = self.library_name(target.library_id);
            let source = self.library_name(self.library_id);
            let place = target.clone();
            let updating = update.is_some();
            let library_path = self.db_path.clone();
            let db_path = library_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                copy(&db_path, &keys, &target, options, update.as_ref())
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let files = this.update(cx, |state, cx| {
                    if state.db_path != library_path {
                        return None;
                    }
                    let name = [("library", Arg::Text(&library))];
                    let report = match result {
                        Ok(report) => report,
                        Err(error) => {
                            let title = zn_i18n::tf(MsgId::CopyFailed, &name);
                            state.toast(title, Some(crate::backend::core_error_message(&error)), ToastKind::Error, cx);
                            return None;
                        }
                    };
                    let (count, done) = if updating {
                        (report.updated, MsgId::CopyUpdated)
                    } else {
                        (report.copied, MsgId::CopyDone)
                    };
                    // Not while another dialog is open: then the message says that the copies are there.
                    let ask = !updating && !report.existing.is_empty() && state.open_dialog.is_none();
                    let (title, kind) = if !report.problems.is_empty() {
                        (zn_i18n::tf(MsgId::CopyFailed, &name), ToastKind::Error)
                    } else if count > 0 {
                        let args = [("count", Arg::Int(count as i64)), ("library", Arg::Text(&library))];
                        (zn_i18n::tp(done, count as i64, &args), ToastKind::Success)
                    } else if updating {
                        (zn_i18n::tf(MsgId::CopyNoChange, &name), ToastKind::Info)
                    } else if !report.existing.is_empty() {
                        (zn_i18n::tf(MsgId::CopyAllThere, &name), ToastKind::Info)
                    } else {
                        (zn_i18n::t(MsgId::CopyNothing).to_string(), ToastKind::Info)
                    };
                    let details = details(&report, options);
                    if !ask || count > 0 || !report.problems.is_empty() {
                        state.toast(title, (!details.is_empty()).then(|| details.join("\n")), kind, cx);
                    }
                    if !report.keys.is_empty() {
                        state.record_cannot_undo(MsgId::CopyToTitle, &report.keys);
                        state.services.acknowledge_db_self_write();
                        state.items_changed(&report.keys);
                        state.reload_changed(cx);
                    }
                    if ask {
                        let prompt = CopyExistsPrompt {
                            offered: state.offered_options(&report.existing),
                            keys: report.existing,
                            target: place,
                            options,
                            library,
                            source,
                            differences: Vec::new(),
                        };
                        state.ask_about_copies(prompt, cx);
                    }
                    (!report.files.is_empty()).then(|| (report.files, state.services.begin_db_self_write()))
                });
                let Ok(Some((files, db_guard))) = files else {
                    return;
                };
                let index_path = library_path.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        if let Ok(db) = RusqliteBackend::open_existing(&index_path) {
                            for key in &files {
                                fulltext_index::index_attachment(&db, &index_path, key);
                            }
                        }
                    })
                    .await;
                // The state is gone when the window was closed meanwhile.
                this.update(cx, |state, _| {
                    if state.db_path == library_path {
                        state.services.acknowledge_db_self_write();
                    }
                })
                .ok();
            })
            .detach();
        }
    }
}
