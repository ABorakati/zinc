//! Host side of `zinc:plugin/reader` (`plugin-api/wit/reader.wit`): live reader snapshots,
//! built-in and custom reader themes, and queued control actions that `AppState` / `zn-ui-reader`
//! apply on the UI thread without ever letting a plugin block the window.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::sandbox::ComponentImportError;

type HostResult<T = Value> = Result<T, ComponentImportError>;

/// Maximum queued reader control actions before oldest entries are dropped.
const MAX_QUEUED_READER_ACTIONS: usize = 256;

/// Snapshot of one open reader tab (`reader.reader-state` + cached outline/labels/selection).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReaderSnapshot {
    pub id: String,
    /// `"pdf"`, `"epub"`, or `"snapshot"`.
    pub kind: String,
    pub attachment_key: String,
    pub library_id: u32,
    pub parent_item: Option<String>,
    pub tab_id: Option<String>,
    pub window: Option<u32>,
    pub title: String,
    pub read_only: bool,
    pub selected: bool,
    pub page_index: Option<u32>,
    pub page_label: Option<String>,
    pub pages_count: Option<u32>,
    pub zoom: Option<f64>,
    pub zoom_mode: Option<String>,
    pub scroll_mode: Option<String>,
    pub spread_mode: Option<String>,
    pub flow_mode: Option<String>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub primary_view_state: String,
    pub tool_kind: String,
    pub tool_color: Option<String>,
    pub selected_annotations: Vec<String>,
    pub filter_query: String,
    pub filter_colors: Vec<String>,
    pub filter_tags: Vec<String>,
    pub filter_authors: Vec<String>,
    pub show_annotations: bool,
    pub sidebar_open: bool,
    pub sidebar_view: String,
    pub sidebar_width: u32,
    pub split: Option<String>,
    pub find_active: bool,
    pub find_query: String,
    pub find_case_sensitive: bool,
    pub find_entire_word: bool,
    pub find_highlight_all: bool,
    pub find_total: Option<u32>,
    pub find_index: Option<u32>,
    pub selection: Option<Value>,
    pub outline: Vec<Value>,
    pub page_labels: Vec<String>,
    pub page_texts: BTreeMap<u32, Value>,
}

impl ReaderSnapshot {
    /// Minimal snapshot constructed from an open `ReaderTabInfo`.
    pub fn basic(
        id: impl Into<String>,
        kind: impl Into<String>,
        attachment_key: impl Into<String>,
        library_id: u32,
        parent_item: Option<String>,
        title: impl Into<String>,
        read_only: bool,
        selected: bool,
    ) -> Self {
        let id = id.into();
        Self {
            tab_id: Some(id.clone()),
            id,
            kind: kind.into(),
            attachment_key: attachment_key.into(),
            library_id,
            parent_item,
            window: Some(1),
            title: title.into(),
            read_only,
            selected,
            page_index: Some(0),
            page_label: Some("1".to_owned()),
            pages_count: None,
            zoom: Some(1.0),
            zoom_mode: Some("auto".to_owned()),
            scroll_mode: Some("vertical".to_owned()),
            spread_mode: Some("none".to_owned()),
            flow_mode: None,
            can_go_back: false,
            can_go_forward: false,
            primary_view_state: "{}".to_owned(),
            tool_kind: "pointer".to_owned(),
            tool_color: None,
            selected_annotations: Vec::new(),
            filter_query: String::new(),
            filter_colors: Vec::new(),
            filter_tags: Vec::new(),
            filter_authors: Vec::new(),
            show_annotations: true,
            sidebar_open: false,
            sidebar_view: "annotations".to_owned(),
            sidebar_width: 260,
            split: None,
            find_active: false,
            find_query: String::new(),
            find_case_sensitive: false,
            find_entire_word: false,
            find_highlight_all: true,
            find_total: None,
            find_index: None,
            selection: None,
            outline: Vec::new(),
            page_labels: Vec::new(),
            page_texts: BTreeMap::new(),
        }
    }

