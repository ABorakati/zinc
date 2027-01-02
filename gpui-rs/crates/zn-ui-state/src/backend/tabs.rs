//! Tab strip, split panes, reader/note/new/library tabs, pinning, and closed-tab history.

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use super::*;

static NEXT_READER_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_reader_window_id() -> u64 {
    NEXT_READER_WINDOW_ID.fetch_add(1, AtomicOrdering::Relaxed)
}

/// Page shown in an open reader tab: either a printed page label from the PDF's
/// `/PageLabels` or the 1-based page number of the PDF file itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderPageSuggestion {
    pub label: String,
    pub is_printed_label: bool,
}

impl ReaderPageSuggestion {
    pub fn printed(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            is_printed_label: true,
        }
    }

    pub fn file_page(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            is_printed_label: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WindowReaderPages {
    last_active_seq: u64,
    active_reader_tab: Option<String>,
    split_other_reader_tab: Option<String>,
    tabs: HashMap<String, (String, ReaderPageSuggestion, u64)>,
    by_item: HashMap<String, (ReaderPageSuggestion, u64)>,
}

/// Process-wide registry of open reader pages across all main windows, ranked by
/// active tab / active split half / last used window.
#[derive(Default)]
pub struct OpenReaderPageRegistry {
    next_seq: u64,
    windows: HashMap<u64, WindowReaderPages>,
}

impl gpui::Global for OpenReaderPageRegistry {}

struct RankedPageCandidate {
    tier: u8,
    window_seq: u64,
    tab_seq: u64,
    suggestion: ReaderPageSuggestion,
}

impl RankedPageCandidate {
    fn beats(&self, other: &Self) -> bool {
        self.tier < other.tier
            || (self.tier == other.tier
                && (self.window_seq > other.window_seq
                    || (self.window_seq == other.window_seq && self.tab_seq > other.tab_seq)))
    }
}

impl WindowReaderPages {
    fn active_and_split_reader_tabs(state: &AppState) -> (Option<&str>, Option<&str>) {
        let (active_tab, other_split_tab) = if let Some(ref split) = state.tab_split {
            match split.focused {
                SplitTabPane::Primary => (&split.primary, Some(&split.secondary)),
                SplitTabPane::Secondary => (&split.secondary, Some(&split.primary)),
            }
        } else {
            (&state.active_tab, None)
        };
        let active_reader_tab = match active_tab {
            ActiveTab::Reader(id) => Some(id.as_str()),
            _ => None,
        };
        let split_other_reader_tab = match other_split_tab {
            Some(ActiveTab::Reader(id)) => Some(id.as_str()),
            _ => None,
        };
        (active_reader_tab, split_other_reader_tab)
    }

    fn snapshot_from(state: &AppState, last_active_seq: u64) -> Self {
        let (active_reader_tab, split_other_reader_tab) = Self::active_and_split_reader_tabs(state);
        let active_reader_tab = active_reader_tab.map(str::to_owned);
        let split_other_reader_tab = split_other_reader_tab.map(str::to_owned);
        let mut tabs = HashMap::new();
        for (att_key, entry) in &state.reader_tab_pages {
            if state.reader_tabs.iter().any(|t| t.id == *att_key) {
                tabs.insert(att_key.clone(), entry.clone());
            }
        }
        let mut by_item = state.reader_item_page_suggestions.clone();
        for (item_key, label) in &state.reader_tab_page_labels {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                by_item
                    .entry(item_key.clone())
                    .or_insert_with(|| (ReaderPageSuggestion::file_page(trimmed), 0));
            }
        }
        Self {
            last_active_seq,
            active_reader_tab,
            split_other_reader_tab,
            tabs,
            by_item,
        }
    }

    /// Resolve the winning candidate directly from `state` without cloning its maps per frame.
    fn best_for_item_in_state(
        state: &AppState,
        last_active_seq: u64,
        item_key: &str,
    ) -> Option<RankedPageCandidate> {
        let (active_reader_tab, split_other_reader_tab) = Self::active_and_split_reader_tabs(state);
        let mut best: Option<RankedPageCandidate> = None;
        let mut consider = |tier: u8, tab_seq: u64, label: &str, is_printed_label: bool| {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                return;
            }
            let cand = RankedPageCandidate {
                tier,
                window_seq: last_active_seq,
                tab_seq,
                suggestion: ReaderPageSuggestion {
                    label: trimmed.to_owned(),
                    is_printed_label,
                },
            };
            if best.as_ref().is_none_or(|cur| cand.beats(cur)) {
                best = Some(cand);
            }
        };

        let is_open_tab = |att_key: &str| state.reader_tabs.iter().any(|t| t.id == att_key);
        if let Some(active_att) = active_reader_tab
            && is_open_tab(active_att)
            && let Some((k, sug, seq)) = state.reader_tab_pages.get(active_att)
            && k == item_key
        {
            consider(0, *seq, &sug.label, sug.is_printed_label);
        }
        if let Some(other_att) = split_other_reader_tab
            && is_open_tab(other_att)
            && let Some((k, sug, seq)) = state.reader_tab_pages.get(other_att)
            && k == item_key
        {
            consider(1, *seq, &sug.label, sug.is_printed_label);
        }
        for (att_key, (k, sug, seq)) in &state.reader_tab_pages {
            if k == item_key && is_open_tab(att_key) {
                consider(2, *seq, &sug.label, sug.is_printed_label);
            }
        }
        if let Some((sug, seq)) = state.reader_item_page_suggestions.get(item_key) {
            consider(3, *seq, &sug.label, sug.is_printed_label);
        } else if let Some(label) = state.reader_tab_page_labels.get(item_key) {
            consider(3, 0, label, false);
        }
        best
    }

    fn best_for_item(&self, item_key: &str) -> Option<RankedPageCandidate> {
        let mut best: Option<RankedPageCandidate> = None;
        let mut consider = |tier: u8, tab_seq: u64, suggestion: &ReaderPageSuggestion| {
            let trimmed = suggestion.label.trim();
            if trimmed.is_empty() {
                return;
            }
            let cand = RankedPageCandidate {
                tier,
                window_seq: self.last_active_seq,
                tab_seq,
                suggestion: ReaderPageSuggestion {
                    label: trimmed.to_owned(),
                    is_printed_label: suggestion.is_printed_label,
                },
            };
            if best.as_ref().is_none_or(|cur| cand.beats(cur)) {
                best = Some(cand);
            }
        };

        if let Some(ref active_att) = self.active_reader_tab
            && let Some((k, sug, seq)) = self.tabs.get(active_att)
            && k == item_key
        {
            consider(0, *seq, sug);
        }
        if let Some(ref other_att) = self.split_other_reader_tab
            && let Some((k, sug, seq)) = self.tabs.get(other_att)
            && k == item_key
        {
            consider(1, *seq, sug);
        }
        for (k, sug, seq) in self.tabs.values() {
            if k == item_key {
                consider(2, *seq, sug);
            }
        }
        if let Some((sug, seq)) = self.by_item.get(item_key) {
            consider(3, *seq, sug);
        }
        best
    }
}

/// Saved state of a single library tab (collection/view, search, and selected paper).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LibraryTabSnapshot {
    pub(super) library_id: i64,
    pub(super) view: LibraryView,
    pub(super) filter_query: String,
    pub(super) qmode: QuickSearchMode,
    pub(super) selected_key: Option<String>,
}

impl From<&LibraryTabInfo> for LibraryTabSnapshot {
    fn from(info: &LibraryTabInfo) -> Self {
        Self {
            library_id: info.library_id,
            view: info.view.clone(),
            filter_query: info.filter_query.clone(),
            qmode: info.qmode,
            selected_key: info.selected_key.clone(),
        }
    }
}

/// What a deferred library tab still needs to load once `ActiveTab::Library` becomes visible.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum PendingLibraryReload {
    #[default]
    None,
    Items,
    All,
}

/// Monotonic close-event sequence shared by closed tabs and closed windows so `Ctrl+Shift+T`
/// reopens whichever was closed last.
pub(super) fn next_close_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, AtomicOrdering::Relaxed)
}

