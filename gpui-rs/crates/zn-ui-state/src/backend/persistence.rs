//! Preferences, read-state persistence, config directory paths, and coalesced atomic writes.

use super::*;

/// Persistence state owned by [`AppState`] (read-state file, read-state metadata, and quit flush).
pub(super) struct PersistenceState {
    pub(super) read_state_path: Option<PathBuf>,
    /// Items marked unread, the read-state install time and the file's on/off switch.
    pub(super) read_meta: read_state::ReadMeta,
    /// `prefs.json` exists but could neither be read nor moved aside: saving would destroy it.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "the browser edition keeps no preferences file")
    )]
    pub(super) prefs_save_blocked: bool,
    /// The preferences as this process last read or saved them. Only what differs is saved, so
    /// that the app and a Citation Manager started on its own keep each other's changes.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) saved_prefs: std::sync::Mutex<PrefsMap>,
    /// Writes queued preference and read-mark files before the process ends.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) quit_flush: Option<Subscription>,
}

/// `prefs.json` as plain JSON.
#[cfg(not(target_arch = "wasm32"))]
pub(super) type PrefsMap = serde_json::Map<String, Value>;

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn prefs_map(prefs: &PersistedPrefs) -> PrefsMap {
    match serde_json::to_value(prefs) {
        Ok(Value::Object(map)) => map,
        _ => PrefsMap::new(),
    }
}

/// Preferences the Citation Manager reads again each time it opens: another process may have
/// changed them.
#[cfg(not(target_arch = "wasm32"))]
const CITATION_PREFS: &[&str] = &[
    "cite_style",
    "recent_cite_styles",
    "universal_picker_default_format",
    "universal_picker_last_format",
    "universal_picker_app_formats",
    "citation_key_format",
    "universal_picker_latex_command",
    "universal_picker_pinned",
    "universal_picker_edge_tab_enabled",
    "edge_cite_sidebar_width",
    "citation_manager_docked",
    "citation_manager_tab",
    "citation_window",
];

