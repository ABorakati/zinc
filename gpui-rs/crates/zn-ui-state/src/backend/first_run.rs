//! First-run choices when no library is configured (`gpui-ui/src/firstrun/FirstRun.tsx`,
//! `libraryFile.ts`, `run.ts`): create a new library, open an existing library file, or
//! import from Zotero.
//!
//! [`needed`] decides when the page shows (no library configured and no `--demo`). Each
//! choice saves the pick in the shared library setting (`<config>/zotero-next-gpui/library.json`)
//! and opens the file in this process, so the library window continues without a restart.
//! Opening an existing library first makes the one first-write backup
//! (`library_backup::backup_once`); a file that is Zotero's own database is refused and
//! pointed at "Import from Zotero" instead.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use gpui::Context;

use super::AppState;
#[cfg(not(target_arch = "wasm32"))]
use crate::types::ToastKind;

#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::SqlBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::library_location::{fresh_library_path, save_library_setting};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::DirInput;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{LocateOptions, locate_zotero};

/// What a file picked in "Open an existing library…" is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryFileKind {
    /// A Zinc library: `items`, `attachments` and `collections` tables.
    Zinc,
    /// Zotero's own `zotero.sqlite`: `itemTypes` and `libraries` tables.
    Zotero,
    /// Something else that happens to be a SQLite database.
    Unknown,
    /// There is no file at that path.
    Missing,
}

/// What "Open an existing library…" can say about a picked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFileInfo {
    pub kind: LibraryFileKind,
    /// Top-level items, for a Zinc library.
    pub items: Option<i64>,
    /// What to tell the person when the file is not a Zinc library.
    pub problem: Option<String>,
}

impl LibraryFileInfo {
    fn problem(kind: LibraryFileKind, problem: impl Into<String>) -> Self {
        Self {
            kind,
            items: None,
            problem: Some(problem.into()),
        }
    }
}

/// Should the first-run page show instead of the library? True only when nothing is
/// configured or the configured file is gone, and `--demo` was not asked for
/// (`gpui-ui/src/packaged.ts` sets `startup.firstRun` in exactly that case).
pub fn needed(resolved: Option<&str>, demo: bool) -> bool {
    if demo {
        return false;
    }
    match resolved {
        None => true,
        Some(path) => path.trim().is_empty(),
    }
}

/// The Zotero data folder this computer has, if any (`core/src/files/zotero-locate.ts`).
#[cfg(not(target_arch = "wasm32"))]
pub fn zotero_folder() -> Option<String> {
    locate_zotero(&LocateOptions::default(), false).recommended
}

/// The browser edition has no Zotero folder to read.
#[cfg(target_arch = "wasm32")]
pub fn zotero_folder() -> Option<String> {
    None
}

/// Is this file a Zinc library? Opened read-only; nothing is written.
#[cfg(not(target_arch = "wasm32"))]
pub fn inspect_library_file(path: &str) -> LibraryFileInfo {
    if !Path::new(path).is_file() {
        return LibraryFileInfo::problem(LibraryFileKind::Missing, "That file does not exist.");
    }
    let db = match RusqliteBackend::open_readonly(path) {
        Ok(db) => db,
        Err(e) => {
            return LibraryFileInfo::problem(
                LibraryFileKind::Unknown,
                format!("That library file could not be opened ({e})."),
            );
        }
    };
    let tables = match db.query_rows("SELECT name FROM sqlite_master WHERE type = 'table'", &[]) {
        Ok(rows) => rows
            .iter()
            .filter_map(|row| row.get_str("name"))
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        Err(e) => {
            return LibraryFileInfo::problem(
                LibraryFileKind::Unknown,
                format!("That library file could not be read ({e})."),
            );
        }
    };
    let has = |name: &str| tables.iter().any(|table| table == name);
    if has("items") && has("attachments") && has("collections") {
        let items = db
            .query_rows(
                "SELECT count(*) AS n FROM items WHERE parent_key IS NULL AND deleted = 0",
                &[],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|row| row.get_i64("n")));
        return LibraryFileInfo {
            kind: LibraryFileKind::Zinc,
            items,
            problem: None,
        };
    }
    if has("itemTypes") && has("libraries") {
        return LibraryFileInfo::problem(
            LibraryFileKind::Zotero,
            "That is Zotero's own database (zotero.sqlite). Use \"Import from Zotero\" to bring its items into a new Zinc library.",
        );
    }
    LibraryFileInfo::problem(LibraryFileKind::Unknown, "That file is not a Zinc library.")
}

