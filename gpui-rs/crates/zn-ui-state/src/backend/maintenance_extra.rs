//! Maintenance actions that the old Bun scripts and `core/src/log.ts` offered, now in the app
//! (Settings > Diagnostics & Maintenance, Settings > Citations):
//!
//! - **Relink files** (`core/scripts/relink-files.ts`): look under a folder you choose for attachment
//!   files that moved, and point the attachments that lost their file at them. Only PDF and EPUB
//!   files are searched. A name that matches more than one file is skipped, never guessed.
//! - **Import tag colours / saved searches from Zotero**
//!   (`core/scripts/import-tag-colors.ts`, `import-saved-searches.ts`): Zotero's database is only
//!   read from a copy in a temporary folder. Colours you already set here win, and a saved search
//!   whose name you already have is skipped, so running it twice changes nothing.
//! - **Remove an installed citation style** (`DELETE /api/cite/styles/<id>`): refuses the built-in
//!   default styles, the style in use, and a style that other installed styles depend on.
//! - **Styles in the library folder**: `<library folder>/styles` (where the browser connector and
//!   Word installed styles) is searched like the app's own styles folder.
//! - **Save log as zip** (`core/src/log.ts`, `features/report/report.ts`): a report of recent errors
//!   plus the daily log files, with secrets and your user folder removed, for a bug report.
//!
//! The work itself is in plain functions that take a database or a folder, so tests run them without
//! a window. The `AppState` methods at the end ask for folders and files and show the result.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::json;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::searches::eval::{ZoteroSavedSearch, read_zotero_saved_searches};
use zn_search::searches::store::{SystemClock, create_saved_search, list_saved_searches};
use zn_sync::import::relink::{RelinkOptions, RelinkReport, relink_attachments};
use zn_sync::import::zotero::{TagColor, read_zotero_tag_colors};
use zn_sync::import::zotero_live::merge_tag_colors;
use zn_sync::websync::zip::{ZipWriteEntry, write_zip};
use zn_ui_theme::daily_log;

use crate::types::ToastKind;

use super::AppState;

// ------------------------------------------------------------------------------------ relink

/// Search `folder` for the files of attachments that lost theirs, and write the paths found.
///
/// `library_dir` is the library's own folder (its `storage/` folder is tried first).
pub fn relink_missing_files(
    db: &dyn SqlBackend,
    library_dir: &Path,
    folder: &Path,
) -> CoreResult<RelinkReport> {
    relink_missing_files_with(db, library_dir, folder, None)
}

