//! The open library windows and tabs from when Zinc was last used, kept in `open-tabs.json` in
//! the config folder and opened again at the next start.
//!
//! Compatibility: the first window's fields live at the top level (`tabs`, `pinned`, `active`,
//! `split`, `libraryTabs`, `activeLibraryTab`, plus the newer `libraryTab` and `frame`), and any
//! further windows live in `windows`. Older Zinc builds ignore unknown fields and still read the
//! first window cleanly; older files without `windows`, `libraryTab`, `frame`, or per-tab search
//! and selection still read cleanly here.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::{App, Entity, Global};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::window_frame::SavedWindowFrame;

use super::persistence::bg_persist;
use super::tabs::{LibraryTabSnapshot, next_close_seq};
use super::*;

const OPEN_TABS_FILE: &str = "open-tabs.json";
const MAX_SAVED_WINDOWS: usize = 32;
const MAX_SAVED_TABS: usize = 128;
const MAX_SAVED_LIBRARY_TABS: usize = 32;
const MAX_CLOSED_WINDOWS: usize = 10;

/// A tab that can be opened again. New Tab pages and Settings hold nothing to come back to, and
/// chats are not kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SavedTab {
    Library,
    Reader { key: String, item: String, title: String },
    Note { key: String, title: String },
}

impl SavedTab {
    fn tab(&self) -> ActiveTab {
        match self {
            Self::Library => ActiveTab::Library,
            Self::Reader { key, .. } => ActiveTab::Reader(key.clone()),
            Self::Note { key, .. } => ActiveTab::Note(key.clone()),
        }
    }
}

/// Collection/view, quick search, and selected paper of a library tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLibraryState {
    pub library_id: i64,
    pub view: LibraryView,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<QuickSearchMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

/// An extra library tab saved in `open-tabs.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLibraryTab {
    pub title: String,
    pub library_id: i64,
    pub view: LibraryView,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<QuickSearchMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSplit {
    pub side_by_side: bool,
    pub primary: usize,
    pub secondary: usize,
    pub ratio: f32,
}

/// Everything saved for one open library window. Tabs are named by their place in `tabs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedWindow {
    /// In the order of the tab strip.
    pub tabs: Vec<SavedTab>,
    #[serde(default)]
    pub pinned: Vec<usize>,
    /// The tab that was shown; none when it was one that does not come back.
    #[serde(default)]
    pub active: Option<usize>,
    #[serde(default)]
    pub split: Option<SavedSplit>,
    /// Further tabs that show a library.
    #[serde(default)]
    pub library_tabs: Vec<SavedLibraryTab>,
    #[serde(default)]
    pub active_library_tab: Option<usize>,
    /// State of the primary library tab (collection/view, search, and selected paper).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_tab: Option<SavedLibraryState>,
    /// Position, size, screen, and maximized/fullscreen state of this window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<SavedWindowFrame>,
}

/// All open library windows saved for one library.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedSession {
    /// The library file the windows belong to.
    pub library: String,
    /// Open windows in order; `windows[0]` is written at the top level for older Zinc versions.
    pub windows: Vec<SavedWindow>,
}

fn no_extra_windows(windows: &[SavedWindow]) -> bool {
    windows.is_empty()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenTabsWire<'a> {
    library: &'a str,
    #[serde(flatten)]
    primary: &'a SavedWindow,
    #[serde(skip_serializing_if = "no_extra_windows")]
    windows: &'a [SavedWindow],
}

pub fn open_tabs_path() -> Option<PathBuf> {
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join(OPEN_TABS_FILE))
}

/// Serializes `session` in the forward- and backward-compatible `open-tabs.json` format.
/// Returns `Ok(None)` if `session.windows` is empty.
pub fn serialize_saved_session(session: &SavedSession) -> Result<Option<String>, serde_json::Error> {
    let Some((primary, rest)) = session.windows.split_first() else {
        return Ok(None);
    };
    let wire = OpenTabsWire {
        library: &session.library,
        primary,
        windows: rest,
    };
    serde_json::to_string(&wire).map(Some)
}

fn has_window_fields(obj: &Map<String, Value>) -> bool {
    obj.get("tabs").is_some_and(Value::is_array)
        || obj.get("libraryTab").is_some_and(Value::is_object)
        || obj.get("frame").is_some_and(Value::is_object)
}