/// Nothing can be opened for writing in the browser edition.
#[cfg(target_arch = "wasm32")]
pub fn inspect_library_file(_path: &str) -> LibraryFileInfo {
    LibraryFileInfo::problem(
        LibraryFileKind::Unknown,
        "Opening a library file is only available in the desktop app.",
    )
}

#[cfg(not(target_arch = "wasm32"))]
impl AppState {
    /// "Create a New Library": a free file name at the default place, made when opened.
    /// A new library never replaces an existing file: that name falls back to
    /// `library-2.sqlite`, `library-3.sqlite`, and so on (`fresh_library_path`).
    pub fn create_first_run_library(&mut self, cx: &mut Context<Self>) -> Result<String, String> {
        let dir_input = DirInput::default();
        let path = fresh_library_path(&dir_input);
        if let Some(parent) = Path::new(&path).parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                let msg = format!("Could not create the library folder ({e}).");
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(msg);
            }
        }
        match self.open_as_library(&path, false) {
            Ok(opened) => {
                cx.notify();
                Ok(opened)
            }
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(e.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(e)
            }
        }
    }

    /// "Open an Existing Library…": only a Zinc library file opens. Zotero's own database
    /// is for "Import from Zotero", and anything else gets the reason why it cannot open.
    pub fn open_first_run_library(
        &mut self,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let info = inspect_library_file(path);
        if info.kind != LibraryFileKind::Zinc {
            let msg = info
                .problem
                .unwrap_or_else(|| "That file is not a Zinc library.".to_owned());
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastOpenThatLibErr).to_string(),
                Some(msg.clone()),
                ToastKind::Error,
                cx,
            );
            return Err(msg);
        }
        match self.open_as_library(path, true) {
            Ok(opened) => {
                cx.notify();
                Ok(opened)
            }
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenThatLibErr).to_string(),
                    Some(e.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(e)
            }
        }
    }

    /// "Import from Zotero…": the Zotero data folder this computer has. When none is
    /// found, the page asks for the folder instead (`import_zotero_first_run_from`).
    pub fn import_zotero_first_run(&mut self, cx: &mut Context<Self>) -> Result<String, String> {
        match zotero_folder() {
            Some(dir) => self.import_zotero_first_run_from(&dir, cx),
            None => {
                let msg = "Zotero was not found on this computer.".to_owned();
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastZoteroNotFound).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(msg)
            }
        }
    }

    /// "Import from Zotero…" with the folder picked by hand: a new library at the default
    /// place, then the items of `zotero_dir/zotero.sqlite`. Zotero's database is only read.
    pub fn import_zotero_first_run_from(
        &mut self,
        zotero_dir: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let source = Path::new(zotero_dir).join("zotero.sqlite");
        if !source.is_file() {
            let msg = format!("There is no Zotero library in {zotero_dir}.");
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastZoteroNotFound).to_string(),
                Some(msg.clone()),
                ToastKind::Error,
                cx,
            );
            return Err(msg);
        }
        let dir_input = DirInput::default();
        let path = fresh_library_path(&dir_input);
        if let Some(parent) = Path::new(&path).parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                let msg = format!("Could not create the library folder ({e}).");
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(msg);
            }
        }
        let opened = match self.open_as_library(&path, false) {
            Ok(opened) => opened,
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(e.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(e);
            }
        };
        // `import_from_path` reports its own result as a toast on the new library.
        let source = source.to_string_lossy().into_owned();
        self.import_from_path(&source, "zotero_sqlite", cx);
        Ok(opened)
    }

    /// "Import from EndNote, Mendeley, Citavi, Papers 3, or BibTeX / RIS…": create a fresh Zinc
    /// library at the default location and auto-import the selected file or package into it.
    pub fn import_reference_file_first_run(
        &mut self,
        file_path: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let trimmed = file_path.trim();
        if trimmed.is_empty() {
            let msg = "No import file was selected.".to_owned();
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastImportLibErr).to_string(),
                Some(msg.clone()),
                ToastKind::Error,
                cx,
            );
            return Err(msg);
        }
        let dir_input = DirInput::default();
        let path = fresh_library_path(&dir_input);
        if let Some(parent) = Path::new(&path).parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                let msg = format!("Could not create the library folder ({e}).");
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(msg);
            }
        }
        let opened = match self.open_as_library(&path, false) {
            Ok(opened) => opened,
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastCreateLibErr).to_string(),
                    Some(e.clone()),
                    ToastKind::Error,
                    cx,
                );
                return Err(e);
            }
        };
        self.import_from_path(trimmed, "auto", cx);
        Ok(opened)
    }

    /// "Explore the Demo Library": replace the empty session with the demo library, so the
    /// app has something to show without making a library on disk.
    pub fn open_first_run_demo(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        match Self::open(None, true) {
            Ok(next) => {
                *self = next;
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastDemoLibOpen).to_string(),
                    Some(zn_i18n::t(zn_i18n::MsgId::ToastDemoNothingSaved).to_string().into()),
                    ToastKind::Info,
                    cx,
                );
                Ok(())
            }
            Err(e) => {
                let msg = format!("Could not open the demo library ({e:#}).");
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenDemoLibErr).to_string(),
                    Some(msg.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(msg)
            }
        }
    }

    /// Save the pick and open the file in this process: the state becomes the library's, so
    /// every view follows it and the first-run page closes (`open_dialog` starts empty).
    /// `open_fast` makes the one first-write backup first, and refuses to open the library
    /// when that backup cannot be made. `existing`: the person had this library before.
    fn open_as_library(&mut self, path: &str, existing: bool) -> Result<String, String> {
        let next = Self::open_fast(Some(path.to_owned()), false)
            .map_err(|e| format!("Could not open the library ({e:#})."))?;
        *self = next;
        let ai_settings = zn_engine_ctl::ai_apps::settings_file_path();
        if let Err(e) = zn_engine_ctl::ai_apps::first_library(&ai_settings, existing) {
            eprintln!("Could not save the setting for other AI apps: {e:#}");
        }
        self.other_ai_apps = Self::read_other_ai_apps();
        if let Err(e) = save_library_setting(path, &DirInput::default()) {
            return Err(format!(
                "The library opened, but its location could not be saved ({e})."
            ));
        }
        Ok(path.to_owned())
    }
}

