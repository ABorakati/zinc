//! "Attach File…": copy a file into the library, below an item.

use gpui::Context;

use super::AppState;
use crate::types::ToastKind;

#[cfg(target_arch = "wasm32")]
impl AppState {
    pub fn attach_stored_file(
        &mut self,
        _parent_key: String,
        _path: String,
        _title: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.toast(zn_i18n::t(zn_i18n::MsgId::ToastFileActionsNoBrowser).to_string(), None, ToastKind::Info, cx);
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::Path;

    use gpui::{AsyncApp, WeakEntity};
    use serde_json::{Map, Value};
    use zn_base::error::{CoreError, CoreResult};
    use zn_connector::additems::api::{AddFileEnv, AddFileRequest, add_file_with, check_new_file};
    use zn_db::db::items::patch_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    use super::*;
    use crate::backend::{drop_files::IMPORT_LOCK, fulltext_index};

    /// Returns the key and the title of the new attachment, and whether `title` differs from the file's name.
    fn store_file(
        db_path: &str,
        parent_key: String,
        path: String,
        title: Option<String>,
    ) -> CoreResult<(String, String, bool)> {
        let _import =
            IMPORT_LOCK.lock().map_err(|_| CoreError::Io("file import interrupted".into()))?;
        let db = RusqliteBackend::open_existing(db_path)?;
        let mut env = AddFileEnv::native(Some(db_path));
        if let Some(storage) = &mut env.storage_view {
            // As for a dropped file: `auto_organize_new_attachments` moves it afterwards, if the settings say so.
            storage.auto = false;
        }
        let request =
            AddFileRequest { path: Some(path), parent_key: Some(parent_key), ..Default::default() };
        let item = add_file_with(&db, &NativeFs, &request, None, &env)?;
        let text = |name: &str| item.data.get(name).and_then(Value::as_str).unwrap_or("").to_owned();
        let key = text("key");
        let mut shown = text("title");
        let mut typed = false;
        if let Some(title) = title.filter(|title| *title != shown) {
            let patch = Map::from_iter([("title".to_owned(), Value::String(title.clone()))]);
            // The file is in the library, so without the new title it keeps the name of the file.
            if patch_item(&db, &key, &patch).is_ok() {
                shown = title;
                typed = true;
            }
        }
        Ok((key, shown, typed))
    }

    impl AppState {
        /// Copy the file at `path` into the library, below `parent_key`. Returns whether the copy started.
        pub fn attach_stored_file(
            &mut self,
            parent_key: String,
            path: String,
            title: Option<String>,
            cx: &mut Context<Self>,
        ) -> bool {
            if !self.guard_writable(cx) {
                return false;
            }
            if self.db_path.is_empty() || self.db_path == ":memory:" {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastOpenLibToAddFiles).to_string(), None, ToastKind::Error, cx);
                return false;
            }
            if !Path::new(&path).is_file() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastNoFileAtPath).to_string(), Some(path), ToastKind::Error, cx);
                return false;
            }
            if let Err(e) = check_new_file(&*self.db, &parent_key, &path) {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ItemPaneErrAttachFile).to_string(), Some(e.to_string()), ToastKind::Error, cx);
                return false;
            }
            let db_path = self.db_path.clone();
            let index_path = db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                store_file(&db_path, parent_key, path, title)
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let shown = this.update(cx, |state, cx| {
                    if state.db_path != index_path {
                        return None;
                    }
                    match result {
                        Ok((key, title, typed)) => {
                            state.services.acknowledge_db_self_write();
                            state.record_cannot_undo(zn_i18n::MsgId::ItemPaneBtnAttachFile, std::slice::from_ref(&key));
                            state.items_changed([&key]);
                            state.reload_changed(cx);
                            let typed = typed.then(|| (key.clone(), title));
                            Some((key, typed, state.services.begin_db_self_write()))
                        }
                        Err(e) => {
                            state.toast(zn_i18n::t(zn_i18n::MsgId::ItemPaneErrAttachFile).to_string(), Some(e.to_string()), ToastKind::Error, cx);
                            None
                        }
                    }
                });
                let Ok(Some((key, typed, db_guard))) = shown else {
                    return;
                };
                // Reading the text of a long PDF takes a while. The file is moved only after that.
                let new_key = key.clone();
                let index_path_bg = index_path.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        if let Ok(db) = RusqliteBackend::open_existing(&index_path_bg) {
                            fulltext_index::index_attachment(&db, &index_path_bg, &new_key);
                        }
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    if state.db_path != index_path {
                        return;
                    }
                    state.services.acknowledge_db_self_write();
                    state.auto_organize_keeping_title(vec![key], typed, cx);
                });
            })
            .detach();
            true
        }
    }
}
