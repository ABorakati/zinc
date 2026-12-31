//! Full export: every format, option and scope the old export dialog offered
//! (`core/src/io/export.ts` + `gpui-ui/src/features/io/dialogs.tsx`).
//!
//! The dialog asks for a format (BibTeX, BibLaTeX, Better BibTeX, Better BibLaTeX,
//! Better CSL JSON, Better CSL YAML, RIS, CSL JSON, Zotero RDF, MODS, CSV, plus the
//! Zotero translators for EndNote XML, Refer and TEI), a scope (selected items, a
//! collection with its subcollections, or the whole library), and whether notes and
//! attachment files travel with the items. Zotero RDF writes the attachment files
//! into `files/1`, `files/2`, … next to the `.rdf` file, as Zotero does.
//!
//! Database gathering and built-in formatting live in [`zn_zport::export_full`] so
//! the desktop dialog and MCP `export_items` share one implementation.

use std::path::{Path, PathBuf};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value};
use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_wasm_runtime::TranslatorCatalog;
use zn_zport::export_full::{
    ExportFormatOptions, ExportScope as CoreExportScope, GatheredExport, format_gathered_export,
    gather_full_export,
};

use super::AppState;
use crate::types::ToastKind;

/// What an export covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportScope {
    /// The picked item keys (top-level items only, as the old app did).
    Selected(Vec<String>),
    /// A collection and every subcollection below it.
    Collection(String),
    /// One library (usually `USER_LIBRARY`).
    Library(i64),
}

impl ExportScope {
    fn to_core(&self) -> CoreExportScope {
        match self {
            Self::Selected(keys) => CoreExportScope::Selected(keys.clone()),
            Self::Collection(key) => CoreExportScope::Collection {
                key: key.clone(),
                include_subcollections: true,
            },
            Self::Library(library) => CoreExportScope::Library(*library),
        }
    }
}

/// Everything the export dialog sends to [`AppState::export_full_to_path`].
#[derive(Debug, Clone)]
pub struct ExportFullRequest {
    pub dest_path: PathBuf,
    pub format: String,
    pub scope: ExportScope,
    pub include_notes: bool,
    /// Zotero RDF only: copy attachment files into `files/<n>/`.
    pub include_files: bool,
    /// Better BibTeX / BibLaTeX and translator exports: write ASCII only.
    pub ascii: Option<bool>,
    /// A Zotero export translator id; wins over `format` when set.
    pub translator_id: Option<String>,
}

/// What an export produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFullResult {
    pub filename: String,
    pub path: PathBuf,
    pub count: usize,
    /// Attachment files copied next to a Zotero RDF export.
    pub files: usize,
}

impl AppState {
    /// Export `req.scope` to `req.dest_path` in `req.format`.
    ///
    /// Runs on the caller's thread so a test can assert the written file; interactive desktop
    /// callers should prefer [`Self::export_full_to_path_async`].
    pub fn export_full_to_path(&self, req: &ExportFullRequest) -> Result<ExportFullResult, String> {
        export_full_with_db(
            &*self.db,
            self.attachments_base_dir.as_ref(),
            &self.translators,
            req,
        )
    }