    pub fn to_info_json(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "attachment": { "key": self.attachment_key, "library": self.library_id },
            "parentItem": self.parent_item,
            "tabId": self.tab_id,
            "window": self.window,
            "title": self.title,
            "readOnly": self.read_only,
            "selected": self.selected,
        })
    }

    pub fn to_find_state_json(&self) -> Value {
        json!({
            "active": self.find_active,
            "query": self.find_query,
            "caseSensitive": self.find_case_sensitive,
            "entireWord": self.find_entire_word,
            "highlightAll": self.find_highlight_all,
            "total": self.find_total,
            "index": self.find_index,
        })
    }

    pub fn to_state_json(&self) -> Value {
        json!({
            "info": self.to_info_json(),
            "primary": {
                "pageIndex": self.page_index,
                "pageLabel": self.page_label,
                "pagesCount": self.pages_count,
                "zoom": self.zoom,
                "zoomMode": self.zoom_mode,
                "scrollMode": self.scroll_mode,
                "spreadMode": self.spread_mode,
                "flowMode": self.flow_mode,
                "canGoBack": self.can_go_back,
                "canGoForward": self.can_go_forward,
            },
            "secondary": Value::Null,
            "primaryIsActive": true,
            "primaryViewState": self.primary_view_state,
            "secondaryViewState": Value::Null,
            "tool": {
                "kind": self.tool_kind,
                "color": self.tool_color,
            },
            "selectedAnnotations": self.selected_annotations,
            "filter": {
                "query": self.filter_query,
                "colors": self.filter_colors,
                "tags": self.filter_tags,
                "authors": self.filter_authors,
            },
            "showAnnotations": self.show_annotations,
            "sidebar": {
                "open": self.sidebar_open,
                "view": self.sidebar_view,
                "width": self.sidebar_width,
            },
            "split": self.split,
            "find": self.to_find_state_json(),
        })
    }
}

/// One reader colour theme (`reader.reader-theme`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReaderThemeSpec {
    pub id: String,
    pub label: String,
    pub background: String,
    pub foreground: String,
    pub invert_images: bool,
    pub builtin: bool,
}

/// Light/dark theme choice (`reader.theme-choice`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReaderThemeChoice {
    pub light: Option<String>,
    pub dark: Option<String>,
}

/// Control action requested by a plugin via `zinc:plugin/reader`.
/// Drained and applied by `AppState` / `zn-ui-reader` on the UI thread.
#[derive(Debug, Clone, PartialEq)]
pub enum ReaderControlAction {
    Open {
        plugin_id: String,
        attachment_key: Option<String>,
        item_uri: Option<String>,
        library_id: Option<u32>,
        title: Option<String>,
        background: bool,
        location: Option<Value>,
    },
    Close {
        plugin_id: String,
        reader_id: String,
    },
    Focus {
        plugin_id: String,
        reader_id: String,
    },
    Navigate {
        plugin_id: String,
        reader_id: String,
        location: Value,
        skip_history: bool,
    },
    NavigateStep {
        plugin_id: String,
        reader_id: String,
        step: String,
    },
    RunCommand {
        plugin_id: String,
        reader_id: String,
        command: String,
    },
    SetLayout {
        plugin_id: String,
        reader_id: String,
        scroll_mode: Option<String>,
        spread_mode: Option<String>,
        flow_mode: Option<String>,
    },
    SetTool {
        plugin_id: String,
        reader_id: String,
        kind: String,
        color: Option<String>,
    },
    SetFilter {
        plugin_id: String,
        reader_id: String,
        query: String,
        colors: Vec<String>,
        tags: Vec<String>,
        authors: Vec<String>,
    },
    ShowAnnotations {
        plugin_id: String,
        reader_id: String,
        show: bool,
    },
    SelectAnnotations {
        plugin_id: String,
        reader_id: String,
        keys: Vec<String>,
        navigate: bool,
    },
    ClearSelection {
        plugin_id: String,
        reader_id: String,
    },
    SetSidebar {
        plugin_id: String,
        reader_id: String,
        open: Option<bool>,
        view: Option<String>,
        width: Option<u32>,
    },
    SetSplit {
        plugin_id: String,
        reader_id: String,
        orientation: Option<String>,
    },
    Find {
        plugin_id: String,
        reader_id: String,
        action: String,
        query: String,
        case_sensitive: bool,
        entire_word: bool,
        highlight_all: bool,
    },
    ThemesChanged,
}

struct ReaderHostState {
    readers: Vec<ReaderSnapshot>,
    // A drag temporarily clears get-selection, but the event is not sent until release.
    selection_before_drag: BTreeMap<String, Value>,
    themes: Vec<ReaderThemeSpec>,
    theme_choice: ReaderThemeChoice,
    actions: VecDeque<ReaderControlAction>,
}

impl Default for ReaderHostState {
    fn default() -> Self {
        Self {
            readers: Vec::new(),
            selection_before_drag: BTreeMap::new(),
            themes: builtin_reader_themes(),
            theme_choice: ReaderThemeChoice::default(),
            actions: VecDeque::new(),
        }
    }
}