/// Coalesced atomic background JSON writer for `prefs.json` and `read-state.json`.
///
/// Desktop users get zero UI-thread file I/O on rapid toggles and arrow-key navigation, while
/// unit tests and `EnvIsolationGuard`-isolated UI tests persist synchronously for deterministic
/// reload assertions. Dropping `AppState` flushes any queued writes cleanly before shutdown.
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod bg_persist {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Map, Value};

    const COALESCE_DELAY: Duration = Duration::from_millis(120);

    enum Write {
        /// The whole file.
        File(String),
        /// Only these entries of a JSON object, `null` to remove one; `whole` if there is no file.
        Entries { changes: Map<String, Value>, whole: String },
    }

    impl Write {
        /// This write with a later one of the same file.
        fn then(self, later: Self) -> Self {
            match (self, later) {
                (Self::Entries { mut changes, .. }, Self::Entries { changes: new, whole }) => {
                    changes.extend(new);
                    Self::Entries { changes, whole }
                }
                (_, later) => later,
            }
        }

        fn run(&self, path: &Path) -> std::io::Result<()> {
            match self {
                Self::File(content) => write_file_atomic(path, content),
                Self::Entries { changes, whole } => write_entries(path, changes, whole),
            }
        }
    }

    /// Change entries of the JSON object in `path`. Two processes that do so take turns.
    fn write_entries(
        path: &Path,
        changes: &Map<String, Value>,
        whole: &str,
    ) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lock = std::fs::File::create(path.with_extension("json.lock"))?;
        // Without the lock (some network folders have none) saving still beats losing the change.
        let _ = lock.lock();
        let saved = std::fs::read(path).ok();
        let Some(mut saved) =
            saved.and_then(|raw| serde_json::from_slice::<Map<String, Value>>(&raw).ok())
        else {
            return write_file_atomic(path, whole);
        };
        for (key, value) in changes {
            if value.is_null() {
                saved.remove(key);
            } else {
                saved.insert(key.clone(), value.clone());
            }
        }
        write_file_atomic(path, &serde_json::to_string_pretty(&saved)?)
    }

    struct State {
        pending: HashMap<PathBuf, Write>,
        deadline: Option<Instant>,
        flush_requested: bool,
        writing: bool,
    }

    struct Writer {
        state: Mutex<State>,
        cv: Condvar,
    }

    static WRITER: OnceLock<Arc<Writer>> = OnceLock::new();

    pub(in crate::backend) fn should_persist_sync() -> bool {
        cfg!(test)
            || std::env::var_os("ZN_CONFIG_DIR").is_some_and(|v| !v.is_empty())
            || std::env::var_os("ZN_READ_STATE").is_some_and(|v| !v.is_empty())
            || std::env::var_os("ZN_SYNC_PERSIST_TEST").is_some_and(|v| !v.is_empty())
    }

    pub(in crate::backend) fn write_file_atomic(path: &Path, content: &str) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = path.with_file_name(format!(
            "{}.{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("zinc.json"),
            std::process::id(),
            nanos
        ));
        std::fs::write(&temp, content)?;
        if let Err(err) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            if std::fs::write(path, content).is_err() {
                return Err(err);
            }
        }
        Ok(())
    }

    fn writer() -> &'static Arc<Writer> {
        WRITER.get_or_init(|| {
            let w = Arc::new(Writer {
                state: Mutex::new(State {
                    pending: HashMap::new(),
                    deadline: None,
                    flush_requested: false,
                    writing: false,
                }),
                cv: Condvar::new(),
            });
            let bg = Arc::clone(&w);
            let _ = std::thread::Builder::new()
                .name("zn-bg-persist".into())
                .spawn(move || loop {
                    let batch: HashMap<PathBuf, Write> = {
                        let mut st = bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.pending.is_empty() {
                                st.flush_requested = false;
                                st.deadline = None;
                                bg.cv.notify_all();
                                st = bg.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                                continue;
                            }
                            if st.flush_requested {
                                break;
                            }
                            let now = Instant::now();
                            let deadline = st.deadline.unwrap_or(now);
                            if now >= deadline {
                                break;
                            }
                            let wait = deadline.saturating_duration_since(now);
                            let (guard, _) = bg
                                .cv
                                .wait_timeout(st, wait)
                                .unwrap_or_else(|e| e.into_inner());
                            st = guard;
                        }
                        st.deadline = None;
                        st.writing = true;
                        std::mem::take(&mut st.pending)
                    };
                    for (path, write) in batch {
                        let _ = write.run(&path);
                    }
                    let mut st = bg.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.writing = false;
                    if st.pending.is_empty() {
                        st.flush_requested = false;
                        bg.cv.notify_all();
                    }
                });
            w
        })
    }

    /// Writes `content` to `path`: soon and off the UI thread, or at once in tests.
    pub(in crate::backend) fn save(path: PathBuf, content: String) {
        save_write(path, Write::File(content));
    }

    /// Like [`save`] for some entries of a JSON object; `whole` is the file if there is none yet.
    pub(in crate::backend) fn save_entries(
        path: PathBuf,
        changes: Map<String, Value>,
        whole: String,
    ) {
        save_write(path, Write::Entries { changes, whole });
    }

    fn save_write(path: PathBuf, write: Write) {
        if !should_persist_sync() {
            enqueue_write(path, write);
        } else if let Err(err) = write.run(&path) {
            eprintln!("zinc-gpui: could not save {}: {err}", path.display());
        }
    }

    pub(in crate::backend) fn enqueue(path: PathBuf, content: String) {
        enqueue_write(path, Write::File(content));
    }

    fn enqueue_write(path: PathBuf, write: Write) {
        let w = writer();
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        let write = match st.pending.remove(&path) {
            Some(earlier) => earlier.then(write),
            None => write,
        };
        st.pending.insert(path, write);
        st.deadline = Some(Instant::now() + COALESCE_DELAY);
        w.cv.notify_all();
    }

    pub(in crate::backend) fn flush() {
        let Some(w) = WRITER.get() else {
            return;
        };
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_empty() && !st.writing {
            return;
        }
        st.flush_requested = true;
        w.cv.notify_all();
        let timeout = Instant::now() + Duration::from_secs(2);
        while !st.pending.is_empty() || st.writing {
            let rem = timeout.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (guard, _) = w
                .cv
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
}

/// What reading the preferences at start-up gave.
pub(super) struct LoadedPrefs {
    pub(super) prefs: PersistedPrefs,
    /// A preferences file is there, usable or not.
    pub(super) existed: bool,
    pub(super) problem: Option<PrefsProblem>,
}

/// Why the preferences file could not be used.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug, PartialEq)]
pub(super) enum PrefsProblem {
    /// It did not parse, and was renamed to this path so nothing in it is lost.
    MovedAside(PathBuf),
    /// It could not be read or renamed: it must not be overwritten.
    Unreadable,
}

impl AppState {
    /// Whether PDF page rendering should use the graphics card right now.
    pub fn effective_pdf_gpu(&self) -> bool {
        self.graphics_mode != GraphicsMode::Cpu && self.pdf_gpu_rendering
    }

    /// Whether local AI search embeddings should use the graphics card right now.
    pub fn effective_embeddings_gpu(&self) -> bool {
        self.graphics_mode != GraphicsMode::Cpu && self.embeddings_gpu
    }

    /// Whether downloadable OCR and layout models should use the graphics card right now.
    pub fn effective_onnx_gpu(&self) -> bool {
        self.graphics_mode != GraphicsMode::Cpu && self.onnx_gpu
    }

    /// Sync runtime GPU flags and refresh the displayed AI search backend label.
    pub fn sync_graphics_runtime(&mut self) {
        super::semantic_search::set_embeddings_gpu_enabled(self.effective_embeddings_gpu());
        super::text_recognition::set_ocr_gpu_enabled(self.effective_onnx_gpu());
        self.refresh_semantic_backend_label();
    }

    pub fn save_prefs_now(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Browser saves look for a PDF in the same places as the app.
            self.services
                .set_fulltext_settings(self.fulltext_settings.clone());
            if self.is_demo || self.persistence_rt.prefs_save_blocked {
                return;
            }
            let mut prefs = PersistedPrefs {
                ui_locale: self.ui_locale.clone(),
                theme_mode: self.theme_mode,
                color_scheme: self.color_scheme,
                custom_accent: self.custom_accent.clone(),
                font_choice: self.font_choice,
                base_font_size: self.base_font_size,
                title_font: self.title_font,
                card_surface: self.card_surface,
                section_header: self.section_header,
                base_palette: self.base_palette,
                contrast_level: self.contrast_level,
                corner_style: self.corner_style,
                item_header_style: self.item_header_style,
                journal_color_style: self.journal_color_style,
                custom_journal: self.custom_journal.clone(),
                custom_theme: self.custom_theme.clone(),
                view_mode: self.view_mode,
                group_by: self.group_by,
                sort_levels: self.sort_levels.clone(),
                qmode: self.qmode,
                left_open: self.left_open,
                right_open: self.right_open,
                sidebar_width: self.sidebar_width,
                itempane_width: self.itempane_width,
                itempane_header_mode: self.itempane_header_mode,
                itempane_header_height: self.itempane_header_height,
                lock_preview_scrolling: self.lock_preview_scrolling,
                two_page_preview: self.two_page_preview,
                two_page_files_preview: self.two_page_files_preview,
                prepare_previews: self.prepare_previews,
                agent_files_section: self.agent_files_section,
                cite_engine: self.cite_engine,
                cite_paper_article_urls: self.cite_paper_article_urls,
                cite_style: self.cite_style.clone(),
                style_list_sort: self.style_list_sort,
                style_list_group: self.style_list_group,
                card_density: self.card_density,
                card_tile_mode: self.card_tile_mode,
                child_order: self.child_order,
                card_fetch_site_icons: self.card_fetch_site_icons,
                show_unread_dots: self.show_unread_dots,
                show_card_tags: self.show_card_tags,
                show_card_star: self.show_card_star,
                show_card_icons: self.show_card_icons,
                show_card_abstract: self.show_card_abstract,
                show_card_venue: self.show_card_venue,
                show_card_doi: self.show_card_doi,
                show_card_citekey: self.show_card_citekey,
                card_fields: self.card_fields.clone(),
                tag_columns: self.tag_columns.clone(),
                show_card_actions: self.show_card_actions,
                show_card_action_primary: self.show_card_action_primary,
                show_card_action_webpage: self.show_card_action_webpage,
                show_card_action_cite: self.show_card_action_cite,
                show_card_action_quick_copy: self.show_card_action_quick_copy,
                show_list_checkboxes: self.show_list_checkboxes,
                visible_columns: self.visible_columns.clone(),
                column_widths: self.column_widths.clone(),
                native_note_editor: self.native_note_editor,
                shortcut_overrides: self.shortcuts.overrides().clone(),
                item_section_order: crate::item_sections::section_order_to_ids(
                    &self.item_section_order,
                ),
                sidebar_section_order: crate::sidebar_sections::sidebar_order_to_ids(
                    &self.sidebar_section_order,
                ),
                hidden_groups: self.hidden_groups.clone(),
                show_hidden_groups: self.show_hidden_groups,
                collapsed_itempane_sections: {
                    let mut ids: Vec<String> = self.collapsed_itempane_sections.iter().cloned().collect();
                    ids.sort();
                    ids
                },
                show_menubar: self.show_menubar,
                custom_titlebar: self.custom_titlebar,
                library_section_open: self.library_section_open,
                collections_section_open: self.collections_section_open,
                searches_section_open: self.searches_section_open,
                groups_section_open: self.groups_section_open,
                tags_section_open: self.tags_section_open,
                show_auto_tags: self.show_auto_tags,
                elastic_scrolling: self.elastic_scrolling,
                reopen_tabs: self.reopen_tabs,
                ask_before_trash: self.ask_before_trash,
                pointer_glow: self.pointer_glow,
                touchpad_scroll_scale: self.touchpad_scroll_scale,
                reader_default_zoom: self.reader_default_zoom.clone(),
                reader_appearance: self.reader_appearance.clone(),
                reader_scroll_mode: self.reader_scroll_mode.clone(),
                reader_spread_mode: self.reader_spread_mode.clone(),
                reader_open_reading_view: self.reader_open_reading_view,
                pdf_open_with: self.pdf_open_with,
                pdf_app: self.pdf_app.clone(),
                graphics_mode: self.graphics_mode,
                pdf_gpu_rendering: self.pdf_gpu_rendering,
                embeddings_gpu: self.embeddings_gpu,
                onnx_gpu: self.onnx_gpu,
                auto_attach_pdfs: self.auto_attach_pdfs,
                auto_tag: self.auto_tag,
                prefer_site_translators: self.prefer_site_translators,
                auto_download_zotero_translators: self.auto_download_zotero_translators,
                openurl_resolver: self.openurl_resolver.clone(),
                fulltext_settings: Some(self.fulltext_settings.clone()),
                item_menu_order: self.item_menu.to_prefs().0,
                item_menu_switches: self.item_menu.to_prefs().1,
                window_frame: self.window_frame.clone(),
                watched_folders: self.watched_folders.clone(),
                recent_cite_styles: self.recent_cite_styles.clone(),
                universal_picker_hotkey_enabled: self.universal_picker_hotkey_enabled,
                universal_picker_hotkey: self.universal_picker_hotkey.clone(),
                // Set below.
                universal_picker_default_format: Default::default(),
                universal_picker_last_format: None,
                universal_picker_app_formats: Default::default(),
                citation_key_format: Default::default(),
                citation_manager_docked: self.citation_manager_docked,
                citation_manager_tab: self.citation_manager_tab,
                citation_window: self.citation_window.clone(),
                universal_picker_latex_command: self.universal_picker_latex_command.clone(),
                universal_picker_pinned: self.universal_picker_pinned,
                universal_picker_edge_tab_enabled: self.universal_picker_edge_tab_enabled,
                edge_cite_sidebar_width: self.edge_cite_sidebar_width,
                watched_documents: self.watched_documents.clone(),
                watched_note_folders: self.watched_note_folders.clone(),
                read_aloud: self.read_aloud.clone(),
                last_seen_version: self.last_seen_version.clone(),
                semantic_search_enabled: self.semantic.enabled,
                semantic_index_pdf_chunks: self.semantic.index_pdf_chunks,
                semantic_endpoint_url: self.semantic.endpoint_url.clone(),
                semantic_model_update_dismissed: self.semantic.legacy_notice_dismissed,
                ai_chat: self.ai_chat.clone(),
            };
            prefs.set_picker_formats((
                self.universal_picker_default_format,
                self.universal_picker_last_format,
                self.universal_picker_app_formats.clone(),
            ));
            let Some(path) = prefs_file_path() else {
                return;
            };
            let Ok(whole) = serde_json::to_string_pretty(&prefs) else {
                return;
            };
            let mut now = prefs_map(&prefs);
            let mut saved = self.saved_prefs();
            let mut changes: PrefsMap = now
                .iter()
                .filter(|(key, value)| saved.get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let gone = saved.keys().filter(|key| !now.contains_key(*key));
            changes.extend(gone.map(|key| (key.clone(), Value::Null)));
            if self.is_secondary_window {
                changes.remove("window_frame");
                match saved.get("window_frame").cloned() {
                    Some(prev) => {
                        now.insert("window_frame".to_owned(), prev);
                    }
                    None => {
                        now.remove("window_frame");
                    }
                }
            }
            *saved = now;
            drop(saved);
            if changes.is_empty() {
                return;
            }
            bg_persist::save_entries(path, changes, whole);
        }
    }

    /// Mirrors a sibling window's `reopen_tabs` preference change without clobbering `prefs.json`
    /// on this window's next preference write.
    pub fn sync_reopen_tabs_from_sibling(&mut self, value: bool, cx: &mut Context<Self>) {
        let changed = self.reopen_tabs != value;
        self.reopen_tabs = value;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.saved_prefs()
                .insert("reopen_tabs".to_owned(), Value::Bool(value));
        }
        if changed {
            cx.notify();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn saved_prefs(&self) -> std::sync::MutexGuard<'_, PrefsMap> {
        self.persistence_rt
            .saved_prefs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Take over what another process changed in the options of the Citation Manager.
    pub(super) fn read_citation_prefs_again(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_demo || self.persistence_rt.prefs_save_blocked {
                return;
            }
            // What this process changed last may still be on its way to the file.
            bg_persist::flush();
            let Some(file) = prefs_file_path()
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|raw| serde_json::from_slice::<PrefsMap>(&raw).ok())
            else {
                return;
            };
            let mut changed: PrefsMap = {
                let mut saved = self.saved_prefs();
                let changed: PrefsMap = CITATION_PREFS
                    .iter()
                    .filter_map(|key| Some((*key, file.get(*key)?)))
                    .filter(|(key, value)| saved.get(*key) != Some(*value))
                    .map(|(key, value)| (key.to_owned(), value.clone()))
                    .collect();
                saved.extend(changed.clone());
                changed
            };
            if changed.is_empty() {
                return;
            }
            // The formats are kept in several entries that belong together.
            for key in CITATION_PREFS.iter().filter(|key| key.contains("format")) {
                if let Some(value) = file.get(*key) {
                    changed.insert((*key).to_owned(), value.clone());
                }
            }
            let has = |key: &str| changed.contains_key(key);
            let Ok(prefs) = serde_json::from_value::<PersistedPrefs>(Value::Object(changed.clone()))
            else {
                return;
            };
            (
                self.universal_picker_default_format,
                self.universal_picker_last_format,
                self.universal_picker_app_formats,
            ) = prefs.picker_formats();
            if has("cite_style") {
                self.cite_style = prefs.cite_style;
            }
            if has("recent_cite_styles") {
                self.recent_cite_styles = prefs.recent_cite_styles;
            }
            if has("universal_picker_latex_command") {
                self.universal_picker_latex_command = prefs.universal_picker_latex_command;
            }
            if has("universal_picker_pinned") {
                self.universal_picker_pinned = prefs.universal_picker_pinned;
            }
            if has("universal_picker_edge_tab_enabled") {
                self.universal_picker_edge_tab_enabled = prefs.universal_picker_edge_tab_enabled;
            }
            if has("edge_cite_sidebar_width") {
                self.edge_cite_sidebar_width = prefs.edge_cite_sidebar_width;
            }
            if has("citation_manager_docked") {
                self.citation_manager_docked = prefs.citation_manager_docked;
            }
            if has("citation_manager_tab") {
                self.citation_manager_tab = prefs.citation_manager_tab;
            }
            if has("citation_window") {
                self.citation_window = prefs.citation_window;
            }
        }
    }

    /// Tell the user their settings file could not be used. The message stays until dismissed.
    pub(super) fn report_prefs_problem(&mut self, problem: &PrefsProblem) {
        let detail = match problem {
            PrefsProblem::MovedAside(kept) => format!(
                "Zinc started with default settings. Your old file was kept as {}.",
                kept.display()
            ),
            PrefsProblem::Unreadable => {
                "Zinc started with default settings and will not save changes to them, so the old file stays as it is."
                    .to_owned()
            }
        };
        let id = self.notifications_rt.alloc_id();
        self.push_toast(
            id,
            zn_i18n::t(zn_i18n::MsgId::StateSettingsCouldNotBeRead).to_string(),
            Some(detail),
            ToastKind::Error,
        );
    }

    pub fn save_read_state_now(&self) {
        if self.is_demo {
            return;
        }
        if let Some(ref path) = self.persistence_rt.read_state_path {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let snapshot = self.read_state_snapshot();
                if bg_persist::should_persist_sync() {
                    let _ = read_state::save_read_state(path, &snapshot);
                } else {
                    bg_persist::enqueue(path.clone(), read_state::render_read_state(&snapshot));
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = path;
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn platform_config_dir(_app_dir: &str) -> Option<PathBuf> {
    None
}

/// Resolves a cross-platform application config directory. `ZN_CONFIG_DIR` (set and not blank)
/// wins on every platform: it is Zinc's own folder (`zotero-next-gpui`) as-is, and any other
/// `app_dir` (the legacy `zotero-next-gpui-rs` and `zotero-next` folders) is looked up inside it, so
/// an isolated run never reads the real user's legacy files. Otherwise:
/// - Windows: `%APPDATA%\<app_dir>` (fallback `%USERPROFILE%\AppData\Roaming\<app_dir>`)
/// - macOS: `$HOME/Library/Application Support/<app_dir>`
/// - Linux / Unix: `$XDG_CONFIG_HOME/<app_dir>` (fallback `$HOME/.config/<app_dir>`)
#[cfg(not(target_arch = "wasm32"))]
pub fn platform_config_dir(app_dir: &str) -> Option<PathBuf> {
    if let Some(root) = zn_ui_theme::platform::config_dir_override() {
        return Some(zn_ui_theme::platform::override_app_dir(&root, app_dir));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(app_dir));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("AppData")
                        .join("Roaming")
                        .join(app_dir),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("Library")
                        .join("Application Support")
                        .join(app_dir),
                );
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(app_dir));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(".config").join(app_dir));
            }
        }
    }
    None
}