    /// Export `req.scope` to `req.dest_path` off the UI thread on file-backed desktop libraries,
    /// falling back to synchronous export for `:memory:` and demo libraries.
    pub fn export_full_to_path_async(&mut self, req: ExportFullRequest, cx: &mut Context<Self>) {
        if self.async_ui_ops_ok() {
            if self.export_in_progress {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastExportAlreadyRunning).to_string(), None, ToastKind::Info, cx);
                return;
            }
            self.export_in_progress = true;
            self.open_dialog = None;
            let progress_toast = self.upsert_toast(
                None,
                "Exporting…",
                Some(req.dest_path.display().to_string()),
                ToastKind::Info,
                cx,
            );
            let db_path = self.db_path.clone();
            let attachments_base_dir = self.attachments_base_dir.clone();
            let translators = self.translators.clone();
            let db_guard = self.services.begin_db_self_write();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        let db = RusqliteBackend::open_existing(&db_path)
                            .map_err(|e| format!("Could not open library: {e}"))?;
                        let outcome = export_full_with_db(
                            &db,
                            attachments_base_dir.as_ref(),
                            &translators,
                            &req,
                        );
                        drop(db);
                        outcome
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.export_in_progress = false;
                    match res {
                        Ok(result) => {
                            let description = if result.files > 0 {
                                format!("{} (+{} files)", result.path.display(), result.files)
                            } else {
                                result.path.display().to_string()
                            };
                            st.upsert_toast(
                                Some(progress_toast),
                                zn_i18n::tf(zn_i18n::MsgId::ToastExportedItems, &[("count", zn_i18n::Arg::Ltr(&result.count.to_string()))]),
                                Some(description),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(error) => {
                            st.upsert_toast(
                                Some(progress_toast),
                                "Export failed",
                                Some(error),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let result = self.export_full_to_path(&req);
        self.open_dialog = None;
        match result {
            Ok(result) => {
                let description = if result.files > 0 {
                    format!("{} (+{} files)", result.path.display(), result.files)
                } else {
                    result.path.display().to_string()
                };
                self.toast(
                    zn_i18n::tf(zn_i18n::MsgId::ToastExportedItems, &[("count", zn_i18n::Arg::Ltr(&result.count.to_string()))]),
                    Some(description),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(error) => {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastExportFailed).to_string(), Some(error), ToastKind::Error, cx);
            }
        }
        cx.notify();
    }
}

fn export_full_with_db(
    db: &dyn SqlBackend,
    attachments_base_dir: Option<&String>,
    translators: &TranslatorCatalog,
    req: &ExportFullRequest,
) -> Result<ExportFullResult, String> {
    let core_scope = req.scope.to_core();
    let gathered = gather_full_export(
        db,
        attachments_base_dir.map(String::as_str),
        req.format.as_str(),
        &core_scope,
        req.include_notes,
    )?;
    if gathered.items.is_empty() {
        return Err("No items to export".to_owned());
    }

    if let Some(translator_id) = req.translator_id.as_deref() {
        let values: Vec<Value> = gathered
            .items
            .iter()
            .map(|item| Value::Object(item.data.clone()))
            .collect();
        let mut display_options = Map::new();
        display_options.insert("exportNotes".to_owned(), Value::Bool(req.include_notes));
        if req.include_files {
            display_options.insert("exportFileData".to_owned(), Value::Bool(true));
        }
        if let Some(ascii) = req.ascii {
            display_options.insert(
                "exportCharset".to_owned(),
                Value::String(if ascii { "US-ASCII" } else { "UTF-8" }.to_owned()),
            );
        }
        let out = translators
            .export_with_translator(translator_id, &values, display_options)
            .map_err(|e| format!("Export translator failed: {e}"))?;
        return write_export(&req.dest_path, &out.output, 0, gathered.items.len());
    }

    let format = req.format.as_str();
    let opts = ExportFormatOptions {
        include_notes: req.include_notes,
        include_files: req.include_files,
        ascii: req.ascii,
    };
    let content = format_gathered_export(db, format, &gathered, &opts)?;

    let files = if format == "rdf" && req.include_files {
        copy_rdf_files(&gathered, req)?
    } else {
        0
    };
    write_export(&req.dest_path, &content, files, gathered.items.len())
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_rdf_files(gathered: &GatheredExport, req: &ExportFullRequest) -> Result<usize, String> {
    let parent = req
        .dest_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut copied = 0;
    for (index, item) in gathered.items.iter().enumerate() {
        for file in &item.files {
            let source = Path::new(file);
            if !source.is_file() {
                continue;
            }
            let Some(name) = source.file_name() else {
                continue;
            };
            let folder = parent.join("files").join((index + 1).to_string());
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Could not create attachment folder: {e}"))?;
            std::fs::copy(source, folder.join(name))
                .map_err(|e| format!("Could not copy attachment file: {e}"))?;
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(target_arch = "wasm32")]
fn copy_rdf_files(_gathered: &GatheredExport, _req: &ExportFullRequest) -> Result<usize, String> {
    Err("Attachment files are not available in the browser version".to_owned())
}

#[cfg(target_arch = "wasm32")]
fn write_export(
    _dest_path: &Path,
    _content: &str,
    _files: usize,
    _count: usize,
) -> Result<ExportFullResult, String> {
    Err("Exporting to a file is not available in the browser version".to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_export(
    dest_path: &Path,
    content: &str,
    files: usize,
    count: usize,
) -> Result<ExportFullResult, String> {
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create the export folder: {e}"))?;
    }
    std::fs::write(dest_path, content)
        .map_err(|e| format!("Could not write the export file: {e}"))?;
    Ok(ExportFullResult {
        filename: dest_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("export")
            .to_owned(),
        path: dest_path.to_path_buf(),
        count,
        files,
    })
}