fn builtin_reader_themes() -> Vec<ReaderThemeSpec> {
    vec![
        ReaderThemeSpec {
            id: "light".to_owned(),
            label: "Light".to_owned(),
            background: "#ffffff".to_owned(),
            foreground: "#1a1a1a".to_owned(),
            invert_images: false,
            builtin: true,
        },
        ReaderThemeSpec {
            id: "sepia".to_owned(),
            label: "Sepia".to_owned(),
            background: "#f4ecd8".to_owned(),
            foreground: "#3d2f1e".to_owned(),
            invert_images: false,
            builtin: true,
        },
        ReaderThemeSpec {
            id: "dark".to_owned(),
            label: "Dark".to_owned(),
            background: "#1c1d20".to_owned(),
            foreground: "#e4e4e7".to_owned(),
            invert_images: false,
            builtin: true,
        },
        ReaderThemeSpec {
            id: "high-contrast".to_owned(),
            label: "High Contrast".to_owned(),
            background: "#000000".to_owned(),
            foreground: "#ffffff".to_owned(),
            invert_images: true,
            builtin: true,
        },
    ]
}

/// Thread-safe host for `zinc:plugin/reader` state reads and control commands.
#[derive(Clone, Default)]
pub struct PluginReaderHost {
    state: Arc<Mutex<ReaderHostState>>,
}

impl std::fmt::Debug for PluginReaderHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.state.lock().map(|s| s.readers.len()).unwrap_or(0);
        f.debug_struct("PluginReaderHost")
            .field("reader_count", &count)
            .finish()
    }
}

