//! Import files dropped from the desktop into the current library.

use std::path::PathBuf;
use std::sync::Mutex;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::Value;
use zn_base::error::{CoreError, CoreResult};
use zn_connector::additems::api::{AddFileEnv, AddFileRequest, add_file_with};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;

use crate::types::ToastKind;

use super::AppState;
use super::fulltext_index;

// Use one import connection at a time even when multiple batches are dropped in quick succession.
pub(super) static IMPORT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct DropResult {
    added: usize,
    folders: usize,
    failed: usize,
    pdf_keys: Vec<String>,
    added_keys: Vec<String>,
}

fn import_files(
    db_path: &str,
    library_id: i64,
    collection: Option<String>,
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
    let mut request = AddFileRequest {
        library_id: Some(library_id),
        collection_key: collection,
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
                if let Some(key) = item.data.get("key").and_then(Value::as_str) {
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
            Err(_) => result.failed += 1,
        }
    }
    Ok(result)
}

impl AppState {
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
        if self.db_path.is_empty() || self.db_path == ":memory:" {
            self.toast("Open a library to add files", None, ToastKind::Error, cx);
            return;
        }

        let db_path = self.db_path.clone();
        let library_id = self.library_id;
        let job = cx.background_executor().spawn(async move {
            import_files(&db_path, library_id, collection, paths)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = job.await;
            let _ = this.update(cx, |state, cx| {
                let Ok(result) = result else {
                    state.toast("Could not add files", None, ToastKind::Error, cx);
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
                    state.reload_all_sync();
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
}