/// The library the app opens when no `--db` is given: `ZN_DB`, else `library.sqlite` in the
/// user config dir. The path may not exist yet.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_user_db_path() -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_DB") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    platform_config_dir("zotero-next").map(|dir| dir.join("library.sqlite"))
}

/// Resolves the cross-platform preferences JSON path:
/// - Windows: `%APPDATA%\zotero-next-gpui\prefs.json`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui/prefs.json`
/// - Linux / Unix: `$XDG_CONFIG_HOME/zotero-next-gpui/prefs.json` or `$HOME/.config/zotero-next-gpui/prefs.json`
pub fn prefs_path() -> Option<PathBuf> {
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join("prefs.json"))
}

/// What the saved preferences say to watch while Zinc is closed; `None` when they cannot be read.
/// Reads one small file and opens no library.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_cite_watch_config() -> Option<zn_services::CiteWatchConfig> {
    let raw = std::fs::read(prefs_path()?).ok()?;
    let prefs: PersistedPrefs = serde_json::from_slice(&raw).ok()?;
    Some(prefs.cite_watch_config())
}

/// Whether the saved preferences keep the Citation Manager at the side of the screen.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_citation_manager_docked() -> bool {
    prefs_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|raw| serde_json::from_slice::<PersistedPrefs>(&raw).ok())
        .is_some_and(|prefs| prefs.citation_manager_docked)
}