impl PluginReaderHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, ReaderHostState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Replaces the live reader snapshots while preserving per-reader runtime fields (page, zoom,
    /// tool, outline, find state) for tabs that are already tracked. Returns IDs of native PDF
    /// readers whose completed selection was lost because the reader closed or changed document.
    pub fn sync_readers(&self, incoming: Vec<ReaderSnapshot>) -> Vec<String> {
        let mut st = self.lock();
        let mut cleared = Vec::new();
        let mut existing: BTreeMap<String, ReaderSnapshot> = st
            .readers
            .drain(..)
            .map(|r| (r.id.clone(), r))
            .collect();
        for mut snap in incoming {
            if let Some(prev) = existing.remove(&snap.id) {
                if snap.pages_count.is_none() {
                    snap.pages_count = prev.pages_count;
                }
                if snap.page_index == Some(0) && prev.page_index.is_some() {
                    snap.page_index = prev.page_index;
                }
                if snap.page_label.as_deref() == Some("1") && prev.page_label.is_some() {
                    snap.page_label = prev.page_label.clone();
                }
                snap.zoom = prev.zoom;
                snap.zoom_mode = prev.zoom_mode.clone();
                snap.scroll_mode = prev.scroll_mode.clone();
                snap.spread_mode = prev.spread_mode.clone();
                snap.flow_mode = prev.flow_mode.clone();
                snap.can_go_back = prev.can_go_back;
                snap.can_go_forward = prev.can_go_forward;
                snap.primary_view_state = prev.primary_view_state.clone();
                snap.tool_kind = prev.tool_kind.clone();
                snap.tool_color = prev.tool_color.clone();
                snap.selected_annotations = prev.selected_annotations.clone();
                snap.filter_query = prev.filter_query.clone();
                snap.filter_colors = prev.filter_colors.clone();
                snap.filter_tags = prev.filter_tags.clone();
                snap.filter_authors = prev.filter_authors.clone();
                snap.show_annotations = prev.show_annotations;
                snap.sidebar_open = prev.sidebar_open;
                snap.sidebar_view = prev.sidebar_view.clone();
                snap.sidebar_width = prev.sidebar_width;
                if snap.split.is_none() {
                    snap.split = prev.split.clone();
                }
                snap.find_active = prev.find_active;
                snap.find_query = prev.find_query.clone();
                snap.find_case_sensitive = prev.find_case_sensitive;
                snap.find_entire_word = prev.find_entire_word;
                snap.find_highlight_all = prev.find_highlight_all;
                snap.find_total = prev.find_total;
                snap.find_index = prev.find_index;
                let same_document =
                    snap.kind == prev.kind && snap.attachment_key == prev.attachment_key;
                if same_document {
                    // A tab switch interrupts a drag, while a finished selection belongs to
                    // its own reader and survives switching between tabs.
                    if prev.selected && !snap.selected
                        && st.selection_before_drag.remove(&snap.id).is_some()
                    {
                        cleared.push(snap.id.clone());
                    }
                    if snap.selection.is_none() {
                        // Move the selection rather than copying the selected page text every poll.
                        snap.selection = prev.selection;
                    }
                } else {
                    let before_drag = st.selection_before_drag.remove(&snap.id);
                    if prev.kind == "pdf" && (prev.selection.is_some() || before_drag.is_some()) {
                        cleared.push(snap.id.clone());
                    }
                }
                if snap.outline.is_empty() {
                    snap.outline = prev.outline.clone();
                }
                if snap.page_labels.is_empty() {
                    snap.page_labels = prev.page_labels.clone();
                }
                if snap.page_texts.is_empty() {
                    snap.page_texts = prev.page_texts.clone();
                }
            }
            st.readers.push(snap);
        }
        for (id, reader) in existing {
            let before_drag = st.selection_before_drag.remove(&id);
            if reader.kind == "pdf" && (reader.selection.is_some() || before_drag.is_some()) {
                cleared.push(id);
            }
        }
        cleared
    }

    /// A pointer press invalidates the readable selection immediately, but keeps its last
    /// completed value for comparison when the gesture finishes. No event while dragging.
    pub fn begin_pdf_selection(&self, reader_id: &str) {
        let mut st = self.lock();
        let previous = st
            .readers
            .iter_mut()
            .find(|r| r.id == reader_id && r.kind == "pdf")
            .and_then(|r| r.selection.take());
        if let Some(previous) = previous {
            st.selection_before_drag
                .entry(reader_id.to_owned())
                .or_insert(previous);
        }
    }

    /// Sets the completed native PDF selection; returns true exactly when it changed.
    pub fn set_pdf_selection(&self, reader_id: &str, selection: Option<Value>) -> bool {
        let mut st = self.lock();
        let before_drag = st.selection_before_drag.remove(reader_id);
        let Some(reader) = st
            .readers
            .iter_mut()
            .find(|r| r.id == reader_id && r.kind == "pdf")
        else {
            return false;
        };
        let changed = before_drag.as_ref().or(reader.selection.as_ref()) != selection.as_ref();
        reader.selection = selection;
        changed
    }

    /// Updates a single tracked reader snapshot in place (called by the active PDF/EPUB view).
    pub fn update_reader(&self, reader_id: &str, f: impl FnOnce(&mut ReaderSnapshot)) {
        let mut st = self.lock();
        if let Some(r) = st.readers.iter_mut().find(|r| r.id == reader_id) {
            f(r);
        }
    }

    /// The context of a genuine PDF selection published by the active PDF view.
    pub fn pdf_popup_context(&self, reader_id: &str) -> Option<Value> {
        let state = self.lock();
        let reader = state.readers.iter().find(|r| r.id == reader_id && r.kind == "pdf")?;
        let selection = reader.selection.as_ref()?;
        Some(json!({
            "slot": "text-selection-popup",
            "reader": reader.to_info_json(),
            "selection": selection,
        }))
    }

    /// Drains all queued reader control actions in FIFO order.
    pub fn drain_actions(&self) -> Vec<ReaderControlAction> {
        self.lock().actions.drain(..).collect()
    }

    /// Returns the currently stored theme choice.
    pub fn theme_choice(&self) -> ReaderThemeChoice {
        self.lock().theme_choice.clone()
    }

    /// Returns all known reader themes (built-in + custom).
    pub fn themes(&self) -> Vec<ReaderThemeSpec> {
        self.lock().themes.clone()
    }

    fn push_action(st: &mut ReaderHostState, action: ReaderControlAction) {
        if st.actions.len() >= MAX_QUEUED_READER_ACTIONS {
            st.actions.pop_front();
        }
        st.actions.push_back(action);
    }
}

fn require(has_permission: &dyn Fn(&str) -> bool, cap: &str) -> HostResult<()> {
    if has_permission(cap) {
        Ok(())
    } else {
        Err(ComponentImportError::permission_denied(cap))
    }
}

fn str_arg<'a>(args: &'a [Value], idx: usize, name: &str) -> HostResult<&'a str> {
    args.get(idx)
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument(format!("{name} must be a string")))
}

fn not_found_reader(id: &str) -> ComponentImportError {
    ComponentImportError::not_found(format!("reader {id}"))
}