/// Internal sequence counters and per-library-tab state.
pub(super) struct TabsRuntimeState {
    pub(super) next_new_tab_seq: u64,
    pub(super) next_library_tab_seq: u64,
    /// Saved state of the primary Library tab while an extra Library tab is active.
    pub(super) primary_library_tab: Option<LibraryTabSnapshot>,
    /// Deferred reload for a restored Library tab that was not visible at startup.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) pending_library_reload: PendingLibraryReload,
    /// A closed library window queued to reopen via `Ctrl+Shift+T`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) pending_reopen_window: Option<super::open_tabs::SavedWindow>,
}

impl Default for TabsRuntimeState {
    fn default() -> Self {
        Self {
            next_new_tab_seq: 1,
            next_library_tab_seq: 1,
            primary_library_tab: None,
            #[cfg(not(target_arch = "wasm32"))]
            pending_library_reload: PendingLibraryReload::None,
            #[cfg(not(target_arch = "wasm32"))]
            pending_reopen_window: None,
        }
    }
}

impl TabsRuntimeState {
    pub(super) fn alloc_new_tab_id(&mut self) -> String {
        let id = format!("newtab-{}", self.next_new_tab_seq);
        self.next_new_tab_seq = self.next_new_tab_seq.saturating_add(1);
        id
    }

    pub(super) fn alloc_library_tab_id(&mut self) -> String {
        let id = format!("libtab-{}", self.next_library_tab_seq);
        self.next_library_tab_seq = self.next_library_tab_seq.saturating_add(1);
        id
    }
}

/// Why an attachment does not open in a reader tab.
pub(super) enum NotAReaderTab {
    /// Its file is not at `expected`, nor anywhere else Zinc looks.
    FileNotFound { expected: String },
    /// Files of its kind open in another app.
    OtherApp { path: Option<String> },
}

impl AppState {
    /// Whether `open_attachment_tab` opens an attachment whose file is not on this computer: a saved web page at its
    /// address, and in the demo library a PDF as the sample article. The browser version keeps its files elsewhere.
    pub fn opens_without_file(&self, att_key: &str, item_key: &str) -> bool {
        use crate::attachment_kind::{AttachmentKind, classify_attachment};
        if cfg!(target_arch = "wasm32") {
            return true;
        }
        let Ok(Some(detail)) = get_item_detail(&*self.db, att_key) else {
            return false;
        };
        let text = |name: &str| detail.data.get(name).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        let (path, _) = self.resolve_attachment_path_and_url(att_key);
        let content_type = get_attachment_with_base(&*self.db, att_key, self.attachments_base_dir.as_deref())
            .ok()
            .flatten()
            .and_then(|a| a.content_type)
            .unwrap_or_default();
        match classify_attachment(&content_type, path.or_else(|| text("filename")).as_deref()) {
            AttachmentKind::Web => self.resolve_snapshot_url(att_key, item_key).is_some(),
            AttachmentKind::Pdf => self.is_demo,
            _ => false,
        }
    }