/// Parses `open-tabs.json` fault-tolerantly: corrupt or unknown tabs, library tabs, splits,
/// frames, or secondary windows are skipped individually so a partly readable file never blocks
/// startup and still restores everything that is intact.
pub fn parse_saved_session(raw: &[u8]) -> Option<SavedSession> {
    let Value::Object(root) = serde_json::from_slice::<Value>(raw).ok()? else {
        return None;
    };
    let library = root
        .get("library")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let mut windows = Vec::new();
    if has_window_fields(&root) {
        windows.push(parse_window(&root));
    }
    if let Some(Value::Array(extra)) = root.get("windows") {
        for item in extra.iter().take(MAX_SAVED_WINDOWS * 4) {
            if windows.len() >= MAX_SAVED_WINDOWS {
                break;
            }
            if let Value::Object(obj) = item
                && has_window_fields(obj)
            {
                windows.push(parse_window(obj));
            }
        }
    }
    if windows.is_empty() {
        return None;
    }
    Some(SavedSession { library, windows })
}

fn parse_window(obj: &Map<String, Value>) -> SavedWindow {
    let mut tabs = Vec::new();
    let mut tab_remap: Vec<Option<usize>> = Vec::new();
    if let Some(Value::Array(arr)) = obj.get("tabs") {
        let cap = arr.len().min(MAX_SAVED_TABS);
        tab_remap.reserve(cap);
        for item in arr.iter().take(MAX_SAVED_TABS) {
            if let Ok(tab) = serde_json::from_value::<SavedTab>(item.clone()) {
                tab_remap.push(Some(tabs.len()));
                tabs.push(tab);
            } else {
                tab_remap.push(None);
            }
        }
    }
    let remap_tab = |old_ix: usize| tab_remap.get(old_ix).copied().flatten();

    let mut pinned = Vec::new();
    if let Some(Value::Array(arr)) = obj.get("pinned") {
        for item in arr.iter().take(MAX_SAVED_TABS * 4) {
            if let Some(ix) = item
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(remap_tab)
            {
                pinned.push(ix);
            }
        }
        pinned.sort_unstable();
        pinned.dedup();
    }

    let active = obj
        .get("active")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .and_then(remap_tab);

    let split = obj
        .get("split")
        .and_then(|val| parse_split(val, remap_tab));

    let mut library_tabs = Vec::new();
    let mut lib_remap: Vec<Option<usize>> = Vec::new();
    if let Some(Value::Array(arr)) = obj.get("libraryTabs") {
        let cap = arr.len().min(MAX_SAVED_LIBRARY_TABS);
        lib_remap.reserve(cap);
        for item in arr.iter().take(MAX_SAVED_LIBRARY_TABS) {
            if let Some(tab) = parse_library_tab(item) {
                lib_remap.push(Some(library_tabs.len()));
                library_tabs.push(tab);
            } else {
                lib_remap.push(None);
            }
        }
    }
    let active_library_tab = obj
        .get("activeLibraryTab")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|old_ix| lib_remap.get(old_ix).copied().flatten());

    let library_tab = obj.get("libraryTab").and_then(parse_library_state);
    let frame = obj.get("frame").and_then(parse_frame);

    SavedWindow {
        tabs,
        pinned,
        active,
        split,
        library_tabs,
        active_library_tab,
        library_tab,
        frame,
    }
}

fn parse_split(val: &Value, remap: impl Fn(usize) -> Option<usize>) -> Option<SavedSplit> {
    let obj = val.as_object()?;
    let side_by_side = obj.get("sideBySide")?.as_bool()?;
    let primary = obj
        .get("primary")?
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(&remap)?;
    let secondary = obj
        .get("secondary")?
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(&remap)?;
    let ratio = obj.get("ratio")?.as_f64()? as f32;
    if !ratio.is_finite() {
        return None;
    }
    Some(SavedSplit {
        side_by_side,
        primary,
        secondary,
        ratio,
    })
}

fn parse_library_state(val: &Value) -> Option<SavedLibraryState> {
    let obj = val.as_object()?;
    let library_id = obj.get("libraryId")?.as_i64()?;
    let view: LibraryView = serde_json::from_value(obj.get("view")?.clone()).ok()?;
    let search = obj
        .get("search")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let search_mode = obj
        .get("searchMode")
        .and_then(|v| serde_json::from_value::<QuickSearchMode>(v.clone()).ok());
    let selected = obj
        .get("selected")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(SavedLibraryState {
        library_id,
        view,
        search,
        search_mode,
        selected,
    })
}

fn parse_library_tab(val: &Value) -> Option<SavedLibraryTab> {
    let obj = val.as_object()?;
    let title = obj.get("title")?.as_str()?.to_owned();
    let library_id = obj.get("libraryId")?.as_i64()?;
    let view: LibraryView = serde_json::from_value(obj.get("view")?.clone()).ok()?;
    let search = obj
        .get("search")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let search_mode = obj
        .get("searchMode")
        .and_then(|v| serde_json::from_value::<QuickSearchMode>(v.clone()).ok());
    let selected = obj
        .get("selected")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(SavedLibraryTab {
        title,
        library_id,
        view,
        search,
        search_mode,
        selected,
    })
}