/// Dispatches `zinc:plugin/reader` state, control, and theme imports.
/// Returns `Ok(None)` for registration/subscription functions owned by `plugins.rs`
/// (`register-listener`, `subscribe`, `unregister`, etc.).
pub fn dispatch_reader_import(
    host: &PluginReaderHost,
    plugin_id: &str,
    func: &str,
    args: &[Value],
    has_permission: &dyn Fn(&str) -> bool,
) -> HostResult<Option<Value>> {
    let reply = match func {
        // ---- Instances & reads (`reader.read`) ----
        "list-readers" => {
            require(has_permission, "reader.read")?;
            let st = host.lock();
            Value::Array(st.readers.iter().map(ReaderSnapshot::to_info_json).collect())
        }
        "get-reader" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let st = host.lock();
            st.readers
                .iter()
                .find(|r| r.id == id)
                .map(ReaderSnapshot::to_info_json)
                .unwrap_or(Value::Null)
        }
        "get-reader-by-tab" => {
            require(has_permission, "reader.read")?;
            let tab_id = str_arg(args, 0, "tab-id")?;
            let st = host.lock();
            st.readers
                .iter()
                .find(|r| r.tab_id.as_deref() == Some(tab_id) || r.id == tab_id)
                .map(ReaderSnapshot::to_info_json)
                .unwrap_or(Value::Null)
        }
        "selected-reader" => {
            require(has_permission, "reader.read")?;
            let window = args.first().and_then(Value::as_u64).map(|w| w as u32);
            let st = host.lock();
            st.readers
                .iter()
                .find(|r| r.selected && window.is_none_or(|w| r.window == Some(w)))
                .map(ReaderSnapshot::to_info_json)
                .unwrap_or(Value::Null)
        }
        "get-state" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let st = host.lock();
            let r = st
                .readers
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.to_state_json()
        }
        "get-selection" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let st = host.lock();
            let r = st
                .readers
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.selection.clone().unwrap_or(Value::Null)
        }
        "get-outline" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let st = host.lock();
            let r = st
                .readers
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            Value::Array(r.outline.clone())
        }
        "get-page-labels" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let st = host.lock();
            let r = st
                .readers
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            json!(r.page_labels)
        }
        "get-page-text" => {
            require(has_permission, "reader.read")?;
            let id = str_arg(args, 0, "id")?;
            let pages: Vec<u32> = args
                .get(1)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64().map(|n| n as u32))
                        .collect()
                })
                .unwrap_or_default();
            let st = host.lock();
            let r = st
                .readers
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            let out: Vec<Value> = pages
                .into_iter()
                .map(|page| {
                    r.page_texts.get(&page).cloned().unwrap_or_else(|| {
                        json!({
                            "pageIndex": page,
                            "width": 612.0,
                            "height": 792.0,
                            "text": "",
                            "words": [],
                        })
                    })
                })
                .collect();
            Value::Array(out)
        }

        // ---- Control (`reader.control`) ----
        "open" => {
            require(has_permission, "reader.control")?;
            let req = args.first().ok_or_else(|| {
                ComponentImportError::invalid_argument("missing open-request")
            })?;
            let target = req.get("target").ok_or_else(|| {
                ComponentImportError::invalid_argument("open-request missing target")
            })?;
            let tag = target.get("tag").and_then(Value::as_str).unwrap_or("");
            let val = target.get("val").unwrap_or(&Value::Null);
            let (attachment_key, library_id, item_uri) = match tag {
                "attachment" => {
                    let key = val
                        .get("key")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ComponentImportError::invalid_argument("target.attachment missing key")
                        })?
                        .to_owned();
                    let lib = val.get("library").and_then(Value::as_u64).map(|n| n as u32);
                    (Some(key), lib, None)
                }
                "item-uri" => {
                    let uri = val
                        .as_str()
                        .ok_or_else(|| {
                            ComponentImportError::invalid_argument("target.item-uri must be string")
                        })?
                        .to_owned();
                    (None, None, Some(uri))
                }
                other => {
                    return Err(ComponentImportError::invalid_argument(format!(
                        "unknown open-target {other}"
                    )));
                }
            };
            let title = req.get("title").and_then(Value::as_str).map(str::to_owned);
            let background = req
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let location = req.get("location").filter(|v| !v.is_null()).cloned();

            let mut st = host.lock();
            let existing = attachment_key.as_deref().and_then(|key| {
                st.readers
                    .iter()
                    .find(|r| r.attachment_key == key || r.id == key)
                    .map(ReaderSnapshot::to_info_json)
            });
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::Open {
                    plugin_id: plugin_id.to_owned(),
                    attachment_key,
                    item_uri,
                    library_id,
                    title,
                    background,
                    location,
                },
            );
            existing.unwrap_or(Value::Null)
        }
        "close" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let mut st = host.lock();
            if !st.readers.iter().any(|r| r.id == id) {
                return Err(not_found_reader(id));
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::Close {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                },
            );
            Value::Null
        }
        "focus" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let mut st = host.lock();
            if !st.readers.iter().any(|r| r.id == id) {
                return Err(not_found_reader(id));
            }
            for r in &mut st.readers {
                r.selected = r.id == id;
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::Focus {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                },
            );
            Value::Null
        }
        "navigate" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let location = args.get(1).cloned().unwrap_or(Value::Null);
            let skip_history = args
                .get(2)
                .and_then(|o| o.get("skipHistory"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            if let Some(page) = location.get("pageIndex").and_then(Value::as_u64) {
                r.page_index = Some(page as u32);
                r.page_label = Some((page + 1).to_string());
            } else if let Some(label) = location.get("pageLabel").and_then(Value::as_str) {
                r.page_label = Some(label.to_owned());
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::Navigate {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    location,
                    skip_history,
                },
            );
            Value::Null
        }
        "navigate-step" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let step = str_arg(args, 1, "step")?;
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            match step {
                "first-page" => {
                    r.page_index = Some(0);
                    r.page_label = Some("1".to_owned());
                }
                "last-page" => {
                    if let Some(count) = r.pages_count.filter(|&c| c > 0) {
                        r.page_index = Some(count - 1);
                        r.page_label = Some(count.to_string());
                    }
                }
                "next-page" => {
                    if let Some(cur) = r.page_index {
                        let next = r
                            .pages_count
                            .map_or(cur.saturating_add(1), |c| (cur + 1).min(c.saturating_sub(1)));
                        r.page_index = Some(next);
                        r.page_label = Some((next + 1).to_string());
                    }
                }
                "previous-page" => {
                    if let Some(cur) = r.page_index {
                        let prev = cur.saturating_sub(1);
                        r.page_index = Some(prev);
                        r.page_label = Some((prev + 1).to_string());
                    }
                }
                "back" | "forward" | "previous-section" | "next-section" => {}
                other => {
                    return Err(ComponentImportError::invalid_argument(format!(
                        "unknown navigation-step {other}"
                    )));
                }
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::NavigateStep {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    step: step.to_owned(),
                },
            );
            Value::Null
        }
        "run-command" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let command = str_arg(args, 1, "command")?;
            let mut st = host.lock();
            if !st.readers.iter().any(|r| r.id == id) {
                return Err(not_found_reader(id));
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::RunCommand {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    command: command.to_owned(),
                },
            );
            Value::Null
        }
        "set-layout" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let patch = args.get(1).unwrap_or(&Value::Null);
            let scroll_mode = patch
                .get("scrollMode")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let spread_mode = patch
                .get("spreadMode")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let flow_mode = patch
                .get("flowMode")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            if let Some(m) = &scroll_mode {
                r.scroll_mode = Some(m.clone());
            }
            if let Some(m) = &spread_mode {
                r.spread_mode = Some(m.clone());
            }
            if let Some(m) = &flow_mode {
                r.flow_mode = Some(m.clone());
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SetLayout {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    scroll_mode,
                    spread_mode,
                    flow_mode,
                },
            );
            Value::Null
        }
        "set-tool" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let tool = args.get(1).unwrap_or(&Value::Null);
            let kind = tool
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| ComponentImportError::invalid_argument("tool.kind is required"))?
                .to_owned();
            let color = tool.get("color").and_then(Value::as_str).map(str::to_owned);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.tool_kind = kind.clone();
            r.tool_color = color.clone();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SetTool {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    kind,
                    color,
                },
            );
            Value::Null
        }
        "set-filter" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let filter = args.get(1).unwrap_or(&Value::Null);
            let query = filter
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let vec_str = |k: &str| -> Vec<String> {
                filter
                    .get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let colors = vec_str("colors");
            let tags = vec_str("tags");
            let authors = vec_str("authors");
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.filter_query = query.clone();
            r.filter_colors = colors.clone();
            r.filter_tags = tags.clone();
            r.filter_authors = authors.clone();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SetFilter {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    query,
                    colors,
                    tags,
                    authors,
                },
            );
            Value::Null
        }
        "show-annotations" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let show = args.get(1).and_then(Value::as_bool).unwrap_or(true);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.show_annotations = show;
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::ShowAnnotations {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    show,
                },
            );
            Value::Null
        }
        "select-annotations" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let keys: Vec<String> = args
                .get(1)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let navigate = args.get(2).and_then(Value::as_bool).unwrap_or(false);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.selected_annotations = keys.clone();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SelectAnnotations {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    keys,
                    navigate,
                },
            );
            Value::Null
        }
        "clear-selection" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.selection = None;
            r.selected_annotations.clear();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::ClearSelection {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                },
            );
            Value::Null
        }
        "set-sidebar" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let open = args.get(1).and_then(Value::as_bool);
            let view = args.get(2).and_then(Value::as_str).map(str::to_owned);
            let width = args.get(3).and_then(Value::as_u64).map(|w| w as u32);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            if let Some(o) = open {
                r.sidebar_open = o;
            }
            if let Some(v) = &view {
                r.sidebar_view = v.clone();
            }
            if let Some(w) = width {
                r.sidebar_width = w;
            }
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SetSidebar {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    open,
                    view,
                    width,
                },
            );
            Value::Null
        }
        "set-split" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let orientation = args.get(1).and_then(Value::as_str).map(str::to_owned);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.split = orientation.clone();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::SetSplit {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    orientation,
                },
            );
            Value::Null
        }
        "find" => {
            require(has_permission, "reader.control")?;
            let id = str_arg(args, 0, "id")?;
            let req = args.get(1).unwrap_or(&Value::Null);
            let action = req
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| ComponentImportError::invalid_argument("find.action is required"))?
                .to_owned();
            let query = req
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let case_sensitive = req
                .get("caseSensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let entire_word = req
                .get("entireWord")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let highlight_all = req
                .get("highlightAll")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut st = host.lock();
            let r = st
                .readers
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| not_found_reader(id))?;
            r.find_active = action != "close";
            if r.find_active {
                r.find_query = query.clone();
                r.find_case_sensitive = case_sensitive;
                r.find_entire_word = entire_word;
                r.find_highlight_all = highlight_all;
            } else {
                r.find_total = None;
                r.find_index = None;
            }
            let out = r.to_find_state_json();
            PluginReaderHost::push_action(
                &mut st,
                ReaderControlAction::Find {
                    plugin_id: plugin_id.to_owned(),
                    reader_id: id.to_owned(),
                    action,
                    query,
                    case_sensitive,
                    entire_word,
                    highlight_all,
                },
            );
            out
        }

        // ---- Themes (`reader.read` / `reader.themes`) ----
        "list-themes" => {
            require(has_permission, "reader.read")?;
            let st = host.lock();
            serde_json::to_value(&st.themes).unwrap_or_else(|_| json!([]))
        }
        "get-theme-choice" => {
            let st = host.lock();
            serde_json::to_value(&st.theme_choice)
                .unwrap_or_else(|_| json!({ "light": null, "dark": null }))
        }
        "set-theme-choice" => {
            require(has_permission, "reader.themes")?;
            let choice = args.first().unwrap_or(&Value::Null);
            let light = choice
                .get("light")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let dark = choice
                .get("dark")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut st = host.lock();
            st.theme_choice = ReaderThemeChoice { light, dark };
            PluginReaderHost::push_action(&mut st, ReaderControlAction::ThemesChanged);
            Value::Null
        }
        "save-theme" => {
            require(has_permission, "reader.themes")?;
            let raw = args.first().ok_or_else(|| {
                ComponentImportError::invalid_argument("missing reader-theme")
            })?;
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ComponentImportError::invalid_argument("theme.id is required"))?
                .to_owned();
            let label = raw
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let background = raw
                .get("background")
                .and_then(Value::as_str)
                .unwrap_or("#ffffff")
                .to_owned();
            let foreground = raw
                .get("foreground")
                .and_then(Value::as_str)
                .unwrap_or("#1a1a1a")
                .to_owned();
            let invert_images = raw
                .get("invertImages")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut st = host.lock();
            if st.themes.iter().any(|t| t.id == id && t.builtin) {
                return Err(ComponentImportError::invalid_argument(format!(
                    "built-in theme '{id}' cannot be modified"
                )));
            }
            let spec = ReaderThemeSpec {
                id: id.clone(),
                label,
                background,
                foreground,
                invert_images,
                builtin: false,
            };
            if let Some(slot) = st.themes.iter_mut().find(|t| t.id == id) {
                *slot = spec;
            } else {
                st.themes.push(spec);
            }
            PluginReaderHost::push_action(&mut st, ReaderControlAction::ThemesChanged);
            Value::Null
        }
        "delete-theme" => {
            require(has_permission, "reader.themes")?;
            let id = str_arg(args, 0, "id")?;
            let mut st = host.lock();
            if st.themes.iter().any(|t| t.id == id && t.builtin) {
                return Err(ComponentImportError::invalid_argument(format!(
                    "built-in theme '{id}' cannot be deleted"
                )));
            }
            let before = st.themes.len();
            st.themes.retain(|t| t.id != id);
            if st.themes.len() == before {
                return Err(ComponentImportError::not_found(format!("theme {id}")));
            }
            if st.theme_choice.light.as_deref() == Some(id) {
                st.theme_choice.light = None;
            }
            if st.theme_choice.dark.as_deref() == Some(id) {
                st.theme_choice.dark = None;
            }
            PluginReaderHost::push_action(&mut st, ReaderControlAction::ThemesChanged);
            Value::Null
        }

        _ => return Ok(None),
    };
    Ok(Some(reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow_all(_: &str) -> bool {
        true
    }

    #[test]
    fn reader_state_and_control_round_trip() {
        let host = PluginReaderHost::new();
        host.sync_readers(vec![ReaderSnapshot::basic(
            "ATT1",
            "pdf",
            "ATT1",
            1,
            Some("ITEM1".to_owned()),
            "Paper.pdf",
            false,
            true,
        )]);

        let listed = dispatch_reader_import(&host, "p", "list-readers", &[], &allow_all)
            .unwrap()
            .unwrap();
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
        assert_eq!(listed[0]["id"], "ATT1");

        dispatch_reader_import(
            &host,
            "p",
            "navigate",
            &[json!("ATT1"), json!({ "pageIndex": 4 }), json!({ "skipHistory": false })],
            &allow_all,
        )
        .unwrap();

        let state = dispatch_reader_import(&host, "p", "get-state", &[json!("ATT1")], &allow_all)
            .unwrap()
            .unwrap();
        assert_eq!(state["primary"]["pageIndex"], 4);
        assert_eq!(state["primary"]["pageLabel"], "5");

        let find = dispatch_reader_import(
            &host,
            "p",
            "find",
            &[
                json!("ATT1"),
                json!({
                    "action": "start",
                    "query": "transplant",
                    "caseSensitive": false,
                    "entireWord": false,
                    "highlightAll": true
                }),
            ],
            &allow_all,
        )
        .unwrap()
        .unwrap();
        assert_eq!(find["active"], true);
        assert_eq!(find["query"], "transplant");

        let actions = host.drain_actions();
        assert_eq!(actions.len(), 2);
        assert!(matches!(actions[0], ReaderControlAction::Navigate { .. }));
        assert!(matches!(actions[1], ReaderControlAction::Find { .. }));
    }

    #[test]
    fn refreshed_reader_keeps_only_its_own_current_selection() {
        let host = PluginReaderHost::new();
        let snapshot = |kind: &str, attachment: &str| {
            ReaderSnapshot::basic("reader-a", kind, attachment, 1, None, "Demo", false, true)
        };
        let selected = || {
            dispatch_reader_import(
                &host,
                "p",
                "get-selection",
                &[json!("reader-a")],
                &allow_all,
            )
            .unwrap()
            .unwrap()
        };
        let text = json!({"text": "a selection"});
        host.sync_readers(vec![snapshot("pdf", "ATT1")]);
        host.update_reader("reader-a", |r| r.selection = Some(text.clone()));
        host.sync_readers(vec![snapshot("pdf", "ATT1")]);
        assert_eq!(selected(), text);

        host.update_reader("reader-a", |r| r.selection = None);
        host.sync_readers(vec![snapshot("pdf", "ATT1")]);
        assert_eq!(selected(), Value::Null);

        host.update_reader("reader-a", |r| r.selection = Some(text.clone()));
        host.sync_readers(vec![snapshot("epub", "ATT1")]);
        assert_eq!(selected(), Value::Null);

        host.sync_readers(vec![snapshot("pdf", "ATT1")]);
        host.update_reader("reader-a", |r| r.selection = Some(text.clone()));
        host.sync_readers(vec![snapshot("pdf", "ATT2")]);
        assert_eq!(selected(), Value::Null);
    }

    #[test]
    fn reader_permissions_and_theme_guards_are_enforced() {
        let host = PluginReaderHost::new();
        let err = dispatch_reader_import(&host, "p", "list-readers", &[], &|_| false).unwrap_err();
        assert_eq!(err, ComponentImportError::permission_denied("reader.read"));

        let err = dispatch_reader_import(&host, "p", "delete-theme", &[json!("dark")], &allow_all)
            .unwrap_err();
        assert!(matches!(err, ComponentImportError::Wit(_)));

        dispatch_reader_import(
            &host,
            "p",
            "save-theme",
            &[json!({
                "id": "solarized",
                "label": "Solarized",
                "background": "#fdf6e3",
                "foreground": "#657b83",
                "invertImages": false,
                "builtin": false
            })],
            &allow_all,
        )
        .unwrap();
        assert!(host.themes().iter().any(|t| t.id == "solarized"));
        dispatch_reader_import(&host, "p", "delete-theme", &[json!("solarized")], &allow_all)
            .unwrap();
        assert!(!host.themes().iter().any(|t| t.id == "solarized"));
    }
}