/// Write preferences that are on their way to the file now.
#[cfg(not(target_arch = "wasm32"))]
pub fn flush_saved_prefs() {
    bg_persist::flush();
}

/// Where the saved preferences say to look for PDFs, `None` when they cannot be read or say nothing.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_fulltext_settings() -> Option<zn_http_fetch::fulltext_sources::FullTextSettings> {
    let raw = std::fs::read(prefs_path()?).ok()?;
    let prefs: PersistedPrefs = serde_json::from_slice(&raw).ok()?;
    prefs.fulltext_settings
}

/// Whether the saved preferences have a document or note folder to watch while Zinc is closed, so
/// the background engine has work to do.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_prefs_watch_documents() -> bool {
    saved_cite_watch_config().is_some_and(|config| config.is_active())
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn prefs_file_path() -> Option<PathBuf> {
    prefs_path()
}

/// Resolves the cross-platform read-state JSON path (`<config_dir>/read-state.json`).
/// Returns `None` in demo mode, on `wasm32`, or when `ZN_READ_STATE=off`.
#[cfg(target_arch = "wasm32")]
pub fn read_state_path(_is_demo: bool) -> Option<PathBuf> {
    None
}

/// Resolves the cross-platform read-state JSON path (`<config_dir>/read-state.json`).
/// Returns `None` in demo mode or when `ZN_READ_STATE=off`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_state_path(is_demo: bool) -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_READ_STATE") {
        let trimmed = env.trim();
        if trimmed == "off" {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if is_demo {
        return None;
    }
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join("read-state.json"))
}

