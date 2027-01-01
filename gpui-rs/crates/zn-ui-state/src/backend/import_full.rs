//! Full text and file import flow shared by the desktop import entry points.

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::Context;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::collections::{CreateCollectionOptions, add_items_to_collection, create_collection};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::items::{CreateItemOptions, create_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_io::decode::decode_text;
#[cfg(not(target_arch = "wasm32"))]
use zn_ops::{ImportDuplicatePolicy, ImportTextRequest, ImportTextResult, import_text_into_library};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::citavi::{CitaviImportOptions, CitaviImportReport, import_citavi};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::endnote::{EndnoteImportOptions, EndnoteImportReport, import_endnote};
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::mendeley::MendeleyImportResult;
#[cfg(not(target_arch = "wasm32"))]
use zn_sync::import::papers3::{Papers3ImportOptions, Papers3ImportReport, import_papers3};
#[cfg(not(target_arch = "wasm32"))]
use zn_wasm_runtime::TranslatorCatalog;

use crate::types::ToastKind;

use super::AppState;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum TextImportOutcome {
    Native(ImportTextResult),
    TranslatorFallback(usize),
}

#[cfg(not(target_arch = "wasm32"))]
fn format_mendeley_import_toast(report: &MendeleyImportResult) -> (String, String) {
    let mut parts = vec![
        format!("{} collection(s)", report.collections),
        format!("{} PDF/attachment(s)", report.attachments),
        format!("{} annotation(s)", report.annotations),
    ];
    if report.missing_files > 0 {
        parts.push(format!("{} missing file(s)", report.missing_files));
    }
    let mut detail = parts.join(" · ");
    if !report.errors.is_empty() {
        detail.push('\n');
        detail.push_str(&report.errors.join("\n"));
    }
    let title = if report.skipped > 0 {
        format!(
            "Imported {} item(s) from Mendeley ({} skipped)",
            report.created, report.skipped
        )
    } else {
        format!("Imported {} item(s) from Mendeley", report.created)
    };
    (title, detail)
}

#[cfg(not(target_arch = "wasm32"))]
fn format_endnote_import_toast(report: &EndnoteImportReport) -> (String, String) {
    let mut parts = vec![
        format!("{} collection(s)", report.collections),
        format!("{} PDF/attachment(s)", report.attachments),
    ];
    if report.notes > 0 {
        parts.push(format!("{} note(s)", report.notes));
    }
    if report.missing_files > 0 {
        parts.push(format!("{} missing file(s)", report.missing_files));
    }
    let mut detail = parts.join(" · ");
    if !report.errors.is_empty() {
        detail.push('\n');
        detail.push_str(&report.errors.join("\n"));
    }
    let title = if report.skipped > 0 {
        format!(
            "Imported {} item(s) from EndNote ({} skipped)",
            report.created, report.skipped
        )
    } else {
        format!("Imported {} item(s) from EndNote", report.created)
    };
    (title, detail)
}

#[cfg(not(target_arch = "wasm32"))]
fn format_citavi_import_toast(report: &CitaviImportReport) -> (String, String) {
    let mut parts = vec![
        format!("{} collection(s)", report.collections),
        format!("{} PDF/attachment(s)", report.attachments),
        format!("{} annotation(s)", report.annotations),
    ];
    if report.notes > 0 {
        parts.push(format!("{} note(s)", report.notes));
    }
    if report.missing_files > 0 {
        parts.push(format!("{} missing file(s)", report.missing_files));
    }
    let mut detail = parts.join(" · ");
    if !report.errors.is_empty() {
        detail.push('\n');
        detail.push_str(&report.errors.join("\n"));
    }
    let title = if report.skipped > 0 {
        format!(
            "Imported {} item(s) from Citavi ({} skipped)",
            report.created, report.skipped
        )
    } else {
        format!("Imported {} item(s) from Citavi", report.created)
    };
    (title, detail)
}

#[cfg(not(target_arch = "wasm32"))]
fn format_papers3_import_toast(report: &Papers3ImportReport) -> (String, String) {
    let mut parts = vec![
        format!("{} collection(s)", report.collections),
        format!("{} PDF/attachment(s)", report.attachments),
        format!("{} annotation(s)", report.annotations),
    ];
    if report.notes > 0 {
        parts.push(format!("{} note(s)", report.notes));
    }
    if report.missing_files > 0 {
        parts.push(format!("{} missing file(s)", report.missing_files));
    }
    let mut detail = parts.join(" · ");
    if !report.errors.is_empty() {
        detail.push('\n');
        detail.push_str(&report.errors.join("\n"));
    }
    let title = if report.skipped > 0 {
        format!(
            "Imported {} item(s) from Papers 3 ({} skipped)",
            report.created, report.skipped
        )
    } else {
        format!("Imported {} item(s) from Papers 3", report.created)
    };
    (title, detail)
}

#[cfg(not(target_arch = "wasm32"))]
fn format_text_import_toast(result: &ImportTextResult) -> (String, String) {
    let mut parts = vec![format!("{} collection(s)", result.collections)];
    if result.notes > 0 {
        parts.push(format!("{} note(s)", result.notes));
    }
    parts.push(format!("{} attachment(s)", result.attachments));
    let mut detail = parts.join(" · ");
    if !result.errors.is_empty() {
        detail.push('\n');
        detail.push_str(&result.errors.join("\n"));
    }
    let title = if result.skipped > 0 {
        format!(
            "Imported {} item(s), skipped {} duplicate(s)",
            result.created, result.skipped
        )
    } else {
        format!("Imported {} item(s)", result.created)
    };
    (title, detail)
}

#[cfg(not(target_arch = "wasm32"))]
fn try_translator_fallback_on_db(
    db: &dyn SqlBackend,
    translators: &TranslatorCatalog,
    library_id: i64,
    raw: &str,
    collection_name: Option<&str>,
) -> Option<Result<usize, String>> {
    let tr_res = translators.import_text(raw, None).ok()?;
    if tr_res.items.is_empty() {
        return None;
    }
    let mut keys = Vec::new();
    for item in tr_res.items {
        if let Value::Object(mut map) = item {
            if !map.contains_key("itemType") {
                if let Some(Value::Object(inner)) = map.get("data").cloned() {
                    map = inner;
                }
            }
            map.entry("itemType".to_owned())
                .or_insert_with(|| Value::String("journalArticle".into()));
            if let Ok(created) = create_item(db, &map, Some(library_id), CreateItemOptions::default())
                && let Some(key) = created.data.get("key").and_then(Value::as_str)
            {
                keys.push(key.to_owned());
            }
        }
    }
    if keys.is_empty() {
        return None;
    }
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    if let Err(error) = zn_search::search::fts::index_items(db, &refs) {
        eprintln!("Could not update search: {error}");
    }
    let filed = match collection_name {
        Some(name) => create_collection(
            db,
            name,
            None,
            Some(library_id),
            CreateCollectionOptions::default(),
        )
        .and_then(|collection| add_items_to_collection(db, &collection.key, &keys))
        .map_err(|error| {
            format!(
                "Imported {} item(s), but could not add them to \"{name}\": {error}",
                keys.len()
            )
        }),
        None => Ok(()),
    };
    Some(filed.map(|()| keys.len()))
}

#[cfg(not(target_arch = "wasm32"))]
fn run_text_import_on_db(
    db: &dyn SqlBackend,
    translators: &TranslatorCatalog,
    library_id: i64,
    text: String,
    base_path: Option<PathBuf>,
    format: &str,
    auto_tag: bool,
    auto_attach_pdfs: bool,
    import_duplicates: bool,
    collection_name: Option<String>,
) -> Result<TextImportOutcome, String> {
    let trimmed_fmt = format.trim();
    let format_opt = (!trimmed_fmt.is_empty() && !trimmed_fmt.eq_ignore_ascii_case("auto"))
        .then(|| trimmed_fmt.to_owned());
    let request = ImportTextRequest {
        text: text.clone(),
        format: format_opt,
        base_path,
        collection_key: None,
        library: None,
        collection_name: collection_name.clone(),
        auto_tag,
        auto_attach_pdfs,
        duplicate_policy: if import_duplicates {
            ImportDuplicatePolicy::Import
        } else {
            ImportDuplicatePolicy::Skip
        },
    };
    let fallback = || {
        try_translator_fallback_on_db(
            db,
            translators,
            library_id,
            &text,
            collection_name.as_deref(),
        )
    };
    match import_text_into_library(db, request) {
        Ok(result) => {
            if result.created == 0
                && result.skipped == 0
                && result.errors.is_empty()
                && let Some(count) = fallback()
            {
                return count.map(TextImportOutcome::TranslatorFallback);
            }
            Ok(TextImportOutcome::Native(result))
        }
        Err(error) => match fallback() {
            Some(count) => count.map(TextImportOutcome::TranslatorFallback),
            None => Err(error.to_string()),
        },
    }
}

impl AppState {
    #[cfg(not(target_arch = "wasm32"))]
    fn begin_async_import(&mut self, label: String, cx: &mut Context<Self>) -> Option<u64> {
        if self.import_in_progress {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastImportAlreadyRunning).to_string(), None, ToastKind::Info, cx);
            return None;
        }
        self.import_in_progress = true;
        let toast_id = self.upsert_toast(None, "Importing…", Some(label), ToastKind::Info, cx);
        Some(toast_id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_text_import_outcome(
        &mut self,
        outcome: Result<TextImportOutcome, String>,
        auto_attach_pdfs: bool,
        progress_toast: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(TextImportOutcome::Native(result)) => {
                if result.attachments > 0 {
                    self.queue_missing_file_index(cx);
                }
                if auto_attach_pdfs {
                    for key in &result.item_keys {
                        self.find_and_attach_pdf_quiet(key.clone(), cx);
                    }
                }
                let (title, detail) = format_text_import_toast(&result);
                let kind = if result.errors.is_empty() {
                    ToastKind::Success
                } else {
                    ToastKind::Info
                };
                if let Some(id) = progress_toast {
                    self.upsert_toast(Some(id), title, Some(detail), kind, cx);
                } else {
                    self.toast(title, Some(detail), kind, cx);
                }
            }
            Ok(TextImportOutcome::TranslatorFallback(count)) => {
                self.queue_missing_file_index(cx);
                let title = format!("Imported {count} item(s)");
                let detail = Some("Imported via translator fallback".to_owned());
                if let Some(id) = progress_toast {
                    self.upsert_toast(Some(id), title, detail, ToastKind::Success, cx);
                } else {
                    self.toast(title, detail, ToastKind::Success, cx);
                }
            }
            Err(error) => {
                if let Some(id) = progress_toast {
                    self.upsert_toast(Some(id), "Import failed", Some(error), ToastKind::Error, cx);
                } else {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastImportFailed).to_string(), Some(error), ToastKind::Error, cx);
                }
            }
        }
    }

    /// Imports a text format with the choices from the import dialog.
    pub fn import_from_path_with_options(
        &mut self,
        path: &str,
        format: &str,
        auto_tag: bool,
        auto_attach_pdfs: bool,
        import_duplicates: bool,
        cx: &mut Context<Self>,
    ) {
        let path = Path::new(path.trim());
        let is_database_ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("sqlite")
                    || ext.eq_ignore_ascii_case("db")
                    || ext.eq_ignore_ascii_case("enl")
                    || ext.eq_ignore_ascii_case("enlx")
                    || ext.eq_ignore_ascii_case("data")
                    || ext.eq_ignore_ascii_case("eni")
                    || ext.eq_ignore_ascii_case("ctv6")
                    || ext.eq_ignore_ascii_case("ctv5")
                    || ext.eq_ignore_ascii_case("ctv6bak")
                    || ext.eq_ignore_ascii_case("papers3")
                    || ext.eq_ignore_ascii_case("papersdb")
            });
        let explicitly_selected_database = matches!(
            format.to_ascii_lowercase().as_str(),
            "sqlite" | "zotero_sqlite" | "mendeley" | "endnote" | "citavi" | "papers3"
        );
        if is_database_ext || explicitly_selected_database {
            self.import_from_path(&path.to_string_lossy(), format, cx);
            return;
        }
        if !self.guard_writable(cx) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, format, auto_tag, auto_attach_pdfs, import_duplicates);
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastFilePathImportNoBrowser).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.import_text_file_with_options(
                path,
                format,
                auto_tag,
                auto_attach_pdfs,
                import_duplicates,
                cx,
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_text_file_with_options(
        &mut self,
        path: &Path,
        format: &str,
        auto_tag: bool,
        auto_attach_pdfs: bool,
        import_duplicates: bool,
        cx: &mut Context<Self>,
    ) {
        if self.async_ui_ops_ok() {
            let path_buf = path.to_path_buf();
            let Some(progress_toast) =
                self.begin_async_import(path_buf.display().to_string(), cx)
            else {
                return;
            };
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            let translators = self.translators.clone();
            let format_owned = format.to_owned();
            let db_guard = self.services.begin_db_self_write();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        let text = std::fs::read(&path_buf).map(decode_text).map_err(|error| {
                            format!("Could not read {}: {error}", path_buf.display())
                        })?;
                        let db = RusqliteBackend::open_existing(&db_path)
                            .map_err(|e| format!("Could not open library: {e}"))?;
                        let outcome = run_text_import_on_db(
                            &db,
                            &translators,
                            library_id,
                            text,
                            path_buf.parent().map(Path::to_path_buf),
                            &format_owned,
                            auto_tag,
                            auto_attach_pdfs,
                            import_duplicates,
                            None,
                        );
                        drop(db);
                        outcome
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.import_in_progress = false;
                    if res.is_ok() {
                        st.reload_all_async(cx);
                    }
                    st.finish_text_import_outcome(
                        res,
                        auto_attach_pdfs,
                        Some(progress_toast),
                        cx,
                    );
                });
            })
            .detach();
            return;
        }
        let text = match std::fs::read(path).map(decode_text) {
            Ok(text) => text,
            Err(error) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastReadFileErr).to_string(),
                    Some(format!("{}: {error}", path.display())),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        };
        self.import_text_with_options(
            text,
            path.parent(),
            format,
            auto_tag,
            auto_attach_pdfs,
            import_duplicates,
            None,
            cx,
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run_mendeley_import_sync(
        &mut self,
        path: &Path,
    ) -> Result<MendeleyImportResult, String> {
        let db_file = (!self.is_demo
            && !self.db_path.trim().is_empty()
            && self.db_path != ":memory:")
            .then_some(self.db_path.as_str());
        let opts = zn_sync::import::mendeley::MendeleyImportOptions {
            path: path.to_string_lossy().into_owned(),
            collection_name: None,
            collection_key: None,
            link_files: false,
        };
        let report = zn_sync::import::mendeley::import_mendeley(&*self.db, db_file, None, &opts)
            .map_err(|e| e.to_string())?;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
        self.reload_all_sync();
        self.load_selected_detail_sync();
        Ok(report)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_db_import_job<F>(
        &mut self,
        label: String,
        err_title: &'static str,
        cx: &mut Context<Self>,
        work: F,
    ) where
        F: FnOnce(&RusqliteBackend, &str) -> Result<(String, String, bool), String>
            + Send
            + 'static,
    {
        let Some(progress_toast) = self.begin_async_import(label, cx) else {
            return;
        };
        let db_path = self.db_path.clone();
        let db_guard = self.services.begin_db_self_write();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _db_guard = db_guard;
                    let db = RusqliteBackend::open_existing(&db_path)
                        .map_err(|e| format!("Could not open library: {e}"))?;
                    let outcome = work(&db, &db_path);
                    drop(db);
                    outcome
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.import_in_progress = false;
                match res {
                    Ok((title, detail, clean)) => {
                        st.reload_all_async(cx);
                        st.queue_missing_file_index(cx);
                        st.upsert_toast(
                            Some(progress_toast),
                            title,
                            Some(detail),
                            if clean {
                                ToastKind::Success
                            } else {
                                ToastKind::Info
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        st.upsert_toast(
                            Some(progress_toast),
                            err_title,
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_mendeley_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.async_ui_ops_ok() {
            let path_str = path.to_string_lossy().into_owned();
            let label = path.display().to_string();
            self.spawn_db_import_job(label, "Mendeley Desktop import failed", cx, move |db, db_path| {
                let opts = zn_sync::import::mendeley::MendeleyImportOptions {
                    path: path_str,
                    collection_name: None,
                    collection_key: None,
                    link_files: false,
                };
                let report =
                    zn_sync::import::mendeley::import_mendeley(db, Some(db_path), None, &opts)
                        .map_err(|e| e.to_string())?;
                let (title, detail) = format_mendeley_import_toast(&report);
                Ok((title, detail, report.errors.is_empty()))
            });
            return Ok(());
        }
        let report = self.run_mendeley_import_sync(path)?;
        self.queue_missing_file_index(cx);
        let (title, detail) = format_mendeley_import_toast(&report);
        self.toast(
            title,
            Some(detail),
            if report.errors.is_empty() {
                ToastKind::Success
            } else {
                ToastKind::Info
            },
            cx,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn active_target_db_file(&self) -> Option<String> {
        (!self.is_demo && !self.db_path.trim().is_empty() && self.db_path != ":memory:")
            .then(|| self.db_path.clone())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_endnote_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.async_ui_ops_ok() {
            let path_buf = path.to_path_buf();
            let label = path_buf.display().to_string();
            self.spawn_db_import_job(label, "EndNote library import failed", cx, move |db, db_path| {
                let opts = EndnoteImportOptions {
                    db_file: Some(db_path.to_owned()),
                    ..Default::default()
                };
                let report = import_endnote(db, &path_buf, &opts).map_err(|e| e.to_string())?;
                let (title, detail) = format_endnote_import_toast(&report);
                Ok((title, detail, report.errors.is_empty()))
            });
            return Ok(());
        }
        let opts = EndnoteImportOptions {
            db_file: self.active_target_db_file(),
            ..Default::default()
        };
        let report = import_endnote(&*self.db, path, &opts).map_err(|e| e.to_string())?;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.queue_missing_file_index(cx);
        let (title, detail) = format_endnote_import_toast(&report);
        self.toast(
            title,
            Some(detail),
            if report.errors.is_empty() {
                ToastKind::Success
            } else {
                ToastKind::Info
            },
            cx,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_citavi_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.async_ui_ops_ok() {
            let path_buf = path.to_path_buf();
            let label = path_buf.display().to_string();
            self.spawn_db_import_job(label, "Citavi project import failed", cx, move |db, db_path| {
                let opts = CitaviImportOptions {
                    target_db_file: Some(db_path.to_owned()),
                    ..Default::default()
                };
                let report = import_citavi(db, &path_buf, &opts).map_err(|e| e.to_string())?;
                let (title, detail) = format_citavi_import_toast(&report);
                Ok((title, detail, report.errors.is_empty()))
            });
            return Ok(());
        }
        let opts = CitaviImportOptions {
            target_db_file: self.active_target_db_file(),
            ..Default::default()
        };
        let report = import_citavi(&*self.db, path, &opts).map_err(|e| e.to_string())?;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.queue_missing_file_index(cx);
        let (title, detail) = format_citavi_import_toast(&report);
        self.toast(
            title,
            Some(detail),
            if report.errors.is_empty() {
                ToastKind::Success
            } else {
                ToastKind::Info
            },
            cx,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_papers3_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.async_ui_ops_ok() {
            let path_buf = path.to_path_buf();
            let label = path_buf.display().to_string();
            self.spawn_db_import_job(label, "Papers 3 library import failed", cx, move |db, db_path| {
                let opts = Papers3ImportOptions {
                    target_db_file: Some(db_path.to_owned()),
                    ..Default::default()
                };
                let report = import_papers3(db, &path_buf, &opts).map_err(|e| e.to_string())?;
                let (title, detail) = format_papers3_import_toast(&report);
                Ok((title, detail, report.errors.is_empty()))
            });
            return Ok(());
        }
        let opts = Papers3ImportOptions {
            target_db_file: self.active_target_db_file(),
            ..Default::default()
        };
        let report = import_papers3(&*self.db, path, &opts).map_err(|e| e.to_string())?;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.queue_missing_file_index(cx);
        let (title, detail) = format_papers3_import_toast(&report);
        self.toast(
            title,
            Some(detail),
            if report.errors.is_empty() {
                ToastKind::Success
            } else {
                ToastKind::Info
            },
            cx,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_zotero_sqlite_path(
        &mut self,
        path: &Path,
        allow_mendeley_fallback: bool,
        cx: &mut Context<Self>,
    ) {
        if self.async_ui_ops_ok() {
            let path_buf = path.to_path_buf();
            let label = path_buf.display().to_string();
            self.spawn_db_import_job(
                label,
                "Zotero library import failed",
                cx,
                move |db, db_path| match zn_services::import_zotero_sqlite(&path_buf, db) {
                    Ok(summary) => Ok((
                        zn_i18n::tf(zn_i18n::MsgId::ToastImportedZoteroItems, &[("count", zn_i18n::Arg::Int(summary.items as i64))]),
                        format!("{} collections", summary.collections),
                        true,
                    )),
                    Err(zot_err) => {
                        if allow_mendeley_fallback {
                            let opts = zn_sync::import::mendeley::MendeleyImportOptions {
                                path: path_buf.to_string_lossy().into_owned(),
                                collection_name: None,
                                collection_key: None,
                                link_files: false,
                            };
                            if let Ok(report) = zn_sync::import::mendeley::import_mendeley(
                                db,
                                Some(db_path),
                                None,
                                &opts,
                            ) {
                                let (title, detail) = format_mendeley_import_toast(&report);
                                return Ok((title, detail, report.errors.is_empty()));
                            }
                        }
                        Err(zot_err.to_string())
                    }
                },
            );
            return;
        }
        match zn_services::import_zotero_sqlite(path, &*self.db) {
            Ok(summary) => {
                self.queue_missing_file_index(cx);
                self.services.acknowledge_db_self_write();
                self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
                self.reload_all_sync();
                self.load_selected_detail_sync();
                self.toast(
                    zn_i18n::tf(zn_i18n::MsgId::ToastImportedZoteroItems, &[("count", zn_i18n::Arg::Int(summary.items as i64))]),
                    Some(zn_i18n::tf(zn_i18n::MsgId::ToastImportedCollectionsCount, &[("count", zn_i18n::Arg::Int(summary.collections as i64))])),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(zot_err) => {
                if allow_mendeley_fallback && self.import_mendeley_path(path, cx).is_ok() {
                    return;
                }
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastZoteroImportFailed).to_string(),
                    Some(zot_err.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run_text_import_sync(
        &mut self,
        text: String,
        base_path: Option<&Path>,
        format: &str,
        auto_tag: bool,
        auto_attach_pdfs: bool,
        import_duplicates: bool,
        collection_name: Option<String>,
    ) -> Result<TextImportOutcome, String> {
        let outcome = run_text_import_on_db(
            &*self.db,
            &self.translators,
            self.library_id,
            text,
            base_path.map(Path::to_path_buf),
            format,
            auto_tag,
            auto_attach_pdfs,
            import_duplicates,
            collection_name,
        )?;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::DialogImportTitle, &[]);
        self.reload_all_sync();
        self.load_selected_detail_sync();
        Ok(outcome)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn import_text_with_options(
        &mut self,
        text: String,
        base_path: Option<&Path>,
        format: &str,
        auto_tag: bool,
        auto_attach_pdfs: bool,
        import_duplicates: bool,
        collection_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.async_ui_ops_ok() {
            let label = base_path
                .map(|p| p.display().to_string())
                .or_else(|| collection_name.clone())
                .unwrap_or_else(|| "Reference data".to_owned());
            let Some(progress_toast) = self.begin_async_import(label, cx) else {
                return;
            };
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            let translators = self.translators.clone();
            let base_buf = base_path.map(Path::to_path_buf);
            let format_owned = format.to_owned();
            let db_guard = self.services.begin_db_self_write();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        let db = RusqliteBackend::open_existing(&db_path)
                            .map_err(|e| format!("Could not open library: {e}"))?;
                        let outcome = run_text_import_on_db(
                            &db,
                            &translators,
                            library_id,
                            text,
                            base_buf,
                            &format_owned,
                            auto_tag,
                            auto_attach_pdfs,
                            import_duplicates,
                            collection_name,
                        );
                        drop(db);
                        outcome
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.import_in_progress = false;
                    if res.is_ok() {
                        st.reload_all_async(cx);
                    }
                    st.finish_text_import_outcome(res, auto_attach_pdfs, Some(progress_toast), cx);
                });
            })
            .detach();
            return;
        }
        let outcome = self.run_text_import_sync(
            text,
            base_path,
            format,
            auto_tag,
            auto_attach_pdfs,
            import_duplicates,
            collection_name,
        );
        self.finish_text_import_outcome(outcome, auto_attach_pdfs, None, cx);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zn_base::traits::{SqlBackend, SqlValue};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn text_import_preserves_notes_nested_collections_and_skips_doi_duplicates() {
        let tmp = TempDir::new("zn-state-text-imp");
        let db_path = tmp.0.join("library.sqlite");
        let mut state =
            AppState::open(Some(db_path.to_string_lossy().into_owned()), false).unwrap();
        let initial_items = state.items.len();

        let rdf = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF
 xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
 xmlns:z="http://www.zotero.org/namespaces/export#"
 xmlns:dc="http://purl.org/dc/elements/1.1/"
 xmlns:dcterms="http://purl.org/dc/terms/"
 xmlns:bib="http://purl.org/net/biblio#"
 xmlns:foaf="http://xmlns.com/foaf/0.1/">
  <bib:Article rdf:about="#item_1">
    <z:itemType>journalArticle</z:itemType>
    <dc:title>Import Wiring Preservation Study</dc:title>
    <dc:identifier>DOI 10.1000/zinc.wiring.1</dc:identifier>
    <dc:date>2025</dc:date>
    <dcterms:isReferencedBy rdf:resource="#note_1"/>
  </bib:Article>
  <bib:Memo rdf:about="#note_1">
    <rdf:value>&lt;p&gt;Critical child note from RDF&lt;/p&gt;</rdf:value>
  </bib:Memo>
  <z:Collection rdf:about="#col_root">
    <dc:title>Root Imported Folder</dc:title>
    <dcterms:hasPart rdf:resource="#col_child"/>
  </z:Collection>
  <z:Collection rdf:about="#col_child">
    <dc:title>Nested Subfolder</dc:title>
    <dcterms:hasPart rdf:resource="#item_1"/>
  </z:Collection>
</rdf:RDF>"##;

        let first = state
            .run_text_import_sync(rdf.to_owned(), Some(&tmp.0), "rdf", true, false, false, None)
            .expect("first RDF import succeeds");
        let TextImportOutcome::Native(res1) = first else {
            panic!("expected native import outcome");
        };
        assert_eq!(res1.created, 1);
        assert_eq!(res1.skipped, 0);
        assert_eq!(res1.notes, 1);
        assert_eq!(res1.collections, 2);
        assert_eq!(state.items.len(), initial_items + 1);
        assert!(
            state
                .collections
                .iter()
                .any(|c| c.name == "Root Imported Folder")
        );
        assert!(
            state
                .collections
                .iter()
                .any(|c| c.name == "Nested Subfolder")
        );

        let item_key = &res1.item_keys[0];
        let notes = state
            .db
            .query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
                &[SqlValue::Text(item_key.clone())],
            )
            .unwrap();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0]
                .get_str("data")
                .unwrap()
                .contains("Critical child note from RDF")
        );

        let (title, detail) = format_text_import_toast(&res1);
        assert_eq!(title, "Imported 1 item(s)");
        assert!(detail.contains("2 collection(s)"));
        assert!(detail.contains("1 note(s)"));

        // Re-importing the exact same DOI must skip it as a duplicate
        let second = state
            .run_text_import_sync(rdf.to_owned(), Some(&tmp.0), "auto", true, false, false, None)
            .expect("duplicate import succeeds");
        let TextImportOutcome::Native(res2) = second else {
            panic!("expected native import outcome");
        };
        assert_eq!(res2.created, 0);
        assert_eq!(res2.skipped, 1);
        assert_eq!(state.items.len(), initial_items + 1);
    }

    #[test]
    fn text_without_a_file_is_imported_into_the_named_collection() {
        let tmp = TempDir::new("zn-state-clipboard-imp");
        let db_path = tmp.0.join("library.sqlite");
        let mut state =
            AppState::open(Some(db_path.to_string_lossy().into_owned()), false).unwrap();
        let bib = "@article{doe, title={Named Collection Paper}, author={Doe, Jane}, year={2024}}";
        state
            .run_text_import_sync(
                bib.to_owned(),
                None,
                "auto",
                false,
                false,
                false,
                Some("Clipboard import 2026-01-02".to_owned()),
            )
            .expect("import succeeds");
        let rows = state
            .db
            .query_rows(
                "SELECT c.name AS name FROM collections c
                 JOIN collection_items ci ON ci.collection_key = c.key
                 JOIN items i ON i.key = ci.item_key WHERE i.title = 'Named Collection Paper'",
                &[],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_str("name"), Some("Clipboard import 2026-01-02"));
    }

    #[test]
    fn mendeley_import_via_zn_sync_imports_pdfs_annotations_and_refreshes_state() {
        let tmp = TempDir::new("zn-state-mendeley");
        let db_path = tmp.0.join("library.sqlite");
        let mut state =
            AppState::open(Some(db_path.to_string_lossy().into_owned()), false).unwrap();

        let m_dir = tmp.0.join("mendeley");
        let dl_dir = m_dir.join("Downloaded");
        std::fs::create_dir_all(&dl_dir).unwrap();
        let pdf = dl_dir.join("study.pdf");
        std::fs::write(&pdf, b"%PDF-1.4 mendeley").unwrap();

        let m_db_path = m_dir.join("alice@www.mendeley.com.sqlite");
        {
            let m = RusqliteBackend::open_file(&m_db_path.to_string_lossy()).unwrap();
            m.execute_batch(
                "BEGIN;
                 CREATE TABLE Documents (
                     id INTEGER PRIMARY KEY, uuid TEXT, type TEXT, title TEXT, abstract TEXT,
                     year TEXT, month TEXT, day TEXT, publication TEXT, volume TEXT, issue TEXT, pages TEXT,
                     doi TEXT, isbn TEXT, issn TEXT, publisher TEXT, city TEXT, country TEXT, note TEXT,
                     added TEXT, modified TEXT, inTrash TEXT, favourite TEXT, citationKey TEXT, pmid TEXT
                 );
                 CREATE TABLE DocumentContributors (documentId INTEGER, contribution TEXT, firstNames TEXT, lastName TEXT);
                 CREATE TABLE DocumentTags (documentId INTEGER, tag TEXT);
                 CREATE TABLE DocumentKeywords (documentId INTEGER, keyword TEXT);
                 CREATE TABLE DocumentFolders (documentId INTEGER, folderId INTEGER);
                 CREATE TABLE Folders (id INTEGER PRIMARY KEY, name TEXT, parentId INTEGER, groupId INTEGER);
                 CREATE TABLE DocumentFiles (documentId INTEGER, hash TEXT);
                 CREATE TABLE Files (hash TEXT, localUrl TEXT);
                 CREATE TABLE FileHighlights (id INTEGER PRIMARY KEY, author TEXT, uuid TEXT, documentId INTEGER, fileHash TEXT, createdTime TEXT, unlinked TEXT, color TEXT);
                 CREATE TABLE FileHighlightRects (id INTEGER PRIMARY KEY, highlightId INTEGER, page INTEGER, x1 REAL, y1 REAL, x2 REAL, y2 REAL);
                 CREATE TABLE FileNotes (id INTEGER PRIMARY KEY, author TEXT, uuid TEXT, documentId INTEGER, fileHash TEXT, page INTEGER, x REAL, y REAL, note TEXT, createdTime TEXT, color TEXT, unlinked TEXT);
                 INSERT INTO Documents VALUES (1, '{DDDDDDDD-1111-2222-3333-444444444444}', 'JournalArticle', 'Mendeley Highlighted Paper', 'Abstract text', '2023', '5', '1', 'BMJ', '381', '', '1-10', '10.1136/bmj.1', NULL, NULL, 'BMJ', 'London', 'UK', '<p>Doc note</p>', '1682899200', '1682899200', 'false', 'true', 'alice2023', '');
                 INSERT INTO DocumentContributors VALUES (1, 'DocumentAuthor', 'Alice', 'Nguyen');
                 INSERT INTO DocumentTags VALUES (1, 'clinical');
                 INSERT INTO Folders VALUES (5, 'Mendeley Folder', -1, 0);
                 INSERT INTO DocumentFolders VALUES (1, 5);
                 INSERT INTO FileHighlights VALUES (1, 'Alice Nguyen', 'hl-uuid', 1, 'pdfhash', '2023-05-02T08:00:00Z', 'false', '#ffd400');
                 INSERT INTO FileHighlightRects VALUES (1, 1, 1, 50.0, 500.0, 220.0, 514.0);
                 INSERT INTO FileNotes VALUES (1, 'Alice Nguyen', 'fn-uuid', 1, 'pdfhash', 1, 80.0, 480.0, 'Sticky reminder', '2023-05-02T08:05:00Z', 'green', 'false');
                 COMMIT;",
            )
            .unwrap();
            let norm = pdf.to_string_lossy().replace('\\', "/");
            let file_url = if norm.starts_with('/') {
                format!("file://{norm}")
            } else {
                format!("file:///{norm}")
            };
            m.execute(
                "INSERT INTO Files VALUES ('pdfhash', ?)",
                &[SqlValue::Text(file_url)],
            )
            .unwrap();
            m.execute("INSERT INTO DocumentFiles VALUES (1, 'pdfhash')", &[])
                .unwrap();
        }

        let report = state
            .run_mendeley_import_sync(&m_db_path)
            .expect("mendeley import succeeds");
        assert_eq!(report.created, 1);
        assert_eq!(report.collections, 1);
        assert_eq!(report.attachments, 1);
        assert_eq!(report.annotations, 2);

        assert!(
            state
                .items
                .iter()
                .any(|i| i.title == "Mendeley Highlighted Paper")
        );
        assert!(state.collections.iter().any(|c| c.name == "Mendeley Folder"));

        let (title, detail) = format_mendeley_import_toast(&report);
        assert_eq!(title, "Imported 1 item(s) from Mendeley");
        assert!(detail.contains("1 collection(s)"));
        assert!(detail.contains("1 PDF/attachment(s)"));
        assert!(detail.contains("2 annotation(s)"));

        // Second import skips duplicate UUID
        let report2 = state
            .run_mendeley_import_sync(&m_db_path)
            .expect("second mendeley import succeeds");
        assert_eq!(report2.created, 0);
        assert_eq!(report2.skipped, 1);
    }
}