    pub fn open_attachment_tab(
        &mut self,
        att_key: &str,
        title: &str,
        item_key: &str,
        cx: &mut Context<Self>,
    ) {
        // Ensure reading-view serif families are loaded lazily on first reader tab open.
        zn_ui_theme::ensure_font_family_loaded(cx, "Literata");
        zn_ui_theme::ensure_font_family_loaded(cx, "Source Serif 4");
        if self.reader_tabs.iter().any(|t| t.id == att_key) {
            self.route_activated_tab_in_split(&ActiveTab::Reader(att_key.to_owned()));
            self.sync_reader_page_registry(cx);
            cx.notify();
            return;
        }
        let info = match self.reader_tab_info(att_key, title, item_key) {
            Ok(info) => info,
            Err(NotAReaderTab::FileNotFound { expected }) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastFileNotFound).to_string(),
                    Some(zn_i18n::tf(
                        zn_i18n::MsgId::ToastFileShouldBeAt,
                        &[("path", zn_i18n::Arg::Ltr(&expected))],
                    )),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
            Err(NotAReaderTab::OtherApp { path }) => {
                if let Some(path) = path.as_deref() {
                    self.confirm_or_open_external_attachment(Path::new(path), Some(att_key), cx);
                }
                return;
            }
        };
        self.reader_tabs.push(info);
        let tab_ref = ActiveTab::Reader(att_key.to_owned());
        self.sync_tab_strip_order();
        if !self.tab_strip_order.contains(&tab_ref) {
            self.tab_strip_order.push(tab_ref.clone());
        }
        self.route_activated_tab_in_split(&tab_ref);
        self.sync_reader_page_registry(cx);
        cx.notify();
    }

    /// What a reader tab on the attachment shows: its file and the kind of file, looked up now.
    pub(super) fn reader_tab_info(
        &self,
        att_key: &str,
        title: &str,
        item_key: &str,
    ) -> Result<ReaderTabInfo, NotAReaderTab> {
        let att =
            get_attachment_with_base(&*self.db, att_key, self.attachments_base_dir.as_deref())
                .ok()
                .flatten();
        let mut file_path = att
            .as_ref()
            .and_then(|a| a.path.clone())
            .filter(|p| !p.trim().is_empty());
        let storage_prefix_name = file_path
            .as_deref()
            .and_then(|p| p.strip_prefix("storage:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        // Saved web pages (and files brought in from other managers) often have no path in the
        // database: their file lives in this library's own `storage/<key>/` folder (or Zotero's
        // `storage/<key>/` folder when synced from Zotero).
        let file_missing = file_path
            .as_deref()
            .map_or(true, |p| !Path::new(p).exists());
        // The recorded file name tells the type apart when the row has neither a path nor a
        // content type.
        let mut filename_hint: Option<String> = storage_prefix_name.clone();
        if file_missing {
            let filename = get_item_detail(&*self.db, att_key)
                .ok()
                .flatten()
                .and_then(|d| {
                    d.data
                        .get("filename")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .or(storage_prefix_name);
            if let Some(found) =
                locate_stored_attachment_file(&self.db_path, att_key, filename.as_deref())
            {
                file_path = Some(found);
            }
            filename_hint = filename;
        }
        let stored_type = att
            .as_ref()
            .and_then(|a| a.content_type.clone())
            .unwrap_or_default();
        let type_hint_path: Option<String> = file_path.clone().or(filename_hint);
        let kind =
            crate::attachment_kind::classify_attachment(&stored_type, type_hint_path.as_deref());

        // Only PDFs, e-books, saved pages and images open inside Zinc; everything else goes to
        // the computer's default app.
        #[cfg(not(target_arch = "wasm32"))]
        let file_exists = file_path.as_deref().is_some_and(|p| Path::new(p).exists());
        #[cfg(target_arch = "wasm32")]
        {
            if kind == crate::attachment_kind::AttachmentKind::Pdf
                && !file_path.as_deref().is_some_and(|p| p.starts_with("mem://"))
            {
                file_path = Some(att_key.to_owned());
            }
        }
        #[cfg(target_arch = "wasm32")]
        let file_exists = true;
        if kind != crate::attachment_kind::AttachmentKind::Web && !file_exists {
            if self.is_demo && kind == crate::attachment_kind::AttachmentKind::Pdf {
                // Placeholder article for demo items that have no file of their own.
                file_path = find_sample_pdf();
            } else {
                let expected = file_path
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| {
                        Path::new(&self.db_path)
                            .parent()
                            .map(|d| d.join("storage").join(att_key))
                            .unwrap_or_else(|| PathBuf::from("storage").join(att_key))
                            .to_string_lossy()
                            .into_owned()
                    });
                return Err(NotAReaderTab::FileNotFound { expected });
            }
        }
        // When a web snapshot has no local file on disk (e.g. unsynced or stale `storage:` path),
        // clear the dead path so the web tab falls back to its recorded URL instead of asking the
        // local reader endpoint to serve a missing file.
        if kind == crate::attachment_kind::AttachmentKind::Web && !file_exists {
            file_path = None;
        }
        if kind == crate::attachment_kind::AttachmentKind::External {
            return Err(NotAReaderTab::OtherApp { path: file_path });
        }
        let content_type = if kind == crate::attachment_kind::AttachmentKind::Image {
            crate::attachment_kind::image_mime_for(&stored_type, type_hint_path.as_deref())
                .unwrap_or("image/png")
                .to_owned()
        } else {
            Some(stored_type.clone())
                .filter(|c| !c.trim().is_empty())
                .or_else(|| {
                    type_hint_path
                        .as_deref()
                        .and_then(|p| Path::new(p).extension())
                        .and_then(|e| e.to_str())
                        .and_then(|e| match e.to_ascii_lowercase().as_str() {
                            "html" | "htm" => Some("text/html".to_owned()),
                            "xhtml" | "xht" => Some("application/xhtml+xml".to_owned()),
                            "mhtml" | "mht" => Some("multipart/related".to_owned()),
                            "epub" => Some("application/epub+zip".to_owned()),
                            _ => None,
                        })
                })
                .unwrap_or_else(|| "application/pdf".into())
        };
        Ok(ReaderTabInfo {
            id: att_key.to_owned(),
            item_key: item_key.to_owned(),
            title: title.to_owned(),
            file_path,
            content_type,
        })
    }

    pub fn close_reader_tab(&mut self, att_key: &str, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.institutional_pdf.remove_tab(att_key);
        let closed = ActiveTab::Reader(att_key.to_owned());
        let was_active = self.active_tab == closed;
        let closed_info = self.reader_tabs.iter().find(|t| t.id == att_key).cloned();
        if let Some(info) = closed_info {
            let parent_key = info.item_key.clone();
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: info.title.clone(),
                reader_info: Some(info),
                note_info: None,
                library_info: None,
                closed_at: 0,
            });
            self.reader_tabs.retain(|t| t.id != att_key);
            self.reader_tab_pages.remove(att_key);
            if !self.reader_tabs.iter().any(|t| t.item_key == parent_key) {
                self.reader_tab_page_labels.remove(&parent_key);
                self.reader_item_page_suggestions.remove(&parent_key);
            } else {
                self.refresh_legacy_page_label_for_item(&parent_key);
            }
        } else {
            self.reader_tabs.retain(|t| t.id != att_key);
            self.reader_tab_pages.remove(att_key);
        }
        self.pinned_tabs.remove(&closed);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Reader(id) if id == att_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_plugin_reader_state();
        cx.notify();
    }

    /// Reconciles `tab_strip_order` with live tabs (`ActiveTab::Library` is always live, along
    /// with `reader_tabs`, `note_tabs`, `new_tabs`, and `settings_open`) in user-reordered order.
    pub fn all_tabs_in_order(&self) -> Vec<ActiveTab> {
        let mut live: Vec<ActiveTab> = Vec::new();
        for tab in &self.tab_strip_order {
            let exists = match tab {
                ActiveTab::Library => true,
                ActiveTab::Reader(id) => self.reader_tabs.iter().any(|t| t.id == *id),
                ActiveTab::Note(id) => self.note_tabs.iter().any(|t| t.id == *id),
                ActiveTab::NewTab(id) => self.new_tabs.iter().any(|t| t == id),
                ActiveTab::Settings => self.settings_open,
                ActiveTab::Chat(id) => self.chats.is_tab(*id),
            };
            if exists && !live.contains(tab) {
                live.push(tab.clone());
            }
        }
        if !live.contains(&ActiveTab::Library) {
            live.insert(0, ActiveTab::Library);
        }
        for t in &self.reader_tabs {
            let tab = ActiveTab::Reader(t.id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        for t in &self.note_tabs {
            let tab = ActiveTab::Note(t.id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        for id in &self.new_tabs {
            let tab = ActiveTab::NewTab(id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        for chat in &self.chats.list {
            let tab = ActiveTab::Chat(chat.id);
            if chat.place == ChatPlace::Tab && !live.contains(&tab) {
                live.push(tab);
            }
        }
        if self.settings_open && !live.contains(&ActiveTab::Settings) {
            live.push(ActiveTab::Settings);
        }
        if !self.pinned_tabs.is_empty() {
            live.sort_by_key(|tab| !self.pinned_tabs.contains(tab));
        }
        live
    }

    /// Reconciles live closable tabs (`reader_tabs`, `note_tabs`, `new_tabs`, and `settings_open`)
    /// in user-reordered order, excluding `ActiveTab::Library`.
    pub fn closable_tabs_in_order(&self) -> Vec<ActiveTab> {
        self.all_tabs_in_order()
            .into_iter()
            .filter(|t| *t != ActiveTab::Library)
            .collect()
    }

    pub(super) fn sync_tab_strip_order(&mut self) {
        self.tab_strip_order = self.all_tabs_in_order();
    }

    /// Reorder any open tab (including `ActiveTab::Library`) before or after `target` in the top tab strip.
    pub fn reorder_tab(
        &mut self,
        dragged: &ActiveTab,
        target: &ActiveTab,
        place_after: bool,
        cx: &mut Context<Self>,
    ) {
        if dragged == target {
            return;
        }
        let from_sidebar = matches!(dragged, ActiveTab::Chat(id) if !self.chats.is_tab(*id));
        self.take_chat_as_tab(dragged);
        self.sync_tab_strip_order();
        let Some(from_idx) = self.tab_strip_order.iter().position(|t| t == dragged) else {
            return;
        };
        if !self.tab_strip_order.iter().any(|t| t == target) {
            return;
        }
        let item = self.tab_strip_order.remove(from_idx);
        let Some(target_idx) = self.tab_strip_order.iter().position(|t| t == target) else {
            self.tab_strip_order.push(item);
            return;
        };
        let insert_idx = if place_after {
            target_idx + 1
        } else {
            target_idx
        };
        self.tab_strip_order.insert(insert_idx, item);

        // Keep `reader_tabs` and `note_tabs` in matching relative order for any consumers iterating them.
        let mut new_readers = Vec::with_capacity(self.reader_tabs.len());
        for tab in &self.tab_strip_order {
            if let ActiveTab::Reader(id) = tab {
                if let Some(pos) = self.reader_tabs.iter().position(|r| r.id == *id) {
                    new_readers.push(self.reader_tabs.remove(pos));
                }
            }
        }
        new_readers.append(&mut self.reader_tabs);
        self.reader_tabs = new_readers;

        let mut new_notes = Vec::with_capacity(self.note_tabs.len());
        for tab in &self.tab_strip_order {
            if let ActiveTab::Note(id) = tab {
                if let Some(pos) = self.note_tabs.iter().position(|n| n.id == *id) {
                    new_notes.push(self.note_tabs.remove(pos));
                }
            }
        }
        new_notes.append(&mut self.note_tabs);
        self.note_tabs = new_notes;

        cx.notify();
        // A chat that left the sidebar stays on screen.
        if from_sidebar {
            self.select_tab(dragged.clone(), cx);
        }
    }

    /// True if `tab` is currently visible (either the active tab or one of the two split panes).
    pub fn is_tab_visible(&self, tab: &ActiveTab) -> bool {
        self.active_tab == *tab
            || self
                .tab_split
                .as_ref()
                .is_some_and(|s| s.primary == *tab || s.secondary == *tab)
    }

    /// Activate `tab`, updating split pane focus or replacing the focused pane when split is active.
    pub fn select_tab(&mut self, tab: ActiveTab, cx: &mut Context<Self>) {
        self.take_chat_as_tab(&tab);
        self.route_activated_tab_in_split(&tab);
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        cx.notify();
    }

    /// Move focus to `pane` within the active 2-pane split tab view.
    pub fn focus_split_pane(&mut self, pane: SplitTabPane, cx: &mut Context<Self>) {
        if let Some(ref mut split) = self.tab_split {
            split.focused = pane;
            self.active_tab = match pane {
                SplitTabPane::Primary => split.primary.clone(),
                SplitTabPane::Secondary => split.secondary.clone(),
            };
            self.sync_reader_page_registry(cx);
            cx.notify();
        }
    }

    /// Enter, update, or toggle a 2-pane split tab view (strictly two distinct open tabs max).
    pub fn toggle_or_set_split(
        &mut self,
        orientation: SplitTabOrientation,
        companion: Option<ActiveTab>,
        cx: &mut Context<Self>,
    ) {
        if let Some(comp) = companion {
            self.take_chat_as_tab(&comp);
            let primary = self.active_tab.clone();
            if comp == primary {
                self.toggle_or_set_split(orientation, None, cx);
                return;
            }
            let ratio = self.tab_split.as_ref().map(|s| s.ratio).unwrap_or(0.5);
            self.tab_split = Some(TabSplitState {
                orientation,
                primary,
                secondary: comp.clone(),
                focused: SplitTabPane::Secondary,
                ratio,
            });
            self.active_tab = comp;
            self.sync_reader_page_registry(cx);
            self.maybe_load_deferred_library_tab(cx);
            cx.notify();
            return;
        }
        if let Some(current_orientation) = self.tab_split.as_ref().map(|s| s.orientation) {
            if current_orientation == orientation {
                self.close_tab_split(cx);
            } else if let Some(ref mut split) = self.tab_split {
                split.orientation = orientation;
                cx.notify();
            }
            return;
        }
        let primary = self.active_tab.clone();
        let secondary = match self
            .all_tabs_in_order()
            .into_iter()
            .rev()
            .find(|t| *t != primary)
        {
            Some(t) => t,
            None => {
                let id = self.tabs_rt.alloc_new_tab_id();
                self.sync_tab_strip_order();
                self.new_tabs.push(id.clone());
                let nt = ActiveTab::NewTab(id);
                self.tab_strip_order.push(nt.clone());
                nt
            }
        };
        self.tab_split = Some(TabSplitState {
            orientation,
            primary,
            secondary: secondary.clone(),
            focused: SplitTabPane::Secondary,
            ratio: 0.5,
        });
        self.active_tab = secondary;
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        cx.notify();
    }

    /// Update the primary pane size fraction in the active split view (clamped to `0.20..=0.80`).
    pub fn set_split_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        if !ratio.is_finite() {
            return;
        }
        let clamped = ratio.clamp(0.20, 0.80);
        if let Some(ref mut split) = self.tab_split {
            if (split.ratio - clamped).abs() > 0.001 {
                split.ratio = clamped;
                cx.notify();
            }
        }
    }

    /// Swap the primary and secondary panes while keeping the same tab focused.
    pub fn swap_split_panes(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut split) = self.tab_split {
            std::mem::swap(&mut split.primary, &mut split.secondary);
            split.focused = match split.focused {
                SplitTabPane::Primary => SplitTabPane::Secondary,
                SplitTabPane::Secondary => SplitTabPane::Primary,
            };
            self.sync_reader_page_registry(cx);
            cx.notify();
        }
    }

    /// Exit split tab view, keeping the focused pane's tab active.
    pub fn close_tab_split(&mut self, cx: &mut Context<Self>) {
        if let Some(split) = self.tab_split.take() {
            self.active_tab = match split.focused {
                SplitTabPane::Primary => split.primary,
                SplitTabPane::Secondary => split.secondary,
            };
            self.sync_reader_page_registry(cx);
            cx.notify();
        }
    }

    /// Exit split tab view by dismissing `pane`, keeping the surviving pane active.
    pub fn close_split_pane(&mut self, pane: SplitTabPane, cx: &mut Context<Self>) {
        if let Some(split) = self.tab_split.take() {
            self.active_tab = match pane {
                SplitTabPane::Primary => split.secondary,
                SplitTabPane::Secondary => split.primary,
            };
            self.sync_reader_page_registry(cx);
            cx.notify();
        }
    }

    pub(super) fn reconcile_tab_split_after_close(&mut self, closed: &ActiveTab) -> bool {
        let Some(split) = self.tab_split.take() else {
            return false;
        };
        if split.primary == *closed {
            self.active_tab = split.secondary;
            true
        } else if split.secondary == *closed {
            self.active_tab = split.primary;
            true
        } else {
            self.tab_split = Some(split);
            false
        }
    }

    fn replace_tab_in_split(&mut self, old: &ActiveTab, new: &ActiveTab) {
        let Some(mut split) = self.tab_split.take() else {
            return;
        };
        if split.primary == *old {
            if split.secondary == *new {
                self.active_tab = new.clone();
                return;
            }
            split.primary = new.clone();
            if split.focused == SplitTabPane::Primary {
                self.active_tab = new.clone();
            }
        } else if split.secondary == *old {
            if split.primary == *new {
                self.active_tab = new.clone();
                return;
            }
            split.secondary = new.clone();
            if split.focused == SplitTabPane::Secondary {
                self.active_tab = new.clone();
            }
        }
        self.tab_split = Some(split);
    }

    fn route_activated_tab_in_split(&mut self, tab: &ActiveTab) {
        if let Some(ref mut split) = self.tab_split {
            if split.primary == *tab {
                split.focused = SplitTabPane::Primary;
            } else if split.secondary == *tab {
                split.focused = SplitTabPane::Secondary;
            } else {
                match split.focused {
                    SplitTabPane::Primary => split.primary = tab.clone(),
                    SplitTabPane::Secondary => split.secondary = tab.clone(),
                }
            }
        }
        self.active_tab = tab.clone();
    }

    /// Open a fresh New Tab start page (PDF Reader / Full-Screen Note Editor launcher).
    pub fn open_new_tab(&mut self, cx: &mut Context<Self>) -> String {
        let id = self.tabs_rt.alloc_new_tab_id();
        self.sync_tab_strip_order();
        self.new_tabs.push(id.clone());
        let tab = ActiveTab::NewTab(id.clone());
        self.tab_strip_order.push(tab.clone());
        self.route_activated_tab_in_split(&tab);
        self.sync_reader_page_registry(cx);
        cx.notify();
        id
    }

    pub fn close_new_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        let closed = ActiveTab::NewTab(id.to_owned());
        let was_active = self.active_tab == closed;
        if self.new_tabs.iter().any(|t| t == id) {
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: zn_ui_theme::tr(zn_i18n::MsgId::StateTabNewTab).to_string(),
                reader_info: None,
                note_info: None,
                library_info: None,
                closed_at: 0,
            });
        }
        self.pinned_tabs.remove(&closed);
        self.new_tabs.retain(|t| t != id);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::NewTab(tid) if tid == id));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        cx.notify();
    }

    /// Open an existing note in a full-screen Note Editor/Reader tab, optionally replacing a
    /// New Tab slot in place.
    pub fn open_note_tab(
        &mut self,
        note_key: &str,
        title: &str,
        parent_key: Option<String>,
        replace_new_tab: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.sync_tab_strip_order();
        let tab = ActiveTab::Note(note_key.to_owned());
        let clean_title = if title.trim().is_empty() {
            "Untitled Note".to_owned()
        } else {
            title.trim().to_owned()
        };
        if let Some(existing) = self.note_tabs.iter_mut().find(|n| n.id == note_key) {
            existing.title = clean_title;
            if parent_key.is_some() {
                existing.parent_key = parent_key;
            }
            if let Some(nt_id) = replace_new_tab {
                let old_nt = ActiveTab::NewTab(nt_id.to_owned());
                self.new_tabs.retain(|t| t != nt_id);
                self.tab_strip_order.retain(|t| *t != old_nt);
                self.replace_tab_in_split(&old_nt, &tab);
            }
            self.route_activated_tab_in_split(&tab);
            self.sync_reader_page_registry(cx);
            cx.notify();
            return;
        }
        self.note_tabs.push(NoteTabInfo {
            id: note_key.to_owned(),
            parent_key,
            title: clean_title,
        });
        if let Some(nt_id) = replace_new_tab {
            let old_nt = ActiveTab::NewTab(nt_id.to_owned());
            self.new_tabs.retain(|t| t != nt_id);
            if let Some(slot) = self.tab_strip_order.iter_mut().find(|t| **t == old_nt) {
                *slot = tab.clone();
            } else {
                self.tab_strip_order.push(tab.clone());
            }
            self.replace_tab_in_split(&old_nt, &tab);
        } else {
            self.tab_strip_order.push(tab.clone());
        }
        self.route_activated_tab_in_split(&tab);
        self.sync_reader_page_registry(cx);
        cx.notify();
    }

    pub fn update_note_tab_title(&mut self, note_key: &str, title: &str, cx: &mut Context<Self>) {
        let clean = if title.trim().is_empty() {
            "Untitled Note".to_owned()
        } else {
            title.trim().to_owned()
        };
        if let Some(t) = self.note_tabs.iter_mut().find(|n| n.id == note_key) {
            if t.title != clean {
                t.title = clean;
                cx.notify();
            }
        }
    }

    pub fn close_note_tab(&mut self, note_key: &str, cx: &mut Context<Self>) {
        let closed = ActiveTab::Note(note_key.to_owned());
        let was_active = self.active_tab == closed;
        if let Some(info) = self.note_tabs.iter().find(|t| t.id == note_key).cloned() {
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: info.title.clone(),
                reader_info: None,
                note_info: Some(info),
                library_info: None,
                closed_at: 0,
            });
        }
        self.pinned_tabs.remove(&closed);
        self.note_tabs.retain(|t| t.id != note_key);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Note(id) if id == note_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        cx.notify();
    }

    /// Create a fresh standalone note in the active library and open it in a full-screen Note tab.
    pub fn create_and_open_note_tab(
        &mut self,
        initial_title: Option<&str>,
        replace_new_tab: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if !self.guard_writable(cx) {
            return None;
        }
        let heading = initial_title.map(str::trim).filter(|s| !s.is_empty());
        let html = if let Some(h) = heading {
            let escaped = h
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!("<div data-schema-version=\"9\"><h1>{escaped}</h1><p></p></div>")
        } else {
            "<div data-schema-version=\"9\"><p></p></div>".to_owned()
        };
        let mut map = Map::new();
        map.insert("itemType".into(), json!("note"));
        map.insert("note".into(), Value::String(html));
        let Ok(det) = create_item(
            &*self.db,
            &map,
            Some(self.library_id),
            CreateItemOptions::default(),
        ) else {
            self.upsert_toast(None, "Could not create note.", None, ToastKind::Error, cx);
            return None;
        };
        let key = det
            .data
            .get("key")
            .and_then(Value::as_str)
            .map(str::to_owned)?;
        self.reindex_item(&key);
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::MenuNewNote, std::slice::from_ref(&key));
        self.reload_items_sync();
        let tab_title = heading.unwrap_or("Untitled Note");
        self.open_note_tab(&key, tab_title, None, replace_new_tab, cx);
        Some(key)
    }

    /// Open a PDF / document attachment in a Reader tab, replacing a New Tab slot in place.
    pub fn open_attachment_replacing_new_tab(
        &mut self,
        att_key: &str,
        title: &str,
        item_key: &str,
        replace_new_tab: &str,
        cx: &mut Context<Self>,
    ) {
        if self.open_pdf_elsewhere(att_key, item_key, cx) {
            return;
        }
        self.sync_tab_strip_order();
        let old_nt = ActiveTab::NewTab(replace_new_tab.to_owned());
        let new_tab = ActiveTab::Reader(att_key.to_owned());
        let already_open = self.reader_tabs.iter().any(|t| t.id == att_key);
        let new_tab_pos = self.tab_strip_order.iter().position(|t| *t == old_nt);
        let prev_split = self.tab_split.clone();
        self.open_attachment_tab(att_key, title, item_key, cx);
        // Only remove/replace the NewTab if the attachment actually opened as a reader tab
        // (external attachments open in the OS app and leave `reader_tabs` unchanged).
        if self.reader_tabs.iter().any(|t| t.id == att_key) {
            self.new_tabs.retain(|t| t != replace_new_tab);
            if already_open {
                self.tab_strip_order.retain(|t| *t != old_nt);
            } else if let Some(pos) = new_tab_pos {
                self.tab_strip_order.retain(|t| *t != new_tab);
                if let Some(slot) = self.tab_strip_order.get_mut(pos) {
                    *slot = new_tab.clone();
                } else {
                    self.tab_strip_order.push(new_tab.clone());
                }
            }
            self.tab_split = prev_split;
            self.replace_tab_in_split(&old_nt, &new_tab);
            self.route_activated_tab_in_split(&new_tab);
            self.sync_reader_page_registry(cx);
            cx.notify();
        }
    }

    pub fn open_settings(&mut self, section: Option<&str>, cx: &mut Context<Self>) {
        // Ensure all bundled UI font choices are available when Appearance settings open.
        zn_ui_theme::register_bundled_fonts(cx);
        self.settings_open = true;
        // Another open window may have changed it.
        self.other_ai_apps = Self::read_other_ai_apps();
        if let Some(s) = section {
            self.settings_section = s.to_owned();
        }
        self.service_status.translator_count = self.translators.count();
        if is_cite_section(&self.settings_section) {
            self.ensure_cite_preview(cx);
        }
        self.sync_tab_strip_order();
        if !self.tab_strip_order.contains(&ActiveTab::Settings) {
            self.tab_strip_order.push(ActiveTab::Settings);
        }
        self.route_activated_tab_in_split(&ActiveTab::Settings);
        self.sync_reader_page_registry(cx);
        cx.notify();
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        let was_active = self.active_tab == ActiveTab::Settings;
        if self.settings_open {
            self.push_closed_tab(ClosedTabEntry {
                tab: ActiveTab::Settings,
                title: zn_ui_theme::tr(zn_i18n::MsgId::A11ySettings).to_string(),
                reader_info: None,
                note_info: None,
                library_info: None,
                closed_at: 0,
            });
        }
        self.pinned_tabs.remove(&ActiveTab::Settings);
        self.settings_open = false;
        self.tab_strip_order.retain(|t| *t != ActiveTab::Settings);
        if !self.reconcile_tab_split_after_close(&ActiveTab::Settings) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        self.sync_reader_page_registry(cx);
        self.maybe_load_deferred_library_tab(cx);
        cx.notify();
    }

    pub(super) fn push_closed_tab(&mut self, mut entry: ClosedTabEntry) {
        const MAX_CLOSED_TAB_HISTORY: usize = 25;
        entry.closed_at = next_close_seq();
        if self.closed_tab_history.len() >= MAX_CLOSED_TAB_HISTORY {
            let overflow = self.closed_tab_history.len() + 1 - MAX_CLOSED_TAB_HISTORY;
            self.closed_tab_history.drain(0..overflow);
        }
        self.closed_tab_history.push(entry);
    }

    /// Pin or unpin `tab`, keeping pinned tabs stably sorted to the front of `tab_strip_order`.
    pub fn toggle_pin_tab(&mut self, tab: &ActiveTab, cx: &mut Context<Self>) {
        if !self.pinned_tabs.remove(tab) {
            self.pinned_tabs.insert(tab.clone());
        }
        self.sync_tab_strip_order();
        cx.notify();
    }

    /// Reopen the most recently closed tab or library window (`Ctrl+Shift+T`).
    pub fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if super::open_tabs::closed_window_is_most_recent(self, cx)
            && let Some(window) = cx.global_mut::<super::open_tabs::ClosedWindows>().pop()
        {
            self.tabs_rt.pending_reopen_window = Some(window);
            cx.notify();
            return true;
        }
        let Some(entry) = self.closed_tab_history.pop() else {
            return false;
        };
        self.reopen_closed_tab_entry(entry, cx)
    }

    /// Reopen a specific closed tab from `closed_tab_history` (e.g. from the Tabs Switcher).
    pub fn reopen_closed_tab_at(&mut self, hist_idx: usize, cx: &mut Context<Self>) -> bool {
        if hist_idx >= self.closed_tab_history.len() {
            return false;
        }
        let entry = self.closed_tab_history.remove(hist_idx);
        self.reopen_closed_tab_entry(entry, cx)
    }

    fn reopen_closed_tab_entry(&mut self, entry: ClosedTabEntry, cx: &mut Context<Self>) -> bool {
        match entry.tab {
            ActiveTab::Reader(id) => {
                if let Some(info) = entry.reader_info {
                    let tab = ActiveTab::Reader(info.id.clone());
                    if !self.reader_tabs.iter().any(|t| t.id == info.id) {
                        self.reader_tabs.push(info);
                    }
                    self.sync_tab_strip_order();
                    self.route_activated_tab_in_split(&tab);
                    self.sync_reader_page_registry(cx);
                    cx.notify();
                    return true;
                }
                let tab = ActiveTab::Reader(id);
                if self
                    .reader_tabs
                    .iter()
                    .any(|t| ActiveTab::Reader(t.id.clone()) == tab)
                {
                    self.route_activated_tab_in_split(&tab);
                    self.sync_reader_page_registry(cx);
                    cx.notify();
                    return true;
                }
                false
            }
            ActiveTab::Note(id) => {
                if let Some(info) = entry.note_info {
                    let tab = ActiveTab::Note(info.id.clone());
                    if !self.note_tabs.iter().any(|t| t.id == info.id) {
                        self.note_tabs.push(info);
                    }
                    self.sync_tab_strip_order();
                    self.route_activated_tab_in_split(&tab);
                    self.sync_reader_page_registry(cx);
                    cx.notify();
                    return true;
                }
                let tab = ActiveTab::Note(id);
                if self
                    .note_tabs
                    .iter()
                    .any(|t| ActiveTab::Note(t.id.clone()) == tab)
                {
                    self.route_activated_tab_in_split(&tab);
                    self.sync_reader_page_registry(cx);
                    cx.notify();
                    return true;
                }
                false
            }
            ActiveTab::NewTab(id) => {
                if !self.new_tabs.contains(&id) {
                    self.new_tabs.push(id.clone());
                }
                let tab = ActiveTab::NewTab(id);
                self.sync_tab_strip_order();
                self.route_activated_tab_in_split(&tab);
                self.sync_reader_page_registry(cx);
                cx.notify();
                true
            }
            ActiveTab::Settings => {
                self.open_settings(None, cx);
                true
            }
            ActiveTab::Chat(id) => self.reopen_chat(id, cx),
            ActiveTab::Library => {
                if let Some(info) = entry.library_info {
                    let id = info.id.clone();
                    if !self.extra_library_tabs.iter().any(|t| t.id == id) {
                        self.extra_library_tabs.push(info);
                    }
                    self.activate_library_tab(Some(&id), cx);
                    true
                } else {
                    self.route_activated_tab_in_split(&ActiveTab::Library);
                    self.sync_reader_page_registry(cx);
                    self.maybe_load_deferred_library_tab(cx);
                    cx.notify();
                    true
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_pending_reopen_window(&self) -> bool {
        self.tabs_rt.pending_reopen_window.is_some()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn take_pending_reopen_window(&mut self) -> Option<super::open_tabs::SavedWindow> {
        self.tabs_rt.pending_reopen_window.take()
    }

    pub fn open_tabs_switcher(&mut self, cx: &mut Context<Self>) {
        if !self.tabs_switcher_open {
            self.tabs_switcher_open = true;
            cx.notify();
        }
    }

    pub fn close_tabs_switcher(&mut self, cx: &mut Context<Self>) {
        if self.tabs_switcher_open {
            self.tabs_switcher_open = false;
            cx.notify();
        }
    }

    pub fn request_new_window(&mut self, cx: &mut Context<Self>) {
        self.pending_new_window_request = true;
        cx.notify();
    }

    pub fn take_pending_new_window_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_new_window_request)
    }

    pub(super) fn library_tab_title(&self, library_id: i64, view: &LibraryView) -> String {
        match view {
            LibraryView::MyLibrary => self
                .libraries
                .iter()
                .find(|l| l.id == library_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "My Library".to_owned()),
            LibraryView::Unfiled => "Unfiled Items".to_owned(),
            LibraryView::Publications => "My Publications".to_owned(),
            LibraryView::Trash => "Trash".to_owned(),
            LibraryView::Duplicates => "Duplicate Items".to_owned(),
            LibraryView::Collection(k) => self
                .collections
                .iter()
                .find(|c| c.key == *k)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "Collection".to_owned()),
            LibraryView::SavedSearch(k) => self
                .saved_searches
                .iter()
                .find(|s| s.key == *k)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Saved Search".to_owned()),
        }
    }

    pub(super) fn current_library_tab_snapshot(&self) -> LibraryTabSnapshot {
        LibraryTabSnapshot {
            library_id: self.library_id,
            view: self.view.clone(),
            filter_query: self.filter_query.clone(),
            qmode: self.qmode,
            selected_key: self.primary_selected.clone(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn primary_library_tab_snapshot(&self) -> LibraryTabSnapshot {
        if self.active_library_tab_id.is_none() {
            self.current_library_tab_snapshot()
        } else {
            self.tabs_rt
                .primary_library_tab
                .clone()
                .unwrap_or_else(|| self.current_library_tab_snapshot())
        }
    }

    pub(super) fn clear_pending_library_reload(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.tabs_rt.pending_library_reload = PendingLibraryReload::None;
        }
    }

    fn save_active_library_tab_state(&mut self) {
        let snap = self.current_library_tab_snapshot();
        if let Some(active_id) = self.active_library_tab_id.clone() {
            let new_title = self
                .extra_library_tabs
                .iter()
                .find(|t| t.id == active_id)
                .filter(|t| t.library_id != snap.library_id || t.view != snap.view)
                .map(|_| self.library_tab_title(snap.library_id, &snap.view));
            if let Some(tab) = self
                .extra_library_tabs
                .iter_mut()
                .find(|t| t.id == active_id)
            {
                if let Some(title) = new_title {
                    tab.title = title;
                }
                tab.library_id = snap.library_id;
                tab.view = snap.view;
                tab.filter_query = snap.filter_query;
                tab.qmode = snap.qmode;
                tab.selected_key = snap.selected_key;
            }
        } else {
            self.tabs_rt.primary_library_tab = Some(snap);
        }
    }

    /// Record a library tab's collection, search, and selection without querying items yet, so
    /// tabs restored behind a PDF or Note tab load their list only once shown.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn defer_library_tab_state(&mut self, snap: LibraryTabSnapshot) {
        let library_changed = self.library_id != snap.library_id;
        self.library_id = snap.library_id;
        self.selected_views.clear();
        self.view = snap.view;
        self.tag_filter.clear();
        self.filter_query = snap.filter_query;
        self.qmode = snap.qmode;
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level =
            zn_search::searches::types::SearchResultLevel::TopLevelItems;
        self.fulltext_hits.clear();
        self.fulltext_total = 0;
        self.hybrid_search_hits.clear();
        self.editing_field = None;
        self.editing_note_key = None;
        if let Some(key) = snap.selected_key {
            self.selected_keys = vec![key.clone()];
            self.primary_selected = Some(key);
        } else {
            self.selected_keys.clear();
            self.primary_selected = None;
        }
        self.focus_index = 0;
        self.selected_detail = None;
        self.invalidate_selection_cache();
        // Always drop any pre-loaded first-paint rows while the Library tab is hidden so
        // revealing it reloads the full saved view and never loses a selection past row 60.
        self.list_load.cancel_hydration();
        if library_changed {
            self.list_load.bg_tags_rx = None;
        }
        self.items.clear();
        self.groups.clear();
        self.total_items = 0;
        if library_changed {
            self.collections.clear();
            self.tags.clear();
            self.auto_only_tags.clear();
            self.expanded_items.clear();
            self.item_children.clear();
            self.list_load.duplicates_loaded = false;
            self.list_load.duplicates_library_id = None;
            self.duplicates_loading = false;
            self.tags_loaded = false;
            self.tags_loading = false;
            self.list_load.tags_library_id = None;
        }
        self.bump_items_revision();
        self.tabs_rt.pending_library_reload = if library_changed {
            PendingLibraryReload::All
        } else {
            PendingLibraryReload::Items
        };
    }

    pub(super) fn maybe_load_deferred_library_tab(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.tabs_rt.pending_library_reload == PendingLibraryReload::None
                || !self.is_tab_visible(&ActiveTab::Library)
            {
                return;
            }
            let reload = std::mem::take(&mut self.tabs_rt.pending_library_reload);
            let snap = self.current_library_tab_snapshot();
            self.apply_library_tab_state(
                snap,
                false,
                true,
                reload == PendingLibraryReload::All,
                cx,
            );
        }
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    pub(super) fn flush_deferred_library_tab_sync(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let reload = std::mem::take(&mut self.tabs_rt.pending_library_reload);
            match reload {
                PendingLibraryReload::None => {}
                PendingLibraryReload::All => self.reload_all_sync(),
                PendingLibraryReload::Items => self.reload_items_sync(),
            }
        }
    }

    /// Apply a library tab's collection, search, and selection in a single transition.
    pub(super) fn apply_library_tab_state(
        &mut self,
        snap: LibraryTabSnapshot,
        activate_tab: bool,
        force_reload_items: bool,
        force_reload_all: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_pending_library_reload();
        let library_changed = force_reload_all || self.library_id != snap.library_id;
        let query_changed = library_changed
            || force_reload_items
            || self.view != snap.view
            || self.filter_query != snap.filter_query
            || self.qmode != snap.qmode
            || !self.selected_views.is_empty()
            || !self.tag_filter.is_empty()
            || self.active_advanced_search.is_some();

        self.library_id = snap.library_id;
        if let LibraryView::Collection(ref key) = snap.view {
            self.record_recent_collection(key);
        }
        self.selected_views.clear();
        self.view = snap.view;
        if activate_tab {
            self.route_activated_tab_in_split(&ActiveTab::Library);
            self.sync_reader_page_registry(cx);
        }
        self.tag_filter.clear();
        self.filter_query = snap.filter_query;
        self.qmode = snap.qmode;
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level =
            zn_search::searches::types::SearchResultLevel::TopLevelItems;
        self.editing_field = None;
        self.editing_note_key = None;

        if !query_changed && !self.items.is_empty() {
            match snap.selected_key {
                Some(key) => {
                    if let Some(idx) = self.items.iter().position(|i| i.key == key) {
                        self.selected_keys = vec![key.clone()];
                        self.primary_selected = Some(key);
                        self.focus_index = idx;
                    } else if self.library_still_loading() {
                        self.selected_keys = vec![key.clone()];
                        self.primary_selected = Some(key);
                        self.focus_index = 0;
                        self.list_load.select_first_after_query = false;
                    } else {
                        self.selected_keys.clear();
                        self.primary_selected = None;
                        self.focus_index = 0;
                    }
                    self.invalidate_selection_cache();
                    self.load_selected_detail_sync();
                    self.sync_services_selection();
                }
                None => {
                    self.selected_keys.clear();
                    self.primary_selected = None;
                    self.focus_index = 0;
                    self.selected_detail = None;
                    self.invalidate_selection_cache();
                    self.sync_services_selection();
                }
            }
            cx.notify();
            return;
        }

        self.fulltext_hits.clear();
        self.fulltext_total = 0;
        self.hybrid_search_hits.clear();
        if library_changed {
            self.expanded_items.clear();
            self.item_children.clear();
            self.list_load.duplicates_loaded = false;
            self.list_load.duplicates_library_id = None;
            self.duplicates_loading = false;
            self.tags_loaded = false;
            self.tags_loading = false;
            self.list_load.tags_library_id = None;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.list_load.bg_tags_rx = None;
                self.list_load.cancel_hydration();
            }
        }
        if matches!(self.view, LibraryView::Duplicates) {
            self.ensure_duplicates_loaded_async(cx);
        }
        if self.async_ui_ops_ok() {
            self.items.clear();
            self.groups.clear();
            self.total_items = 0;
            if library_changed {
                self.collections.clear();
                self.tags.clear();
                self.auto_only_tags.clear();
            }
            self.bump_items_revision();
            match snap.selected_key {
                Some(key) => {
                    self.selected_keys = vec![key.clone()];
                    self.primary_selected = Some(key);
                    self.focus_index = 0;
                    self.list_load.select_first_after_query = false;
                    self.invalidate_selection_cache();
                    self.load_selected_detail_sync();
                }
                None => {
                    self.selected_keys.clear();
                    self.primary_selected = None;
                    self.focus_index = 0;
                    self.selected_detail = None;
                    self.list_load.select_first_after_query = true;
                    self.invalidate_selection_cache();
                }
            }
            self.sync_services_selection();
            if library_changed {
                self.search_pending = true;
                self.reload_all_async(cx);
            } else {
                self.reload_items_async_or_sync(cx);
            }
            cx.notify();
        } else {
            if library_changed {
                self.reload_all_sync();
            } else {
                self.reload_items_sync();
            }
            self.search_semantically_again(cx);
            match snap.selected_key {
                Some(key) => {
                    if let Some(idx) = self.items.iter().position(|i| i.key == key) {
                        self.selected_keys = vec![key.clone()];
                        self.primary_selected = Some(key);
                        self.focus_index = idx;
                    } else {
                        self.selected_keys.clear();
                        self.primary_selected = None;
                        self.focus_index = 0;
                    }
                }
                None => {
                    if let Some(first) = self.items.first().map(|i| i.key.clone()) {
                        self.selected_keys = vec![first.clone()];
                        self.primary_selected = Some(first);
                        self.focus_index = 0;
                    } else {
                        self.selected_keys.clear();
                        self.primary_selected = None;
                        self.focus_index = 0;
                    }
                }
            }
            self.invalidate_selection_cache();
            self.load_selected_detail_sync();
            self.sync_services_selection();
            #[cfg(target_arch = "wasm32")]
            self.spawn_wasm_hydration_if_needed(cx);
            cx.notify();
        }
    }

    /// Open an additional Library tab scoped to `(library_id, view)` and activate it.
    pub fn open_library_tab(
        &mut self,
        library_id: i64,
        view: LibraryView,
        title: String,
        cx: &mut Context<Self>,
    ) -> String {
        self.save_active_library_tab_state();
        let id = self.tabs_rt.alloc_library_tab_id();
        let clean_title = if title.trim().is_empty() {
            self.library_tab_title(library_id, &view)
        } else {
            title.trim().to_owned()
        };
        let qmode = self.qmode;
        self.extra_library_tabs.push(LibraryTabInfo {
            id: id.clone(),
            title: clean_title,
            library_id,
            view: view.clone(),
            filter_query: String::new(),
            qmode,
            selected_key: None,
        });
        self.active_library_tab_id = Some(id.clone());
        self.apply_library_tab_state(
            LibraryTabSnapshot {
                library_id,
                view,
                filter_query: String::new(),
                qmode,
                selected_key: None,
            },
            true,
            false,
            false,
            cx,
        );
        id
    }

    /// Close an extra Library tab by `id` and record it in `closed_tab_history`.
    pub fn close_library_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        let was_active_library = self.active_library_tab_id.as_deref() == Some(id);
        if was_active_library {
            self.save_active_library_tab_state();
        }
        let Some(pos) = self.extra_library_tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let info = self.extra_library_tabs.remove(pos);
        self.push_closed_tab(ClosedTabEntry {
            tab: ActiveTab::Library,
            title: info.title.clone(),
            reader_info: None,
            note_info: None,
            library_info: Some(info),
            closed_at: 0,
        });
        if was_active_library {
            if let Some(next) = self.extra_library_tabs.last().cloned() {
                let snap = LibraryTabSnapshot::from(&next);
                self.active_library_tab_id = Some(next.id);
                self.apply_library_tab_state(snap, true, false, false, cx);
            } else {
                self.active_library_tab_id = None;
                if let Some(primary) = self.tabs_rt.primary_library_tab.clone() {
                    self.apply_library_tab_state(primary, true, false, false, cx);
                } else {
                    self.route_activated_tab_in_split(&ActiveTab::Library);
                    self.sync_reader_page_registry(cx);
                    self.maybe_load_deferred_library_tab(cx);
                    cx.notify();
                }
            }
        } else {
            cx.notify();
        }
    }

    /// Activate an extra Library tab by `id`, or the primary `ActiveTab::Library` when `None`.
    pub fn activate_library_tab(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        if self.active_library_tab_id.as_deref() == id {
            self.route_activated_tab_in_split(&ActiveTab::Library);
            self.sync_reader_page_registry(cx);
            self.maybe_load_deferred_library_tab(cx);
            cx.notify();
            return;
        }
        match id {
            Some(target_id) => {
                let Some(snap) = self
                    .extra_library_tabs
                    .iter()
                    .find(|t| t.id == target_id)
                    .map(LibraryTabSnapshot::from)
                else {
                    return;
                };
                self.save_active_library_tab_state();
                self.active_library_tab_id = Some(target_id.to_owned());
                self.apply_library_tab_state(snap, true, false, false, cx);
            }
            None => {
                self.save_active_library_tab_state();
                self.active_library_tab_id = None;
                if let Some(primary) = self.tabs_rt.primary_library_tab.clone() {
                    self.apply_library_tab_state(primary, true, false, false, cx);
                } else {
                    self.route_activated_tab_in_split(&ActiveTab::Library);
                    self.sync_reader_page_registry(cx);
                    self.maybe_load_deferred_library_tab(cx);
                    cx.notify();
                }
            }
        }
    }

    fn refresh_legacy_page_label_for_item(&mut self, item_key: &str) {
        let key = item_key.trim();
        if key.is_empty() {
            return;
        }
        // Clear any stale legacy entry before recomputing so best_for_item_in_state
        // cannot read back a closed tab's old label through reader_tab_page_labels.
        self.reader_tab_page_labels.remove(key);
        if let Some(best) = WindowReaderPages::best_for_item_in_state(self, 0, key) {
            self.reader_tab_page_labels
                .insert(key.to_owned(), best.suggestion.label);
        }
    }

    /// Sync this window's open reader tabs, active tab, and split state into the global
    /// cross-window registry without changing window activation order (unless registering
    /// for the first time).
    pub fn sync_reader_page_registry(&self, cx: &mut Context<Self>) {
        if let Some(existing) = cx
            .try_global::<OpenReaderPageRegistry>()
            .and_then(|reg| reg.windows.get(&self.reader_window_id))
            && existing.last_active_seq > 0
        {
            let snap = WindowReaderPages::snapshot_from(self, existing.last_active_seq);
            if *existing == snap {
                return;
            }
            cx.global_mut::<OpenReaderPageRegistry>()
                .windows
                .insert(self.reader_window_id, snap);
            return;
        }
        let reg = cx.default_global::<OpenReaderPageRegistry>();
        reg.next_seq = reg.next_seq.saturating_add(1);
        let seq = reg.next_seq;
        let snap = WindowReaderPages::snapshot_from(self, seq);
        reg.windows.insert(self.reader_window_id, snap);
    }

    /// Record that this main window became the active/focused window so its open readers
    /// take priority over older windows when suggesting a citation page.
    pub fn note_window_activated(&mut self, cx: &mut Context<Self>) {
        let reg = cx.default_global::<OpenReaderPageRegistry>();
        reg.next_seq = reg.next_seq.saturating_add(1);
        let seq = reg.next_seq;
        let snap = WindowReaderPages::snapshot_from(self, seq);
        reg.windows.insert(self.reader_window_id, snap);
    }

    /// Remove this window from the global open-reader registry when the window closes.
    pub fn unregister_reader_window(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<OpenReaderPageRegistry>().is_some() {
            cx.global_mut::<OpenReaderPageRegistry>()
                .windows
                .remove(&self.reader_window_id);
        }
    }

    /// Record the current display page suggestion for a specific reader attachment tab.
    pub fn set_reader_tab_page_label(
        &mut self,
        att_key: &str,
        item_key: &str,
        suggestion: ReaderPageSuggestion,
        cx: &mut Context<Self>,
    ) {
        let att = att_key.trim();
        let key = item_key.trim();
        if att.is_empty() || key.is_empty() {
            return;
        }
        let label = suggestion.label.trim();
        if label.is_empty() {
            self.reader_tab_pages.remove(att);
        } else {
            self.reader_page_seq = self.reader_page_seq.saturating_add(1);
            let cleaned = ReaderPageSuggestion {
                label: label.to_owned(),
                is_printed_label: suggestion.is_printed_label,
            };
            self.reader_tab_pages
                .insert(att.to_owned(), (key.to_owned(), cleaned, self.reader_page_seq));
        }
        self.refresh_legacy_page_label_for_item(key);
        self.sync_reader_page_registry(cx);
    }

    /// Record the current display page suggestion by parent item key (without a specific tab id).
    pub fn set_reader_item_page_suggestion(
        &mut self,
        item_key: &str,
        suggestion: ReaderPageSuggestion,
        cx: &mut Context<Self>,
    ) {
        let key = item_key.trim();
        if key.is_empty() {
            return;
        }
        let label = suggestion.label.trim();
        if label.is_empty() {
            self.reader_item_page_suggestions.remove(key);
            self.reader_tab_page_labels.remove(key);
        } else {
            self.reader_page_seq = self.reader_page_seq.saturating_add(1);
            let cleaned = ReaderPageSuggestion {
                label: label.to_owned(),
                is_printed_label: suggestion.is_printed_label,
            };
            self.reader_tab_page_labels
                .insert(key.to_owned(), cleaned.label.clone());
            self.reader_item_page_suggestions
                .insert(key.to_owned(), (cleaned, self.reader_page_seq));
        }
        self.sync_reader_page_registry(cx);
    }

    /// Record the current display page label for a reader tab's parent item key.
    pub fn set_reader_item_page_label(&mut self, item_key: &str, page_label: &str) {
        let key = item_key.trim();
        let label = page_label.trim();
        if key.is_empty() {
            return;
        }
        if label.is_empty() {
            self.reader_tab_page_labels.remove(key);
            self.reader_item_page_suggestions.remove(key);
        } else {
            self.reader_page_seq = self.reader_page_seq.saturating_add(1);
            self.reader_tab_page_labels
                .insert(key.to_owned(), label.to_owned());
            self.reader_item_page_suggestions.insert(
                key.to_owned(),
                (ReaderPageSuggestion::file_page(label), self.reader_page_seq),
            );
        }
    }

    /// Return the winning open reader page suggestion for `item_key` within this window.
    pub fn open_reader_page_suggestion_for_item(
        &self,
        item_key: &str,
    ) -> Option<ReaderPageSuggestion> {
        let key = item_key.trim();
        if key.is_empty() {
            return None;
        }
        WindowReaderPages::best_for_item_in_state(self, 0, key).map(|c| c.suggestion)
    }

    /// Resolve the winning open reader page suggestion for `item_key` across all open main
    /// windows: active reader / active half of a split first, then visible split companion,
    /// then background reader tabs, breaking ties by last used window.
    pub fn resolve_open_reader_page_for_item(
        &self,
        item_key: &str,
        cx: &gpui::App,
    ) -> Option<ReaderPageSuggestion> {
        let key = item_key.trim();
        if key.is_empty() {
            return None;
        }
        let reg = cx.try_global::<OpenReaderPageRegistry>();
        let self_seq = reg
            .and_then(|r| r.windows.get(&self.reader_window_id))
            .map_or(0, |w| w.last_active_seq);
        let mut best = WindowReaderPages::best_for_item_in_state(self, self_seq, key);
        if let Some(reg) = reg {
            for (&win_id, win) in &reg.windows {
                if win_id == self.reader_window_id {
                    continue;
                }
                if let Some(cand) = win.best_for_item(key)
                    && best.as_ref().is_none_or(|cur| cand.beats(cur))
                {
                    best = Some(cand);
                }
            }
        }
        best.map(|c| c.suggestion)
    }

    /// Return the current display page label for a specific reader attachment tab, falling back
    /// to any open reader tab matching `item_key`.
    pub fn open_reader_page_label_for_tab(
        &self,
        att_key: &str,
        item_key: &str,
    ) -> Option<String> {
        if let Some((_, sug, _)) = self.reader_tab_pages.get(att_key.trim())
            && !sug.label.trim().is_empty()
        {
            return Some(sug.label.clone());
        }
        self.open_reader_page_label_for_item(item_key)
    }

    /// Return the current display page label if an open reader tab matches `item_key`.
    pub fn open_reader_page_label_for_item(&self, item_key: &str) -> Option<String> {
        self.open_reader_page_suggestion_for_item(item_key)
            .map(|s| s.label)
    }
}