/// [`relink_missing_files`] with the folder of Zotero's settings named (tests give an empty one,
/// so the result does not depend on the computer's own Zotero).
pub fn relink_missing_files_with(
    db: &dyn SqlBackend,
    library_dir: &Path,
    folder: &Path,
    zotero_profiles_dir: Option<&Path>,
) -> CoreResult<RelinkReport> {
    if !folder.is_dir() {
        return Err(CoreError::InvalidInput(format!(
            "{} is not a folder",
            folder.display()
        )));
    }
    let opts = RelinkOptions {
        zotero_dir: library_dir.to_string_lossy().into_owned(),
        base_attachment_path: None,
        profiles_dir: zotero_profiles_dir.map(|p| p.to_string_lossy().into_owned()),
        extra_roots: vec![folder.to_string_lossy().into_owned()],
        skip_default_roots: true,
        fuzzy_match: Some(true),
        apply: true,
    };
    let report = relink_attachments(db, &opts, None)?;
    if report.applied {
        // The app remembers which attachment files exist; forget that so the new paths show up.
        zn_db::db::attachments::clear_file_cache();
    }
    Ok(report)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The toast for a relink: `(title, detail)`.
pub fn relink_message(report: &RelinkReport) -> (String, String) {
    let found = report.updates.len();
    let missing = report.unresolved.len();
    let title = if found > 0 {
        format!("Relinked {}", plural(found, "file", "files"))
    } else if missing > 0 {
        "No moved files found".to_owned()
    } else {
        "All attachment files were found".to_owned()
    };
    let mut detail = Vec::new();
    if missing > 0 {
        detail.push(format!("{} still missing", plural(missing, "file", "files")));
    }
    if report.already_ok > 0 {
        detail.push(format!("{} already fine", plural(report.already_ok, "file", "files")));
    }
    if detail.is_empty() {
        detail.push("Nothing else needed attention".to_owned());
    }
    (title, format!("{}.", detail.join(", ")))
}

// ------------------------------------------------------------------------------ Zotero import

/// A copy of Zotero's database in a temporary folder. Zotero's own files are only read.
struct ZoteroSnapshot {
    db: Option<RusqliteBackend>,
    dir: PathBuf,
}

impl ZoteroSnapshot {
    fn open(zotero_dir: &Path) -> CoreResult<Self> {
        let src = zotero_dir.join("zotero.sqlite");
        if !src.is_file() {
            return Err(CoreError::Io(format!(
                "There is no zotero.sqlite in {}.",
                zotero_dir.display()
            )));
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("zn-zotero-snapshot-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| CoreError::Io(e.to_string()))?;
        // Built before the copies, so a failed copy still removes the folder.
        let mut snap = Self { db: None, dir };
        for ext in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{ext}", src.display()));
            if from.is_file() {
                fs::copy(&from, snap.dir.join(format!("zotero.sqlite{ext}")))
                    .map_err(|e| CoreError::Io(format!("Could not read {}: {e}", from.display())))?;
            }
        }
        let copy = snap.dir.join("zotero.sqlite");
        snap.db = Some(RusqliteBackend::open_file(&copy.to_string_lossy())?);
        Ok(snap)
    }

    fn db(&self) -> &RusqliteBackend {
        self.db.as_ref().expect("the snapshot is open")
    }
}

impl Drop for ZoteroSnapshot {
    fn drop(&mut self) {
        // Close the connection first: Windows will not delete a file that is open.
        self.db.take();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The coloured tags of the Zotero library in `zotero_dir`.
pub fn zotero_tag_colors(zotero_dir: &Path) -> CoreResult<Vec<TagColor>> {
    let snap = ZoteroSnapshot::open(zotero_dir)?;
    Ok(read_zotero_tag_colors(snap.db(), None))
}

/// Add Zotero's tag colours to this library. A tag that already has a colour keeps it. Returns how
/// many were added.
pub fn import_tag_colors(db: &dyn SqlBackend, colors: &[TagColor]) -> CoreResult<usize> {
    merge_tag_colors(db, colors)
}

/// The saved searches of the Zotero library in `zotero_dir`.
pub fn zotero_saved_searches(zotero_dir: &Path) -> CoreResult<Vec<ZoteroSavedSearch>> {
    let snap = ZoteroSnapshot::open(zotero_dir)?;
    read_zotero_saved_searches(snap.db())
}

/// What an import of saved searches did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SavedSearchImport {
    /// Saved searches Zotero has.
    pub found: usize,
    /// Saved searches added here.
    pub added: usize,
    /// Skipped: a saved search with that name is already here.
    pub existing: usize,
    /// Skipped: none of its conditions could be converted.
    pub no_conditions: usize,
    /// Skipped: this library refused it.
    pub failed: usize,
    /// Conditions left out of the searches that were added.
    pub conditions_left_out: usize,
}

/// Add Zotero's saved searches to this library. A name that is already here (any case) is skipped.
pub fn import_saved_searches(
    db: &dyn SqlBackend,
    found: &[ZoteroSavedSearch],
) -> CoreResult<SavedSearchImport> {
    let mut have: std::collections::HashSet<String> = list_saved_searches(db)?
        .into_iter()
        .map(|s| s.name.to_lowercase())
        .collect();
    let clock = SystemClock;
    let mut report = SavedSearchImport {
        found: found.len(),
        ..Default::default()
    };
    for s in found {
        if have.contains(&s.name.to_lowercase()) {
            report.existing += 1;
            continue;
        }
        if s.conditions.is_empty() {
            report.no_conditions += 1;
            continue;
        }
        let input = json!({
            "name": s.name,
            "conditions": s.conditions,
            "options": s.options,
        });
        match create_saved_search(db, &input, &clock) {
            Ok(_) => {
                have.insert(s.name.to_lowercase());
                report.added += 1;
                report.conditions_left_out += s.skipped.len();
            }
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}

/// The toast for a saved-search import: `(title, detail)`.
pub fn saved_search_message(r: &SavedSearchImport) -> (String, String) {
    if r.found == 0 {
        return ("Zotero has no saved searches".to_owned(), "Nothing to import.".to_owned());
    }
    let title = if r.added > 0 {
        format!("Imported {}", plural(r.added, "saved search", "saved searches"))
    } else {
        "No new saved searches".to_owned()
    };
    let mut detail = Vec::new();
    if r.existing > 0 {
        detail.push(format!("{} already here", r.existing));
    }
    if r.no_conditions > 0 {
        detail.push(format!(
            "{} left out (Zinc cannot run their conditions)",
            r.no_conditions
        ));
    }
    if r.failed > 0 {
        detail.push(format!("{} could not be added", r.failed));
    }
    if r.conditions_left_out > 0 {
        detail.push(format!(
            "{} left out of the new searches",
            plural(r.conditions_left_out, "condition", "conditions")
        ));
    }
    if detail.is_empty() {
        detail.push("All of them were added".to_owned());
    }
    (title, format!("{}.", detail.join(", ")))
}

// -------------------------------------------------------------------------------------- styles

/// The styles Zinc offers from the start. They are never removed.
pub const DEFAULT_STYLE_IDS: [&str; 8] = [
    "vancouver",
    "apa",
    "nature",
    "the-lancet",
    "bmj",
    "american-medical-association",
    "harvard-cite-them-right",
    "chicago-author-date",
];

/// Why a style was not removed. `Display` is the sentence to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveStyleError {
    /// The id is not a style file name.
    Invalid(String),
    /// No installed style has that id.
    NotInstalled(String),
    /// One of the built-in default styles.
    Default(String),
    /// The style the person is using now.
    InUse(String),
    /// Other installed styles are built on it.
    Parent { id: String, dependents: Vec<String> },
    /// The file could not be deleted.
    Io(String),
}

impl std::fmt::Display for RemoveStyleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(id) => write!(f, "\"{id}\" is not a valid style name."),
            Self::NotInstalled(id) => write!(f, "The style \"{id}\" is not installed."),
            Self::Default(id) => {
                write!(f, "\"{id}\" is one of the built-in styles and cannot be removed.")
            }
            Self::InUse(id) => write!(f, "\"{id}\" is the style in use. Choose another style first."),
            Self::Parent { id, dependents } => {
                let shown: Vec<&str> = dependents.iter().take(3).map(String::as_str).collect();
                let more = if dependents.len() > 3 { ", ..." } else { "" };
                write!(
                    f,
                    "\"{id}\" is the parent of the installed style{} {}{more}. Remove {} first.",
                    if dependents.len() == 1 { "" } else { "s" },
                    shown.join(", "),
                    if dependents.len() == 1 { "it" } else { "them" },
                )
            }
            Self::Io(msg) => write!(f, "The style file could not be deleted: {msg}"),
        }
    }
}

fn valid_style_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The `.csl` files of `dir` as `(lower-case id, path)`.
fn csl_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let stem = path.file_name()?.to_str()?.strip_suffix(".csl")?.to_ascii_lowercase();
            path.is_file().then_some((stem, path))
        })
        .collect()
}

