//! Copying items into another library: the drop on a library in the sidebar and the "Copy to…" dialog.

use gpui::Context;
use zn_connector::additems::copy_to_library::{CopyOptions, CopyTarget};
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
}

/// A library, or one of its collections `depth` levels down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPlace {
    pub target: CopyTarget,
    pub name: String,
    pub depth: usize,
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

    pub fn open_copy_dialog(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        let mut places = Vec::new();
        for library_id in self.copy_targets() {
            let target = CopyTarget { library_id, collection: None };
            places.push(CopyPlace { target, name: self.library_name(library_id), depth: 0 });
            let collections = list_collections_without_counts(&*self.db, library_id).unwrap_or_default();
            add_collections(&mut places, &collections, library_id, None, 1);
        }
        let prompt = CopyToPrompt { keys, places, selected: None, options: CopyOptions::default() };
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

    #[cfg(target_arch = "wasm32")]
    pub fn copy_items_to_library(&mut self, _: Vec<String>, _: CopyTarget, _: CopyOptions, _: &mut Context<Self>) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod job {
    use std::sync::PoisonError;

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::error::CoreResult;
    use zn_connector::additems::api::AddFileEnv;
    use zn_connector::additems::copy_to_library::{CopyOptions, CopyReport, CopyTarget, copy_items_with_fs};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;
    use zn_i18n::{Arg, MsgId};

    use super::AppState;
    use crate::backend::{drop_files::IMPORT_LOCK, fulltext_index};
    use crate::types::ToastKind;

    fn copy(db_path: &str, keys: &[String], target: &CopyTarget, options: CopyOptions) -> CoreResult<CopyReport> {
        let _import = IMPORT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let db = RusqliteBackend::open_existing(db_path)?;
        copy_items_with_fs(&db, &NativeFs, keys, target, options, &AddFileEnv::native(Some(db_path)))
    }

    /// What the message says besides the number of copies.
    fn details(report: &CopyReport, options: CopyOptions) -> Vec<String> {
        let new = report.keys.len() - report.existing;
        let mut lines: Vec<String> = [
            // With no new copy the title says it.
            (MsgId::CopyAlreadyThere, if new > 0 { report.existing } else { 0 }),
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
            if keys.is_empty() || !self.can_copy_to(target.library_id) {
                return;
            }
            let library = self.library_name(target.library_id);
            let library_path = self.db_path.clone();
            let db_path = library_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                copy(&db_path, &keys, &target, options)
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
                    let new = report.keys.len() - report.existing;
                    let (title, kind) = if !report.problems.is_empty() {
                        (zn_i18n::tf(MsgId::CopyFailed, &name), ToastKind::Error)
                    } else if new > 0 {
                        let args = [("count", Arg::Int(new as i64)), ("library", Arg::Text(&library))];
                        (zn_i18n::tp(MsgId::CopyDone, new as i64, &args), ToastKind::Success)
                    } else if report.existing > 0 {
                        (zn_i18n::tf(MsgId::CopyAllThere, &name), ToastKind::Info)
                    } else {
                        (zn_i18n::t(MsgId::CopyNothing).to_string(), ToastKind::Info)
                    };
                    let details = details(&report, options);
                    state.toast(title, (!details.is_empty()).then(|| details.join("\n")), kind, cx);
                    if !report.keys.is_empty() {
                        state.services.acknowledge_db_self_write();
                        state.reload_after_write(cx);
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