/// The browser edition opens its library through the extension, so the first-run choices
/// have nothing to do there.
#[cfg(target_arch = "wasm32")]
impl AppState {
    pub fn create_first_run_library(&mut self, _cx: &mut Context<Self>) -> Result<String, String> {
        Err(BROWSER_EDITION.to_owned())
    }

    pub fn open_first_run_library(
        &mut self,
        _path: &str,
        _cx: &mut Context<Self>,
    ) -> Result<String, String> {
        Err(BROWSER_EDITION.to_owned())
    }

    pub fn import_zotero_first_run(&mut self, _cx: &mut Context<Self>) -> Result<String, String> {
        Err(BROWSER_EDITION.to_owned())
    }

    pub fn import_zotero_first_run_from(
        &mut self,
        _zotero_dir: &str,
        _cx: &mut Context<Self>,
    ) -> Result<String, String> {
        Err(BROWSER_EDITION.to_owned())
    }

    pub fn import_reference_file_first_run(
        &mut self,
        _file_path: &str,
        _cx: &mut Context<Self>,
    ) -> Result<String, String> {
        Err(BROWSER_EDITION.to_owned())
    }

    pub fn open_first_run_demo(&mut self, _cx: &mut Context<Self>) -> Result<(), String> {
        Err(BROWSER_EDITION.to_owned())
    }
}

#[cfg(target_arch = "wasm32")]
const BROWSER_EDITION: &str = "The browser edition has no library files.";