/// Loads persisted read item keys from `path`, gracefully handling missing or malformed files.
#[cfg(target_arch = "wasm32")]
pub fn load_read_keys_from(_path: &Path) -> HashSet<String> {
    HashSet::new()
}

/// Loads the item keys marked read from `path`, gracefully handling missing or malformed files.
/// Reads the old app's file as well as Zinc's first format.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_read_keys_from(path: &Path) -> HashSet<String> {
    read_state::load_read_state(path)
        .map(|file| {
            file.items
                .into_iter()
                .filter(|(_, read)| *read)
                .map(|(key, _)| key)
                .collect()
        })
        .unwrap_or_default()
}

/// Atomically persists `keys` to `path` via a sibling temp file + rename so read marks
/// made just before exit are never lost or half-written (no-op on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn save_read_keys_atomic(_path: &Path, _keys: &HashSet<String>) -> std::io::Result<()> {
    Ok(())
}

/// Atomically persists `keys` as the read items of `path` via a sibling temp file + rename so
/// read marks made just before exit are never lost or half-written. The file keeps the old
/// app's format; the install time and the items marked unread already in it stay.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_read_keys_atomic(path: &Path, keys: &HashSet<String>) -> std::io::Result<()> {
    let mut file = read_state::load_read_state(path).unwrap_or_else(|| read_state::ReadStateFile {
        installed_at: zn_base::util::format_iso_utc(zn_ops::maintenance::now_ms()),
        enabled: true,
        items: Default::default(),
    });
    file.items.retain(|key, read| !*read && !keys.contains(key));
    for key in keys {
        file.items.insert(key.clone(), true);
    }
    read_state::save_read_state(path, &file)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn load_prefs(_is_demo: bool) -> LoadedPrefs {
    LoadedPrefs {
        prefs: PersistedPrefs::default(),
        existed: false,
        problem: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn load_prefs(is_demo: bool) -> LoadedPrefs {
    // A demo never saves, so it leaves a broken file for the real app to report.
    if let Some(loaded) = prefs_file_path().and_then(|path| read_prefs_file(&path, !is_demo)) {
        return loaded;
    }
    // Backward-compatible fallback for older Windows builds that stored prefs under zotero-next-gpui-rs.
    if let Some(legacy_dir) = platform_config_dir("zotero-next-gpui-rs") {
        let legacy_path = legacy_dir.join("prefs.json");
        if let Ok(raw) = std::fs::read_to_string(legacy_path) {
            if let Ok(prefs) = serde_json::from_str(&raw) {
                return LoadedPrefs {
                    prefs,
                    existed: true,
                    problem: None,
                };
            }
        }
    }
    LoadedPrefs {
        prefs: PersistedPrefs::default(),
        existed: false,
        problem: None,
    }
}

/// Read the preferences file at `path`; `None` when there is none. A file that does not parse is
/// renamed to `prefs.json.bad` (with `move_aside`), so the next save cannot destroy it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn read_prefs_file(path: &Path, move_aside: bool) -> Option<LoadedPrefs> {
    let parsed = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<PersistedPrefs>(&bytes).map_err(|_| true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => Err(false),
    };
    let (prefs, problem) = match parsed {
        Ok(prefs) => (prefs, None),
        Err(_) if !move_aside => (PersistedPrefs::default(), None),
        Err(unparsable) => {
            let kept = path.with_extension("json.bad");
            let problem = if unparsable && std::fs::rename(path, &kept).is_ok() {
                PrefsProblem::MovedAside(kept)
            } else {
                PrefsProblem::Unreadable
            };
            (PersistedPrefs::default(), Some(problem))
        }
    };
    Some(LoadedPrefs {
        prefs,
        existed: true,
        problem,
    })
}