fn parse_frame(val: &Value) -> Option<SavedWindowFrame> {
    let frame: SavedWindowFrame = serde_json::from_value(val.clone()).ok()?;
    SavedWindowFrame::new(frame.rect(), frame.state, frame.display)
}

/// Reads `open-tabs.json` if it exists, is readable, and belongs to `db_path`.
pub fn read_saved_session(db_path: &str) -> Option<SavedSession> {
    if db_path.is_empty() || db_path == ":memory:" {
        return None;
    }
    let path = open_tabs_path()?;
    let raw = std::fs::read(&path).ok()?;
    let Some(saved) = parse_saved_session(&raw) else {
        eprintln!(
            "zinc-gpui: could not read the windows and tabs that were open in {}",
            path.display()
        );
        return None;
    };
    (saved.library == db_path).then_some(saved)
}

/// Writes `session` to `open-tabs.json` via the coalesced atomic writer.
pub fn save_saved_session(session: &SavedSession) {
    if session.library.is_empty() || session.library == ":memory:" || session.windows.is_empty() {
        return;
    }
    let Some(path) = open_tabs_path() else {
        return;
    };
    match serialize_saved_session(session) {
        Ok(Some(content)) => bg_persist::save(path, content),
        Ok(None) => {}
        Err(err) => eprintln!("zinc-gpui: could not save the open tabs: {err}"),
    }
}

/// True when persistence runs synchronously (unit tests and `EnvIsolationGuard`-isolated UI tests).
pub fn persist_sync_for_tests() -> bool {
    bg_persist::should_persist_sync()
}

/// Writes `session` to `open-tabs.json` and flushes pending writes synchronously (used on quit
/// or when closing the last window).
pub fn save_saved_session_now(session: &SavedSession) {
    save_saved_session(session);
    bg_persist::flush();
}

#[derive(Debug, Clone)]
struct ClosedWindowEntry {
    closed_at: u64,
    window: SavedWindow,
}

/// Library windows closed on purpose while other library windows remained open, most recent last.
#[derive(Default)]
pub struct ClosedWindows {
    entries: Vec<ClosedWindowEntry>,
}

impl Global for ClosedWindows {}

impl ClosedWindows {
    pub fn push(&mut self, window: SavedWindow) {
        if self.entries.len() >= MAX_CLOSED_WINDOWS {
            let overflow = self.entries.len() + 1 - MAX_CLOSED_WINDOWS;
            self.entries.drain(0..overflow);
        }
        self.entries.push(ClosedWindowEntry {
            closed_at: next_close_seq(),
            window,
        });
    }