/// The id of the independent parent a dependent style points to (`rel="independent-parent"`).
fn independent_parent(xml: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(pos) = rest.find("<link") {
        let after = &rest[pos..];
        let end = after.find('>')?;
        let tag = &after[..end];
        rest = &after[end..];
        if !(tag.contains("rel=\"independent-parent\"") || tag.contains("rel='independent-parent'")) {
            continue;
        }
        let href_at = tag.find("href=")?;
        let value = &tag[href_at + 5..];
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let inner = &value[1..];
        let url = &inner[..inner.find(quote)?];
        return url
            .rsplit('/')
            .find(|seg| !seg.trim().is_empty())
            .map(|seg| seg.trim().to_ascii_lowercase());
    }
    None
}

/// Delete the installed style `id` from the first of `style_dirs` that has it.
///
/// Refused: a built-in default style, the style named by `in_use`, and a style that another style in
/// `style_dirs` points to as its parent. Returns the file that was deleted.
pub fn remove_installed_style(
    style_dirs: &[PathBuf],
    id: &str,
    in_use: &str,
) -> Result<PathBuf, RemoveStyleError> {
    let id = id.trim().strip_suffix(".csl").unwrap_or(id.trim()).to_ascii_lowercase();
    if !valid_style_id(&id) {
        return Err(RemoveStyleError::Invalid(id));
    }
    let files: Vec<(String, PathBuf)> = style_dirs.iter().flat_map(|d| csl_files(d)).collect();
    let Some((_, target)) = files.iter().find(|(stem, _)| *stem == id) else {
        return Err(RemoveStyleError::NotInstalled(id));
    };
    if DEFAULT_STYLE_IDS.contains(&id.as_str()) {
        return Err(RemoveStyleError::Default(id));
    }
    if in_use.trim().eq_ignore_ascii_case(&id) {
        return Err(RemoveStyleError::InUse(id));
    }
    let mut dependents: Vec<String> = files
        .iter()
        .filter(|(stem, path)| *stem != id && path != target)
        .filter(|(_, path)| {
            fs::read_to_string(path)
                .ok()
                .and_then(|xml| independent_parent(&xml))
                .is_some_and(|parent| parent == id)
        })
        .map(|(stem, _)| stem.clone())
        .collect();
    dependents.sort();
    dependents.dedup();
    if !dependents.is_empty() {
        return Err(RemoveStyleError::Parent { id, dependents });
    }
    fs::remove_file(target).map_err(|e| RemoveStyleError::Io(e.to_string()))?;
    Ok(target.clone())
}

/// Tell the style lookup about `<library folder>/styles` (nothing for a demo or in-memory library).
pub(super) fn register_library_styles(db_path: &str, is_demo: bool) {
    let dir = (!is_demo && !db_path.trim().is_empty() && db_path != ":memory:")
        .then(|| Path::new(db_path).parent().map(|p| p.join("styles")))
        .flatten();
    zn_cite_runtime::set_library_styles_dir(dir);
}

/// Folders that hold styles the person installed: `extra`, the app's own folder and the library's.
pub fn user_style_dirs(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = extra.to_vec();
    dirs.push(zn_cite_runtime::user_styles_dir());
    if let Some(library) = zn_cite_runtime::library_styles_dir() {
        dirs.push(library);
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let canon = fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
        if !unique
            .iter()
            .any(|u| fs::canonicalize(u).unwrap_or_else(|_| u.clone()) == canon)
        {
            unique.push(d);
        }
    }
    unique
}

// ------------------------------------------------------------------------------------ log zip

/// Most bytes kept from any one log file in a bundle (the newest end of it).
const MAX_BUNDLE_FILE_BYTES: usize = 6 * 1024 * 1024;

