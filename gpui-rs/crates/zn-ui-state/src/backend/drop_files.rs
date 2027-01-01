//! Import files dropped from the desktop into the current library.

use std::path::PathBuf;
use std::sync::Mutex;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::Value;
use zn_base::error::{CoreError, CoreResult};
use zn_connector::additems::api::{AddFileEnv, AddFileRequest, add_file_with};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;

use crate::types::{LibraryView, ToastKind};

use super::AppState;
use super::fulltext_index;

// Use one import connection at a time even when multiple batches are dropped in quick succession.
pub(super) static IMPORT_LOCK: Mutex<()> = Mutex::new(());

const NOT_IN_THE_TRASH: &str = "Files cannot be added to the Trash.";

/// Where dropped files go.
enum DropTarget {
    /// New items of their own, in this collection if there is one.
    Library(Option<String>),
    /// Attachments of this item.
    Item(String),
}

#[derive(Default)]
struct DropResult {
    added: usize,
    folders: usize,
    failed: usize,
    /// Why the first file that Zinc could not add was refused.
    error: Option<String>,
    pdf_keys: Vec<String>,
    added_keys: Vec<String>,
}

fn import_files(
    db_path: &str,
    library_id: i64,
    target: DropTarget,
    paths: Vec<PathBuf>,
) -> CoreResult<DropResult> {
    let _import = IMPORT_LOCK
        .lock()
        .map_err(|_| CoreError::Io("file import interrupted".into()))?;
    let db = RusqliteBackend::open_existing(db_path)?;
    let mut env = AddFileEnv::native(Some(db_path));
    if let Some(storage) = &mut env.storage_view {
        // A drop stores a copy in the library, even when automatic file moves are enabled.
        storage.auto = false;
    }
    let (collection_key, parent_key) = match target {
        DropTarget::Library(collection) => (collection, None),
        DropTarget::Item(key) => (None, Some(key)),
    };
    // Reading the text of a long PDF takes a while: an attachment is listed first and read later.
    let index_now = parent_key.is_none();
    let mut request = AddFileRequest {
        library_id: Some(library_id),
        collection_key,
        parent_key,
        ..Default::default()
    };
    let mut result = DropResult::default();
    for path in paths {
        match path.metadata() {
            Ok(meta) if meta.is_dir() => {
                result.folders += 1;
                continue;
            }
            Ok(meta) if meta.is_file() => {}
            _ => {
                result.failed += 1;
                continue;
            }
        }
        let Some(path) = path.into_os_string().into_string().ok() else {
            result.failed += 1;
            continue;
        };
        request.path = Some(path);
        match add_file_with(&db, &NativeFs, &request, None, &env) {
            Ok(item) => {
                if index_now && let Some(key) = item.data.get("key").and_then(Value::as_str) {
                    fulltext_index::index_attachment(&db, db_path, key);
                }
                result.added += 1;
                if let Some(key) = item.data.get("key").and_then(Value::as_str) {
                    result.added_keys.push(key.to_owned());
                }
                if item.data.get("contentType").and_then(Value::as_str) == Some("application/pdf")
                    && let Some(key) = item.data.get("key").and_then(Value::as_str)
                {
                    result.pdf_keys.push(key.to_owned());
                }
            }
            Err(error) => {
                result.failed += 1;
                result.error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    Ok(result)
}

impl AppState {
    /// What happens to `count` files when they are dropped on the paper with this title.
    pub fn attach_files_label(&self, title: &str, count: usize) -> String {
        if self.is_active_library_readonly() {
            return self.read_only_message();
        }
        if self.view == LibraryView::Trash {
            return zn_i18n::t(zn_i18n::MsgId::StateDropNotItemInTrash).to_string();
        }
        let title = if title.trim().is_empty() { "(untitled)" } else { title.trim() };
        if count == 1 {
            zn_i18n::tf(
                zn_i18n::MsgId::StateDropAttachOne,
                &[("title", zn_i18n::Arg::Text(title))],
            )
        } else {
            zn_i18n::tp(
                zn_i18n::MsgId::StateDropAttachMany,
                count as i64,
                &[
                    ("count", zn_i18n::Arg::Int(count as i64)),
                    ("title", zn_i18n::Arg::Text(title)),
                ],
            )
        }
    }

    /// What happens to `count` files when they are dropped on the list, see `add_dropped_files`.
    pub fn add_files_label(&self, count: usize) -> String {
        if self.is_active_library_readonly() {
            return self.read_only_message();
        }
        if self.view == LibraryView::Trash {
            return zn_i18n::t(zn_i18n::MsgId::StateDropNotInTrash).to_string();
        }
        let collection = match &self.view {
            LibraryView::Collection(key) => self.collections.iter().find(|c| c.key == *key).map(|c| c.name.as_str()),
            _ => None,
        };
        let my_lib = zn_i18n::t(zn_i18n::MsgId::SidebarMyLibrary);
        let place = collection
            .or_else(|| self.libraries.iter().find(|l| l.id == self.library_id).map(|l| l.name.as_str()))
            .unwrap_or(my_lib.as_str());
        if count == 1 {
            zn_i18n::tf(
                zn_i18n::MsgId::StateDropAddNewOne,
                &[("place", zn_i18n::Arg::Text(place))],
            )
        } else {
            zn_i18n::tp(
                zn_i18n::MsgId::StateDropAddNewMany,
                count as i64,
                &[
                    ("count", zn_i18n::Arg::Int(count as i64)),
                    ("place", zn_i18n::Arg::Text(place)),
                ],
            )
        }
    }

    /// Copy dropped files into the library, then look up metadata for the new PDFs.
    pub fn add_dropped_files(
        &mut self,
        paths: Vec<PathBuf>,
        collection: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || !self.guard_writable(cx) {
            return;
        }
        // A collection in the sidebar takes files also while the Trash is open.
        if self.view == LibraryView::Trash && collection.is_none() {
            self.toast(NOT_IN_THE_TRASH, None, ToastKind::Error, cx);
            return;
        }
        if self.db_path.is_empty() || self.db_path == ":memory:" {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToAddFiles).to_string(), None, ToastKind::Error, cx);
            return;
        }

        let db_path = self.db_path.clone();
        let library_id = self.library_id;
        let job = cx.background_executor().spawn(async move {
            import_files(&db_path, library_id, DropTarget::Library(collection), paths)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |state, cx| {
                let Ok(result) = result else {
                    state.toast(zn_i18n::t(zn_i18n::MsgId::ToastAddFilesErr).to_string(), None, ToastKind::Error, cx);
                    return;
                };

                let mut notes = Vec::new();
                if result.folders > 0 {
                    notes.push("Folders are not supported.".to_owned());
                }
                if result.failed == 1 {
                    notes.push("1 file could not be added.".to_owned());
                } else if result.failed > 1 {
                    notes.push(format!("{} files could not be added.", result.failed));
                }
                let description = (!notes.is_empty()).then(|| notes.join(" "));
                let (title, kind) = match result.added {
                    0 if result.failed == 0 => ("No files added".to_owned(), ToastKind::Info),
                    0 => ("Could not add files".to_owned(), ToastKind::Error),
                    1 => ("Added 1 file".to_owned(), ToastKind::Success),
                    count => (format!("Added {count} files"), ToastKind::Success),
                };
                if result.added > 0 {
                    state.services.acknowledge_db_self_write();
                    state.record_cannot_undo(zn_i18n::MsgId::ToolbarAddItem, &[]);
                    state.items_changed(&result.added_keys);
                    state.reload_all_changed_sync();
                }
                state.toast(title, description, kind, cx);
                if !result.added_keys.is_empty() {
                    state.auto_organize_new_attachments(result.added_keys, cx);
                }
                if !result.pdf_keys.is_empty() {
                    state.retrieve_metadata_for_pdfs(result.pdf_keys, cx);
                }
            });
        })
        .detach();
    }

    /// Copy dropped files into the library as attachments of the item `parent_key`. They appear among its
    /// files, so a message is shown only when something was not attached.
    pub fn attach_dropped_files(&mut self, parent_key: String, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || !self.guard_writable(cx) {
            return;
        }
        if self.db_path.is_empty() || self.db_path == ":memory:" {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToAddFiles).to_string(), None, ToastKind::Error, cx);
            return;
        }

        let db_path = self.db_path.clone();
        let library_path = db_path.clone();
        let library_id = self.library_id;
        let db_guard = self.services.begin_db_self_write();
        let job = cx.background_executor().spawn(async move {
            let _db_guard = db_guard;
            import_files(&db_path, library_id, DropTarget::Item(parent_key), paths)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let attached = this.update(cx, |state, cx| {
                if state.db_path != library_path {
                    return None;
                }
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        state.toast(zn_i18n::t(zn_i18n::MsgId::ToastAttachFilesErr).to_string(), Some(error.to_string()), ToastKind::Error, cx);
                        return None;
                    }
                };
                if result.added > 0 {
                    state.services.acknowledge_db_self_write();
                    state.record_cannot_undo(zn_i18n::MsgId::ItemPaneBtnAttachFile, &[]);
                    state.items_changed(&result.added_keys);
                    state.reload_changed(cx);
                }
                match result.failed {
                    0 => {}
                    count => state.toast(
                        zn_i18n::tp(
                            zn_i18n::MsgId::ToastCouldNotAttachFiles,
                            count as i64,
                            &[("count", zn_i18n::Arg::Int(count as i64))],
                        ),
                        result.error,
                        ToastKind::Error,
                        cx,
                    ),
                }
                if result.folders > 0 {
                    state.toast(zn_i18n::t(zn_i18n::MsgId::ToastFoldersCannotAttach).to_string(), None, ToastKind::Info, cx);
                }
                (result.added > 0).then(|| (result.added_keys, state.services.begin_db_self_write()))
            });
            let Ok(Some((keys, db_guard))) = attached else {
                return;
            };
            let (new_keys, index_path) = (keys.clone(), library_path.clone());
            cx.background_executor()
                .spawn(async move {
                    let _db_guard = db_guard;
                    if let Ok(db) = RusqliteBackend::open_existing(&index_path) {
                        for key in &new_keys {
                            fulltext_index::index_attachment(&db, &index_path, key);
                        }
                    }
                })
                .await;
            // The files are moved only after they were read, if the settings say so.
            let _ = this.update(cx, |state, cx| {
                if state.db_path == library_path {
                    state.services.acknowledge_db_self_write();
                    state.auto_organize_new_attachments(keys, cx);
                }
            });
        })
        .detach();
    }
}