    pub fn last_seq(&self) -> Option<u64> {
        self.entries.last().map(|e| e.closed_at)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn pop(&mut self) -> Option<SavedWindow> {
        self.entries.pop().map(|e| e.window)
    }
}

/// Records a library window that the user closed on purpose, so `Ctrl+Shift+T` can bring it back.
pub fn record_closed_window(window: SavedWindow, cx: &mut App) {
    cx.default_global::<ClosedWindows>().push(window);
}

/// Whether at least one closed library window is waiting to be reopened.
pub fn has_closed_window(cx: &App) -> bool {
    cx.try_global::<ClosedWindows>()
        .is_some_and(|cw| !cw.is_empty())
}

/// True when the last closed library window was closed more recently than the last closed tab in
/// `st`.
pub fn closed_window_is_most_recent(st: &AppState, cx: &App) -> bool {
    let Some(win_seq) = cx.try_global::<ClosedWindows>().and_then(ClosedWindows::last_seq) else {
        return false;
    };
    st.closed_tab_history
        .last()
        .is_none_or(|tab| win_seq > tab.closed_at)
}

impl AppState {
    /// Fast, allocation-free hash of the fields written to `open-tabs.json`, so unrelated
    /// `AppState::notify()` events skip snapshotting and debounced persistence in O(1).
    pub fn session_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.reopen_tabs.hash(&mut h);
        self.db_path.hash(&mut h);
        self.active_tab.hash(&mut h);
        self.tab_strip_order.hash(&mut h);
        // Hash pinned tabs order-independently since `HashSet` iteration order is arbitrary.
        let mut pinned_xor = 0u64;
        for tab in &self.pinned_tabs {
            let mut th = DefaultHasher::new();
            tab.hash(&mut th);
            pinned_xor ^= th.finish();
        }
        self.pinned_tabs.len().hash(&mut h);
        pinned_xor.hash(&mut h);
        if let Some(split) = &self.tab_split {
            true.hash(&mut h);
            split.orientation.hash(&mut h);
            split.primary.hash(&mut h);
            split.secondary.hash(&mut h);
            split.ratio.to_bits().hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        for t in &self.reader_tabs {
            t.id.hash(&mut h);
            t.item_key.hash(&mut h);
            t.title.hash(&mut h);
        }
        for t in &self.note_tabs {
            t.id.hash(&mut h);
            t.title.hash(&mut h);
        }
        self.library_id.hash(&mut h);
        self.view.hash(&mut h);
        self.filter_query.hash(&mut h);
        self.qmode.hash(&mut h);
        self.primary_selected.hash(&mut h);
        self.active_library_tab_id.hash(&mut h);
        if let Some(primary) = &self.tabs_rt.primary_library_tab {
            true.hash(&mut h);
            primary.library_id.hash(&mut h);
            primary.view.hash(&mut h);
            primary.filter_query.hash(&mut h);
            primary.qmode.hash(&mut h);
            primary.selected_key.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        for t in &self.extra_library_tabs {
            t.id.hash(&mut h);
            t.title.hash(&mut h);
            t.library_id.hash(&mut h);
            t.view.hash(&mut h);
            t.filter_query.hash(&mut h);
            t.qmode.hash(&mut h);
            t.selected_key.hash(&mut h);
        }
        if let Some(frame) = &self.window_frame {
            true.hash(&mut h);
            frame.x.to_bits().hash(&mut h);
            frame.y.to_bits().hash(&mut h);
            frame.width.to_bits().hash(&mut h);
            frame.height.to_bits().hash(&mut h);
            frame.state.hash(&mut h);
            frame.display.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        h.finish()
    }

    /// Snapshot of this window's tabs, split, library tabs (collection, search, selection), and
    /// window frame.
    pub fn saved_window(&self) -> SavedWindow {
        let tabs: Vec<SavedTab> = self
            .all_tabs_in_order()
            .iter()
            .filter_map(|tab| match tab {
                ActiveTab::Library => Some(SavedTab::Library),
                ActiveTab::Reader(id) => {
                    let info = self.reader_tabs.iter().find(|t| t.id == *id)?;
                    Some(SavedTab::Reader {
                        key: id.clone(),
                        item: info.item_key.clone(),
                        title: info.title.clone(),
                    })
                }
                ActiveTab::Note(id) => {
                    let info = self.note_tabs.iter().find(|t| t.id == *id)?;
                    Some(SavedTab::Note {
                        key: id.clone(),
                        title: info.title.clone(),
                    })
                }
                ActiveTab::NewTab(_) | ActiveTab::Settings | ActiveTab::Chat(_) => None,
            })
            .collect();
        let place = |tab: &ActiveTab| tabs.iter().position(|saved| saved.tab() == *tab);
        let split = self.tab_split.as_ref().and_then(|split| {
            Some(SavedSplit {
                side_by_side: split.orientation == SplitTabOrientation::Vertical,
                primary: place(&split.primary)?,
                secondary: place(&split.secondary)?,
                ratio: split.ratio,
            })
        });
        let mut pinned: Vec<usize> = self.pinned_tabs.iter().filter_map(place).collect();
        pinned.sort_unstable();
        let active = place(&self.active_tab);
        let primary_lib = self.primary_library_tab_snapshot();
        let library_tab = Some(SavedLibraryState {
            library_id: primary_lib.library_id,
            view: primary_lib.view,
            search: primary_lib.filter_query,
            search_mode: Some(primary_lib.qmode),
            selected: primary_lib.selected_key,
        });
        let library_tabs = self
            .extra_library_tabs
            .iter()
            .map(|t| {
                if self.active_library_tab_id.as_deref() == Some(t.id.as_str()) {
                    let title = if t.library_id != self.library_id || t.view != self.view {
                        self.library_tab_title(self.library_id, &self.view)
                    } else {
                        t.title.clone()
                    };
                    SavedLibraryTab {
                        title,
                        library_id: self.library_id,
                        view: self.view.clone(),
                        search: self.filter_query.clone(),
                        search_mode: Some(self.qmode),
                        selected: self.primary_selected.clone(),
                    }
                } else {
                    SavedLibraryTab {
                        title: t.title.clone(),
                        library_id: t.library_id,
                        view: t.view.clone(),
                        search: t.filter_query.clone(),
                        search_mode: Some(t.qmode),
                        selected: t.selected_key.clone(),
                    }
                }
            })
            .collect();
        SavedWindow {
            tabs,
            pinned,
            active,
            split,
            library_tabs,
            active_library_tab: self
                .active_library_tab_id
                .as_ref()
                .and_then(|id| self.extra_library_tabs.iter().position(|t| t.id == *id)),
            library_tab,
            frame: self.window_frame.clone(),
        }
    }

    /// Single-window session to save, or `None` if the setting is off, or where the library itself
    /// does not stay (the sample library, or a `.bib` file opened on its own).
    fn open_tabs(&self) -> Option<SavedSession> {
        if !self.reopen_tabs || self.is_demo || self.db_path.is_empty() || self.db_path == ":memory:"
        {
            return None;
        }
        Some(SavedSession {
            library: self.db_path.clone(),
            windows: vec![self.saved_window()],
        })
    }

    /// Restores one [`SavedWindow`] into `self`, leaving out papers, notes, collections and saved
    /// searches that are gone without showing a message. With `show_library` the tabs are there
    /// but the library is shown, and no document tab opens its file yet (for a start after a
    /// crash). A tab already shown (such as one asked for on the command line) stays in front.
    /// Hidden tabs (PDFs, notes, web/image tabs, inactive library tabs, and even the active
    /// library tab when another tab is in front) do not load their content until shown.
    pub fn restore_saved_window(
        &mut self,
        saved: SavedWindow,
        show_library: bool,
        cx: &mut Context<Self>,
    ) {
        self.sync_tab_strip_order();
        // The place each saved tab has now, `None` for those that are gone.
        let restored: Vec<Option<ActiveTab>> =
            saved.tabs.iter().map(|tab| self.restore_tab(tab)).collect();
        let tab_at = |ix: usize| restored.get(ix).cloned().flatten();
        self.tab_strip_order = restored.iter().flatten().cloned().collect();
        self.pinned_tabs
            .extend(saved.pinned.iter().filter_map(|ix| tab_at(*ix)));
        self.sync_tab_strip_order();
        if !self.reader_tabs.is_empty() {
            zn_ui_theme::ensure_font_family_loaded(cx, "Literata");
            zn_ui_theme::ensure_font_family_loaded(cx, "Source Serif 4");
        }

        let primary_snap = saved
            .library_tab
            .map(|lib| self.validate_primary_library_state(lib));
        let mut library_tabs: Vec<Option<String>> = Vec::with_capacity(saved.library_tabs.len());
        for tab in saved.library_tabs {
            library_tabs.push(self.restore_library_tab(tab));
        }

        let restore_active = !show_library && self.active_tab == ActiveTab::Library;
        if restore_active {
            let active = saved.active.and_then(tab_at).unwrap_or(ActiveTab::Library);
            self.tab_split = saved.split.and_then(|split| {
                let (primary, secondary) = (tab_at(split.primary)?, tab_at(split.secondary)?);
                let focused = if active == primary {
                    SplitTabPane::Primary
                } else if active == secondary {
                    SplitTabPane::Secondary
                } else {
                    return None;
                };
                (primary != secondary).then_some(TabSplitState {
                    orientation: if split.side_by_side {
                        SplitTabOrientation::Vertical
                    } else {
                        SplitTabOrientation::Horizontal
                    },
                    primary,
                    secondary,
                    focused,
                    ratio: split.ratio.clamp(0.20, 0.80),
                })
            });
            self.active_tab = active;
        }
        self.sync_reader_page_registry(cx);

        let active_extra_id = saved
            .active_library_tab
            .and_then(|ix| library_tabs.get(ix).cloned().flatten());
        let target_snap = if let Some(extra_id) = active_extra_id {
            self.tabs_rt.primary_library_tab =
                Some(primary_snap.unwrap_or_else(|| self.current_library_tab_snapshot()));
            let snap = self
                .extra_library_tabs
                .iter()
                .find(|t| t.id == extra_id)
                .map(LibraryTabSnapshot::from);
            self.active_library_tab_id = Some(extra_id);
            snap
        } else {
            self.active_library_tab_id = None;
            self.tabs_rt.primary_library_tab = primary_snap.clone();
            primary_snap
        };

        if let Some(snap) = target_snap {
            if self.is_tab_visible(&ActiveTab::Library) {
                self.apply_library_tab_state(snap, false, false, false, cx);
                return;
            }
            self.defer_library_tab_state(snap);
        }
        cx.notify();
    }

    /// Opens the first window's tabs saved in `open-tabs.json` again, if the setting is on and
    /// they belong to this library.
    pub fn restore_open_tabs(&mut self, show_library: bool, cx: &mut Context<Self>) {
        if !self.reopen_tabs || self.is_demo {
            return;
        }
        let Some(saved) = read_saved_session(&self.db_path) else {
            return;
        };
        let Some(first) = saved.windows.into_iter().next() else {
            return;
        };
        self.restore_saved_window(first, show_library, cx);
    }

    fn validate_primary_library_state(&self, saved: SavedLibraryState) -> LibraryTabSnapshot {
        let library_exists = self.libraries.iter().any(|l| l.id == saved.library_id);
        let view_exists = library_exists && self.library_view_exists(saved.library_id, &saved.view);
        let (library_id, view) = if view_exists {
            (saved.library_id, saved.view)
        } else {
            (USER_LIBRARY, LibraryView::MyLibrary)
        };
        let selected_key = saved
            .selected
            .filter(|key| self.item_in_use(key).is_some());
        LibraryTabSnapshot {
            library_id,
            view,
            filter_query: saved.search,
            qmode: saved.search_mode.unwrap_or(self.qmode),
            selected_key,
        }
    }

    fn library_view_exists(&self, library_id: i64, view: &LibraryView) -> bool {
        match view {
            LibraryView::Collection(key) => zn_db::db::collections::get_collection(&*self.db, key)
                .ok()
                .flatten()
                .is_some_and(|col| col.library_id.unwrap_or(USER_LIBRARY) == library_id),
            LibraryView::SavedSearch(key) => {
                zn_search::searches::store::get_saved_search(&*self.db, key)
                    .ok()
                    .flatten()
                    .is_some()
            }
            _ => true,
        }
    }

    fn restore_tab(&mut self, saved: &SavedTab) -> Option<ActiveTab> {
        match saved {
            SavedTab::Library => {}
            SavedTab::Reader { key, item, title } => {
                if self.reader_tabs.iter().any(|t| t.id == *key) {
                    return None;
                }
                let detail = self.item_in_use(key)?;
                // The paper may have another title now.
                let current = detail
                    .data
                    .get("parentItem")
                    .and_then(Value::as_str)
                    .map(|parent| self.item_in_use(parent).ok_or(()))
                    .transpose()
                    .ok()?
                    .and_then(|parent| Some(parent.data.get("title")?.as_str()?.to_owned()))
                    .filter(|current| !current.trim().is_empty());
                let info = self
                    .reader_tab_info(key, current.as_deref().unwrap_or(title), item)
                    .ok()?;
                self.reader_tabs.push(info);
            }
            SavedTab::Note { key, title } => {
                if self.note_tabs.iter().any(|t| t.id == *key) {
                    return None;
                }
                let detail = self.item_in_use(key)?;
                let parent_key = detail
                    .data
                    .get("parentItem")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(parent) = &parent_key {
                    self.item_in_use(parent)?;
                }
                self.note_tabs.push(NoteTabInfo {
                    id: key.clone(),
                    parent_key,
                    title: title.clone(),
                });
            }
        }
        Some(saved.tab())
    }

    fn restore_library_tab(&mut self, saved: SavedLibraryTab) -> Option<String> {
        if !self.libraries.iter().any(|l| l.id == saved.library_id) {
            return None;
        }
        if !self.library_view_exists(saved.library_id, &saved.view) {
            return None;
        }
        let selected_key = saved
            .selected
            .filter(|key| self.item_in_use(key).is_some());
        let id = self.tabs_rt.alloc_library_tab_id();
        self.extra_library_tabs.push(LibraryTabInfo {
            id: id.clone(),
            title: saved.title,
            library_id: saved.library_id,
            view: saved.view,
            filter_query: saved.search,
            qmode: saved.search_mode.unwrap_or(self.qmode),
            selected_key,
        });
        Some(id)
    }

    /// The item, unless it was deleted or is in the trash.
    fn item_in_use(&self, key: &str) -> Option<ItemDetail> {
        get_item_detail(&*self.db, key)
            .ok()
            .flatten()
            .filter(|detail| {
                !detail.data.get("deleted").is_some_and(|deleted| {
                    deleted.as_bool().unwrap_or(false) || deleted.as_i64().unwrap_or(0) != 0
                })
            })
    }
}

/// Saves the tabs of the window that shows `state` whenever they change, so that they also come
/// back after a crash.
pub fn save_open_tabs_on_change(state: &Entity<AppState>, cx: &mut App) {
    let mut saved = state.read(cx).open_tabs();
    cx.observe(state, move |state, cx| {
        zn_ui_theme::hot_call(|| {
            let open = state.read(cx).open_tabs();
            if open == saved {
                return;
            }
            if let Some(session) = &open {
                save_saved_session(session);
            }
            saved = open;
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_frame::{Rect, WindowFrameState};

    /// Exact schema used by older Zinc versions before multi-window restore.
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct LegacyOpenTabs {
        library: String,
        tabs: Vec<SavedTab>,
        #[serde(default)]
        pinned: Vec<usize>,
        #[serde(default)]
        active: Option<usize>,
        #[serde(default)]
        split: Option<SavedSplit>,
        #[serde(default)]
        library_tabs: Vec<LegacySavedLibraryTab>,
        #[serde(default)]
        active_library_tab: Option<usize>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct LegacySavedLibraryTab {
        title: String,
        library_id: i64,
        view: LibraryView,
    }

    fn sample_window(search: &str, selected: Option<&str>, x: f32) -> SavedWindow {
        SavedWindow {
            tabs: vec![
                SavedTab::Library,
                SavedTab::Reader {
                    key: "ATT1".into(),
                    item: "ITEM1".into(),
                    title: "Paper".into(),
                },
            ],
            pinned: vec![0],
            active: Some(1),
            split: Some(SavedSplit {
                side_by_side: true,
                primary: 0,
                secondary: 1,
                ratio: 0.45,
            }),
            library_tabs: vec![SavedLibraryTab {
                title: "Systems".into(),
                library_id: 1,
                view: LibraryView::Collection("COL1".into()),
                search: "compiler".into(),
                search_mode: Some(QuickSearchMode::Everything),
                selected: Some("ITEM2".into()),
            }],
            active_library_tab: Some(0),
            library_tab: Some(SavedLibraryState {
                library_id: 1,
                view: LibraryView::MyLibrary,
                search: search.into(),
                search_mode: Some(QuickSearchMode::TitleCreatorYear),
                selected: selected.map(str::to_owned),
            }),
            frame: SavedWindowFrame::new(
                Rect::new(x, 40.0, 1200.0, 800.0),
                WindowFrameState::Windowed,
                Some("display-a".into()),
            ),
        }
    }

    #[test]
    fn new_multi_window_file_round_trips_and_is_readable_by_older_zinc() {
        let session = SavedSession {
            library: "/tmp/lib.sqlite".into(),
            windows: vec![
                sample_window("climate", Some("ITEM1"), 100.0),
                sample_window("vision", Some("ITEM9"), 1920.0),
            ],
        };
        let json = serialize_saved_session(&session)
            .expect("serialize")
            .expect("non-empty");
        let parsed = parse_saved_session(json.as_bytes()).expect("parse");
        assert_eq!(parsed, session);

        // An older version of Zinc reads the new file without failing and recovers window 0.
        let legacy: LegacyOpenTabs =
            serde_json::from_str(&json).expect("older Zinc must parse the new file");
        assert_eq!(legacy.library, "/tmp/lib.sqlite");
        assert_eq!(legacy.tabs, session.windows[0].tabs);
        assert_eq!(legacy.pinned, vec![0]);
        assert_eq!(legacy.active, Some(1));
        assert_eq!(legacy.split, session.windows[0].split);
        assert_eq!(legacy.library_tabs.len(), 1);
        assert_eq!(legacy.library_tabs[0].title, "Systems");
        assert_eq!(legacy.active_library_tab, Some(0));
    }

    #[test]
    fn older_single_window_file_is_still_read() {
        let legacy_json = r#"{
            "library": "/tmp/lib.sqlite",
            "tabs": [
                {"kind": "library"},
                {"kind": "note", "key": "NOTE1", "title": "Summary"}
            ],
            "pinned": [0],
            "active": 1,
            "split": null,
            "libraryTabs": [
                {"title": "Unfiled", "libraryId": 1, "view": "unfiled"}
            ],
            "activeLibraryTab": 0
        }"#;
        let parsed = parse_saved_session(legacy_json.as_bytes()).expect("parse legacy");
        assert_eq!(parsed.library, "/tmp/lib.sqlite");
        assert_eq!(parsed.windows.len(), 1);
        let w = &parsed.windows[0];
        assert_eq!(w.tabs.len(), 2);
        assert_eq!(w.active, Some(1));
        assert_eq!(w.pinned, vec![0]);
        assert_eq!(w.library_tab, None);
        assert_eq!(w.frame, None);
        assert_eq!(w.library_tabs.len(), 1);
        assert_eq!(w.library_tabs[0].search, "");
        assert_eq!(w.library_tabs[0].selected, None);
    }

    #[test]
    fn partly_damaged_file_keeps_readable_tabs_and_windows() {
        // Corrupt tab at index 1, corrupt frame on window 0, corrupt window entry in `windows`,
        // and a valid second window whose split/active indices still remap past a bad tab.
        let damaged = r#"{
            "library": "/tmp/lib.sqlite",
            "tabs": [
                {"kind": "library"},
                {"kind": "futureTab", "weird": 123},
                {"kind": "reader", "key": "ATT1", "item": "ITEM1", "title": "Good"}
            ],
            "pinned": [2, "bad"],
            "active": 2,
            "split": {"sideBySide": true, "primary": 0, "secondary": 2, "ratio": 0.5},
            "frame": {"x": 0, "y": 0, "width": -5, "height": 0},
            "libraryTabs": [
                {"broken": true},
                {"title": "Ok", "libraryId": 1, "view": "trash", "search": "q", "searchMode": "bogus", "selected": "P1"}
            ],
            "activeLibraryTab": 1,
            "windows": [
                "not an object",
                {},
                {
                    "tabs": [{"kind": "library"}],
                    "frame": {"x": 50, "y": 60, "width": 1000, "height": 700, "state": "maximized", "display": "scr-2"},
                    "libraryTab": {"libraryId": 1, "view": {"collection": "C1"}, "search": "abc", "selected": "P2"}
                }
            ]
        }"#;
        let parsed = parse_saved_session(damaged.as_bytes()).expect("parse partly damaged");
        assert_eq!(parsed.windows.len(), 2);
        let w0 = &parsed.windows[0];
        assert_eq!(w0.tabs.len(), 2);
        assert_eq!(w0.pinned, vec![1]);
        assert_eq!(w0.active, Some(1));
        assert_eq!(
            w0.split,
            Some(SavedSplit {
                side_by_side: true,
                primary: 0,
                secondary: 1,
                ratio: 0.5,
            })
        );
        assert_eq!(w0.frame, None);
        assert_eq!(w0.library_tabs.len(), 1);
        assert_eq!(w0.library_tabs[0].title, "Ok");
        assert_eq!(w0.library_tabs[0].search, "q");
        assert_eq!(w0.library_tabs[0].search_mode, None);
        assert_eq!(w0.library_tabs[0].selected.as_deref(), Some("P1"));
        assert_eq!(w0.active_library_tab, Some(0));

        let w1 = &parsed.windows[1];
        assert_eq!(
            w1.frame.as_ref().and_then(|f| f.display.as_deref()),
            Some("scr-2")
        );
        assert_eq!(
            w1.frame.as_ref().map(|f| f.state),
            Some(WindowFrameState::Maximized)
        );
        let lib = w1.library_tab.as_ref().expect("w1 library tab");
        assert_eq!(lib.view, LibraryView::Collection("C1".into()));
        assert_eq!(lib.search, "abc");
        assert_eq!(lib.selected.as_deref(), Some("P2"));
    }

    #[test]
    fn completely_damaged_files_return_none() {
        assert_eq!(parse_saved_session(b""), None);
        assert_eq!(parse_saved_session(b"{\"library\":"), None);
        assert_eq!(parse_saved_session(b"[]"), None);
        assert_eq!(parse_saved_session(b"{\"library\": 42}"), None);
        assert_eq!(parse_saved_session(b"{\"library\": \"\"}"), None);
        assert_eq!(
            parse_saved_session(b"{\"library\": \"/tmp/lib.sqlite\", \"tabs\": 123}"),
            None
        );
    }

    #[test]
    fn oversized_arrays_in_open_tabs_file_are_bounded() {
        let huge_tabs: Vec<Value> = (0..(MAX_SAVED_TABS + 50))
            .map(|i| serde_json::json!({"kind": "note", "key": format!("N{i}"), "title": "t"}))
            .collect();
        let huge_pinned: Vec<Value> = (0..(MAX_SAVED_TABS + 50))
            .flat_map(|i| [serde_json::json!(i), serde_json::json!(i)])
            .collect();
        let huge_lib_tabs: Vec<Value> = (0..(MAX_SAVED_LIBRARY_TABS + 20))
            .map(|i| serde_json::json!({"title": format!("L{i}"), "libraryId": 1, "view": "myLibrary"}))
            .collect();
        let huge_windows: Vec<Value> = (0..(MAX_SAVED_WINDOWS + 20))
            .map(|_| serde_json::json!({"tabs": [{"kind": "library"}]}))
            .collect();
        let payload = serde_json::json!({
            "library": "/tmp/lib.sqlite",
            "tabs": huge_tabs,
            "pinned": huge_pinned,
            "libraryTabs": huge_lib_tabs,
            "windows": huge_windows,
        });
        let parsed = parse_saved_session(payload.to_string().as_bytes()).expect("bounded parse");
        assert_eq!(parsed.windows.len(), MAX_SAVED_WINDOWS);
        assert_eq!(parsed.windows[0].tabs.len(), MAX_SAVED_TABS);
        assert_eq!(parsed.windows[0].pinned.len(), MAX_SAVED_TABS);
        assert_eq!(parsed.windows[0].library_tabs.len(), MAX_SAVED_LIBRARY_TABS);
    }
}