fn tail_text(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // Begin on a whole line.
    match text[start..].find('\n') {
        Some(nl) => &text[start + nl + 1..],
        None => &text[start..],
    }
}

fn redact_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(&daily_log::redact(line));
        out.push('\n');
    }
    out
}

/// A zip of the problem report and the log files in `log_dir`, with secrets and the user's folder
/// removed. `facts` head the report. `today` is days since 1970-01-01.
pub fn build_log_bundle(
    log_dir: &Path,
    facts: &[(String, String)],
    today: i64,
) -> CoreResult<Vec<u8>> {
    let recent = daily_log::read_recent_logs(log_dir, 2, 400, today);
    let report = daily_log::format_report(facts, &recent.lines, recent.total);
    let mut files: Vec<(String, Vec<u8>)> = vec![("report.txt".to_owned(), report.into_bytes())];
    for (path, _day, _old) in daily_log::list_log_files(log_dir) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        files.push((
            format!("logs/{name}"),
            redact_lines(tail_text(&text, MAX_BUNDLE_FILE_BYTES)).into_bytes(),
        ));
    }
    // The plain log of earlier versions and the last crash report, if there are any.
    let plain = zn_ui_theme::telemetry::read_recent_logs_in(log_dir, 2000);
    if !plain.is_empty() {
        files.push(("logs/zinc.log".to_owned(), format!("{plain}\n").into_bytes()));
    }
    if let Some(crash) = zn_ui_theme::telemetry::read_last_crash_in(log_dir) {
        files.push(("logs/last-crash.log".to_owned(), format!("{crash}\n").into_bytes()));
    }
    let entries: Vec<ZipWriteEntry<'_>> = files
        .iter()
        .map(|(name, data)| ZipWriteEntry {
            name,
            data,
            deflate: true,
        })
        .collect();
    Ok(write_zip(&entries)?)
}

/// Write the bundle to `dest`. Returns the number of files in it.
pub fn save_log_bundle(
    dest: &Path,
    log_dir: &Path,
    facts: &[(String, String)],
    today: i64,
) -> CoreResult<usize> {
    let bytes = build_log_bundle(log_dir, facts, today)?;
    let count = zn_sync::websync::zip::read_zip(&bytes)?.len();
    fs::write(dest, &bytes).map_err(|e| CoreError::Io(format!("{}: {e}", dest.display())))?;
    Ok(count)
}

fn report_facts(is_demo: bool) -> Vec<(String, String)> {
    vec![
        ("Version".to_owned(), env!("CARGO_PKG_VERSION").to_owned()),
        (
            "Build".to_owned(),
            if cfg!(debug_assertions) { "debug" } else { "release" }.to_owned(),
        ),
        (
            "System".to_owned(),
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        ),
        (
            "Library".to_owned(),
            if is_demo { "demo" } else { "local file" }.to_owned(),
        ),
        (
            "Last session ended unexpectedly".to_owned(),
            if zn_ui_theme::telemetry::previous_crash().is_some() {
                "yes"
            } else {
                "no"
            }
            .to_owned(),
        ),
    ]
}

// --------------------------------------------------------------------------------- app actions

/// What to copy from Zotero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoteroImportJob {
    TagColors,
    SavedSearches,
}

