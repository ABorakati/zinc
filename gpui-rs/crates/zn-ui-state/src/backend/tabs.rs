//! Tab strip, split panes, reader/note/new/library tabs, pinning, and closed-tab history.

use super::*;

/// Internal sequence counters for newly created tabs.
pub(super) struct TabsRuntimeState {
    pub(super) next_new_tab_seq: u64,
    pub(super) next_library_tab_seq: u64,
}

impl Default for TabsRuntimeState {
    fn default() -> Self {
        Self {
            next_new_tab_seq: 1,
            next_library_tab_seq: 1,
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

fn strip_note_html_preview(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(512));
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' => {
                in_tag = false;
                let tag = tag_buf
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag.as_str(),
                    "p" | "div" | "br" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => out.push(ch),
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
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
            });
            self.reader_tabs.retain(|t| t.id != att_key);
            if !self.reader_tabs.iter().any(|t| t.item_key == parent_key) {
                self.reader_tab_page_labels.remove(&parent_key);
            }
        } else {
            self.reader_tabs.retain(|t| t.id != att_key);
        }
        self.pinned_tabs.remove(&closed);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Reader(id) if id == att_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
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
            });
        }
        self.pinned_tabs.remove(&closed);
        self.new_tabs.retain(|t| t != id);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::NewTab(tid) if tid == id));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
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
            });
        }
        self.pinned_tabs.remove(&closed);
        self.note_tabs.retain(|t| t.id != note_key);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Note(id) if id == note_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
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
            cx.notify();
        }
    }

    /// Query recent readable PDFs/documents and notes in the current library for the New Tab page.
    pub fn list_recent_pdfs_and_notes(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<NewTabPdfEntry>, Vec<NewTabNoteEntry>) {
        let q = query.trim().to_ascii_lowercase();
        let cap = limit.max(1);
        let mut pdfs = Vec::new();
        let mut notes = Vec::new();

        // 1. Readable attachments (PDF, EPUB, HTML snapshots, images) joined with parent title/meta.
        let pdf_sql = "SELECT a.item_key AS att_key,
                              COALESCE(ai.parent_key, a.item_key) AS item_key,
                              COALESCE(NULLIF(pi.title, ''), NULLIF(ai.title, ''), a.item_key) AS title,
                              COALESCE(pi.creators_summary, '') AS creators,
                              pi.year AS year,
                              COALESCE(a.content_type, '') AS content_type,
                              a.path AS path
                       FROM attachments a
                       JOIN items ai ON ai.key = a.item_key
                       LEFT JOIN items pi ON pi.key = ai.parent_key
                       WHERE ai.deleted = 0
                         AND ai.library_id = ?
                         AND (pi.key IS NULL OR pi.deleted = 0)
                         AND (
                             lower(COALESCE(a.content_type, '')) LIKE '%pdf%'
                             OR lower(COALESCE(a.content_type, '')) LIKE '%epub%'
                             OR lower(COALESCE(a.content_type, '')) LIKE '%html%'
                             OR lower(COALESCE(a.path, '')) LIKE '%.pdf'
                             OR lower(COALESCE(a.path, '')) LIKE '%.epub'
                         )
                       ORDER BY COALESCE(pi.date_modified, ai.date_modified) DESC
                       LIMIT 200";
        if let Ok(rows) = self
            .db
            .query_rows(pdf_sql, &[zn_base::traits::SqlValue::Integer(self.library_id)])
        {
            for row in rows {
                let att_key = row.get_str("att_key").unwrap_or("").to_owned();
                if att_key.is_empty() {
                    continue;
                }
                let item_key = row.get_str("item_key").unwrap_or(&att_key).to_owned();
                let title = row.get_str("title").unwrap_or(&att_key).to_owned();
                let creators = row.get_str("creators").unwrap_or("");
                let year = row.get_i64("year");
                let subtitle = match (creators.is_empty(), year) {
                    (false, Some(y)) => format!("{creators} · {y}"),
                    (false, None) => creators.to_owned(),
                    (true, Some(y)) => y.to_string(),
                    (true, None) => String::new(),
                };
                if !q.is_empty()
                    && !title.to_ascii_lowercase().contains(&q)
                    && !subtitle.to_ascii_lowercase().contains(&q)
                {
                    continue;
                }
                let content_type = row
                    .get_str("content_type")
                    .filter(|s| !s.is_empty())
                    .unwrap_or("application/pdf")
                    .to_owned();
                let file_path = row
                    .get_str("path")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                pdfs.push(NewTabPdfEntry {
                    att_key,
                    item_key,
                    title,
                    subtitle,
                    content_type,
                    file_path,
                });
                if pdfs.len() >= cap {
                    break;
                }
            }
        }

        // 2. Standalone and child notes ordered by date_modified DESC.
        let note_sql = "SELECT n.key AS note_key,
                               n.parent_key AS parent_key,
                               COALESCE(n.title, '') AS title,
                               COALESCE(json_extract(n.data, '$.note'), '') AS note_html,
                               COALESCE(pi.title, '') AS parent_title,
                               COALESCE(n.date_modified, n.date_added, '') AS date_modified
                        FROM items n
                        LEFT JOIN items pi ON pi.key = n.parent_key
                        WHERE n.item_type = 'note'
                          AND n.deleted = 0
                          AND n.library_id = ?
                          AND (pi.key IS NULL OR pi.deleted = 0)
                        ORDER BY n.date_modified DESC
                        LIMIT 200";
        if let Ok(rows) = self
            .db
            .query_rows(note_sql, &[zn_base::traits::SqlValue::Integer(self.library_id)])
        {
            for row in rows {
                let note_key = row.get_str("note_key").unwrap_or("").to_owned();
                if note_key.is_empty() {
                    continue;
                }
                let parent_key = row
                    .get_str("parent_key")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let parent_title = row
                    .get_str("parent_title")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let raw_html = row.get_str("note_html").unwrap_or("");
                let plain = strip_note_html_preview(raw_html);
                let mut lines = plain.lines().map(str::trim).filter(|l| !l.is_empty());
                let first_line = lines.next().unwrap_or("");
                let stored_title = row.get_str("title").unwrap_or("").trim();
                let title = if !stored_title.is_empty() {
                    stored_title.to_owned()
                } else if !first_line.is_empty() {
                    first_line.chars().take(80).collect()
                } else {
                    "Untitled Note".to_owned()
                };
                let snippet: String = lines
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(140)
                    .collect();
                if !q.is_empty()
                    && !title.to_ascii_lowercase().contains(&q)
                    && !plain.to_ascii_lowercase().contains(&q)
                    && !parent_title
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
                {
                    continue;
                }
                let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
                notes.push(NewTabNoteEntry {
                    note_key,
                    parent_key,
                    title,
                    snippet,
                    parent_title,
                    date_modified,
                });
                if notes.len() >= cap {
                    break;
                }
            }
        }

        (pdfs, notes)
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
            });
        }
        self.pinned_tabs.remove(&ActiveTab::Settings);
        self.settings_open = false;
        self.tab_strip_order.retain(|t| *t != ActiveTab::Settings);
        if !self.reconcile_tab_split_after_close(&ActiveTab::Settings) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    pub(super) fn push_closed_tab(&mut self, entry: ClosedTabEntry) {
        const MAX_CLOSED_TAB_HISTORY: usize = 25;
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

    /// Reopen the most recently closed tab from `closed_tab_history` (`Ctrl+Shift+T`).
    pub fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.closed_tab_history.pop() else {
            return false;
        };
        match entry.tab {
            ActiveTab::Reader(id) => {
                if let Some(info) = entry.reader_info {
                    let tab = ActiveTab::Reader(info.id.clone());
                    if !self.reader_tabs.iter().any(|t| t.id == info.id) {
                        self.reader_tabs.push(info);
                    }
                    self.sync_tab_strip_order();
                    self.route_activated_tab_in_split(&tab);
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
                    cx.notify();
                    true
                }
            }
        }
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

    /// Open an additional Library tab scoped to `(library_id, view)` and activate it.
    pub fn open_library_tab(
        &mut self,
        library_id: i64,
        view: LibraryView,
        title: String,
        cx: &mut Context<Self>,
    ) -> String {
        let id = self.tabs_rt.alloc_library_tab_id();
        let clean_title = if title.trim().is_empty() {
            self.library_tab_title(library_id, &view)
        } else {
            title.trim().to_owned()
        };
        self.extra_library_tabs.push(LibraryTabInfo {
            id: id.clone(),
            title: clean_title,
            library_id,
            view,
        });
        self.activate_library_tab(Some(&id), cx);
        id
    }

    /// Close an extra Library tab by `id` and record it in `closed_tab_history`.
    pub fn close_library_tab(&mut self, id: &str, cx: &mut Context<Self>) {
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
        });
        if self.active_library_tab_id.as_deref() == Some(id) {
            let next = self.extra_library_tabs.last().map(|t| t.id.clone());
            self.activate_library_tab(next.as_deref(), cx);
        } else {
            cx.notify();
        }
    }

    /// Activate an extra Library tab by `id`, or the primary `ActiveTab::Library` when `None`.
    pub fn activate_library_tab(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        match id {
            Some(target_id) => {
                if let Some(info) = self
                    .extra_library_tabs
                    .iter()
                    .find(|t| t.id == target_id)
                    .cloned()
                {
                    self.active_library_tab_id = Some(info.id);
                    self.switch_library(info.library_id, info.view, cx);
                }
            }
            None => {
                self.active_library_tab_id = None;
                self.route_activated_tab_in_split(&ActiveTab::Library);
                cx.notify();
            }
        }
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
        } else {
            self.reader_tab_page_labels
                .insert(key.to_owned(), label.to_owned());
        }
    }

    /// Return the current display page label if an open reader tab matches `item_key`.
    pub fn open_reader_page_label_for_item(&self, item_key: &str) -> Option<String> {
        self.reader_tab_page_labels.get(item_key.trim()).cloned()
    }
}
