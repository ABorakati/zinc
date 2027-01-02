//! The tabs that were open when Zinc was last used, kept in `open-tabs.json` in the config folder
//! and opened again at the next start.
//!
//! They have a file of their own, and not a place in `prefs.json`, because every window saves the
//! preferences and only the main window's tabs come back.

use gpui::{App, Entity};
use serde::{Deserialize, Serialize};

use super::persistence::bg_persist;
use super::*;

const OPEN_TABS_FILE: &str = "open-tabs.json";

/// A tab that can be opened again. New Tab pages and Settings hold nothing to come back to, and
/// chats are not kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum SavedTab {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedLibraryTab {
    title: String,
    library_id: i64,
    view: LibraryView,
}

/// The open tabs of a window. Tabs are named by their place in `tabs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenTabs {
    /// The library file the tabs belong to.
    library: String,
    /// In the order of the tab strip.
    tabs: Vec<SavedTab>,
    #[serde(default)]
    pinned: Vec<usize>,
    /// The tab that was shown; none when it was one that does not come back.
    #[serde(default)]
    active: Option<usize>,
    #[serde(default)]
    split: Option<SavedSplit>,
    /// Further tabs that show a library.
    #[serde(default)]
    library_tabs: Vec<SavedLibraryTab>,
    #[serde(default)]
    active_library_tab: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedSplit {
    side_by_side: bool,
    primary: usize,
    secondary: usize,
    ratio: f32,
}

fn open_tabs_path() -> Option<PathBuf> {
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join(OPEN_TABS_FILE))
}

impl AppState {
    /// The tabs to save, or `None` if the setting is off, or where the library itself does not stay
    /// (the sample library, or a `.bib` file opened on its own).
    fn open_tabs(&self) -> Option<OpenTabs> {
        if !self.reopen_tabs || self.is_demo || self.db_path.is_empty() || self.db_path == ":memory:" {
            return None;
        }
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
                    Some(SavedTab::Note { key: id.clone(), title: info.title.clone() })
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
        Some(OpenTabs {
            library: self.db_path.clone(),
            pinned,
            active: place(&self.active_tab),
            split,
            library_tabs: self
                .extra_library_tabs
                .iter()
                .map(|t| SavedLibraryTab {
                    title: t.title.clone(),
                    library_id: t.library_id,
                    view: t.view.clone(),
                })
                .collect(),
            active_library_tab: self
                .active_library_tab_id
                .as_ref()
                .and_then(|id| self.extra_library_tabs.iter().position(|t| t.id == *id)),
            tabs,
        })
    }

    /// Opens the tabs saved by [`save_open_tabs_on_change`] again, if they belong to this library. Papers,
    /// notes and files that are gone since are left out without a message. With `show_library` the
    /// tabs are there but the library is shown, and no tab opens its file yet: for a start after a
    /// crash, which the file in the shown tab may have caused. A tab that is shown already, such as
    /// one asked for on the command line, stays in front.
    pub fn restore_open_tabs(&mut self, show_library: bool, cx: &mut Context<Self>) {
        if !self.reopen_tabs {
            return;
        }
        let Some(raw) = open_tabs_path().and_then(|path| std::fs::read(path).ok()) else {
            return;
        };
        let saved: OpenTabs = match serde_json::from_slice(&raw) {
            Ok(saved) => saved,
            Err(err) => {
                eprintln!("zinc-gpui: could not read the tabs that were open: {err}");
                return;
            }
        };
        if self.is_demo || saved.library != self.db_path {
            return;
        }

        self.sync_tab_strip_order();
        // The place each saved tab has now, `None` for those that are gone.
        let restored: Vec<Option<ActiveTab>> =
            saved.tabs.iter().map(|tab| self.restore_tab(tab)).collect();
        let tab_at = |ix: usize| restored.get(ix).cloned().flatten();
        self.tab_strip_order = restored.iter().flatten().cloned().collect();
        self.pinned_tabs.extend(saved.pinned.iter().filter_map(|ix| tab_at(*ix)));
        self.sync_tab_strip_order();
        if !self.reader_tabs.is_empty() {
            zn_ui_theme::ensure_font_family_loaded(cx, "Literata");
            zn_ui_theme::ensure_font_family_loaded(cx, "Source Serif 4");
        }

        let mut library_tabs: Vec<Option<String>> = Vec::with_capacity(saved.library_tabs.len());
        for tab in saved.library_tabs {
            library_tabs.push(self.restore_library_tab(tab));
        }
        if !show_library && self.active_tab == ActiveTab::Library {
            let library_tab = saved
                .active_library_tab
                .and_then(|ix| library_tabs.get(ix).cloned().flatten());
            if library_tab.is_some() {
                self.activate_library_tab(library_tab.as_deref(), cx);
            }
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
        cx.notify();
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
        if let LibraryView::Collection(key) = &saved.view {
            zn_db::db::collections::get_collection(&*self.db, key).ok().flatten()?;
        }
        if let LibraryView::SavedSearch(key) = &saved.view {
            zn_search::searches::store::get_saved_search(&*self.db, key).ok().flatten()?;
        }
        let id = self.tabs_rt.alloc_library_tab_id();
        self.extra_library_tabs.push(LibraryTabInfo {
            id: id.clone(),
            title: saved.title,
            library_id: saved.library_id,
            view: saved.view,
        });
        Some(id)
    }

    /// The item, unless it was deleted or is in the trash.
    fn item_in_use(&self, key: &str) -> Option<ItemDetail> {
        get_item_detail(&*self.db, key).ok().flatten().filter(|detail| {
            !detail.data.get("deleted").is_some_and(|deleted| {
                deleted.as_bool().unwrap_or(false) || deleted.as_i64().unwrap_or(0) != 0
            })
        })
    }
}

/// Opens the tabs of last time once the window shows something, so that looking up their papers and
/// files does not delay it, and saves the tabs from then on.
pub fn reopen_tabs_after_first_picture(state: &Entity<AppState>, after_crash: bool, cx: &mut App) {
    let state = state.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .spawn(async { crate::first_picture::wait() })
            .await;
        cx.update(|cx| {
            state.update(cx, |st, cx| st.restore_open_tabs(after_crash, cx));
            save_open_tabs_on_change(&state, cx);
        });
    })
    .detach();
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
            if let (Some(tabs), Some(path)) = (&open, open_tabs_path()) {
                match serde_json::to_string(tabs) {
                    Ok(content) => bg_persist::save(path, content),
                    Err(err) => eprintln!("zinc-gpui: could not save the open tabs: {err}"),
                }
            }
            saved = open;
        });
    })
    .detach();
}