impl AppState {
    /// The folder of the library file, if this is a real library (not the demo or in memory).
    fn maintenance_library_dir(&self) -> Option<PathBuf> {
        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            return None;
        }
        Path::new(&self.db_path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| Some(PathBuf::from(".")))
    }

    /// "Relink files…": choose a folder, then look in it for attachment files that moved.
    pub fn relink_files_choose_folder(&mut self, cx: &mut Context<Self>) {
        if self.maintenance_library_dir().is_none() {
            self.toast(
                "Open your library first",
                Some("Relinking changes the files a library points to, and the demo library has none.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the folder your moved files are in".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update(cx, |state, cx| match chosen {
                Some(folder) => state.relink_files_in_folder(&folder, cx),
                None => state.toast("Nothing was relinked", None, ToastKind::Info, cx),
            });
        })
        .detach();
    }

    /// Look in `folder` (and the folders under it) for the files of attachments that lost theirs.
    pub fn relink_files_in_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let Some(library_dir) = self.maintenance_library_dir() else {
            return;
        };
        match relink_missing_files(&*self.db, &library_dir, folder) {
            Ok(report) => {
                if report.applied {
                    self.services.acknowledge_db_self_write();
                    self.reload_all_sync();
                    self.load_selected_detail_sync();
                }
                let (title, detail) = relink_message(&report);
                let kind = if report.updates.is_empty() {
                    ToastKind::Info
                } else {
                    ToastKind::Success
                };
                self.toast(title, Some(detail), kind, cx);
            }
            Err(e) => self.toast("Could not relink files", Some(e.to_string()), ToastKind::Error, cx),
        }
        cx.notify();
    }

    /// The Zotero folder to read, if Zotero's database is where Zinc expects it.
    fn zotero_folder_with_database(&self) -> Option<PathBuf> {
        let db_file = Some(self.db_path.as_str())
            .filter(|p| !self.is_demo && !p.is_empty() && *p != ":memory:");
        let (dir, _source) = super::zotero_local_sync::zotero_local_dir_in_use(db_file);
        let dir = PathBuf::from(dir);
        dir.join("zotero.sqlite").is_file().then_some(dir)
    }

    /// "Import tag colours from Zotero".
    pub fn import_zotero_tag_colors(&mut self, cx: &mut Context<Self>) {
        self.start_zotero_import(ZoteroImportJob::TagColors, cx);
    }

    /// "Import saved searches from Zotero".
    pub fn import_zotero_saved_searches(&mut self, cx: &mut Context<Self>) {
        self.start_zotero_import(ZoteroImportJob::SavedSearches, cx);
    }

    fn start_zotero_import(&mut self, job: ZoteroImportJob, cx: &mut Context<Self>) {
        if self.is_demo {
            self.toast(
                "Open your library first",
                Some("The demo library cannot take Zotero's settings.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }
        if let Some(dir) = self.zotero_folder_with_database() {
            self.run_zotero_import(job, &dir, cx);
            return;
        }
        // Zotero's folder is not where Zinc looked: ask for it.
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose your Zotero data folder (the one with zotero.sqlite)".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update(cx, |state, cx| match chosen {
                Some(dir) => state.run_zotero_import(job, &dir, cx),
                None => state.toast("Nothing was imported", None, ToastKind::Info, cx),
            });
        })
        .detach();
    }

    /// Copy tag colours or saved searches from the Zotero library in `zotero_dir` into this library.
    pub fn run_zotero_import(&mut self, job: ZoteroImportJob, zotero_dir: &Path, cx: &mut Context<Self>) {
        if !self.guard_library_writable(zn_db::db::libraries::USER_LIBRARY, cx) {
            return;
        }
        match job {
            ZoteroImportJob::TagColors => {
                let result = zotero_tag_colors(zotero_dir)
                    .and_then(|colors| import_tag_colors(&*self.db, &colors).map(|added| (colors.len(), added)));
                match result {
                    Ok((found, added)) => {
                        if added > 0 {
                            self.services.acknowledge_db_self_write();
                            self.reload_all_sync();
                        }
                        let (title, detail) = match (found, added) {
                            (0, _) => (
                                "Zotero has no tag colours".to_owned(),
                                "Nothing to import.".to_owned(),
                            ),
                            (_, 0) => (
                                "No new tag colours".to_owned(),
                                "Every coloured tag in Zotero already has a colour here.".to_owned(),
                            ),
                            (_, n) => (
                                format!("Imported {}", plural(n, "tag colour", "tag colours")),
                                "Colours you had already set were kept.".to_owned(),
                            ),
                        };
                        let kind = if added > 0 { ToastKind::Success } else { ToastKind::Info };
                        self.toast(title, Some(detail), kind, cx);
                    }
                    Err(e) => self.toast(
                        "Could not import tag colours",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    ),
                }
            }
            ZoteroImportJob::SavedSearches => {
                let result = zotero_saved_searches(zotero_dir)
                    .and_then(|found| import_saved_searches(&*self.db, &found));
                match result {
                    Ok(report) => {
                        if report.added > 0 {
                            self.services.acknowledge_db_self_write();
                            self.reload_all_sync();
                        }
                        let (title, detail) = saved_search_message(&report);
                        let kind = if report.added > 0 { ToastKind::Success } else { ToastKind::Info };
                        self.toast(title, Some(detail), kind, cx);
                    }
                    Err(e) => self.toast(
                        "Could not import saved searches",
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    ),
                }
            }
        }
        cx.notify();
    }

    /// "Remove" on an installed style: delete it unless it is a default, in use, or a parent.
    /// `extra_dirs` are the folders the Settings window installs styles into. Returns whether the
    /// style was removed.
    pub fn remove_custom_style(&mut self, id: &str, extra_dirs: &[PathBuf], cx: &mut Context<Self>) -> bool {
        let dirs = user_style_dirs(extra_dirs);
        match remove_installed_style(&dirs, id, &self.cite_style) {
            Ok(_) => {
                self.toast(
                    format!("Removed the style \"{id}\""),
                    None,
                    ToastKind::Success,
                    cx,
                );
                cx.notify();
                true
            }
            Err(e) => {
                self.toast("Could not remove the style", Some(e.to_string()), ToastKind::Error, cx);
                false
            }
        }
    }

    /// "Save log as zip…": choose where, then write the problem report and recent logs there.
    pub fn save_log_zip_choose_path(&mut self, cx: &mut Context<Self>) {
        let suggested = format!(
            "zinc-problem-report-{}.zip",
            daily_log::day_string(daily_log::today_days())
        );
        let rx = cx.prompt_for_new_path(Path::new("."), Some(suggested.as_str()));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let chosen = match rx.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            let _ = this.update(cx, |state, cx| match chosen {
                Some(path) => state.save_log_zip_to(&path, cx),
                None => state.toast("Report not saved", None, ToastKind::Info, cx),
            });
        })
        .detach();
    }

    /// Write the problem report and recent logs to `dest` as a zip.
    pub fn save_log_zip_to(&mut self, dest: &Path, cx: &mut Context<Self>) {
        daily_log::flush_logs();
        let facts = report_facts(self.is_demo);
        let log_dir = zn_ui_theme::telemetry::log_dir();
        match save_log_bundle(dest, &log_dir, &facts, daily_log::today_days()) {
            Ok(count) => self.toast(
                "Report saved",
                Some(format!(
                    "{} in {}. Passwords, keys and your user folder were removed.",
                    plural(count, "file", "files"),
                    dest.display()
                )),
                ToastKind::Success,
                cx,
            ),
            Err(e) => self.toast("Could not save the report", Some(e.to_string()), ToastKind::Error, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_base::traits::SqlValue;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "zn-maintenance-extra-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn insert_attachment(db: &RusqliteBackend, key: &str, link_mode: &str, path: Option<&str>, data: &str) {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES(?, 'attachment', NULL, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(data.to_owned()),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, 'application/pdf', ?, NULL)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(link_mode.to_owned()),
                path.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
            ],
        )
        .unwrap();
    }

    fn stored_path(db: &RusqliteBackend, key: &str) -> Option<String> {
        db.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()[0]
            .get_str("path")
            .map(str::to_owned)
    }

    #[test]
    fn relink_finds_moved_files_under_the_chosen_folder() {
        let tmp = TempDir::new("relink");
        let library = tmp.0.join("library");
        let moved = tmp.0.join("moved").join("deep").join("er");
        fs::create_dir_all(&library).unwrap();
        fs::create_dir_all(&moved).unwrap();
        fs::write(moved.join("Smith 2020 notes.pdf"), b"%PDF-1").unwrap();
        // Two files with the same name: never guessed.
        fs::create_dir_all(tmp.0.join("moved").join("a")).unwrap();
        fs::create_dir_all(tmp.0.join("moved").join("b")).unwrap();
        fs::write(tmp.0.join("moved").join("a").join("twin.pdf"), b"%PDF-a").unwrap();
        fs::write(tmp.0.join("moved").join("b").join("twin.pdf"), b"%PDF-bb").unwrap();
        // A file that is fine where it is.
        let fine = library.join("fine.pdf");
        fs::write(&fine, b"%PDF-1").unwrap();
        let fine_path = fine.to_string_lossy().into_owned();

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_attachment(
            &db,
            "MOVED001",
            "linked_file",
            Some("C:/old/place/Smith 2020 notes.pdf"),
            r#"{"path":"C:/old/place/Smith 2020 notes.pdf","linkMode":"linked_file"}"#,
        );
        insert_attachment(
            &db,
            "TWIN0001",
            "linked_file",
            Some("C:/old/place/twin.pdf"),
            r#"{"path":"C:/old/place/twin.pdf","linkMode":"linked_file"}"#,
        );
        insert_attachment(
            &db,
            "GONE0001",
            "linked_file",
            Some("C:/old/place/nowhere.pdf"),
            r#"{"path":"C:/old/place/nowhere.pdf","linkMode":"linked_file"}"#,
        );
        insert_attachment(
            &db,
            "FINE0001",
            "linked_file",
            Some(&fine_path),
            r#"{"path":"fine.pdf","linkMode":"linked_file"}"#,
        );

        let profiles = tmp.0.join("no-zotero-profiles");
        let report = relink_missing_files_with(
            &db,
            &library,
            &tmp.0.join("moved"),
            Some(profiles.as_path()),
        )
        .unwrap();
        assert!(report.applied);
        assert_eq!(report.already_ok, 1);
        assert_eq!(report.updates.len(), 1, "{report:?}");
        assert_eq!(report.updates[0].key, "MOVED001");

        let found = stored_path(&db, "MOVED001").unwrap();
        assert!(found.ends_with("Smith 2020 notes.pdf"), "{found}");
        assert!(Path::new(&found).is_file());
        assert_eq!(
            stored_path(&db, "TWIN0001").as_deref(),
            Some("C:/old/place/twin.pdf"),
            "an ambiguous name is left alone"
        );
        assert_eq!(
            stored_path(&db, "GONE0001").as_deref(),
            Some("C:/old/place/nowhere.pdf")
        );
        assert_eq!(stored_path(&db, "FINE0001").as_deref(), Some(fine_path.as_str()));

        let (title, detail) = relink_message(&report);
        assert_eq!(title, "Relinked 1 file");
        assert!(detail.contains("2 files still missing"), "{detail}");

        // Running it again changes nothing.
        let again = relink_missing_files_with(&db, &library, &tmp.0.join("moved"), Some(profiles.as_path())).unwrap();
        assert!(again.updates.is_empty());
        assert!(!again.applied);
    }

    #[test]
    fn relink_refuses_a_folder_that_does_not_exist() {
        let tmp = TempDir::new("relink-missing");
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let err = relink_missing_files_with(&db, &tmp.0, &tmp.0.join("nope"), Some(tmp.0.join("p").as_path())).unwrap_err();
        assert!(err.to_string().contains("is not a folder"), "{err}");
    }

    fn zotero_fixture(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let z = RusqliteBackend::open_file(&dir.join("zotero.sqlite").to_string_lossy()).unwrap();
        z.execute_batch(
            "CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT);
             INSERT INTO libraries VALUES (1, 'user');
             CREATE TABLE syncedSettings (setting TEXT, libraryID INT, value TEXT, version INT, synced INT);
             INSERT INTO syncedSettings VALUES ('tagColors', 1, '[{\"name\":\"Starred\",\"color\":\"#FFD400\"},{\"name\":\"ml\",\"color\":\"#FF6666\"}]', 1, 1);
             CREATE TABLE savedSearches (savedSearchID INTEGER PRIMARY KEY, savedSearchName TEXT);
             CREATE TABLE savedSearchConditions (savedSearchID INT, searchConditionID INT, condition TEXT, operator TEXT, value TEXT);
             INSERT INTO savedSearches VALUES (1, 'Zebras'), (2, 'Empty'), (3, 'Already here');
             INSERT INTO savedSearchConditions VALUES (1, 1, 'title', 'contains', 'zebra'), (1, 2, 'creator', 'is', 'Lee'), (2, 1, 'libraryID', 'is', '1'), (3, 1, 'title', 'contains', 'x');",
        )
        .unwrap();
    }

    #[test]
    fn tag_colors_come_from_a_copy_and_existing_colours_win() {
        let tmp = TempDir::new("tagcolors");
        let zdir = tmp.0.join("Zotero");
        zotero_fixture(&zdir);
        let before = fs::read(zdir.join("zotero.sqlite")).unwrap();

        let colors = zotero_tag_colors(&zdir).unwrap();
        assert_eq!(colors.len(), 2);
        assert_eq!(colors[0].name, "Starred");

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO meta(name, value) VALUES('tagColors', ?)",
            &[SqlValue::Text(r##"[{"name":"Starred","color":"#00AA00","position":0}]"##.to_owned())],
        )
        .unwrap();
        assert_eq!(import_tag_colors(&db, &colors).unwrap(), 1);
        let stored: Vec<TagColor> = serde_json::from_str(
            db.query_rows("SELECT value FROM meta WHERE name = 'tagColors'", &[]).unwrap()[0]
                .get_str("value")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].color, "#00AA00", "a colour set here is kept");
        assert_eq!(stored[1].name, "ml");
        assert_eq!(import_tag_colors(&db, &colors).unwrap(), 0, "a second run adds nothing");

        // Zotero's own file was only read.
        assert_eq!(fs::read(zdir.join("zotero.sqlite")).unwrap(), before);
    }

    #[test]
    fn tag_colors_report_a_folder_without_a_zotero_database() {
        let tmp = TempDir::new("nozotero");
        let err = zotero_tag_colors(&tmp.0).unwrap_err();
        assert!(err.to_string().contains("no zotero.sqlite"), "{err}");
    }

    #[test]
    fn saved_searches_import_skips_names_you_have_and_searches_without_conditions() {
        let tmp = TempDir::new("searches");
        let zdir = tmp.0.join("Zotero");
        zotero_fixture(&zdir);
        let found = zotero_saved_searches(&zdir).unwrap();
        assert_eq!(found.len(), 3);

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_saved_search(
            &db,
            &json!({"name": "already here", "conditions": [{"field": "title", "operator": "contains", "value": "y"}]}),
            &SystemClock,
        )
        .unwrap();

        let report = import_saved_searches(&db, &found).unwrap();
        assert_eq!(report.found, 3);
        assert_eq!(report.added, 1);
        assert_eq!(report.existing, 1, "the name match ignores case");
        assert_eq!(report.no_conditions, 1);
        let names: Vec<String> = list_saved_searches(&db).unwrap().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"Zebras".to_owned()), "{names:?}");
        assert_eq!(names.len(), 2);
        let zebras = list_saved_searches(&db)
            .unwrap()
            .into_iter()
            .find(|s| s.name == "Zebras")
            .unwrap();
        assert_eq!(zebras.conditions.len(), 2);

        let again = import_saved_searches(&db, &found).unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(again.existing, 2);
        let (title, _) = saved_search_message(&report);
        assert_eq!(title, "Imported 1 saved search");
    }

    fn write_style(dir: &Path, id: &str, parent: Option<&str>) {
        fs::create_dir_all(dir).unwrap();
        let link = parent
            .map(|p| {
                format!(
                    r#"<link href="http://www.zotero.org/styles/{p}" rel="independent-parent"/>"#
                )
            })
            .unwrap_or_default();
        let body = if parent.is_some() { "" } else { "<citation/>" };
        fs::write(
            dir.join(format!("{id}.csl")),
            format!(
                r#"<?xml version="1.0"?><style xmlns="http://purl.org/net/xbiblio/csl"><info><title>{id}</title><id>http://www.zotero.org/styles/{id}</id>{link}</info>{body}</style>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn remove_style_deletes_a_custom_style_and_refuses_protected_ones() {
        let tmp = TempDir::new("styles");
        let user = tmp.0.join("styles");
        let library = tmp.0.join("library-styles");
        write_style(&user, "my-custom", None);
        write_style(&user, "apa", None);
        write_style(&user, "in-use-style", None);
        write_style(&user, "parent-style", None);
        write_style(&library, "journal-of-x", Some("parent-style"));
        write_style(&library, "from-library", None);
        let dirs = vec![user.clone(), library.clone()];

        assert_eq!(
            remove_installed_style(&dirs, "apa", "vancouver").unwrap_err(),
            RemoveStyleError::Default("apa".to_owned())
        );
        assert_eq!(
            remove_installed_style(&dirs, "in-use-style", "In-Use-Style").unwrap_err(),
            RemoveStyleError::InUse("in-use-style".to_owned())
        );
        let err = remove_installed_style(&dirs, "parent-style", "vancouver").unwrap_err();
        assert_eq!(
            err,
            RemoveStyleError::Parent {
                id: "parent-style".to_owned(),
                dependents: vec!["journal-of-x".to_owned()]
            }
        );
        assert!(err.to_string().contains("Remove it first"), "{err}");
        assert_eq!(
            remove_installed_style(&dirs, "missing", "vancouver").unwrap_err(),
            RemoveStyleError::NotInstalled("missing".to_owned())
        );
        assert_eq!(
            remove_installed_style(&dirs, "../escape", "vancouver").unwrap_err(),
            RemoveStyleError::Invalid("../escape".to_owned())
        );
        assert!(user.join("apa.csl").is_file());
        assert!(user.join("parent-style.csl").is_file());

        // A custom style goes, and so does one that only the library folder has.
        let removed = remove_installed_style(&dirs, "my-custom", "vancouver").unwrap();
        assert_eq!(removed, user.join("my-custom.csl"));
        assert!(!user.join("my-custom.csl").exists());
        remove_installed_style(&dirs, "from-library", "vancouver").unwrap();
        assert!(!library.join("from-library.csl").exists());

        // Once the dependent style is gone, its parent can go too.
        remove_installed_style(&dirs, "journal-of-x", "vancouver").unwrap();
        remove_installed_style(&dirs, "parent-style", "vancouver").unwrap();
        assert!(!user.join("parent-style.csl").exists());
    }

    #[test]
    fn parent_link_is_read_from_either_quote_style() {
        assert_eq!(
            independent_parent(r#"<link href="http://www.zotero.org/styles/nature/" rel="independent-parent"/>"#),
            Some("nature".to_owned())
        );
        assert_eq!(
            independent_parent("<link rel='independent-parent' href='http://x/styles/Cell'/>"),
            Some("cell".to_owned())
        );
        assert_eq!(
            independent_parent(r#"<link href="http://x/styles/a" rel="self"/>"#),
            None
        );
    }

    #[test]
    fn log_bundle_holds_a_report_and_redacted_logs() {
        let tmp = TempDir::new("bundle");
        let today = daily_log::days_from_civil(2026, 12, 4);
        let day = daily_log::day_string(today);
        let log_dir = tmp.0.join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join(daily_log::file_name(&day, false)),
            concat!(
                r#"{"time":"2026-12-04T10:00:00.000Z","level":"error","area":"sync","message":"push failed with password=hunter2xx"}"#,
                "\n",
                r#"{"time":"2026-12-04T10:01:00.000Z","level":"info","area":"ui","message":"opened D:\\Users\\alice\\lib.sqlite"}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(log_dir.join("zinc.log"), "old line Bearer abcdef1234567890\n").unwrap();
        fs::write(log_dir.join("last-crash.log"), "message: boom\n").unwrap();
        fs::write(log_dir.join("unrelated.txt"), "not a log").unwrap();

        let dest = tmp.0.join("report.zip");
        let facts = vec![("Version".to_owned(), "9.9.9".to_owned())];
        let count = save_log_bundle(&dest, &log_dir, &facts, today).unwrap();
        assert_eq!(count, 4);

        let files = zn_sync::websync::zip::read_zip(&fs::read(&dest).unwrap()).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "report.txt",
                format!("logs/{}", daily_log::file_name(&day, false)).as_str(),
                "logs/zinc.log",
                "logs/last-crash.log"
            ]
        );
        let text = |name: &str| {
            String::from_utf8(files.iter().find(|f| f.name == name).unwrap().data.clone()).unwrap()
        };
        let report = text("report.txt");
        assert!(report.contains("Version: 9.9.9"), "{report}");
        assert!(report.contains("Errors in this log: 1 error, 0 fatal, 0 warning"), "{report}");
        for (name, body) in files.iter().map(|f| (&f.name, String::from_utf8_lossy(&f.data))) {
            assert!(!body.contains("hunter2xx"), "{name}");
            assert!(!body.contains("abcdef1234567890"), "{name}");
            assert!(!body.contains("alice"), "{name}");
        }
        assert!(text("logs/zinc.log").contains("Bearer [REDACTED]"));
    }

    #[test]
    fn tail_keeps_whole_lines_from_the_newest_end() {
        let text = "first line\nsecond line\nthird line\n";
        assert_eq!(tail_text(text, 1000), text);
        assert_eq!(tail_text(text, 15), "third line\n");
    }
}
