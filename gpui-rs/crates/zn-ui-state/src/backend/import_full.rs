//! Full text and file import flow shared by the desktop import entry points.

use std::path::Path;

use gpui::Context;
#[cfg(not(target_arch = "wasm32"))]
use zn_ops::{import_text_into_library, ImportDuplicatePolicy, ImportTextRequest};

use crate::types::ToastKind;

use super::AppState;

impl AppState {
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
        let is_sqlite = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("sqlite") || ext.eq_ignore_ascii_case("db")
            });
        let explicitly_selected_database = matches!(
            format.to_ascii_lowercase().as_str(),
            "sqlite" | "zotero_sqlite" | "mendeley"
        );
        if is_sqlite || explicitly_selected_database {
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
                "File path import is not available in browser mode",
                None,
                ToastKind::Info,
                cx,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    self.toast(
                        "Could not read file",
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
                cx,
            );
        }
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
        cx: &mut Context<Self>,
    ) {
        let request = ImportTextRequest {
            text,
            format: (!format.eq_ignore_ascii_case("auto")).then(|| format.to_owned()),
            base_path: base_path.map(Path::to_path_buf),
            collection_key: None,
            collection_name: None,
            auto_tag,
            auto_attach_pdfs,
            duplicate_policy: if import_duplicates {
                ImportDuplicatePolicy::Import
            } else {
                ImportDuplicatePolicy::Skip
            },
        };
        match import_text_into_library(&*self.db, request) {
            Ok(result) => {
                #[cfg(not(target_arch = "wasm32"))]
                if result.attachments > 0 {
                    self.queue_missing_file_index(cx);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if auto_attach_pdfs {
                    for key in &result.item_keys {
                        self.find_and_attach_pdf_quiet(key.clone(), cx);
                    }
                }
                self.services.acknowledge_db_self_write();
                self.reload_all_sync();
                self.load_selected_detail_sync();
                let mut detail = format!(
                    "{} collection(s), {} attachment(s)",
                    result.collections, result.attachments
                );
                if !result.errors.is_empty() {
                    detail.push_str("\n");
                    detail.push_str(&result.errors.join("\n"));
                }
                self.toast(
                    format!(
                        "Imported {} item(s), skipped {} duplicate(s)",
                        result.created, result.skipped
                    ),
                    Some(detail),
                    if result.errors.is_empty() {
                        ToastKind::Success
                    } else {
                        ToastKind::Info
                    },
                    cx,
                );
            }
            Err(error) => self.toast(
                "Import failed",
                Some(error.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }
}
